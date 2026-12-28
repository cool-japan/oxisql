//! What becomes of a statement before the engine compiles it.

use super::parse;
use super::partial::{own, prove, stored, Partial};
use turso_core::ast::{Cmd, Stmt};

const INDEXES: [&str; 3] = [
    "CREATE INDEX i ON t (a) WHERE a IS NOT NULL",
    "CREATE INDEX j ON u (b) WHERE b IS NULL AND c > 5",
    "CREATE UNIQUE INDEX k ON t (b) WHERE state = 'open'",
];

fn statement(sql: &str) -> Stmt {
    match parse(sql) {
        Ok((Some(Cmd::Stmt(statement)), _)) => statement,
        other => panic!("{sql}: {other:?}"),
    }
}

/// A definition as the engine has it in its memory.
fn definition(sql: &str) -> Stmt {
    let mut definition = statement(sql);
    stored(&mut definition).expect("a definition");
    definition
}

/// The statement in the form in which the engine gets it, and how many terms were added.
fn rewritten(sql: &str) -> (String, usize) {
    let mut partial = Partial::default();
    for index in INDEXES {
        let Stmt::CreateIndex {
            tbl_name,
            where_clause: Some(predicate),
            ..
        } = definition(index)
        else {
            panic!("no partial index");
        };
        assert!(partial.add(tbl_name.as_str(), &predicate), "{index}");
    }
    let mut statement = statement(sql);
    own(&mut statement).expect("a statement");
    let added = prove(&mut statement, &partial).expect("a statement");
    (statement.to_string(), added)
}

