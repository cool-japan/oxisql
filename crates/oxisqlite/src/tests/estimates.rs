//! Which index the engine takes where nobody has run `ANALYZE`.

use crate::tests::support::{connection, each, on_disk, one, plan, run};
use crate::{Builder, Connection, Result, Value};

/// All keys begin with the tenant. The engine alone reads all rows of the tenant here, and in the join for every row again.
async fn both_columns_count(conn: &Connection) -> Result<()> {
    for sql in [
        "SELECT * FROM address WHERE tenant = 1 AND owner = 2",
        "DELETE FROM address WHERE tenant = 1 AND owner = 2",
        "SELECT * FROM lead l JOIN address a ON a.tenant = l.tenant AND a.owner = l.owner WHERE l.tenant = 1",
    ] {
        let plan = plan(conn, sql).await?;
        assert!(
            plan.contains("INDEX address_owner (tenant=? AND owner=?)"),
            "{sql}: {plan}"
        );
    }
    Ok(())
}

const TABLES: &str = "CREATE TABLE lead (id TEXT PRIMARY KEY, tenant, owner);
    CREATE TABLE address (tenant, hash, owner, text, PRIMARY KEY (tenant, hash));
    CREATE INDEX address_owner ON address (tenant, owner);";

#[test]
fn an_index_with_more_of_the_columns_is_better() -> Result<()> {
    let (_files, path) = on_disk();
    run(async {
        let conn = Builder::new_local(&path).build().await?.connect()?;
        each(&conn, TABLES).await?;
        both_columns_count(&conn).await?;
        // Nothing of it is in the file.
        assert_eq!(
            one(
                &conn,
                "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'sqlite_stat%'"
            )
            .await?,
            Value::Integer(0)
        );
        drop(conn);
        both_columns_count(&Builder::new_local(&path).build().await?.connect()?).await
    })
}

/// An index that comes when its table has numbers already.
#[test]
fn a_later_index_counts_as_well() -> Result<()> {
    run(async {
        let conn = connection().await?;
        each(&conn, TABLES).await?;
        both_columns_count(&conn).await?;
        conn.execute("DROP INDEX address_owner", ()).await?;
        let without = plan(
            &conn,
            "SELECT * FROM address WHERE tenant = 1 AND owner = 2",
        )
        .await?;
        assert!(!without.contains("address_owner"), "{without}");
        conn.execute("CREATE INDEX address_owner ON address (tenant, owner)", ())
            .await?;
        both_columns_count(&conn).await
    })
}

/// What `ANALYZE` has counted is not covered up.
#[test]
fn the_results_of_analyze_stay() -> Result<()> {
    run(async {
        for (good, bad) in [("a", "b"), ("b", "a")] {
            let conn = connection().await?;
            each(
                &conn,
                &format!(
                    "CREATE TABLE t (a, b, c);
                CREATE INDEX t_a ON t (a);
                CREATE INDEX t_b ON t (b);
                INSERT INTO t ({good}, {bad}) SELECT value, 1 FROM generate_series(1, 2000);
                ANALYZE;"
                ),
            )
            .await?;
            let plan = plan(&conn, "SELECT c FROM t WHERE a = 1 AND b = 1").await?;
            assert!(plan.contains(&format!("t_{good} ")), "{plan}");
            assert!(!plan.contains(&format!("t_{bad} ")), "{plan}");
        }
        Ok(())
    })
}

/// `ANALYZE` finds one row in a partial index, or none, for which SQLite writes a line of zeros. That says nothing about the table.
#[test]
fn a_small_partial_index_does_not_make_the_table_small() -> Result<()> {
    run(async {
        for of_sqlite in [false, true] {
            let (_directory, path) = on_disk();
            {
                let conn = Builder::new_local(&path).build().await?.connect()?;
                each(
                    &conn,
                    "CREATE TABLE key (id TEXT PRIMARY KEY, hash TEXT, gone INTEGER);
                    CREATE UNIQUE INDEX key_hash ON key (hash) WHERE gone IS NULL;
                    WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
                        INSERT INTO key SELECT 'k' || i, 'h' || i, nullif(i, 1) FROM n;
                    ANALYZE",
                )
                .await?;
                if of_sqlite {
                    let zeros = "UPDATE sqlite_stat1 SET stat = '0 0' WHERE idx = 'key_hash'";
                    conn.execute(zeros, ()).await?;
                    assert_eq!(conn.changes()?, 1);
                }
            }
            let conn = Builder::new_local(&path).build().await?.connect()?;
            for (sql, index) in [
                (
                    "SELECT * FROM key WHERE id = 'k7'",
                    "sqlite_autoindex_key_1",
                ),
                (
                    "SELECT * FROM key WHERE hash = 'h7' AND gone IS NULL",
                    "key_hash",
                ),
            ] {
                let plan = plan(&conn, sql).await?;
                assert!(plan.contains(index), "{sql}: {plan}");
            }
        }
        Ok(())
    })
}

