//! Waiting without a runtime.
//!
//! A statement waits only for a lock. The programs that use this crate have all kinds of runtimes, some without a clock and
//! some none at all, so the alarm clock is our own: one thread for the process, which starts with the first wait and ends
//! when nobody has waited for a while.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

/// Comes back after this time, without holding up the thread.
pub fn sleep(time: Duration) -> Sleep {
    Sleep {
        end: clock::now().saturating_add(time),
        alarm: None,
    }
}

/// See [`sleep`].
pub struct Sleep {
    end: Duration,
    alarm: Option<clock::Alarm>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.alarm = None;
        if clock::now() >= self.end {
            return Poll::Ready(());
        }
        self.alarm = Some(clock::Alarm::set(self.end, cx.waker()));
        Poll::Pending
    }
}

/// Lets others go first, once.
pub(crate) async fn give_way() {
    let mut gone = false;
    std::future::poll_fn(|cx| {
        if gone {
            return Poll::Ready(());
        }
        gone = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

/// Runs a future to its end on this thread. It needs no runtime, and works inside of one, too.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    clock::with_waker(|cx, park| loop {
        if let Poll::Ready(output) = future.as_mut().poll(cx) {
            return output;
        }
        park();
    })
}

/// The time since some moment in the past.
pub fn now() -> Duration {
    clock::now()
}

#[cfg(not(target_family = "wasm"))]
mod clock {
    use crate::io::locked;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
    use std::task::{Context, Wake, Waker};
    use std::thread::Thread;
    use std::time::{Duration, Instant};

    /// The thread ends after this time without anybody waiting.
    const IDLE: Duration = Duration::from_secs(2);

    /// When it rings, and a number, because several can ring at the same time.
    type Key = (Duration, u64);

    #[derive(Default)]
    struct Alarms {
        waiting: BTreeMap<Key, Waker>,
        last: u64,
        running: bool,
    }

    static ALARMS: LazyLock<Mutex<Alarms>> = LazyLock::new(Mutex::default);
    static NEW: Condvar = Condvar::new();
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    pub(super) fn now() -> Duration {
        START.elapsed()
    }

    /// Wakes a task, unless it goes before.
    pub(super) struct Alarm(Key);

    impl Alarm {
        pub(super) fn set(at: Duration, waker: &Waker) -> Self {
            let mut alarms = locked(&ALARMS);
            alarms.last += 1;
            let key = (at, alarms.last);
            alarms.waiting.insert(key, waker.clone());
            if alarms.running {
                if alarms.waiting.first_key_value().map(|(first, _)| *first) == Some(key) {
                    NEW.notify_one();
                }
                return Self(key);
            }
            let started = std::thread::Builder::new()
                .name("oxisqlite-timer".into())
                .spawn(run);
            match started {
                Ok(_) => alarms.running = true,
                Err(_) => {
                    // No thread to be had: this one waits itself.
                    alarms.waiting.remove(&key);
                    drop(alarms);
                    std::thread::sleep(at.saturating_sub(now()));
                    waker.wake_by_ref();
                }
            }
            Self(key)
        }
    }

    impl Drop for Alarm {
        fn drop(&mut self) {
            locked(&ALARMS).waiting.remove(&self.0);
        }
    }

    fn run() {
        let mut alarms = locked(&ALARMS);
        loop {
            let now = now();
            let next = alarms.waiting.first_key_value().map(|(key, _)| *key);
            match next {
                Some((at, _)) if at <= now => {
                    if let Some((_, waker)) = alarms.waiting.pop_first() {
                        drop(alarms);
                        waker.wake();
                        alarms = locked(&ALARMS);
                    }
                    continue;
                }
                _ => {}
            }
            let time = next.map_or(IDLE, |(at, _)| at.saturating_sub(now));
            let (guard, result) = NEW
                .wait_timeout(alarms, time)
                .unwrap_or_else(PoisonError::into_inner);
            alarms = guard;
            if next.is_none() && result.timed_out() && alarms.waiting.is_empty() {
                alarms.running = false;
                return;
            }
        }
    }

    struct Parked(Thread);

