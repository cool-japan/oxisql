//! Whose turn it is on a connection.
//!
//! All clones of a [`SqliteConnection`](crate::SqliteConnection) are one connection of the engine, and that has one
//! transaction. A call has the turn for as long as it runs, and a transaction has it from its `BEGIN` until it is committed,
//! rolled back or dropped: what another task does with the connection meanwhile comes before or after it, never into it.
//!
//! The task that has opened a transaction may go on with the connection, and with statements prepared from it. These run
//! inside of its transaction, as everywhere with SQLite: there is no other way to use a prepared statement in a transaction.
//! Two futures that one task drives at the same time (`join!`) are the same task here.
//!
//! Nobody waits for ever. Who waits behind one that does nothing for half a minute, or that has the turn for ten minutes,
//! gets an [`OxiSqlError::Timeout`] that says who it is.

use limbo::support::{now, sleep};
use oxisql_core::OxiSqlError;
use std::fmt;
use std::future::{poll_fn, Future};
use std::pin::pin;
use std::sync::{Mutex as StdMutex, MutexGuard as StdGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

/// For how long one waits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Patience {
    /// Behind somebody who does nothing with the connection.
    pub(crate) idle: Duration,
    /// Behind the same one, whatever it does.
    pub(crate) same: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(30),
            same: Duration::from_secs(600),
        }
    }
}

/// Who calls: a task of tokio, or a thread where there is none.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    Task(tokio::task::Id),
    Thread(std::thread::ThreadId),
}

impl Who {
    fn here() -> Self {
        match tokio::task::try_id() {
            Some(id) => Who::Task(id),
            None => Who::Thread(std::thread::current().id()),
        }
    }
}

impl fmt::Display for Who {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Who::Task(id) => write!(f, "task {id}"),
            Who::Thread(id) => write!(f, "{id:?}"),
        }
    }
}

struct Holder {
    /// Counts the turns of the connection.
    number: u64,
    who: Who,
    transaction: bool,
    since: Duration,
    /// When it last began or ended a statement.
    active: Duration,
    /// How many statements it runs just now.
    running: usize,
}

#[derive(Default)]
struct State {
    holder: Option<Holder>,
    last: u64,
}

#[derive(Default)]
pub(crate) struct Turn {
    lock: Mutex<()>,
    state: StdMutex<State>,
    patience: Patience,
}

impl Turn {
    #[cfg(test)]
    pub(crate) fn with(patience: Patience) -> Self {
        Self {
            patience,
            ..Self::default()
        }
    }

    fn state(&self) -> StdGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For a call. Inside of a transaction of the same task it has nothing to wait for.
    pub(crate) async fn enter(&self) -> Result<Guard<'_>, OxiSqlError> {
        let who = Who::here();
        let inside = matches!(&self.state().holder, Some(h) if h.transaction && h.who == who);
        if inside {
            return Ok(Guard {
                turn: self,
                _held: None,
            });
        }
        self.take(who, false).await
    }

    /// Only if nobody has it, not even a transaction of the same task.
    pub(crate) fn try_enter(&self) -> Option<Guard<'_>> {
        let held = self.lock.try_lock().ok()?;
        Some(self.taken(held, Who::here(), false))
    }

    /// For a transaction.
    pub(crate) async fn begin(&self) -> Result<Guard<'_>, OxiSqlError> {
        self.take(Who::here(), true).await
    }

    async fn take(&self, who: Who, transaction: bool) -> Result<Guard<'_>, OxiSqlError> {
        let held = match self.lock.try_lock() {
            Ok(held) => held,
            Err(_) => self.queue(who, transaction).await?,
        };
        Ok(self.taken(held, who, transaction))
    }

    fn taken<'a>(&'a self, held: MutexGuard<'a, ()>, who: Who, transaction: bool) -> Guard<'a> {
        let now = now();
        let mut state = self.state();
        state.last += 1;
        state.holder = Some(Holder {
            number: state.last,
            who,
            transaction,
            since: now,
            active: now,
            running: 0,
        });
        Guard {
            turn: self,
            _held: Some(held),
        }
    }

    async fn queue(&self, who: Who, transaction: bool) -> Result<MutexGuard<'_, ()>, OxiSqlError> {
        let mut lock = pin!(self.lock.lock());
        let begin = now();
        // The one who is in front, and since when.
        let mut front = (0, begin);
        loop {
            let now = now();
            let time = match &self.state().holder {
                None => Duration::ZERO,
                Some(holder) => {
                    if front.0 != holder.number {
                        front = (holder.number, now);
                    }
                    let idle = match holder.running {
                        0 => now.saturating_sub(holder.active.max(begin)),
                        _ => Duration::ZERO,
                    };
                    let left = self.patience.idle.saturating_sub(idle);
                    let left = left.min((front.1 + self.patience.same).saturating_sub(now));
                    if left.is_zero() {
                        return Err(holder.keeps_us_waiting(now, now - begin, who, transaction));
                    }
                    left
                }
            };
            let mut time = pin!(sleep(time.max(Duration::from_millis(1))));
            let turn = poll_fn(|cx| match lock.as_mut().poll(cx) {
                Poll::Ready(held) => Poll::Ready(Some(held)),
                Poll::Pending => time.as_mut().poll(cx).map(|()| None),
            });
            if let Some(held) = turn.await {
                return Ok(held);
            }
        }
    }
}

