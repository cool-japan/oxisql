//! Joins and subqueries that the engine alone computes wrong. What they become before says `dialect/rephrase.rs`. All answers are those
//! of SQLite 3.54.

use crate::tests::support::{connection, play, run};
use crate::Result;

/// The engine alone fills the table of a hash join before it has run the subquery whose value says which rows it wants, and finds none.
#[test]
fn rows_are_looked_up_by_what_a_subquery_gives() -> Result<()> {
    let script = [
        ("CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT)", ""),
        ("CREATE TABLE orders (id INTEGER PRIMARY KEY, customer INT, item INT, total REAL)", ""),
        ("CREATE TABLE returned (item INT, reason TEXT)", ""),
        ("INSERT INTO customers VALUES (1, 'Ada'), (2, 'Ben'), (3, 'Cy')", ""),
        ("INSERT INTO orders VALUES (1, 1, 10, 5), (2, 1, 20, 50), (3, 2, 30, 7), (4, 2, 10, 9), (5, 3, 40, 1), (6, 3, 50, 1.5), (7, 3, 50, 0.5)", ""),
        ("INSERT INTO returned VALUES (10, 'broken'), (NULL, 'lost')", ""),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) = o.id AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT name, o.id FROM customers c JOIN orders o ON customer = c.id WHERE o.id = (SELECT id FROM orders WHERE customer = c.id ORDER BY total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id, (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AS largest FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = largest AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2|2 'Cy'|6|6"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = 0 + (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id IN ((SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1), 99) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id BETWEEN (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND 99 AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6 'Cy'|7"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE (o.id, o.customer) = ((SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1), c.id) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = 2 * EXISTS (SELECT 1 FROM orders l WHERE l.customer = c.id AND l.total > 10) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = 2 * (c.id IN (SELECT l.customer FROM orders l WHERE l.total > c.id + 10)) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE (o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) OR o.id = 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id, r.reason FROM customers c JOIN orders o ON o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) LEFT JOIN returned r ON r.item = o.item AND r.reason > ''", "'Ada'|2|NULL 'Ben'|4|'broken' 'Cy'|6|NULL"),
        ("SELECT count(*), sum(o.id) FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "2|8"),
        ("SELECT * FROM (SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item))", "'Ada'|2 'Cy'|6"),
        ("WITH kept AS (SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)) SELECT * FROM kept", "'Ada'|2 'Cy'|6"),
        ("WITH c AS (SELECT * FROM customers) SELECT c.name, o.id FROM c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT c.name, o.id FROM (customers c JOIN orders o ON o.customer = c.id) WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", "'Ada'|2 'Cy'|6"),
        ("SELECT x.id FROM customers x WHERE EXISTS (SELECT 1 FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item) AND c.id = x.id)", "1 3"),
        ("SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item) UNION ALL SELECT 'all', 0", "'Ada'|2 'Cy'|6 'all'|0"),
        ("CREATE TABLE copy AS SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", ""),
        ("SELECT * FROM copy", "'Ada'|2 'Cy'|6"),
        ("INSERT INTO copy SELECT c.name, o.id + 100 FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", ""),
        ("SELECT * FROM copy", "'Ada'|102 'Ada'|2 'Cy'|106 'Cy'|6"),
        ("DELETE FROM copy WHERE id IN (SELECT o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item))", ""),
        ("SELECT * FROM copy", "'Ada'|102 'Cy'|106"),
        ("CREATE VIEW kept AS SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item)", ""),
        ("SELECT * FROM kept", "'Ada'|2 'Cy'|6"),
        ("SELECT name FROM kept WHERE id > 2", "'Cy'"),
        ("CREATE TRIGGER look AFTER INSERT ON returned BEGIN DELETE FROM copy; INSERT INTO copy SELECT c.name, o.id FROM customers c JOIN orders o ON o.customer = c.id WHERE o.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = o.item); END", ""),
        ("INSERT INTO returned VALUES (20, 'late')", ""),
        ("SELECT * FROM copy", "'Cy'|6"),
        ("UPDATE orders SET total = 100 FROM customers c WHERE orders.customer = c.id AND orders.id = (SELECT l.id FROM orders l WHERE l.customer = c.id ORDER BY l.total DESC LIMIT 1) AND NOT EXISTS (SELECT 1 FROM returned r WHERE r.item = orders.item)", ""),
        ("SELECT id, total FROM orders WHERE total = 100", "6|100.0"),
    ];
    run(async { play(&connection().await?, &script).await })
}

/// The engine alone loses the rows that a `NOT EXISTS` lets through, if another subquery has to say something about them, too.
#[test]
fn several_exists_and_not_exists_beside_each_other() -> Result<()> {
    let script = [
        ("CREATE TABLE posts (id INTEGER PRIMARY KEY, author INT, topic INT)", ""),
        ("CREATE TABLE days (id INTEGER PRIMARY KEY, d)", ""),
        ("CREATE TABLE hidden (author INT)", ""),
        ("CREATE TABLE followed (topic INT)", ""),
        ("INSERT INTO posts VALUES (1, 1, 1), (2, 2, 1), (3, NULL, 2), (4, 4, 3), (5, 1, 2), (6, 2, 0), (7, NULL, 1), (8, 3, 5)", ""),
        ("INSERT INTO days VALUES (1, 'a'), (2, 'b'), (3, 'c')", ""),
        ("INSERT INTO hidden VALUES (1), (NULL)", ""),
        ("INSERT INTO followed VALUES (2), (3), (NULL)", ""),
        ("CREATE TABLE titles (post INTEGER PRIMARY KEY, writer INT, about INT)", ""),
        ("INSERT INTO titles SELECT id, author, topic FROM posts", ""),
        ("SELECT p.id FROM posts p WHERE NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "2 3 6 7"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "2|3 3|3 6|3 7|3"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic) AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author)", "2|3 3|3 6|3 7|3"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND (NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic))", "2|3 3|3 6|3 7|3"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic = p.topic)", "3|3 4|3"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND p.topic IN (SELECT f.topic FROM followed f WHERE f.topic <> p.id)", "3|3 4|3"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND NOT EXISTS (SELECT 1 FROM followed f WHERE f.topic = p.topic)", "2|3 6|3 7|3 8|3"),
        ("SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden AS h WHERE p.author = h.author AND h.author > 0) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "2|3 3|3 6|3 7|3"),
        ("SELECT p.id, d.id FROM (SELECT id, author AS a, topic FROM posts) p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden WHERE author = a) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "2|3 3|3 6|3 7|3"),
        ("SELECT p.id, d.id FROM (SELECT id AS i, d AS e FROM days) x, days d, posts p WHERE x.i = 1 AND d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "2|3 3|3 6|3 7|3"),
        ("SELECT post, d.id FROM titles, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden WHERE author = writer) AND EXISTS (SELECT 1 FROM followed WHERE topic > about)", "2|3 3|3 6|3 7|3"),
        ("SELECT p.id, d.id FROM posts p JOIN days d ON d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) WHERE EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "2|3 3|3 6|3 7|3"),
        ("SELECT count(*), sum(p.id) FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", "4|18"),
        ("SELECT count(*) FROM (SELECT p.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic))", "4"),
        ("SELECT e.id FROM days e WHERE (SELECT count(*) FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic) AND d.id >= e.id) > 2", "1 2 3"),
        ("SELECT p.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic) ORDER BY p.id DESC LIMIT 3", "3 6 7"),
        ("CREATE VIEW shown AS SELECT p.id AS post, d.id AS day FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", ""),
        ("SELECT * FROM shown", "2|3 3|3 6|3 7|3"),
        ("SELECT post FROM shown WHERE day = 3 AND post > 2", "3 6 7"),
        ("CREATE TABLE log (post, day)", ""),
        ("CREATE TRIGGER look AFTER INSERT ON followed BEGIN INSERT INTO log SELECT p.id, d.id FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic) AND new.topic IS NOT NULL; END", ""),
        ("INSERT INTO followed VALUES (0)", ""),
        ("SELECT * FROM log", "2|3 3|3 6|3 7|3"),
        ("INSERT INTO log SELECT p.id, -1 FROM posts p, days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", ""),
        ("SELECT * FROM log WHERE day < 0", "2|-1 3|-1 6|-1 7|-1"),
        ("UPDATE posts AS p SET topic = 9 FROM days d WHERE d.id = 3 AND NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic > p.topic)", ""),
        ("SELECT id FROM posts WHERE topic = 9", "2 3 6 7"),
        ("DELETE FROM posts AS p WHERE NOT EXISTS (SELECT 1 FROM hidden h WHERE h.author = p.author) AND EXISTS (SELECT 1 FROM followed f WHERE f.topic < p.topic)", ""),
        ("SELECT id FROM posts", "1 5"),
    ];
    run(async { play(&connection().await?, &script).await })
}
