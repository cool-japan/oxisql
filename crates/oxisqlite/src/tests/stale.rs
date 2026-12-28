//! One connection keeps its statements while the schema changes: by itself, by another connection, by another program.
//!
//! After every change it has to answer as a new database does on which everything has been done again from the start, and to read
//! the same indexes for that.

use crate::link::fault::take_work;
use crate::tests::support::{answer, connection, on_disk, one, plan, run, shown, Other};
use crate::{Builder, Connection, Result, Statement, Value};

const START: &[&str] = &[
    "CREATE TABLE parent (id INTEGER PRIMARY KEY)",
    "CREATE TABLE child (id INTEGER PRIMARY KEY, p REFERENCES parent DEFERRABLE INITIALLY DEFERRED)",
    "CREATE TABLE log (id INTEGER PRIMARY KEY, t)",
    "CREATE TABLE t (id INTEGER PRIMARY KEY, a, b)",
    "CREATE INDEX t_b ON t (b)",
    "CREATE VIEW v AS SELECT id, b FROM t WHERE a > 1 ORDER BY b",
    "INSERT INTO t (id, a, b) VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 3), (4, 4, 4), (5, 5, -5)",
];

/// Each of them holds for those behind it. The partial index comes back under its name with another condition.
const CHANGES: &[&[&str]] = &[
    &["CREATE INDEX t_a ON t (a, b)"],
    &["CREATE INDEX part ON t (b) WHERE a > 1"],
    &["DROP INDEX part"],
    &["CREATE INDEX part ON t (b) WHERE a IS NULL"],
    &["DROP INDEX part", "CREATE INDEX part ON t (b) WHERE b > 3"],
    &["ALTER TABLE t ADD COLUMN c DEFAULT 'x'"],
    &["ALTER TABLE t RENAME COLUMN c TO d"],
    &["CREATE TRIGGER noted AFTER INSERT ON t BEGIN INSERT INTO log (t) VALUES (new.id); END"],
    &["CREATE TRIGGER lost AFTER DELETE ON t WHEN old.a > 1 BEGIN INSERT INTO log (t) VALUES (-old.id); END"],
    &["DROP TRIGGER noted"],
    &["DROP VIEW v", "CREATE VIEW v AS SELECT b, d, id FROM t WHERE a IS NULL"],
    &["DROP VIEW v"],
    &[
        "DROP TABLE t",
        "CREATE TABLE t (id INTEGER PRIMARY KEY, b, e DEFAULT 7, a)",
        "INSERT INTO t (id, a, b) VALUES (1, 1, 1), (2, 2, 2), (3, NULL, 3), (4, 4, 4), (5, 5, -5)",
    ],
    &["CREATE UNIQUE INDEX one ON t (e, id)"],
    &["CREATE VIEW v AS SELECT * FROM t"],
    &["CREATE INDEX part ON t (b) WHERE a > 1"],
    &["ANALYZE"],
    &["ALTER TABLE t RENAME TO old", "CREATE TABLE t (id INTEGER PRIMARY KEY, a, b)", "INSERT INTO t SELECT id, a, b FROM old"],
];

const QUESTIONS: &[&str] = &[
    "SELECT * FROM t",
    "SELECT id FROM t WHERE b > 0 AND a > 1",
    "SELECT id FROM t WHERE b > 0 AND a IS NULL",
    "SELECT id FROM t WHERE b > 3",
    "SELECT id FROM t WHERE a = 4 ORDER BY id LIMIT 1",
    "SELECT * FROM v",
    "SELECT * FROM log",
];

const WRITES: &[&str] = &[
    "UPDATE t SET b = b + 10 WHERE a > 1 AND b > 0",
    "INSERT INTO t (id, a, b) SELECT max(id) + 1, 2, 9 FROM t",
    "DELETE FROM t WHERE b = 3 OR id = (SELECT max(id) - 2 FROM t)",
    "INSERT INTO t (id, a, b) SELECT max(id) + 1, NULL, 3 FROM t",
];

/// What a statement says, or that it is an error: the text of an error can name other things here.
fn said(answer: Result<String>) -> String {
    answer.unwrap_or_else(|_| "an error".to_owned())
}

struct Kept<'a> {
    conn: &'a Connection,
    questions: Vec<Option<Statement>>,
    writes: Vec<Statement>,
    /// All that counts, from the start.
    history: Vec<String>,
    /// A new database, and how much of the history it has. One that has seen another schema is not used again.
    fresh: Option<(Connection, usize)>,
    /// `ANALYZE` has run in a transaction that is still open: its numbers count when that is over.
    counting: bool,
}

