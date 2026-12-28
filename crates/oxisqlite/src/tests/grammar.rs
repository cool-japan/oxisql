//! Where SQLite reads a text in another way than the parser of the engine: see `dialect/grammar.rs`. All answers and errors are those of
//! SQLite 3.54.

use crate::tests::support::{connection, ints, play, run, shown};
use crate::Result;

/// The parser takes brackets behind a value for the number of an element in an array, and `[]` behind a type for an array.
#[test]
fn a_name_in_brackets_can_stand_behind_everything() -> Result<()> {
    let script = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY, x INT[], [two words] [my type], h TEXT[][], a \"text\", g [int] [y], v VARCHAR(5))", ""),
        ("INSERT INTO t VALUES (1, '5', '6', 7, 8, '9', 10), (2, 50, 60, '70', '80', 90, '100')", ""),
        ("SELECT name, type FROM pragma_table_info('t')", "'a'|'TEXT' 'g'|'int' 'h'|'TEXT[][]' 'id'|'INTEGER' 'two words'|'my type' 'v'|'VARCHAR(5)' 'x'|'INT[]'"),
        ("SELECT typeof(x), typeof([two words]), typeof(h), typeof(a), typeof(g), typeof(v) FROM t WHERE id = 1", "'integer'|'integer'|'text'|'text'|'integer'|'text'"),
        ("SELECT x [y] FROM t", "5 50"),
        ("SELECT count(*) [total], sum(x) [the sum], [max](id) [m] FROM t", "2|55|2"),
        ("SELECT x + 1 [my sum], -x [minus], x IS NULL [i], x ISNULL [j], x NOT NULL [k], x IN (5) [l] FROM t", "51|-50|0|0|1|0 6|-5|0|0|1|1"),
        ("SELECT CASE x WHEN 5 THEN 1 END [c], NULL [n], 'a' [t], 5 [f], 1.5 [r], 5. [p], x'00' [b], CURRENT_DATE > '2' [d] FROM t WHERE id = 1", "1|NULL|'a'|5|1.5|5.0|x'00'|1"),
        ("SELECT [x] [y], t.[x] [z], t.[x] + 1, [x] + [a], a LIKE [a], a NOT GLOB [a] || 'x' FROM t [t]", "50|50|51|130|1|1 5|5|6|13|1|1"),
        ("SELECT (SELECT x [y] FROM t LIMIT 1), CAST(a AS INT[]) [c] FROM t", "5|8 5|80"),
        ("SELECT 'x' [a`b], 'y' [c\"d], 2 [a[b], 3 [a``b c]", "'x'|'y'|2|3"),
        ("SELECT [n], [Total] FROM (SELECT x [n], count(*) [Total] FROM t GROUP BY [x]) [q] ORDER BY [n]", "50|1 5|1"),
        ("SELECT sum(x) OVER ([w]), sum(x) OVER ([w] ROWS 1 PRECEDING), rank() OVER [w] FROM t WINDOW [w] AS (ORDER BY [id])", "55|55|2 5|5|1"),
        ("WITH [c d]([e f]) AS (SELECT 5) SELECT [e f] [g h] FROM [c d] [i j]", "5"),
        ("CREATE VIEW [v w] AS SELECT id [the id], x + 1 [x plus] FROM t [q] WHERE [id] IS NOT NULL", ""),
        ("SELECT [the id], [x plus] FROM [v w]", "1|6 2|51"),
        ("CREATE INDEX [i;x] ON t ([two words], [h] DESC) WHERE [x] > 0", ""),
        ("SELECT id FROM t WHERE [two words] = 60 AND [x] > 0", "2"),
        ("CREATE TABLE log ([what] TEXT)", ""),
        ("CREATE TRIGGER [t g] AFTER UPDATE OF [x] ON [t] WHEN new.[x] > old.[x] BEGIN INSERT INTO log SELECT 'row ' || id [text] FROM t WHERE id = new.[id]; END", ""),
        ("UPDATE t SET [x] = [x] + 1 WHERE [id] = 2", ""),
        ("SELECT * FROM log", "'row 2'"),
        ("ALTER TABLE t RENAME COLUMN [x] TO [x y]", ""),
        ("SELECT [x y] [x] FROM t", "5 51"),
        ("ALTER TABLE t ADD COLUMN [new one] INT[] DEFAULT 3", ""),
        ("SELECT name, type FROM pragma_table_info('t')", "'a'|'TEXT' 'g'|'int' 'h'|'TEXT[][]' 'id'|'INTEGER' 'new one'|'INT[]' 'two words'|'my type' 'v'|'VARCHAR(5)' 'x y'|'INT[]'"),
        ("SELECT [new one] FROM t", "3 3"),
        ("UPDATE t SET [new one] = '4' WHERE id = 1 RETURNING typeof([new one]) [type]", "'integer'"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &script).await?;
        Ok(())
    })
}

