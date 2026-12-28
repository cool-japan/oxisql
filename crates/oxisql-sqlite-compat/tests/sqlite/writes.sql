-- Changes, and what is there after them. SQLite's answers are in writes.txt, written by its own shell (3.54.0) with
--     sqlite3 :memory: < writes.sql > writes.txt
-- `.print` gives each part a number. "in order": its rows come in this order. "fails": its last statement is an error.
.mode quote
CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, b INTEGER, c REAL DEFAULT 1.5, UNIQUE (b, a));
CREATE INDEX t_a ON t (a DESC, b);
CREATE INDEX t_part ON t (b) WHERE b > 5;
CREATE INDEX t_expr ON t (lower(a), b * 2);
CREATE INDEX t_nocase ON t (a COLLATE NOCASE);
INSERT INTO t (id, a, b) VALUES (1, 'one', 1), (2, 'two', 2), (3, 'Three', 3), (4, 'four', NULL), (5, NULL, 5);
.print # 1 in order
SELECT * FROM t ORDER BY id;
.print # 2 in order
SELECT changes(), total_changes(), last_insert_rowid();
.print # 3 in order
INSERT INTO t (a, b) VALUES ('six', 6), ('seven', 7) RETURNING id, a, b, c, rowid;
.print # 4 fails
INSERT INTO t (id, a, b) VALUES (8, 'eight', 8), (9, 'nine', 9), (3, 'again', 10);
.print # 5 fails
INSERT INTO t (id, a, b) VALUES (8, 'eight', 8), (9, 'six', 6);
.print # 6 in order
SELECT id, a FROM t WHERE id > 7;
SELECT count(*), last_insert_rowid() FROM t;
.print # 7 in order
INSERT OR IGNORE INTO t (id, a, b) VALUES (8, 'eight', 8), (9, 'six', 6), (10, 'ten', 10);
SELECT changes();
SELECT id FROM t ORDER BY id;
.print # 8 in order
INSERT OR REPLACE INTO t (id, a, b) VALUES (11, 'six', 6), (1, 'eight', 8) RETURNING id, a;
SELECT id, a, b, c FROM t ORDER BY id;
.print # 9 fails
INSERT OR FAIL INTO t (id, a, b) VALUES (12, 'twelve', 12), (2, 'again', 13), (13, 'thirteen', 13);
.print # 10 in order
SELECT id FROM t WHERE id > 11;
.print # 11 in order
INSERT INTO t (id, a, b) VALUES (2, 'zwei', 20), (14, 'vierzehn', 14) ON CONFLICT (id) DO UPDATE SET a = excluded.a || '/' || a, b = b + excluded.b RETURNING id, a, b;
SELECT id, a FROM t WHERE b = 22;
.print # 12 in order
INSERT INTO t (a, b) VALUES ('seven', 7), ('x', 70) ON CONFLICT (b, a) DO UPDATE SET c = c + 1 WHERE excluded.b < 5;
SELECT id, a, b, c FROM t WHERE b >= 7 ORDER BY b;
.print # 12 a in order
INSERT INTO t (id, a, b) VALUES (7, 'eight', 8) ON CONFLICT (id) DO UPDATE SET c = 9 RETURNING id, a, b, c;
INSERT INTO t (id, a, b) VALUES (7, 'eight', 8) ON CONFLICT (b, a) DO UPDATE SET c = 1.5 RETURNING id, a, b, c;
UPDATE t SET c = 1.5 WHERE id = 7;
.print # 13 in order
INSERT INTO t (id, a, b) VALUES (2, 'nothing', 0) ON CONFLICT DO NOTHING;
SELECT changes(), (SELECT a FROM t WHERE id = 2);
.print # 14 in order
UPDATE t SET b = b + 100 WHERE b > 5 AND b < 13;
SELECT changes();
SELECT id, b FROM t ORDER BY b, id;
SELECT id, b FROM t WHERE b > 100 ORDER BY b DESC;
.print # 15 fails
UPDATE t SET id = id + 1;
.print # 16 in order
UPDATE t SET id = id + 1000 WHERE id >= 10;
SELECT id, a, b FROM t WHERE id > 1000 ORDER BY id;
.print # 17 fails
UPDATE t SET a = 'same', b = 0 WHERE id > 1000;
.print # 18 in order
UPDATE OR IGNORE t SET a = 'same', b = 0 WHERE id > 1000;
SELECT count(*) FROM t WHERE b = 0;
UPDATE t SET (a, b) = (SELECT 'pair', max(b) + 1 FROM t) WHERE a = 'same' RETURNING a, b;
.print # 19
DELETE FROM t WHERE b BETWEEN 100 AND 110 RETURNING b;
.print # 19 a in order
SELECT changes();
SELECT id, a, b FROM t ORDER BY id;
.print # 20 in order
DELETE FROM t WHERE a IS NULL OR lower(a) = 'three';
SELECT changes();
SELECT a FROM t ORDER BY a DESC;
SELECT a FROM t ORDER BY a COLLATE NOCASE;
SELECT id FROM t WHERE a = 'TWO/zwei' COLLATE NOCASE OR lower(a) = 'four' ORDER BY id;
.print # 21
PRAGMA integrity_check;
.print # 22 in order
BEGIN;
DELETE FROM t;
INSERT INTO t (id, a, b) VALUES (1, 'only this', 1);
SELECT count(*), min(a) FROM t;
ROLLBACK;
SELECT count(*) FROM t;
SELECT count(*) FROM t WHERE a = 'only this';
.print # 23 in order
BEGIN;
SAVEPOINT one;
INSERT INTO t (id, a, b) VALUES (100, 'one', 100);
SAVEPOINT two;
INSERT INTO t (id, a, b) VALUES (101, 'two', 101);
ROLLBACK TO two;
INSERT INTO t (id, a, b) VALUES (102, 'three', 102);
RELEASE two;
RELEASE one;
SAVEPOINT three;
DELETE FROM t WHERE id > 100;
ROLLBACK TO three;
COMMIT;
SELECT id, a FROM t WHERE id >= 100 AND id < 200 ORDER BY id;
.print # 24 fails
BEGIN;
INSERT INTO t (id, a, b) VALUES (200, 'kept', 200);
INSERT INTO t (id, a, b) VALUES (201, 'gone', 201), (200, 'twice', 202);
.print # 25 in order
COMMIT;
SELECT id, a FROM t WHERE id >= 200 AND id < 1000;
.print # 26 fails
BEGIN;
INSERT INTO t (id, a, b) VALUES (300, 'gone', 300);
INSERT OR ROLLBACK INTO t (id, a, b) VALUES (200, 'twice', 302);
.print # 27 fails
COMMIT;
.print # 28
SELECT count(*) FROM t WHERE id = 300;
.print # 28 a in order
UPDATE t SET b = b WHERE id IN (100, 102);
CREATE INDEX "for a moment" ON t (c, "b");
SELECT changes();
DROP INDEX "for a moment";
CREATE TABLE log (n INTEGER PRIMARY KEY AUTOINCREMENT, what TEXT);
SELECT changes();
INSERT INTO log (what) VALUES ('first');
DELETE FROM log;
SELECT changes(), last_insert_rowid();
CREATE TRIGGER t_ai AFTER INSERT ON t BEGIN INSERT INTO log (what) VALUES ('+' || new.id); END;
CREATE TRIGGER t_bu BEFORE UPDATE OF a ON t WHEN new.a <> old.a BEGIN INSERT INTO log (what) VALUES (old.a || '>' || new.a); SELECT CASE WHEN new.a = 'bad' THEN raise(ABORT, 'not this one') END; END;
CREATE TRIGGER t_ad AFTER DELETE ON t BEGIN DELETE FROM log WHERE what = '+' || old.id; INSERT INTO log (what) VALUES ('-' || old.id); END;
.print # 29 in order
INSERT INTO t (id, a, b) VALUES (400, 'x', 400), (401, 'y', 401);
UPDATE t SET a = 'z', b = 0 WHERE id = 401;
UPDATE t SET b = 1 WHERE id = 401;
DELETE FROM t WHERE id IN (400, 1);
SELECT * FROM log ORDER BY n;
SELECT * FROM sqlite_sequence;
.print # 30 fails
UPDATE t SET a = 'bad' WHERE id = 401;
.print # 31 in order
SELECT count(*), max(n) FROM log;
SELECT a FROM t WHERE id = 401;
DROP TRIGGER t_ai;
DROP TRIGGER t_bu;
DROP TRIGGER t_ad;
DELETE FROM log;
INSERT INTO log (what) VALUES ('after it');
SELECT * FROM log;
PRAGMA foreign_keys = ON;
CREATE TABLE parent (id INTEGER PRIMARY KEY, code TEXT UNIQUE);
CREATE TABLE child (id INTEGER PRIMARY KEY, p INTEGER REFERENCES parent (id) ON DELETE CASCADE ON UPDATE CASCADE, code TEXT REFERENCES parent (code) ON DELETE SET NULL);
CREATE TABLE strict (p INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED);
INSERT INTO parent VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd');
INSERT INTO child VALUES (1, 1, 'b'), (2, 1, 'c'), (3, 2, 'c'), (4, NULL, NULL);
.print # 32 fails
INSERT INTO child VALUES (5, 9, NULL);
.print # 33 in order
UPDATE parent SET id = 10 WHERE id = 1;
DELETE FROM parent WHERE id = 3;
SELECT * FROM child ORDER BY id;
DELETE FROM parent WHERE id = 10;
SELECT * FROM child ORDER BY id;
.print # 34 fails
INSERT INTO strict VALUES (77);
.print # 35 in order
BEGIN;
INSERT INTO strict VALUES (77);
INSERT INTO parent VALUES (77, 'late');
COMMIT;
SELECT * FROM strict;
.print # 36 fails
DELETE FROM parent WHERE id = 77;
.print # 36 a
PRAGMA foreign_keys = OFF;
CREATE TABLE checked (a INTEGER NOT NULL CHECK (a > 0), b TEXT DEFAULT 'x' NOT NULL, CHECK (length(b) < 4));
.print # 37 fails
INSERT INTO checked VALUES (0, 'a');
.print # 38 fails
INSERT INTO checked VALUES (1, 'long');
.print # 39 fails
INSERT INTO checked VALUES (NULL, 'a');
.print # 40 in order
INSERT INTO checked (a) VALUES ('7');
INSERT INTO checked VALUES (2.0, 5);
SELECT a, typeof(a), b, typeof(b) FROM checked ORDER BY a DESC;
.print # 41 in order
ALTER TABLE checked ADD COLUMN c REAL DEFAULT 2;
ALTER TABLE checked RENAME COLUMN b TO beta;
ALTER TABLE checked RENAME TO renamed;
INSERT INTO renamed (a, c) VALUES (3, 3);
SELECT * FROM renamed ORDER BY a;
SELECT name FROM pragma_table_info('renamed') ORDER BY cid;
.print # 42 in order
CREATE TABLE wide (a, b, c);
INSERT INTO wide SELECT id, a, b FROM t;
CREATE INDEX wide_c ON wide (c);
ALTER TABLE wide DROP COLUMN b;
SELECT count(*), count(c) FROM wide;
SELECT * FROM wide WHERE c > 90 ORDER BY c;
.print # 43 in order
CREATE TABLE copy AS SELECT a, b * 2 AS twice FROM t WHERE b IS NOT NULL;
SELECT * FROM copy ORDER BY twice, a;
INSERT INTO copy SELECT * FROM copy;
SELECT count(*), sum(twice) FROM copy;
.print # 44 in order
CREATE VIEW v AS SELECT upper(a) AS name, b FROM t WHERE b > 50;
SELECT * FROM v ORDER BY b;
SELECT count(*) FROM v JOIN t ON t.b = v.b;
DROP VIEW v;
.print # 45 in order
CREATE TEMP TABLE scratch (n);
INSERT INTO scratch SELECT id FROM t;
DELETE FROM t WHERE id IN (SELECT n FROM scratch WHERE n < 100);
SELECT id FROM t ORDER BY id;
DROP TABLE scratch;
.print # 46 in order
ATTACH ':memory:' AS other;
CREATE TABLE other.t (id INTEGER PRIMARY KEY, a);
INSERT INTO other.t SELECT id, a FROM main.t;
SELECT count(*) FROM other.t AS o JOIN main.t AS m ON m.id = o.id AND m.a = o.a;
DROP TABLE other.t;
DETACH other;
.print # 47 in order
DROP INDEX t_a;
CREATE UNIQUE INDEX t_b ON t (b);
REINDEX;
SELECT name FROM sqlite_schema WHERE tbl_name = 't' ORDER BY name;
PRAGMA integrity_check;
.print # 48 fails
CREATE UNIQUE INDEX twice ON copy (twice);
.print # 49 in order
SELECT count(*) FROM sqlite_schema WHERE name = 'twice';
DROP TABLE t;
SELECT name FROM sqlite_schema WHERE tbl_name = 't';
.print # 50 in order
CREATE TABLE "it's a name" ( [a b] INTEGER PRIMARY KEY AUTOINCREMENT , "c""d" TEXT /* a comment */ , `e` DEFAULT ( 1 + 2 ) ) ;
CREATE UNIQUE INDEX "i d x" ON "it's a name" ( "c""d" COLLATE NOCASE DESC ) WHERE `e`   > 0;
CREATE VIEW  w (x, y)  AS SELECT [a b], "c""d"  FROM "it's a name";
create table  if not exists without_rowid_or_strict (a int primary key, b any) strict;
CREATE TRIGGER tr AFTER INSERT ON "it's a name" BEGIN SELECT 1 ; END;
INSERT INTO "it's a name" ("c""d") VALUES ('x'), ('y');
SELECT x, y FROM w ORDER BY x;
SELECT type, name, tbl_name FROM sqlite_schema ORDER BY name;
.print # 51 in order
SELECT * FROM sqlite_sequence ORDER BY name;
DROP TRIGGER tr;
DROP VIEW w;
DROP TABLE "it's a name";
SELECT * FROM sqlite_sequence;
SELECT name FROM sqlite_schema ORDER BY name;
.print # 52 in order
PRAGMA user_version = 7;
PRAGMA user_version;
PRAGMA integrity_check;