impl<'a> Kept<'a> {
    async fn new(conn: &'a Connection) -> Result<Self> {
        Self::new_for(conn, START).await
    }

    async fn new_for(conn: &'a Connection, history: &[&str]) -> Result<Self> {
        let mut questions = Vec::new();
        for sql in QUESTIONS {
            // The view is not always there.
            let mut kept = conn.prepare(sql).await.ok();
            if let Some(kept) = &mut kept {
                shown(kept.query(()).await?).await?;
            }
            questions.push(kept);
        }
        let mut writes = Vec::new();
        for sql in WRITES {
            writes.push(conn.prepare(sql).await?);
        }
        let history = history.iter().map(|sql| (*sql).to_owned()).collect();
        Ok(Self {
            conn,
            questions,
            writes,
            history,
            fresh: None,
            counting: false,
        })
    }

    async fn again(&mut self) -> Result<Connection> {
        let (fresh, done) = match self.fresh.take() {
            Some(known) => known,
            None => (connection().await?, 0),
        };
        for sql in &self.history[done..] {
            fresh.execute(sql, ()).await?;
        }
        Ok(fresh)
    }

    /// The kept statements, and the same ones made anew.
    async fn check(&mut self, when: &str) -> Result<()> {
        let fresh = self.again().await?;
        for (sql, kept) in QUESTIONS.iter().zip(&mut self.questions) {
            let wanted = said(answer(&fresh, sql).await);
            assert_eq!(said(answer(self.conn, sql).await), wanted, "{when}: {sql}");
            if let Some(kept) = kept {
                let found = match kept.query(()).await {
                    Ok(rows) => said(shown(rows).await),
                    Err(_) => "an error".to_owned(),
                };
                assert_eq!(found, wanted, "{when}, kept: {sql}");
            }
        }
        // What is known about the indexes when a statement is compiled decides only this, and never the answer.
        for sql in QUESTIONS.iter().chain(WRITES).filter(|_| !self.counting) {
            let wanted = said(plan(&fresh, sql).await);
            assert_eq!(said(plan(self.conn, sql).await), wanted, "{when}: {sql}");
        }
        self.fresh = Some((fresh, self.history.len()));
        Ok(())
    }

    /// Every write is done twice: kept, and made anew.
    async fn write(&mut self, when: &str) -> Result<()> {
        for (place, sql) in WRITES.iter().enumerate() {
            self.writes[place].execute(()).await?;
            self.history.push((*sql).to_owned());
            self.check(&format!("{when}, after the kept {sql}")).await?;
            self.conn.execute(sql, ()).await?;
            self.history.push((*sql).to_owned());
        }
        self.check(&format!("{when}, after the writes")).await
    }

    fn did(&mut self, change: &[&str]) {
        self.fresh = None;
        self.history
            .extend(change.iter().map(|sql| (*sql).to_owned()));
    }