/// `NOT NULL` right behind a foreign key, `DEFERRABLE` anywhere else, names without a constraint.
#[test]
fn the_clauses_of_a_column_can_stand_in_any_order() -> Result<()> {
    let script = [
        ("PRAGMA foreign_keys = ON", ""),
        ("CREATE TABLE p (id INTEGER PRIMARY KEY, c TEXT UNIQUE DEFERRABLE INITIALLY DEFERRED, d INT DEFERRABLE)", ""),
        ("CREATE TABLE a (x INT REFERENCES p NOT NULL)", ""),
        ("CREATE TABLE b (x INT REFERENCES p(id) ON DELETE CASCADE NOT NULL ON CONFLICT IGNORE DEFAULT 5, y)", ""),
        ("CREATE TABLE c (x INT REFERENCES p NOT NULL DEFERRABLE INITIALLY DEFERRED)", ""),
        ("CREATE TABLE d (x INT REFERENCES p DEFERRABLE INITIALLY DEFERRED NOT NULL, y INT UNIQUE)", ""),
        ("CREATE TABLE e (x INT REFERENCES p, y INT UNIQUE DEFERRABLE /* é */ INITIALLY DEFERRED, z INT, FOREIGN KEY (z) REFERENCES p DEFERRABLE INITIALLY DEFERRED)", ""),
        ("CREATE TABLE f (x INT REFERENCES p(id)NOT NULL,y INT CONSTRAINT one CONSTRAINT two CHECK (y > 0) CONSTRAINT three)", ""),
        ("CREATE TABLE g (x INT, y INT, CHECK (x < y) ON CONFLICT FAIL, CONSTRAINT alone, CONSTRAINT one CONSTRAINT two UNIQUE (x), CONSTRAINT last)", ""),
        ("CREATE TABLE w (a INT, WITHOUT TEXT NOT NULL CHECK (without <> 'x'), b, PRIMARY KEY (a, without))", ""),
        ("INSERT INTO w VALUES (1, 'one', 2), (1, 'two', 3)", ""),
        ("ALTER TABLE w ADD COLUMN c INT", ""),
        ("ALTER TABLE w RENAME COLUMN a TO Without2", ""),
        ("SELECT without, c FROM w WHERE without2 = 1", "'one'|NULL 'two'|NULL"),
        ("SELECT name, type, \"notnull\", pk FROM pragma_table_info('w')", "'WITHOUT'|'TEXT'|1|2 'Without2'|'INT'|0|1 'b'|''|0|0 'c'|'INT'|0|0"),
        ("CREATE TABLE h (x INT REFERENCES p CONSTRAINT later DEFERRABLE INITIALLY DEFERRED NOT NULL)", ""),
        ("ALTER TABLE h ADD y REFERENCES p NOT NULL ON CONFLICT IGNORE", ""),
        ("CREATE TABLE o (generated ALWAYS AS (x + 1), x, Generated2 ALWAYS AS (x + 2) STORED)", ""),
        ("ALTER TABLE a ADD generated always AS (x * 2)", ""),
        ("INSERT INTO o VALUES (5)", ""),
        ("SELECT generated, * FROM o", "6|6|5|7"),
        ("SELECT name, type FROM pragma_table_xinfo('o')", "'Generated2'|'ALWAYS' 'generated'|'ALWAYS' 'x'|''"),
        ("SELECT name, type FROM pragma_table_xinfo('a')", "'generated'|'always' 'x'|'INT'"),
        ("CREATE TABLE n (x INT NOT NULL NULL, y INT NULL NOT NULL, z INT NULL, u INT NOT NULL DEFAULT 5 NULL)", ""),
        ("SELECT name, \"notnull\" FROM pragma_table_info('n')", "'u'|1 'x'|1 'y'|1 'z'|0"),
        ("BEGIN", ""),
        ("INSERT INTO c VALUES (1)", ""),
        ("INSERT INTO d VALUES (1, 2)", ""),
        ("INSERT INTO e VALUES (NULL, 3, 1), (NULL, 4, 1)", ""),
        ("INSERT INTO p VALUES (1, 'a', 1), (2, 'b', 2)", ""),
        ("COMMIT", ""),
        ("INSERT INTO b VALUES (NULL, 1), (1, 2), (2, 3)", ""),
        ("INSERT OR IGNORE INTO a VALUES (NULL), (1), (NULL), (2)", ""),
        ("INSERT OR IGNORE INTO f VALUES (1, 1), (NULL, 1), (2, 0), (2, 2)", ""),
        ("INSERT OR IGNORE INTO g VALUES (1, 2), (2, 1), (1, 3), (4, 5)", ""),
        ("INSERT OR IGNORE INTO h VALUES (1, 1), (NULL, 1), (1, NULL)", ""),
        ("SELECT count(*), sum(x) FROM a", "2|3"),
        ("SELECT * FROM b", "1|2 2|3"),
        ("SELECT * FROM f", "1|1 2|2"),
        ("SELECT * FROM g", "1|2 4|5"),
        ("SELECT * FROM h", "1|1"),
        ("SELECT name, \"notnull\" FROM pragma_table_info('b')", "'x'|1 'y'|0"),
        ("ALTER TABLE g ADD COLUMN z INT REFERENCES p NULL DEFERRABLE INITIALLY DEFERRED", ""),
        ("BEGIN", ""),
        ("INSERT INTO g VALUES (6, 7, 8)", ""),
        ("INSERT INTO p VALUES (8, 'c', 3)", ""),
        ("COMMIT", ""),
        ("SELECT * FROM g", "1|2|NULL 4|5|NULL 6|7|8"),
        ("ALTER TABLE b RENAME TO \"B b\"", ""),
        ("INSERT INTO \"B b\" VALUES (NULL, 9), (8, 10)", ""),
        ("SELECT * FROM \"B b\"", "1|2 2|3 8|10"),
        ("DELETE FROM p WHERE id = 8 AND NOT EXISTS (SELECT 1 FROM g WHERE z = 8)", ""),
        ("SELECT sql FROM sqlite_schema WHERE type = 'table' AND name NOT IN ('B b', 'w')", "'CREATE TABLE a (x INT REFERENCES p NOT NULL, generated always AS (x * 2))' 'CREATE TABLE c (x INT REFERENCES p NOT NULL DEFERRABLE INITIALLY DEFERRED)' 'CREATE TABLE d (x INT REFERENCES p DEFERRABLE INITIALLY DEFERRED NOT NULL, y INT UNIQUE)' 'CREATE TABLE e (x INT REFERENCES p, y INT UNIQUE DEFERRABLE /* é */ INITIALLY DEFERRED, z INT, FOREIGN KEY (z) REFERENCES p DEFERRABLE INITIALLY DEFERRED)' 'CREATE TABLE f (x INT REFERENCES p(id)NOT NULL,y INT CONSTRAINT one CONSTRAINT two CHECK (y > 0) CONSTRAINT three)' 'CREATE TABLE g (x INT, y INT, z INT REFERENCES p NULL DEFERRABLE INITIALLY DEFERRED, CHECK (x < y) ON CONFLICT FAIL, CONSTRAINT alone, CONSTRAINT one CONSTRAINT two UNIQUE (x), CONSTRAINT last)' 'CREATE TABLE h (x INT REFERENCES p CONSTRAINT later DEFERRABLE INITIALLY DEFERRED NOT NULL, y REFERENCES p NOT NULL ON CONFLICT IGNORE)' 'CREATE TABLE n (x INT NOT NULL NULL, y INT NULL NOT NULL, z INT NULL, u INT NOT NULL DEFAULT 5 NULL)' 'CREATE TABLE o (generated ALWAYS AS (x + 1), x, Generated2 ALWAYS AS (x + 2) STORED)' 'CREATE TABLE p (id INTEGER PRIMARY KEY, c TEXT UNIQUE DEFERRABLE INITIALLY DEFERRED, d INT DEFERRABLE)'"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &script).await?;
        for (sql, wanted) in [
            (
                "INSERT INTO a VALUES (NULL)",
                "NOT NULL constraint failed: a.x",
            ),
            (
                "INSERT INTO n VALUES (NULL, 1, 1, 1)",
                "NOT NULL constraint failed: n.x",
            ),
            (
                "INSERT INTO n VALUES (1, NULL, 1, 1)",
                "NOT NULL constraint failed: n.y",
            ),
            (
                "INSERT INTO n VALUES (1, 1, NULL, NULL)",
                "NOT NULL constraint failed: n.u",
            ),
            ("INSERT INTO a VALUES (77)", "FOREIGN KEY constraint failed"),
            ("INSERT INTO c VALUES (77)", "FOREIGN KEY constraint failed"),
            (
                "INSERT INTO f VALUES (1, 0)",
                "CHECK constraint failed: two",
            ),
        ] {
            let error = conn.execute(sql, ()).await.expect_err(sql).to_string();
            assert!(error.contains(wanted), "{sql}: {error}");
        }
        Ok(())
    })
}

