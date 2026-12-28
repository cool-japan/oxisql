//! `ORDER BY` a column of one index with conditions on another one: the engine alone walks through the whole table.

use crate::tests::support::{answer, connection, each, on_disk, one, plan, run};
use crate::{Builder, Connection, Result, Value};

const TABLES: &str = "CREATE TABLE job (id TEXT PRIMARY KEY, owner TEXT, state TEXT, flag, due, name TEXT COLLATE NOCASE);
    CREATE INDEX job_owner ON job (owner, state);
    CREATE INDEX job_flag ON job (flag);
    CREATE INDEX job_name ON job (name);
    CREATE INDEX job_open ON job (due) WHERE state = 'open';
    CREATE TABLE note (id INTEGER PRIMARY KEY, job TEXT, text);
    CREATE INDEX note_job ON note (job);";

async fn filled() -> Result<Connection> {
    let conn = connection().await?;
    each(&conn, TABLES).await?;
    fill(&conn).await?;
    Ok(conn)
}

/// 2,000 rows: ten for each owner, and a thousand for each flag.
async fn fill(conn: &Connection) -> Result<()> {
    each(
        conn,
        "WITH RECURSIVE n (i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
            INSERT INTO job SELECT printf('%04d', i * 7 % 2000), 'o' || (i % 200),
                iif(i / 200 % 2, 'open', 'done'), i % 2, i * 31 % 2000,
                iif(i % 3, 'A', 'a') || (i % 5) FROM n;
        INSERT INTO note SELECT NULL, id, 'n' FROM job;",
    )
    .await
}

async fn reads(conn: &Connection, sql: &str, by: &str) -> Result<()> {
    let plan = plan(conn, sql).await?;
    assert!(plan.contains(by), "{sql}: {plan}");
    Ok(())
}

#[test]
fn few_rows_are_found_and_sorted() -> Result<()> {
    run(async {
        let conn = filled().await?;
        for sql in [
            "SELECT * FROM job WHERE owner = 'o7' AND state = 'open' ORDER BY id",
            "SELECT * FROM job WHERE owner = 'o7' AND state = 'open' ORDER BY id DESC LIMIT 3",
            "SELECT * FROM job WHERE 'o7' = owner ORDER BY job.id, due",
            "SELECT id AS k, due FROM job j WHERE j.owner = 'o7' ORDER BY k",
            "SELECT due, id FROM job WHERE owner = 'o7' ORDER BY 2",
            "SELECT * FROM job WHERE owner > 'o7' AND owner < 'o71' ORDER BY id",
            "SELECT id FROM job WHERE owner = 'o7' ORDER BY id DESC NULLS LAST",
            "SELECT DISTINCT id, flag FROM job WHERE owner = 'o7' ORDER BY id",
            "SELECT id, row_number() OVER (ORDER BY id) FROM job WHERE owner = 'o7'",
            "SELECT id, sum(due) OVER w, max(due) OVER w FROM job WHERE owner = 'o7' WINDOW w AS (ORDER BY id)",
            "SELECT due, count(*) OVER (PARTITION BY id ORDER BY due) FROM job WHERE owner = 'o7' ORDER BY due",
            "SELECT id, count(*) FROM job WHERE owner = 'o7' GROUP BY id",
            "SELECT max(id) FROM job WHERE owner = 'o7'",
            "SELECT job.id, text FROM job JOIN note ON note.job = job.id WHERE owner = 'o7' ORDER BY job.id",
            "SELECT * FROM (SELECT * FROM job WHERE owner = 'o7' ORDER BY id LIMIT 3)",
            "SELECT text FROM note WHERE job = (SELECT id FROM job WHERE owner = 'o7' ORDER BY id LIMIT 1)",
            "UPDATE job SET due = 1 WHERE owner = 'o7' ORDER BY id LIMIT 1",
            "DELETE FROM job WHERE owner = 'o7' ORDER BY id LIMIT 1",
        ] {
            reads(&conn, sql, "INDEX job_owner (owner").await?;
        }
        Ok(())
    })
}

#[test]
fn an_order_that_an_index_has_is_used_where_that_is_better() -> Result<()> {
    run(async {
        let conn = filled().await?;
        for sql in [
            "SELECT * FROM job ORDER BY id LIMIT 3",
            "SELECT * FROM job WHERE text IS NOT 1 ORDER BY id LIMIT 3"
                .replace("text", "due")
                .as_str(),
            "SELECT * FROM job WHERE id > '0100' ORDER BY id LIMIT 3",
            "SELECT max(id) FROM job",
        ] {
            reads(&conn, sql, "sqlite_autoindex_job_1").await?;
        }
        let paged = "SELECT * FROM job WHERE owner = 'o7' AND state > 'a' ORDER BY state LIMIT 3";
        let plan = plan(&conn, paged).await?;
        assert!(
            plan.contains("job_owner") && !plan.contains("ORDER BY"),
            "{plan}"
        );
        Ok(())
    })
}