    fn undo(&mut self, before: usize) {
        self.fresh = None;
        self.history.truncate(before);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    BeforeBegin,
    /// The transaction has begun and has not read anything yet.
    BeforeRead,
    /// It has read, and goes on seeing what it has seen.
    AfterRead,
}

async fn others_change(by: &Connection, conn: &Connection, when: When) -> Result<()> {
    let mut kept = Kept::new(conn).await?;
    for (count, change) in CHANGES.iter().enumerate() {
        let said = format!("{when:?}, {change:?}");
        if when != When::BeforeBegin {
            conn.execute("BEGIN", ()).await?;
        }
        if when == When::AfterRead {
            kept.check(&said).await?;
        }
        for sql in *change {
            by.execute(sql, ()).await?;
        }
        if when == When::AfterRead {
            kept.check(&format!("{said}, not seen yet")).await?;
            conn.execute("COMMIT", ()).await?;
        }
        kept.did(change);
        if when != When::BeforeRead {
            conn.execute("BEGIN", ()).await?;
        }
        // One time a question comes first, one time a write.
        if count % 2 == 0 {
            kept.check(&said).await?;
        }
        let before = kept.history.len();
        kept.write(&said).await?;
        if count % 3 == 0 {
            conn.execute("ROLLBACK", ()).await?;
            kept.undo(before);
        } else {
            conn.execute("COMMIT", ()).await?;
        }
        kept.check(&format!("{said}, at the end")).await?;
    }
    assert_eq!(
        one(conn, "PRAGMA integrity_check").await?,
        Value::Text("ok".into())
    );
    Ok(())
}

async fn started(path: &str) -> Result<(crate::Database, Connection)> {
    let database = Builder::new_local(path).build().await?;
    let conn = database.connect()?;
    for sql in START {
        conn.execute(sql, ()).await?;
    }
    Ok((database, conn))
}

#[test]
fn another_connection_changes_the_schema() -> Result<()> {
    run(async {
        for when in [When::BeforeBegin, When::BeforeRead, When::AfterRead] {
            let (_directory, path) = on_disk();
            let (database, conn) = started(&path).await?;
            others_change(&database.connect()?, &conn, when).await?;
        }
        Ok(())
    })
}

/// Another program cannot open the file as long as this one has it, with a connection or without. So it can change nothing under a
/// connection, and what it changes in between is read when the file is opened again.
#[test]
fn another_program_changes_the_schema_only_in_between() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let mut open = Some(started(&path).await?);
        let mut history: Vec<&str> = START.to_vec();
        for change in CHANGES {
            if let Some((database, conn)) = open.take() {
                conn.execute("BEGIN", ()).await?;
                conn.execute("COMMIT", ()).await?;
                let (_, opened) = Other::start(&path);
                assert!(opened.contains("another program has"), "{opened}");
                drop(conn);
                let (_, opened) = Other::start(&path);
                assert!(opened.contains("another program has"), "{opened}");
                drop(database);
            }
            let (mut other, opened) = Other::start(&path);
            assert_eq!(opened, "open");
            for sql in *change {
                let said = other.ask(sql);
                assert!(!said.contains("failure"), "{sql}: {said}");
            }
            other.end();
            history.extend(*change);
            let database = Builder::new_local(&path).build().await?;
            let conn = database.connect()?;
            let mut kept = Kept::new_for(&conn, &history).await?;
            kept.check(&format!("{change:?}")).await?;
            conn.execute("BEGIN", ()).await?;
            kept.write(&format!("{change:?}")).await?;
            conn.execute("ROLLBACK", ()).await?;
            drop(kept);
            open = Some((database, conn));
        }
        Ok(())
    })
}

/// How a transaction of the connection itself ends that has changed the schema.
#[derive(Clone, Copy, Debug)]
enum End {
    Commit,
    Release,
    Rollback,
    RollbackTo,
    /// `COMMIT` is refused because of a foreign key, and then everything is taken back.
    Refused,
    /// The same, but what stood in the way is put right.
    RefusedOnce,
}

#[test]
fn the_connection_changes_the_schema_itself() -> Result<()> {
    run(async {
        for end in [
            End::Commit,
            End::Release,
            End::Rollback,
            End::RollbackTo,
            End::Refused,
            End::RefusedOnce,
        ] {
            let (_directory, path) = on_disk();
            let (_database, conn) = started(&path).await?;
            conn.execute("PRAGMA foreign_keys = ON", ()).await?;
            let mut kept = Kept::new(&conn).await?;
            for change in CHANGES {
                let said = format!("{end:?}, {change:?}");
                let before = kept.history.len();
                conn.execute("BEGIN", ()).await?;
                if matches!(end, End::Release | End::RollbackTo) {
                    conn.execute("SAVEPOINT s", ()).await?;
                }
                for sql in *change {
                    conn.execute(sql, ()).await?;
                }
                kept.did(change);
                kept.counting = change.contains(&"ANALYZE");
                kept.check(&said).await?;
                kept.write(&said).await?;
                let mut undone = true;
                match end {
                    End::Commit | End::Release => {
                        if matches!(end, End::Release) {
                            conn.execute("RELEASE s", ()).await?;
                            kept.check(&format!("{said}, released")).await?;
                        }
                        conn.execute("COMMIT", ()).await?;
                        undone = false;
                    }
                    End::Rollback => {
                        conn.execute("ROLLBACK", ()).await?;
                        kept.undo(before);
                    }
                    End::RollbackTo => {
                        conn.execute("ROLLBACK TO s", ()).await?;
                        kept.undo(before);
                        kept.check(&format!("{said}, within")).await?;
                        conn.execute("RELEASE s", ()).await?;
                        kept.check(&format!("{said}, released")).await?;
                        conn.execute("COMMIT", ()).await?;
                    }
                    End::Refused | End::RefusedOnce => {
                        conn.execute("INSERT INTO child (p) VALUES (99)", ())
                            .await?;
                        assert!(conn.execute("COMMIT", ()).await.is_err(), "{said}");
                        kept.check(&format!("{said}, refused")).await?;
                        if matches!(end, End::Refused) {
                            conn.execute("ROLLBACK", ()).await?;
                            kept.undo(before);
                        } else {
                            conn.execute("DELETE FROM child", ()).await?;
                            conn.execute("COMMIT", ()).await?;
                            undone = false;
                        }
                    }
                }
                kept.counting = false;
                kept.check(&format!("{said}, at the end")).await?;
                if undone {
                    for sql in *change {
                        conn.execute(sql, ()).await?;
                    }
                    kept.did(change);
                    kept.check(&format!("{said}, once more")).await?;
                }
                conn.execute("BEGIN", ()).await?;
                kept.write(&format!("{said}, the next one")).await?;
                conn.execute("COMMIT", ()).await?;
            }
            assert_eq!(
                one(&conn, "PRAGMA integrity_check").await?,
                Value::Text("ok".into())
            );
        }
        Ok(())
    })
}