    impl Wake for Parked {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    pub(super) fn with_waker<T>(run: impl FnOnce(&mut Context<'_>, fn()) -> T) -> T {
        let waker = Waker::from(Arc::new(Parked(std::thread::current())));
        run(&mut Context::from_waker(&waker), std::thread::park)
    }

    /// How many alarms are set.
    #[cfg(test)]
    pub(super) fn set() -> usize {
        locked(&ALARMS).waiting.len()
    }
}

/// In a browser the alarm clock is that of the page. Asking again at once would keep everything else there from running.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod clock {
    use js_sys::{Function, Reflect};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::task::{Context, Waker};
    use std::time::Duration;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    /// What the page calls, and the name that it has given to the timer.
    struct Timer {
        _call: Closure<dyn FnMut()>,
        name: JsValue,
    }

    thread_local! {
        static TIMERS: RefCell<(u32, HashMap<u32, Timer>)> = RefCell::default();
    }

    pub(super) fn now() -> Duration {
        crate::io::since_start()
    }

    fn global(name: &str) -> Option<Function> {
        Reflect::get(&js_sys::global(), &name.into())
            .ok()?
            .dyn_into()
            .ok()
    }

    /// Wakes a task, unless it goes before.
    pub(super) struct Alarm(u32);

    impl Alarm {
        pub(super) fn set(at: Duration, waker: &Waker) -> Self {
            let after = at.saturating_sub(now()).as_millis().min(i32::MAX as u128) as i32;
            let caller = waker.clone();
            let call = Closure::<dyn FnMut()>::new(move || caller.wake_by_ref());
            let name = global("setTimeout").and_then(|set| {
                let call = call.as_ref().unchecked_ref();
                set.call2(&JsValue::UNDEFINED, call, &after.into()).ok()
            });
            let Some(name) = name else {
                // There is no clock.
                waker.wake_by_ref();
                return Self(0);
            };
            TIMERS.with_borrow_mut(|(last, timers)| {
                *last = last.wrapping_add(1).max(1);
                timers.insert(*last, Timer { _call: call, name });
                Self(*last)
            })
        }
    }

    impl Drop for Alarm {
        fn drop(&mut self) {
            let timer = TIMERS.with_borrow_mut(|(_, timers)| timers.remove(&self.0));
            if let (Some(timer), Some(clear)) = (timer, global("clearTimeout")) {
                let _ = clear.call1(&JsValue::UNDEFINED, &timer.name);
            }
        }
    }

    pub(super) fn with_waker<T>(run: impl FnOnce(&mut Context<'_>, fn()) -> T) -> T {
        run(&mut Context::from_waker(Waker::noop()), || {})
    }
}

/// Without threads there is nobody else to do anything in the meantime.
#[cfg(all(
    target_family = "wasm",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
mod clock {
    use std::sync::LazyLock;
    use std::task::{Context, Waker};
    use std::time::{Duration, Instant};

    const MOMENT: Duration = Duration::from_millis(10);

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    pub(super) fn now() -> Duration {
        START.elapsed()
    }

    pub(super) struct Alarm;

    impl Alarm {
        pub(super) fn set(at: Duration, waker: &Waker) -> Self {
            std::thread::sleep(at.saturating_sub(now()).min(MOMENT));
            waker.wake_by_ref();
            Self
        }
    }

    pub(super) fn with_waker<T>(run: impl FnOnce(&mut Context<'_>, fn()) -> T) -> T {
        run(&mut Context::from_waker(Waker::noop()), || {})
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn a_sleeper_wakes_up_in_time() {
        let begin = now();
        block_on(sleep(Duration::from_millis(30)));
        let slept = now() - begin;
        assert!(slept >= Duration::from_millis(30), "{slept:?}");
        block_on(sleep(Duration::ZERO));
        // Several at once, the last one first.
        let begin = now();
        let threads = [40, 20, 1]
            .map(|time| std::thread::spawn(move || block_on(sleep(Duration::from_millis(time)))));
        threads
            .into_iter()
            .for_each(|thread| assert!(thread.join().is_ok()));
        assert!(now() - begin >= Duration::from_millis(40));
    }

    #[test]
    fn who_does_not_wait_any_more_leaves_no_alarm() {
        let mut sleepers: Vec<_> = (0..1000)
            .map(|_| Box::pin(sleep(Duration::from_secs(3600))))
            .collect();
        let mut cx = Context::from_waker(std::task::Waker::noop());
        for _ in 0..3 {
            for sleeper in &mut sleepers {
                assert!(sleeper.as_mut().poll(&mut cx).is_pending());
            }
        }
        // Other tests have a few of their own.
        assert!((1000..1500).contains(&clock::set()), "{}", clock::set());
        drop(sleepers);
        assert!(clock::set() < 500, "{}", clock::set());
    }
}