/// Every term stands beside the condition from which it follows, and is about a table of the same `FROM` that no join leaves out.
#[test]
fn a_term_stands_beside_the_condition_that_proves_it() {
    let cases = [
        ("SELECT * FROM t WHERE a = 1", "SELECT * FROM t WHERE (a = 1) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a IS NOT NULL AND state = 'open'", "SELECT * FROM t WHERE ((a IS NOT NULL AND state = 'open') AND NOT (NOT (a NOTNULL))) AND NOT (NOT (state = 'open'))"),
        ("SELECT * FROM t WHERE a NOTNULL", "SELECT * FROM t WHERE (a NOTNULL) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a NOT NULL", "SELECT * FROM t WHERE (a NOTNULL) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a IN (1, 2) AND STATE = 'open'", "SELECT * FROM t WHERE ((a IN (1, 2) AND STATE = 'open') AND NOT (NOT (a NOTNULL))) AND NOT (NOT (STATE = 'open'))"),
        ("SELECT * FROM t WHERE a BETWEEN 1 AND 2", "SELECT * FROM t WHERE (a BETWEEN 1 AND 2) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a LIKE 'x%'", "SELECT * FROM t WHERE (a LIKE 'x%') AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE 5 < a", "SELECT * FROM t WHERE (5 < a) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t x WHERE x.a = 1", "SELECT * FROM t x WHERE (x.a = 1) AND NOT (NOT (x.a NOTNULL))"),
        ("SELECT * FROM t INDEXED BY i WHERE a = 1", "SELECT * FROM t INDEXED BY i WHERE (a = 1) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t x, u y WHERE x.a = y.b", "SELECT * FROM t x, u y WHERE (x.a = y.b) AND NOT (NOT (x.a NOTNULL))"),
        ("SELECT * FROM t x JOIN u y ON x.a = y.b", "SELECT * FROM t x JOIN u y ON (x.a = y.b) AND NOT (NOT (x.a NOTNULL))"),
        ("SELECT * FROM t x LEFT JOIN u y ON y.b IS NULL AND y.c > 5 WHERE x.a = 5", "SELECT * FROM t x LEFT OUTER JOIN u y ON ((y.b IS NULL AND y.c > 5) AND NOT (NOT (y.b ISNULL))) AND NOT (NOT (y.c > 5)) WHERE (x.a = 5) AND NOT (NOT (x.a NOTNULL))"),
        ("SELECT * FROM t x LEFT JOIN t y ON y.a = x.a WHERE y.a = 5 AND x.a = 7", "SELECT * FROM t x LEFT OUTER JOIN t y ON (y.a = x.a) AND NOT (NOT (y.a NOTNULL)) WHERE (y.a = 5 AND x.a = 7) AND NOT (NOT (x.a NOTNULL))"),
        ("SELECT * FROM t x LEFT JOIN u y ON 1 JOIN t z ON z.a = 5 AND x.a = 6 AND y.b IS NULL AND y.c > 5", "SELECT * FROM t x LEFT OUTER JOIN u y ON 1 JOIN t z ON ((z.a = 5 AND x.a = 6 AND y.b IS NULL AND y.c > 5) AND NOT (NOT (x.a NOTNULL))) AND NOT (NOT (z.a NOTNULL))"),
        ("SELECT * FROM t x WHERE NOT EXISTS (SELECT 1 FROM t y WHERE y.a = x.a)", "SELECT * FROM t x WHERE NOT EXISTS (SELECT 1 FROM t y WHERE (y.a = x.a) AND NOT (NOT (y.a NOTNULL)))"),
        ("SELECT * FROM t x WHERE NOT EXISTS (SELECT 1 FROM t y WHERE a = 5)", "SELECT * FROM t x WHERE NOT EXISTS (SELECT 1 FROM t y WHERE (a = 5) AND NOT (NOT (y.a NOTNULL)))"),
        ("SELECT * FROM t WHERE a = (SELECT max(a) FROM t)", "SELECT * FROM t WHERE (a = (SELECT max (a) FROM t)) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a = (SELECT max(y.a) FROM t y WHERE y.a < t.a)", "SELECT * FROM t WHERE (a = (SELECT max (y.a) FROM t y WHERE (y.a < t.a) AND NOT (NOT (y.a NOTNULL)))) AND NOT (NOT (a NOTNULL))"),
        ("SELECT (SELECT 1 FROM t y WHERE y.a = 5) FROM t x WHERE x.a = 5 GROUP BY x.a HAVING x.a = 5 ORDER BY (SELECT y.b FROM t y WHERE y.a = x.a) LIMIT (SELECT y.a FROM t y WHERE y.a = 5)", "SELECT (SELECT 1 FROM t y WHERE (y.a = 5) AND NOT (NOT (y.a NOTNULL))) FROM t x WHERE (x.a = 5) AND NOT (NOT (x.a NOTNULL)) GROUP BY x.a HAVING x.a = 5 ORDER BY (SELECT y.b FROM t y WHERE (y.a = x.a) AND NOT (NOT (y.a NOTNULL))) LIMIT (SELECT y.a FROM t y WHERE (y.a = 5) AND NOT (NOT (y.a NOTNULL)))"),
        ("SELECT * FROM (SELECT * FROM t WHERE a = 5)", "SELECT * FROM (SELECT * FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL)))"),
        ("SELECT * FROM (SELECT * FROM t z WHERE z.a = 5)", "SELECT * FROM (SELECT * FROM t z WHERE (z.a = 5) AND NOT (NOT (z.a NOTNULL)))"),
        ("WITH c AS (SELECT * FROM t WHERE a = 5) SELECT * FROM c WHERE a = 5", "WITH c AS (SELECT * FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL))) SELECT * FROM c WHERE a = 5"),
        ("WITH RECURSIVE c(a) AS (SELECT 1 UNION ALL SELECT t.a FROM t, c WHERE t.a = c.a) SELECT * FROM c", "WITH RECURSIVE c (a) AS (SELECT 1 UNION ALL SELECT t.a FROM t, c WHERE (t.a = c.a) AND NOT (NOT (t.a NOTNULL))) SELECT * FROM c"),
        ("SELECT * FROM t WHERE a = 1 UNION SELECT * FROM t WHERE a = 2 ORDER BY 1", "SELECT * FROM t WHERE (a = 1) AND NOT (NOT (a NOTNULL)) UNION SELECT * FROM t WHERE (a = 2) AND NOT (NOT (a NOTNULL)) ORDER BY 1"),
        ("VALUES ((SELECT a FROM t WHERE a = 5))", "VALUES ((SELECT a FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL))))"),
        ("UPDATE t SET b = 5 WHERE a = 5", "UPDATE t SET b = 5 WHERE (a = 5) AND NOT (NOT (a NOTNULL))"),
        ("UPDATE t SET b = (SELECT u.b FROM u WHERE u.b IS NULL AND u.c > 5 AND u.a = t.a) WHERE t.a = 5", "UPDATE t SET b = (SELECT u.b FROM u WHERE ((u.b IS NULL AND u.c > 5 AND u.a = t.a) AND NOT (NOT (u.b ISNULL))) AND NOT (NOT (u.c > 5))) WHERE (t.a = 5) AND NOT (NOT (t.a NOTNULL))"),
        ("UPDATE t AS x SET b = 5 WHERE x.a = 5 AND t.a = 6", "UPDATE t AS x SET b = 5 WHERE (x.a = 5 AND t.a = 6) AND NOT (NOT (x.a NOTNULL))"),
        ("UPDATE t SET b = 5 WHERE a = 5 RETURNING (SELECT y.a FROM t y WHERE y.a = 5), (SELECT a FROM t WHERE a = 5)", "UPDATE t SET b = 5 WHERE (a = 5) AND NOT (NOT (a NOTNULL)) RETURNING (SELECT y.a FROM t y WHERE (y.a = 5) AND NOT (NOT (y.a NOTNULL))), (SELECT a FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL)))"),
        ("DELETE FROM t WHERE a = 5", "DELETE FROM t WHERE (a = 5) AND NOT (NOT (a NOTNULL))"),
        ("DELETE FROM t WHERE NOT EXISTS (SELECT 1 FROM t y WHERE y.a = t.a AND a = 5)", "DELETE FROM t WHERE NOT EXISTS (SELECT 1 FROM t y WHERE (y.a = t.a AND a = 5) AND NOT (NOT (y.a NOTNULL)))"),
        ("INSERT INTO t SELECT * FROM t WHERE a = 5", "INSERT INTO t SELECT * FROM t WHERE (a = 5) AND NOT (NOT (a NOTNULL))"),
        ("INSERT INTO t VALUES ((SELECT a FROM t WHERE a = 5)) ON CONFLICT (b) WHERE state = 'open' DO UPDATE SET a = (SELECT a FROM t WHERE a = 5) WHERE a = 5", "INSERT INTO t VALUES ((SELECT a FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL)))) ON CONFLICT (b) WHERE NOT (NOT (state = 'open')) DO UPDATE SET a = (SELECT a FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL))) WHERE a = 5"),
        ("INSERT INTO t VALUES (1) ON CONFLICT (b) WHERE state = 'open' AND a > 5 DO NOTHING RETURNING (SELECT a FROM t WHERE a = 5)", "INSERT INTO t VALUES (1) ON CONFLICT (b) WHERE NOT (NOT (state = 'open')) AND NOT (NOT (a > 5)) DO NOTHING RETURNING (SELECT a FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL)))"),
        ("SELECT 1 FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE +(+(r.a IS NOT NULL)) AND r.a = p.a)", "SELECT 1 FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE (+ (+ (r.a IS NOT NULL)) AND r.a = p.a) AND NOT (NOT (r.a NOTNULL)))"),
        ("SELECT 1 FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE NOT NOT (p.a IS NOT NULL) AND r.a = p.a)", "SELECT 1 FROM t p WHERE NOT EXISTS (SELECT 1 FROM t r WHERE (NOT + (NOT (p.a IS NOT NULL)) AND r.a = p.a) AND NOT (NOT (r.a NOTNULL)))"),
        ("SELECT 1 FROM t p WHERE NOT (NOT (EXISTS (SELECT 1 FROM t r WHERE NOT NOT NOT NOT p.a AND r.a = p.a)))", "SELECT 1 FROM t p WHERE NOT + (NOT (EXISTS (SELECT 1 FROM t r WHERE (NOT + (NOT + (NOT + (NOT p.a))) AND r.a = p.a) AND NOT (NOT (r.a NOTNULL)))))"),
        ("SELECT * FROM t WHERE a IN (SELECT 1 EXCEPT SELECT 2)", "SELECT * FROM t WHERE (a IN (SELECT * FROM (SELECT 1 EXCEPT SELECT 2))) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a IN (SELECT 1 UNION SELECT 2)", "SELECT * FROM t WHERE (a IN (SELECT 1 UNION SELECT 2)) AND NOT (NOT (a NOTNULL))"),
        ("SELECT * FROM t WHERE a IN (VALUES (1))", "SELECT * FROM t WHERE (a IN (VALUES (1))) AND NOT (NOT (a NOTNULL))"),
        ("SELECT 1 FROM t WHERE EXISTS (SELECT 1 FROM t WHERE a = 5)", "SELECT 1 FROM t WHERE EXISTS (SELECT 1 FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL)))"),
        ("WITH c AS (SELECT 1 FROM t WHERE t.a = 5) SELECT 1 FROM u x WHERE EXISTS (SELECT 1 FROM c)", "WITH c AS (SELECT 1 FROM t WHERE (t.a = 5) AND NOT (NOT (t.a NOTNULL))) SELECT 1 FROM u x WHERE EXISTS (SELECT 1 FROM c)"),
        ("SELECT 1 FROM u x WHERE EXISTS (WITH c AS (SELECT 1 FROM t WHERE a = 5) SELECT 1 FROM c)", "SELECT 1 FROM u x WHERE EXISTS (WITH c AS (SELECT 1 FROM t WHERE (a = 5) AND NOT (NOT (t.a NOTNULL))) SELECT 1 FROM c)"),
        ("SELECT 1 FROM (SELECT 1 FROM t \"Ä b\" WHERE a = 5)", "SELECT 1 FROM (SELECT 1 FROM t \"Ä b\" WHERE (a = 5) AND NOT (NOT (\"Ä b\".a NOTNULL)))"),
        ("CREATE TABLE n AS SELECT * FROM t WHERE a = 5", "CREATE TABLE n AS SELECT * FROM t WHERE (a = 5) AND NOT (NOT (a NOTNULL))"),
    ];
    for (sql, wanted) in cases {
        let (found, added) = rewritten(sql);
        assert_eq!(found, wanted, "{sql}");
        assert!(added > 0, "{sql}");
    }
}