/// Whether a kept statement has nothing to do is asked each time.
#[test]
fn a_kept_definition_does_its_work_again() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let database = Builder::new_local(&path).build().await?;
        let (conn, other) = (database.connect()?, database.connect()?);
        for table in ["t", "temp.t"] {
            let mut create = conn
                .prepare(&format!("CREATE TABLE IF NOT EXISTS {table} (a)"))
                .await?;
            let insert = format!("INSERT INTO {table} VALUES (1)");
            for end in ["ROLLBACK", "ROLLBACK TO s", "COMMIT"] {
                conn.execute("BEGIN", ()).await?;
                conn.execute("SAVEPOINT s", ()).await?;
                create.execute(()).await?;
                create.execute(()).await?;
                conn.execute(&insert, ()).await?;
                conn.execute(end, ()).await?;
                if end == "ROLLBACK TO s" {
                    create.execute(()).await?;
                    conn.execute(&insert, ()).await?;
                    conn.execute("COMMIT", ()).await?;
                    conn.execute(&format!("DROP TABLE {table}"), ()).await?;
                }
            }
            create.execute(()).await?;
            let count = format!("SELECT count(*) FROM {table}");
            assert_eq!(one(&conn, &count).await?, Value::Integer(1), "{table}");
            if table == "t" {
                other.execute("DROP TABLE t", ()).await?;
                create.execute(()).await?;
                assert_eq!(one(&conn, &count).await?, Value::Integer(0));
            }
        }
        Ok(())
    })
}

/// A program that runs for long and sends nothing but transactions, while a table without rows becomes a large one.
#[test]
fn a_growing_table_is_searched_as_at_the_start() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        let database = Builder::new_local(&path).build().await?;
        let conn = database.connect()?;
        for sql in [
            "CREATE TABLE job (tenant, id, owner, state, due, PRIMARY KEY (tenant, id))",
            "CREATE INDEX job_owner ON job (tenant, owner)",
            "CREATE INDEX job_due ON job (due)",
            "CREATE INDEX job_open ON job (due) WHERE state = 'open'",
        ] {
            conn.execute(sql, ()).await?;
        }
        let questions = [
            "SELECT * FROM job WHERE tenant = 1 AND owner = 7",
            "SELECT * FROM job WHERE tenant = 1 AND id = 7",
            "SELECT * FROM job WHERE tenant = 1 AND owner = 7 ORDER BY due LIMIT 5",
            "SELECT * FROM job WHERE state = 'open' AND due < 9",
            "UPDATE job SET state = 'done' WHERE tenant = 1 AND owner = 7",
        ];
        let plans = async |conn: &Connection| {
            let mut all = Vec::new();
            for sql in questions {
                all.push(plan(conn, sql).await?);
            }
            Ok::<_, crate::Error>(all)
        };
        let at_first = plans(&conn).await?;
        for (sql, plan) in questions.iter().zip(&at_first) {
            assert!(plan.contains("SEARCH"), "{sql}: {plan}");
        }
        let mut kept = conn
            .prepare(
                "WITH RECURSIVE n (i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1 + 499)
                INSERT INTO job SELECT 1, i, i % 1000, iif(i % 50, 'done', 'open'), i * 31 % 1009 FROM n",
            )
            .await?;
        take_work();
        for start in 0..20 {
            conn.execute("BEGIN", ()).await?;
            kept.execute([start * 500]).await?;
            conn.execute("COMMIT", ()).await?;
        }
        assert_eq!(take_work().1, 0);
        assert_eq!(plans(&conn).await?, at_first);
        assert_eq!(plans(&database.connect()?).await?, at_first);
        // What another connection has counted is known in the next transaction.
        let other = database.connect()?;
        other.execute("ANALYZE", ()).await?;
        conn.execute("BEGIN", ()).await?;
        let counted = plans(&conn).await?;
        conn.execute("COMMIT", ()).await?;
        assert_eq!(counted, plans(&database.connect()?).await?);
        assert!(take_work().1 > 0);
        Ok(())
    })
}