/// The names of transactions say nothing, and one can be called like a kind of them.
#[test]
fn a_transaction_can_have_every_name() -> Result<()> {
    let script = [
        ("CREATE TABLE t (id INTEGER PRIMARY KEY)", ""),
        ("BEGIN TRANSACTION IMMEDIATE", ""),
        ("INSERT INTO t VALUES (1)", ""),
        ("COMMIT TRANSACTION exclusive", ""),
        ("BEGIN DEFERRED TRANSACTION immediate", ""),
        ("INSERT INTO t VALUES (2)", ""),
        ("ROLLBACK TRANSACTION deferred", ""),
        ("BEGIN EXCLUSIVE TRANSACTION replace", ""),
        ("INSERT INTO t VALUES (3)", ""),
        ("SAVEPOINT immediate", ""),
        ("INSERT INTO t VALUES (4)", ""),
        ("ROLLBACK TRANSACTION cast TO SAVEPOINT immediate", ""),
        ("END TRANSACTION \"a b\"", ""),
        ("SELECT id FROM t", "1 3"),
    ];
    run(async {
        let conn = connection().await?;
        play(&conn, &script).await?;
        Ok(())
    })
}

/// The parser takes much that SQLite does not know. SQLite could not open the file any more.
#[test]
fn what_sqlite_could_not_read_is_no_definition() -> Result<()> {
    let refused = [
        ("CREATE VIEW w AS SELECT DISTINCT ON (a) a, b FROM t", "near \"ON\": syntax error"),
        ("CREATE VIEW w AS SELECT * FROM t, LATERAL (SELECT a) AS l", "near \"SELECT\": syntax error"),
        ("CREATE VIEW w AS SELECT * FROM t JOIN LATERAL (VALUES (1)) AS l", "near \"VALUES\": syntax error"),
        ("CREATE VIEW w AS SELECT a && b FROM t", "near \"&\": syntax error"),
        ("CREATE VIEW w AS SELECT a @> b FROM t", "unrecognized token: \"@\""),
        ("CREATE VIEW w AS SELECT sum(a) WITHIN GROUP (ORDER BY a) FROM t", "near \"(\": syntax error"),
        ("CREATE VIEW w AS SELECT a IN (1, 2, ) FROM t", "near \")\": syntax error"),
        ("CREATE VIEW w AS SELECT max(a, ) FROM t", "near \")\": syntax error"),
        ("CREATE VIEW w AS SELECT group_concat(a, ORDER BY b) FROM t", "near \"ORDER\": syntax error"),
        ("CREATE VIEW w AS SELECT a union FROM t", "near \"FROM\": syntax error"),
        ("CREATE VIEW w AS SELECT except FROM t", "near \"except\": syntax error"),
        ("CREATE VIEW w AS SELECT 1 AS intersect", "near \"intersect\": syntax error"),
        ("CREATE VIEW w AS SELECT DEFAULT", "near \"DEFAULT\": syntax error"),
        ("CREATE VIEW w AS SELECT a + DEFAULT FROM t", "near \"DEFAULT\": syntax error"),
        ("CREATE TABLE w (union)", "near \"union\": syntax error"),
        ("CREATE TABLE w (a, except INT)", "near \"except\": syntax error"),
        ("CREATE TABLE w (a CHECK (a IN (1, )))", "near \")\": syntax error"),
        ("CREATE TABLE w (a CHECK (DEFAULT > 1))", "near \"DEFAULT\": syntax error"),
        ("CREATE TABLE w (a DEFAULT (DEFAULT))", "near \"DEFAULT\": syntax error"),
        ("ALTER TABLE t ADD COLUMN c CHECK (c IN (1, ))", "near \")\": syntax error"),
        ("ALTER TABLE t ADD COLUMN union", "near \"union\": syntax error"),
        ("CREATE INDEX w ON t (max(a, ))", "near \")\": syntax error"),
        ("CREATE INDEX w ON t (a) WHERE a IN (1, )", "near \")\": syntax error"),
        ("CREATE TRIGGER w AFTER INSERT ON t BEGIN SELECT RAISE('no'); END", "near \"'no'\": syntax error"),
        ("CREATE TRIGGER w AFTER INSERT ON t BEGIN UPDATE t SET a = DEFAULT; END", "near \"DEFAULT\": syntax error"),
        ("CREATE TRIGGER w AFTER INSERT ON t BEGIN INSERT INTO t DEFAULT VALUES; END", "near \"DEFAULT\": syntax error"),
        ("CREATE TRIGGER w AFTER INSERT ON t BEGIN INSERT INTO t VALUES (1, DEFAULT); END", "near \"DEFAULT\": syntax error"),
        ("CREATE MATERIALIZED VIEW w AS SELECT 1", "near \"MATERIALIZED\": syntax error"),
        ("CREATE SEQUENCE w", "near \"SEQUENCE\": syntax error"),
        ("CREATE DOMAIN w AS INT", "near \"DOMAIN\": syntax error"),
        ("CREATE TYPE w AS ENUM ('a')", "near \"TYPE\": syntax error"),
        ("DROP SEQUENCE w", "near \"SEQUENCE\": syntax error"),
        ("DROP TYPE w", "near \"TYPE\": syntax error"),
        ("BEGIN CONCURRENT", "near \"CONCURRENT\": syntax error"),
        ("ALTER TABLE t ALTER COLUMN a TO c INT", "near \"TO\": syntax error"),
        ("OPTIMIZE INDEX w", "near \"OPTIMIZE\": syntax error"),
        ("CREATE TABLE w (a INT REFERENCES t DEFERRABLE INITIALLY nonsense)", "near \"nonsense\": syntax error"),
        ("CREATE TABLE w (a INT UNIQUE DEFERRABLE INITIALLY nonsense)", "syntax error"),
        ("CREATE TABLE w (a INT, UNIQUE (a) DEFERRABLE)", "near \"DEFERRABLE\": syntax error"),
        ("CREATE TABLE w (a REFERENCES t NOT NULL ON CONFLICT nonsense)", "syntax error"),
        ("BEGIN TRANSACTION select", "near \"select\": syntax error"),
        ("CREATE VIEW w AS SELECT a FROM t WHERE b = ?1", "parameters are not allowed in views"),
        ("CREATE VIEW w AS SELECT :name", "parameters are not allowed in views"),
        ("CREATE TRIGGER w AFTER INSERT ON t WHEN new.a > $least BEGIN SELECT 1; END", "trigger cannot use variables"),
        ("CREATE TRIGGER w AFTER INSERT ON t BEGIN INSERT INTO t VALUES (?, @b); END", "trigger cannot use variables"),
        ("CREATE INDEX w ON t (a, b DESC NULLS LAST)", "unsupported use of NULLS LAST"),
        ("CREATE TABLE w (a, b, PRIMARY KEY (a NULLS FIRST, b))", "unsupported use of NULLS FIRST"),
        ("CREATE TABLE w (a, UNIQUE (a NULLS LAST))", "unsupported use of NULLS LAST"),
        ("CREATE TABLE w (a COLLATE de)", "no such collation sequence: de"),
        ("CREATE TABLE w (a, UNIQUE (a COLLATE [ja]))", "no such collation sequence: ja"),
        ("CREATE INDEX w ON t (a COLLATE \"KEY\")", "no such collation sequence: KEY"),
        ("CREATE INDEX w ON t (a) WHERE b > '' COLLATE 'tr'", "no such collation sequence: tr"),
        ("SELECT a FROM t ORDER BY a COLLATE de", "no such collation sequence: de"),
        ("SELECT max(a COLLATE nordic) FROM t", "no such collation sequence: nordic"),
        ("SELECT a FROM t WHERE a = b COLLATE \"end\"", "no such collation sequence: end"),
        ("CREATE TABLE w (a DEFAULT (abs(a) IN ()))", "syntax error"),
        ("CREATE TRIGGER w AFTER INSERT ON t BEGIN INSERT INTO t VALUES (1, 2) ON CONFLICT (a NULLS LAST) DO NOTHING; END", "unsupported use of NULLS LAST"),
    ];
    let taken = [
        "CREATE TABLE w (a INT REFERENCES t ON DELETE SET DEFAULT DEFAULT 0, b UNIQUE DEFAULT 5, c glob DEFAULT 5)",
        "CREATE VIEW w AS SELECT a FROM t UNION SELECT b FROM t EXCEPT VALUES (1)",
        "CREATE VIEW w AS SELECT lateral FROM (SELECT 1 AS lateral)",
        "CREATE VIEW w AS SELECT DISTINCT a, sum(b) FROM t GROUP BY (a)",
        "CREATE TRIGGER w AFTER INSERT ON t BEGIN SELECT RAISE(ABORT, 'no'); VALUES (1); END",
        "CREATE TABLE w AS SELECT a & b FROM t",
        "CREATE VIEW w AS SELECT a AS [?1], b AS \"$b\", ':c' FROM t ORDER BY a NULLS LAST",
        "CREATE TABLE w (a NULLS FIRST, b LAST DEFAULT '?')",
        "CREATE TABLE w AS SELECT a, row_number() OVER (ORDER BY a DESC NULLS LAST) AS n FROM t",
        "CREATE TABLE w (a COLLATE [NoCase] DEFAULT (1 + (2)), b CHECK (b IN ()), UNIQUE (b COLLATE 'rtrim'))",
        "CREATE VIEW w AS SELECT a AS \"collate\", b [de] FROM t ORDER BY b COLLATE Binary",
    ];
    run(async {
        let conn = connection().await?;
        conn.execute("CREATE TABLE t (a, b)", ()).await?;
        for (sql, wanted) in refused {
            let error = conn.execute(sql, ()).await.expect_err(sql).to_string();
            assert!(error.contains(wanted), "{sql}: {error}");
            assert_eq!(
                ints(&conn, "SELECT count(*) FROM sqlite_schema").await?,
                [1],
                "{sql}"
            );
        }
        // SQLite says that only when they are used.
        for sql in [
            "CREATE VIEW w AS SELECT a FROM t ORDER BY a COLLATE de",
            "CREATE TABLE w (a CHECK (a > 'a' COLLATE de))",
            "SELECT a COLLATE de FROM t",
        ] {
            let error = conn.execute(sql, ()).await.expect_err(sql).to_string();
            assert!(
                error.contains("no such collation sequence: de"),
                "{sql}: {error}"
            );
        }
        // The mark of the statements that this crate runs itself opens nothing.
        assert!(conn
            .execute("/* as it is */ CREATE SEQUENCE w", ())
            .await
            .is_err());
        for sql in taken {
            conn.execute(sql, ()).await?;
            conn.execute("DROP TABLE IF EXISTS w", ())
                .await
                .or(conn.execute("DROP VIEW IF EXISTS w", ()).await)?;
            conn.execute("DROP TRIGGER IF EXISTS w", ()).await?;
        }
        Ok(())
    })
}