/// No index is proven here, or the name of a table can mean another one, or an outer join can leave the table out.
#[test]
fn a_statement_that_proves_nothing_stays_as_it_is() {
    let cases = [
        "SELECT * FROM t WHERE a = 1 OR a = 2",
        "SELECT * FROM t WHERE NOT (a = 1)",
        "SELECT * FROM t WHERE a IS 1",
        "SELECT * FROM t WHERE a NOT IN (1, 2)",
        "SELECT * FROM t WHERE state = 'Open'",
        "SELECT * FROM t WHERE a NOT BETWEEN 1 AND 2",
        "SELECT * FROM t WHERE a + 1 = 2",
        "SELECT * FROM t WHERE abs(a) = 2",
        "SELECT * FROM t WHERE +a = 2",
        "SELECT * FROM t x WHERE t.a = 1",
        "SELECT * FROM main.t WHERE main.t.a = 1",
        "SELECT * FROM t NOT INDEXED WHERE a = 1",
        "SELECT * FROM t x, u y WHERE a = 5",
        "SELECT * FROM t x LEFT JOIN u y ON x.a = 5",
        "SELECT * FROM t x LEFT JOIN u y ON x.a = 5 WHERE y.b IS NULL AND y.c > 5",
        "SELECT * FROM t x RIGHT JOIN u y ON x.a = y.b WHERE x.a = 5",
        "SELECT * FROM t x FULL JOIN u y ON x.a = y.b WHERE x.a = 5",
        "SELECT * FROM t x NATURAL JOIN t y WHERE x.a = 5",
        "SELECT * FROM t x JOIN t y USING (a) WHERE x.a = 5",
        "SELECT * FROM (t x JOIN u y ON x.a = 1) WHERE x.a = 5",
        "SELECT * FROM t x WHERE NOT EXISTS (SELECT 1 FROM t y WHERE x.a = 5)",
        "SELECT * FROM t WHERE NOT EXISTS (SELECT 1 FROM u WHERE t.a = 5)",
        "WITH t AS (SELECT * FROM u) SELECT * FROM t WHERE a = 5",
        "UPDATE t SET b = u.b FROM u WHERE u.b IS NULL AND u.c > 5 AND t.a = u.a",
        "SELECT +(+(a)), + + a, +(+(+(a))) FROM t WHERE +(+(a IS NOT NULL)) AND +(a IS NOT NULL)",
        "SELECT 1 FROM u t WHERE EXISTS (SELECT 1 FROM t WHERE a = 5)",
        "SELECT 1 FROM u t WHERE EXISTS (SELECT 1 FROM t WHERE t.a = 5)",
        "SELECT 1 FROM main.t WHERE EXISTS (SELECT 1 FROM t WHERE t.a = 5)",
        "SELECT 1 FROM (SELECT 1 FROM t WHERE state = 'open' AND a = 5) t",
        "WITH c AS (SELECT 1 FROM t WHERE a = 5) SELECT 1 FROM u t WHERE EXISTS (SELECT 1 FROM c)",
        "WITH c AS (SELECT 1 FROM t WHERE t.a = 5) SELECT 1 FROM u t WHERE EXISTS (SELECT 1 FROM c)",
    ];
    for sql in cases {
        assert_eq!(rewritten(sql), (statement(sql).to_string(), 0));
    }
}