/// SQLite's `ANALYZE` writes nothing about an empty table but a line of zeros for each partial index. Then the table is filled.
#[test]
fn a_table_that_was_empty_is_not_read_as_a_whole() -> Result<()> {
    run(async {
        let (_directory, path) = on_disk();
        {
            let conn = Builder::new_local(&path).build().await?.connect()?;
            each(
                &conn,
                "CREATE TABLE key (id TEXT PRIMARY KEY, hash TEXT, owner TEXT, gone INTEGER);
                CREATE INDEX key_owner ON key (owner);
                CREATE UNIQUE INDEX key_hash ON key (hash) WHERE gone IS NULL;
                ANALYZE;
                INSERT INTO sqlite_stat1 VALUES ('key', 'key_hash', '0 0');
                INSERT INTO key VALUES ('k7', 'h7', 'o7', NULL)",
            )
            .await?;
        }
        let conn = Builder::new_local(&path).build().await?.connect()?;
        for (sql, index) in [
            (
                "SELECT * FROM key WHERE id = 'k7'",
                "sqlite_autoindex_key_1",
            ),
            ("SELECT * FROM key WHERE owner = 'o7'", "key_owner"),
            (
                "SELECT * FROM key WHERE hash = 'h7' AND gone IS NULL",
                "key_hash",
            ),
        ] {
            let plan = plan(&conn, sql).await?;
            assert!(plan.contains(index), "{sql}: {plan}");
        }
        Ok(())
    })
}

/// `ANALYZE` behind a comment or within a transaction: its numbers count as soon as that is over, for kept statements, too.
#[test]
fn analyze_counts_after_its_transaction() -> Result<()> {
    run(async {
        // What it is searched by at the end: the index on (f, g), of which every row has the same values, or that on k.
        for (script, by) in [
            ("ANALYZE", "INDEX k "),
            ("/* all */ analyze", "INDEX k "),
            ("-- all\nANALYZE", "INDEX k "),
            (";; ANALYZE", "INDEX k "),
            ("BEGIN; ANALYZE; COMMIT", "INDEX k "),
            ("BEGIN; UPDATE t SET f = 1 WHERE id = 1; ANALYZE; UPDATE t SET f = 1 WHERE id = 1; COMMIT", "INDEX k "),
            ("SAVEPOINT s; ANALYZE; RELEASE s", "INDEX k "),
            ("BEGIN; SAVEPOINT s; ANALYZE; RELEASE s; END", "INDEX k "),
            ("BEGIN; ANALYZE t; COMMIT", "INDEX k "),
            ("BEGIN; ANALYZE; ROLLBACK", "INDEX fg "),
            ("BEGIN; SAVEPOINT s; ANALYZE; ROLLBACK TO s; COMMIT", "INDEX fg "),
            ("ANALYZE; BEGIN; DELETE FROM sqlite_stat1; ANALYZE; ROLLBACK", "INDEX k "),
        ] {
            let conn = connection().await?;
            each(
                &conn,
                "CREATE TABLE t (id INTEGER PRIMARY KEY, f, g, k);
                CREATE INDEX fg ON t (f, g);
                CREATE INDEX k ON t (k);
                WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
                    INSERT INTO t SELECT i, 1, 1, i FROM n",
            )
            .await?;
            let sql = "SELECT id FROM t WHERE f = 1 AND g = 1 AND k = 5";
            assert!(plan(&conn, sql).await?.contains("INDEX fg "));
            let mut kept = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).await?;
            kept.query(()).await?.next().await?;
            each(&conn, script).await?;
            let found = plan(&conn, &format!("{sql} AND id > 0")).await?;
            assert!(found.contains(by), "{script}: {found}");
            let row = kept.query(()).await?.next().await?;
            let found = row.map(|row| row.get_value(3)).transpose()?;
            let Some(Value::Text(found)) = found else {
                panic!("{script}: {found:?}");
            };
            assert!(found.contains(by), "{script}, kept: {found}");
            assert_eq!(one(&conn, sql).await?, Value::Integer(5));
        }
        Ok(())
    })
}