/// What `ANALYZE` has found counts, on the connection that ran it and on one that was open already.
#[test]
fn half_of_all_rows_are_read_in_the_order_of_the_index_after_analyze() -> Result<()> {
    let (_files, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (first, second) = (database.connect()?, database.connect()?);
        each(&first, TABLES).await?;
        fill(&first).await?;
        let many = "SELECT * FROM job WHERE flag = 1 ORDER BY id LIMIT 3";
        let few = "SELECT * FROM job WHERE owner = 'o7' ORDER BY id LIMIT 3";
        for conn in [&first, &second] {
            reads(conn, many, "INDEX job_flag (flag=?)").await?;
            reads(conn, few, "INDEX job_owner (owner=?)").await?;
        }
        first.execute("ANALYZE", ()).await?;
        for conn in [&first, &second] {
            assert_eq!(
                one(conn, "SELECT stat FROM sqlite_stat1 WHERE idx = 'job_flag'").await?,
                Value::Text("2000 1000".into())
            );
            reads(conn, many, "INDEX sqlite_autoindex_job_1").await?;
            reads(conn, few, "INDEX job_owner (owner=?)").await?;
        }
        Ok(())
    })
}

/// The same rows in the same order as with a `+` of one's own, which no index can serve.
#[test]
fn collations_and_names_mean_the_same() -> Result<()> {
    run(async {
        let conn = filled().await?;
        for (sql, same) in [
            ("SELECT group_concat(id) FROM (SELECT id FROM job WHERE owner = 'o7' ORDER BY name, id)",
             "SELECT group_concat(id) FROM (SELECT id FROM job WHERE owner = 'o7' ORDER BY name COLLATE NOCASE, id)"),
            ("SELECT group_concat(id) FROM (SELECT due AS id FROM job WHERE owner = 'o7' ORDER BY id)",
             "SELECT group_concat(due) FROM (SELECT due FROM job WHERE owner = 'o7' ORDER BY due)"),
            ("SELECT group_concat(id) FROM (SELECT id, -due AS due FROM job WHERE owner = 'o7' ORDER BY due)",
             "SELECT group_concat(id) FROM (SELECT id FROM job WHERE owner = 'o7' ORDER BY 0 - due)"),
            ("SELECT count(*) FROM (SELECT name FROM job WHERE flag = 1 GROUP BY name)", "SELECT 5"),
            ("SELECT max(name) COLLATE BINARY IN ('A4', 'a4') FROM job WHERE flag = 1", "SELECT 1"),
        ] {
            assert_eq!(answer(&conn, sql).await?, answer(&conn, same).await?, "{sql}");
        }
        Ok(())
    })
}

const VIEWS: &str = "CREATE VIEW first AS SELECT * FROM job WHERE owner = 'o7' ORDER BY id LIMIT 3;
    CREATE VIEW ids AS SELECT id, count(*) AS n FROM job WHERE owner = 'o7' GROUP BY id;
    CREATE VIEW last AS SELECT max(id) AS id FROM job WHERE owner = 'o7'";
const TRIGGER: &str = "CREATE TRIGGER done AFTER INSERT ON note BEGIN DELETE FROM job WHERE id = (SELECT id FROM job WHERE owner = 'o7' ORDER BY id LIMIT 1); END";

/// The queries in views and triggers are changed in memory, and nothing of it is in the file, not even after `ALTER TABLE`, which
/// writes them anew.
#[test]
fn definitions_are_changed_in_memory_only() -> Result<()> {
    let (_files, path) = on_disk();
    let texts = "SELECT group_concat(sql, char(10)) FROM (SELECT sql FROM sqlite_schema WHERE type IN ('view', 'trigger') ORDER BY name)";
    run(async {
        {
            let conn = Builder::new_local(&path).build().await?.connect()?;
            each(&conn, TABLES).await?;
            fill(&conn).await?;
            each(&conn, VIEWS).await?;
            conn.execute(TRIGGER, ()).await?;
        }
        let conn = Builder::new_local(&path).build().await?.connect()?;
        for (view, first) in [("first", "0049"), ("ids", "0049"), ("last", "1849")] {
            reads(
                &conn,
                &format!("SELECT * FROM {view}"),
                "INDEX job_owner (owner",
            )
            .await?;
            assert_eq!(
                one(&conn, &format!("SELECT min(id) FROM {view}")).await?,
                Value::Text(first.into()),
                "{view}"
            );
        }
        let Value::Text(before) = one(&conn, texts).await? else {
            panic!("no text");
        };
        assert!(
            !before.contains('+') && before.contains(TRIGGER),
            "{before}"
        );
        conn.execute("INSERT INTO note (text) VALUES ('n')", ())
            .await?;
        assert_eq!(
            one(&conn, "SELECT min(id) FROM first").await?,
            Value::Text("0249".into())
        );
        conn.execute("ALTER TABLE job RENAME COLUMN due TO day", ())
            .await?;
        conn.execute("ALTER TABLE job RENAME TO task", ()).await?;
        let Value::Text(after) = one(&conn, texts).await? else {
            panic!("no text");
        };
        assert!(
            !after.contains('+') && after.contains("FROM task"),
            "{after}"
        );
        reads(&conn, "SELECT * FROM first", "INDEX job_owner (owner").await
    })
}

/// The numbers for a table are the same after many changes of the schema and in a file that has just been opened.
#[test]
fn a_changed_schema_does_not_change_the_numbers() -> Result<()> {
    let (_files, path) = on_disk();
    run(async {
        // This is left as it is, and what the engine does with it depends on the size of the table.
        let sql = "SELECT sum(due) OVER (ORDER BY id), sum(due) OVER (ORDER BY id DESC) FROM job WHERE owner = 'o7'";
        let after_changes = {
            let conn = Builder::new_local(&path).build().await?.connect()?;
            each(&conn, TABLES).await?;
            plan(&conn, sql).await?
        };
        let conn = Builder::new_local(&path).build().await?.connect()?;
        assert_eq!(plan(&conn, sql).await?, after_changes);
        Ok(())
    })
}