/// The form in which the engine has the conditions of indexes is written by nobody else.
#[test]
fn a_double_not_of_the_user_is_another_form() {
    let cases = [
        (
            "SELECT NOT NOT a, NOT NOT NOT a FROM t WHERE NOT (NOT (a IS NOT NULL))",
            "SELECT NOT + (NOT a), NOT + (NOT + (NOT a)) FROM t WHERE NOT + (NOT (a IS NOT NULL))",
        ),
        (
            "SELECT * FROM t WHERE NOT NOT state = 'open'",
            "SELECT * FROM t WHERE NOT + (NOT state = 'open')",
        ),
    ];
    for (sql, wanted) in cases {
        assert_eq!(rewritten(sql), (wanted.to_owned(), 0), "{sql}");
    }
}

/// The engine makes hash joins of these that lose rows. An `EXISTS` that reads their tables, and is always true, keeps it from that.
#[test]
fn a_join_that_would_lose_rows_gets_company() {
    let cases = [
        ("SELECT 1 FROM p, q WHERE q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u WHERE u.k > p.b)", "SELECT 1 FROM p, q WHERE (q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u WHERE u.k > p.b)) AND EXISTS (SELECT p.a)"),
        ("SELECT 1 FROM p, q WHERE q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a AND s.l = q.id AND s.m = p.b AND s.t = 'x') AND p.b IN (SELECT u.k FROM u)", "SELECT 1 FROM p, q WHERE (q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a AND s.l = q.id AND s.m = p.b AND s.t = 'x') AND p.b IN (SELECT u.k FROM u)) AND EXISTS (SELECT p.a, q.id)"),
        ("SELECT 1 FROM p, q WHERE q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE k = a) AND NOT EXISTS (SELECT 1 FROM u WHERE u.k > p.b)", "SELECT 1 FROM p, q WHERE q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE (k >= a AND k <= a)) AND NOT EXISTS (SELECT 1 FROM u WHERE u.k > p.b)"),
        ("SELECT 1 FROM p, q WHERE q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE k = a AND s.k = s.l AND l = 5 AND k = p.a AND s.k = a) AND NOT (EXISTS (SELECT 1 FROM u))", "SELECT 1 FROM p, q WHERE (q.id = 3 AND NOT EXISTS (SELECT 1 FROM s WHERE (k >= a AND k <= a) AND s.k = s.l AND l = 5 AND k = p.a AND (s.k >= a AND s.k <= a)) AND NOT (EXISTS (SELECT 1 FROM u))) AND EXISTS (SELECT p.a)"),
        ("SELECT 1 FROM p, q WHERE q.id = 3 AND (NOT EXISTS (SELECT 1 FROM s WHERE (s.k = p.a AND s.l = 1) OR (s.k = p.a AND s.l = 2)) AND EXISTS (SELECT 1 FROM u))", "SELECT 1 FROM p, q WHERE (q.id = 3 AND (NOT EXISTS (SELECT 1 FROM s WHERE (s.k = p.a AND s.l = 1) OR (s.k = p.a AND s.l = 2)) AND EXISTS (SELECT 1 FROM u))) AND EXISTS (SELECT p.a)"),
        ("SELECT 1 FROM p JOIN q ON NOT EXISTS (SELECT 1 FROM s z WHERE z.k = p.a) WHERE EXISTS (SELECT 1 FROM u)", "SELECT 1 FROM p JOIN q ON (NOT EXISTS (SELECT 1 FROM s z WHERE z.k = p.a)) AND EXISTS (SELECT p.a) WHERE EXISTS (SELECT 1 FROM u)"),
        ("SELECT 1 FROM p JOIN q ON EXISTS (SELECT 1 FROM u) WHERE NOT EXISTS (SELECT 1 FROM s AS p WHERE p.k = p.a AND p.k = q.a + 1)", "SELECT 1 FROM p JOIN q ON EXISTS (SELECT 1 FROM u) WHERE (NOT EXISTS (SELECT 1 FROM s AS p WHERE p.k = p.a AND p.k = q.a + 1)) AND EXISTS (SELECT q.a)"),
        ("SELECT 1 FROM (p JOIN q ON EXISTS (SELECT 1 FROM u)) WHERE NOT EXISTS (SELECT 1 FROM s WHERE main.s.k = main.p.a)", "SELECT 1 FROM (p JOIN q ON EXISTS (SELECT 1 FROM u)) WHERE (NOT EXISTS (SELECT 1 FROM s WHERE main.s.k = main.p.a)) AND EXISTS (SELECT main.p.a)"),
        ("SELECT 1 FROM p WHERE EXISTS (SELECT 1 FROM q WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k = q.a AND s.l = p.a) AND EXISTS (SELECT 1 FROM u WHERE u.k = q.b))", "SELECT 1 FROM p WHERE EXISTS (SELECT 1 FROM q WHERE (NOT EXISTS (SELECT 1 FROM s WHERE s.k = q.a AND s.l = p.a) AND EXISTS (SELECT 1 FROM u WHERE u.k = q.b)) AND EXISTS (SELECT q.a, p.a))"),
        ("UPDATE p SET a = 1 WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)", "UPDATE p SET a = 1 WHERE (NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)) AND EXISTS (SELECT p.a)"),
        ("UPDATE p SET a = 1 FROM q WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)", "UPDATE p SET a = 1 FROM q WHERE (NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)) AND EXISTS (SELECT p.a)"),
        ("DELETE FROM p WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)", "DELETE FROM p WHERE (NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)) AND EXISTS (SELECT p.a)"),
        ("INSERT INTO p SELECT 1 FROM p, q WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)", "INSERT INTO p SELECT 1 FROM p, q WHERE (NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)) AND EXISTS (SELECT p.a)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND p.id = (SELECT max(k) FROM s WHERE l = q.c)", "SELECT 1 FROM p, q WHERE (p.a = q.b AND p.id = (SELECT max (k) FROM s WHERE l = q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND p.c = q.c AND p.id = (SELECT max(k) FROM s WHERE l = q.c)", "SELECT 1 FROM p, q WHERE (p.a = q.b AND p.c = q.c AND p.id = (SELECT max (k) FROM s WHERE l = q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p JOIN q ON p.a = q.b WHERE p.id = (SELECT 1)", "SELECT 1 FROM p JOIN q ON (p.a = q.b) AND EXISTS (SELECT p.a, q.b) WHERE (p.id = (SELECT 1)) AND EXISTS (SELECT p.id)"),
        ("SELECT 1 FROM p LEFT JOIN q ON p.a = q.b AND q.id > (SELECT p.c) LEFT JOIN o ON o.a = q.c WHERE p.id > 0", "SELECT 1 FROM p LEFT OUTER JOIN q ON (p.a = q.b AND q.id > (SELECT p.c)) AND EXISTS (SELECT p.a, q.b) LEFT OUTER JOIN o ON (o.a = q.c) AND EXISTS (SELECT o.a, q.c) WHERE (p.id > 0) AND EXISTS (SELECT p.id)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.c) AND p.id = (SELECT q.c)", "SELECT 1 FROM p, q WHERE (p.a = q.b AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.c) AND p.id = (SELECT q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND NOT EXISTS (SELECT 1 FROM s WHERE k = d) AND p.id = (SELECT q.c)", "SELECT 1 FROM p, q WHERE (p.a = q.b AND NOT EXISTS (SELECT 1 FROM s WHERE (k >= d AND k <= d)) AND p.id = (SELECT q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND p.id = 1 + EXISTS (SELECT 1 FROM s WHERE s.k = q.c)", "SELECT 1 FROM p, q WHERE (p.a = q.b AND p.id = 1 + EXISTS (SELECT 1 FROM s WHERE s.k = q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND p.id = 1 + (q.c IN (SELECT k FROM s))", "SELECT 1 FROM p, q WHERE (p.a = q.b AND p.id = 1 + (q.c IN (SELECT k FROM s))) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND (p.id = 1 OR p.id BETWEEN 5 AND (SELECT q.c))", "SELECT 1 FROM p, q WHERE (p.a = q.b AND (p.id = 1 OR p.id BETWEEN 5 AND (SELECT q.c))) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE NOT (p.a = q.b AND p.id IN (5, (SELECT q.c)))", "SELECT 1 FROM p, q WHERE (NOT (p.a = q.b AND p.id IN (5, (SELECT q.c)))) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT (SELECT q.c) AS m FROM p, q WHERE p.a = q.b AND p.id = M", "SELECT (SELECT q.c) AS m FROM p, q WHERE (p.a = q.b AND p.id = M) AND EXISTS (SELECT p.a, q.b, M)"),
        ("SELECT 1 FROM p, q WHERE a = b AND A = c AND p.id = (SELECT q.c)", "SELECT 1 FROM p, q WHERE (a = b AND A = c AND p.id = (SELECT q.c)) AND EXISTS (SELECT a, b, c, p.id)"),
        ("SELECT 1 FROM p, (SELECT 1 AS x) WHERE rowid = x AND p.id = (SELECT x)", "SELECT 1 FROM p, (SELECT 1 AS x) WHERE (rowid = x AND p.id = (SELECT x)) AND EXISTS (SELECT x, p.id)"),
        ("SELECT 1 FROM main.p, q WHERE main.p.a = q.b AND temp.p.a = main.p.b AND main.p.id = (SELECT q.c)", "SELECT 1 FROM main.p, q WHERE (main.p.a = q.b AND \"temp\".p.a = main.p.b AND main.p.id = (SELECT q.c)) AND EXISTS (SELECT main.p.a, q.b, \"temp\".p.a)"),
        ("SELECT 1 FROM p, q WHERE (p.a, 1) = (q.b, 1) AND p.id = (SELECT q.c)", "SELECT 1 FROM p, q WHERE ((p.a, 1) = (q.b, 1) AND p.id = (SELECT q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM p, q WHERE lower(p.a) = q.b || 'x' AND p.id = (SELECT q.c)", "SELECT 1 FROM p, q WHERE (lower (p.a) = q.b || 'x' AND p.id = (SELECT q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("SELECT 1 FROM (p JOIN q ON p.a = q.b) WHERE p.id = (SELECT q.c)", "SELECT 1 FROM (p JOIN q ON (p.a = q.b) AND EXISTS (SELECT p.a, q.b)) WHERE (p.id = (SELECT q.c)) AND EXISTS (SELECT p.id)"),
        ("SELECT 1 FROM p, q WHERE p.id = (SELECT 5)", "SELECT 1 FROM p, q WHERE (p.id = (SELECT 5)) AND EXISTS (SELECT p.id)"),
        ("SELECT 1 FROM o WHERE EXISTS (SELECT 1 FROM p, q WHERE p.a = q.b AND p.id = (SELECT o.c))", "SELECT 1 FROM o WHERE EXISTS (SELECT 1 FROM p, q WHERE (p.a = q.b AND p.id = (SELECT o.c)) AND EXISTS (SELECT p.a, q.b))"),
        ("SELECT 1 FROM p, q WHERE p.a = q.b AND p.id = (SELECT max(s.k) FROM s, u WHERE s.k = u.k AND s.l = (SELECT q.c))", "SELECT 1 FROM p, q WHERE (p.a = q.b AND p.id = (SELECT max (s.k) FROM s, u WHERE (s.k = u.k AND s.l = (SELECT q.c)) AND EXISTS (SELECT s.k, u.k))) AND EXISTS (SELECT p.a, q.b)"),
        ("WITH c AS (SELECT 1 FROM p, q WHERE p.a = q.b AND p.id = (SELECT q.c)) SELECT 1 FROM c, q", "WITH c AS (SELECT 1 FROM p, q WHERE (p.a = q.b AND p.id = (SELECT q.c)) AND EXISTS (SELECT p.a, q.b)) SELECT 1 FROM c, q"),
        ("UPDATE p SET a = 1 FROM q WHERE p.a = q.b AND p.id = (SELECT q.c)", "UPDATE p SET a = 1 FROM q WHERE (p.a = q.b AND p.id = (SELECT q.c)) AND EXISTS (SELECT p.a, q.b)"),
        ("UPDATE p SET a = 1 FROM (q JOIN o ON q.a = o.a) WHERE p.id = (SELECT q.c)", "UPDATE p SET a = 1 FROM (q JOIN o ON (q.a = o.a) AND EXISTS (SELECT q.a, o.a)) WHERE (p.id = (SELECT q.c)) AND EXISTS (SELECT p.id)"),
    ];
    for (sql, wanted) in cases {
        assert_eq!(rewritten(sql), (wanted.to_owned(), 0), "{sql}");
    }
}

/// There is one table, or no comparison with a subquery, or a join of which the engine makes no hash join.
#[test]
fn other_joins_and_subqueries_stay_as_they_are() {
    let cases = [
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a)",
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM s, u WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)",
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM (SELECT 1 AS k) s WHERE s.k = p.a) AND EXISTS (SELECT 1 FROM u)",
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM s) AND EXISTS (SELECT 1 FROM u)",
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM s WHERE s.k > p.a) OR EXISTS (SELECT 1 FROM u)",
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM s WHERE (s.k, s.l) = (p.a, p.b)) AND EXISTS (SELECT 1 FROM u)",
        "SELECT 1 FROM p WHERE NOT EXISTS (SELECT 1 FROM s WHERE (k, l) = (a, b)) AND EXISTS (SELECT 1 FROM u)",
        "SELECT 1 FROM p WHERE p.id = (SELECT max(k) FROM s WHERE l = p.c)",
        "SELECT 1 FROM p FULL JOIN q ON p.a = q.b WHERE p.id = (SELECT max(k) FROM s)",
        "SELECT 1 FROM p RIGHT JOIN q ON p.a = q.b AND p.id = (SELECT max(k) FROM s)",
        "SELECT 1 FROM (p FULL JOIN q ON p.a = q.b) JOIN o ON o.a = p.a AND p.id = (SELECT max(k) FROM s)",
        "SELECT 1 FROM p, q WHERE p.a = q.b AND EXISTS (SELECT 1 FROM s WHERE s.k = p.a)",
        "SELECT 1 FROM p, q WHERE p.a = q.b AND (p.id IN (SELECT k FROM s) OR NOT q.id NOT IN (SELECT k FROM s WHERE l = p.c))",
        "SELECT 1 FROM p, q WHERE p.a = q.b AND NOT EXISTS (SELECT 1 FROM s WHERE s.k = p.a)",
        "SELECT q.c AS m FROM p, q WHERE p.a = q.b AND p.id = m",
        "SELECT 1 FROM p, q WHERE (SELECT 5)",
        "UPDATE p SET a = 1 WHERE p.a = b AND p.id = (SELECT p.c)",
        "DELETE FROM p WHERE p.a = b AND p.id = (SELECT p.c)",
    ];
    for sql in cases {
        assert_eq!(rewritten(sql), (statement(sql).to_string(), 0));
    }
}