impl Holder {
    /// The error of one who has waited for this one.
    fn keeps_us_waiting(
        &self,
        now: Duration,
        waited: Duration,
        who: Who,
        transaction: bool,
    ) -> OxiSqlError {
        let seconds = |time: Duration| time.as_secs_f64().round();
        let mut text = format!(
            "the connection was not free for {} s: {} of {} has it since {} s",
            seconds(waited),
            if self.transaction {
                "a transaction"
            } else {
                "a statement"
            },
            self.who,
            seconds(now.saturating_sub(self.since)),
        );
        if self.running == 0 {
            let idle = seconds(now.saturating_sub(self.active));
            text.push_str(&format!(", and has done nothing with it for {idle} s"));
        }
        text.push_str(match (self.transaction, self.who == who) {
            (true, true) if transaction => {
                ". It is the same task: a transaction cannot be opened inside of another one, commit or drop the first before"
            }
            (true, _) => {
                ". Commit it, roll it back or drop it, or give each task a connection of its own; inside of a transaction \
                 use the functions of the transaction"
            }
            (false, _) => "",
        });
        OxiSqlError::Timeout(text)
    }
}

/// The turn, until it is dropped.
pub(crate) struct Guard<'a> {
    turn: &'a Turn,
    /// `None`: the transaction around us has it.
    _held: Option<MutexGuard<'a, ()>>,
}

impl<'a> Guard<'a> {
    /// A statement runs for as long as the answer lives.
    pub(crate) fn work(&self) -> Work<'a> {
        if let Some(holder) = &mut self.turn.state().holder {
            holder.running += 1;
            holder.active = now();
        }
        Work(self.turn)
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if self._held.is_some() {
            self.turn.state().holder = None;
        }
    }
}

pub(crate) struct Work<'a>(&'a Turn);