/// The engine has pragmas of its own, and some of them make tables in the file. Where SQLite knows none it does nothing.
#[test]
fn a_pragma_of_the_engine_alone_does_nothing() -> Result<()> {
    run(async {
        let conn = connection().await?;
        for sql in [
            "PRAGMA capture_data_changes_conn('full')",
            "PRAGMA unstable_capture_data_changes_conn = 'id'",
            "PRAGMA list_types",
            "PRAGMA mvcc_group_commit = ON",
            "PRAGMA nonsense(5)",
            "PRAGMA main.nonsense",
        ] {
            assert_eq!(shown(conn.query(sql, ()).await?).await?, "", "{sql}");
        }
        conn.execute("CREATE TABLE t (a)", ()).await?;
        conn.execute("INSERT INTO t VALUES (1)", ()).await?;
        assert_eq!(
            ints(&conn, "SELECT count(*) FROM sqlite_schema").await?,
            [1]
        );
        for sql in [
            "PRAGMA key = 'secret'",
            "PRAGMA main.rekey('x')",
            "PRAGMA hexkey = 'ff'",
        ] {
            let error = conn.execute(sql, ()).await.expect_err(sql).to_string();
            assert!(
                error.contains("it does not encrypt databases"),
                "{sql}: {error}"
            );
        }
        Ok(())
    })
}