#[test]
fn definitions_in_the_memory_of_the_engine() {
    let cases = [
        ("CREATE INDEX i ON t (a) WHERE a IS NOT NULL", "CREATE INDEX i ON t (a) WHERE NOT (NOT (a NOTNULL))"),
        ("CREATE INDEX i ON t (a) WHERE (a NOT NULL AND (b > 5))", "CREATE INDEX i ON t (a) WHERE NOT (NOT (a NOTNULL)) AND NOT (NOT (b > 5))"),
        ("CREATE INDEX i ON t (a) WHERE a OR NOT NOT b", "CREATE INDEX i ON t (a) WHERE NOT (NOT (a OR NOT + (NOT b)))"),
        // A view and a trigger never open a partial index: what is known about the indexes can change while they stay.
        ("CREATE VIEW v AS SELECT * FROM t WHERE a = 5 AND NOT NOT b", "CREATE VIEW v AS SELECT * FROM t WHERE a = 5 AND NOT + (NOT b)"),
        (
            "CREATE TRIGGER g AFTER INSERT ON t WHEN NOT NOT new.a BEGIN INSERT INTO t (b) VALUES (1) ON CONFLICT (b) WHERE state = 'open' DO NOTHING; END",
            "CREATE TRIGGER g AFTER INSERT ON t WHEN NOT + (NOT new.a) BEGIN\nINSERT INTO t (b) VALUES (1) ON CONFLICT (b) WHERE NOT (NOT (state = 'open')) DO NOTHING;\nEND",
        ),
        ("CREATE TABLE t (a CHECK (NOT NOT a))", "CREATE TABLE t (a CHECK (NOT NOT a))"),
    ];
    for (sql, wanted) in cases {
        assert_eq!(definition(sql).to_string(), wanted, "{sql}");
    }
    let Stmt::CreateIndex {
        where_clause: Some(predicate),
        ..
    } = statement(INDEXES[0])
    else {
        panic!("no partial index");
    };
    assert!(
        !Partial::default().add("t", &predicate),
        "this one the engine has not read through the dialect"
    );
}