impl Drop for Work<'_> {
    fn drop(&mut self) {
        if let Some(holder) = &mut self.0.state().holder {
            holder.running = holder.running.saturating_sub(1);
            holder.active = now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const SHORT: Patience = Patience {
        idle: Duration::from_millis(80),
        same: Duration::from_millis(400),
    };

    fn text<T>(answer: Result<T, OxiSqlError>) -> String {
        match answer {
            Err(OxiSqlError::Timeout(text)) => text,
            Err(other) => panic!("{other}"),
            Ok(_) => panic!("it should not have the turn"),
        }
    }

    #[tokio::test]
    async fn one_after_the_other_in_the_order_of_their_coming() {
        let turn = Arc::new(Turn::default());
        let order = Arc::new(StdMutex::new(Vec::new()));
        let first = turn.enter().await.unwrap();
        let mut tasks = Vec::new();
        for i in 0..5 {
            let (mine, order) = (turn.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let guard = mine.enter().await.unwrap();
                order.lock().unwrap().push(i);
                tokio::task::yield_now().await;
                order.lock().unwrap().push(i);
                drop(guard);
            }));
            tokio::task::yield_now().await;
        }
        drop(first);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(*order.lock().unwrap(), [0, 0, 1, 1, 2, 2, 3, 3, 4, 4]);
        assert!(turn.state().holder.is_none());
    }

    #[tokio::test]
    async fn the_task_of_a_transaction_goes_on_inside_of_it_and_others_do_not() {
        let turn = Arc::new(Turn::with(SHORT));
        let transaction = turn.begin().await.unwrap();
        drop(turn.enter().await.unwrap());
        drop(turn.enter().await.unwrap());
        let other = turn.clone();
        let answer = tokio::spawn(async move { other.enter().await.map(drop) });
        let text = text(answer.await.unwrap());
        assert!(text.contains("a transaction of "), "{text}");
        assert!(text.contains("has done nothing with it"), "{text}");
        drop(transaction);
        let other = turn.clone();
        let answer = tokio::spawn(async move { other.enter().await.map(drop) });
        answer.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_second_transaction_of_the_same_task_ends_with_a_reason() {
        let turn = Turn::with(SHORT);
        let first = turn.begin().await.unwrap();
        let text = text(turn.begin().await.map(drop));
        assert!(text.contains("It is the same task"), "{text}");
        drop(first);
        drop(turn.begin().await.unwrap());
    }

    #[tokio::test]
    async fn who_does_not_want_to_wait() {
        let turn = Turn::default();
        let first = turn.begin().await.unwrap();
        assert!(turn.try_enter().is_none());
        drop(first);
        let second = turn.try_enter().unwrap();
        assert!(turn.try_enter().is_none());
        drop(second);
        drop(turn.try_enter().unwrap());
    }

    /// A transaction that works is waited for longer than one that does nothing, but not for ever.
    #[tokio::test]
    async fn patience_depends_on_what_the_other_does() {
        let turn = Arc::new(Turn::with(SHORT));
        let transaction = turn.begin().await.unwrap();
        let other = turn.clone();
        let waiting = tokio::spawn(async move {
            let begin = now();
            (other.enter().await.map(drop), now() - begin)
        });
        for _ in 0..200 {
            drop(transaction.work());
            sleep(Duration::from_millis(5)).await;
            if waiting.is_finished() {
                break;
            }
        }
        let (answer, waited) = waiting.await.unwrap();
        let text = text(answer);
        assert!(waited >= SHORT.same, "{waited:?} {text}");
        // Who runs a long statement is not idle.
        let turn = Arc::new(Turn::with(SHORT));
        let transaction = turn.begin().await.unwrap();
        let other = turn.clone();
        let waiting = tokio::spawn(async move { other.enter().await.map(drop) });
        let work = transaction.work();
        sleep(SHORT.idle * 2).await;
        drop(work);
        drop(transaction);
        waiting.await.unwrap().unwrap();
    }

    /// A queue in which everybody works for a while is no reason to give up.
    #[tokio::test]
    async fn a_queue_that_moves_on_does_not_fail() {
        let turn = Arc::new(Turn::with(SHORT));
        let tasks: Vec<_> = (0..12)
            .map(|_| {
                let turn = turn.clone();
                tokio::spawn(async move {
                    let guard = turn.begin().await?;
                    let _work = guard.work();
                    sleep(Duration::from_millis(60)).await;
                    Ok::<_, OxiSqlError>(())
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn who_gives_up_leaves_the_queue() {
        let turn = Arc::new(Turn::default());
        let first = turn.begin().await.unwrap();
        let other = turn.clone();
        let waiting = tokio::spawn(async move { other.enter().await.map(drop) });
        tokio::task::yield_now().await;
        waiting.abort();
        assert!(waiting.await.is_err());
        drop(first);
        drop(turn.enter().await.unwrap());
    }

    /// Without a runtime the thread is the one who calls.
    #[test]
    fn it_works_without_a_runtime() {
        let turn = Arc::new(Turn::with(SHORT));
        let transaction = limbo::support::block_on(turn.begin()).unwrap();
        drop(limbo::support::block_on(turn.enter()).unwrap());
        let other = turn.clone();
        let thread = std::thread::spawn(move || limbo::support::block_on(other.enter()).map(drop));
        text(thread.join().unwrap());
        drop(transaction);
        drop(limbo::support::block_on(turn.enter()).unwrap());
    }
}
