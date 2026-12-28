-- Questions with one right answer. SQLite's are in queries.txt, written by its own shell (3.54.0) with
--     sqlite3 :memory: < queries.sql > queries.txt
-- `.print` gives each question a number. Without the words "in order" the rows may come in any order.
.mode quote
CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER, r REAL, s TEXT, c TEXT, b BLOB);
CREATE TABLE u (id INTEGER PRIMARY KEY, t_id INTEGER, v INTEGER);
CREATE TABLE x (k TEXT PRIMARY KEY, v TEXT);
INSERT INTO t VALUES (55, NULL, 0.0, 'a', 'c', x'');
INSERT INTO t VALUES (106, NULL, 0.0, 'äb', 'c', NULL);
INSERT INTO t VALUES (27, NULL, NULL, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'c', x'00ff61');
INSERT INTO t VALUES (99, -2, NULL, 'b%', 'c', x'00ff61');
INSERT INTO t VALUES (74, NULL, 0.1, '5', NULL, x'');
INSERT INTO t VALUES (59, NULL, NULL, 'it''s', 'b', x'00ff61');
INSERT INTO t VALUES (40, 5, -1.5, 'B', NULL, x'');
INSERT INTO t VALUES (101, NULL, -1.5, 'äb', 'b', NULL);
INSERT INTO t VALUES (19, 1, 8.51628497646902, 'B', 'c', NULL);
INSERT INTO t VALUES (45, -1, 0.0, 'b%', NULL, x'');
INSERT INTO t VALUES (31, 2, 0.1, '', NULL, NULL);
INSERT INTO t VALUES (50, 7, -1.5, 'äb', 'b', x'');
INSERT INTO t VALUES (87, NULL, NULL, 'b%', NULL, x'00ff61');
INSERT INTO t VALUES (104, 9, 0.1, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'c', x'00ff61');
INSERT INTO t VALUES (89, 3, -1.5, 'ab c', 'b', x'00ff61');
INSERT INTO t VALUES (52, 9, NULL, '5', 'a', x'');
INSERT INTO t VALUES (21, NULL, -1.5, '', NULL, NULL);
INSERT INTO t VALUES (42, NULL, 8.242423860398414, '', 'a', NULL);
INSERT INTO t VALUES (58, 4, -1.5, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'a', x'');
INSERT INTO t VALUES (113, 4, -0.9243882934413854, 'b%', 'a', x'');
INSERT INTO t VALUES (23, -3, NULL, 'ab c', 'b', x'00ff61');
INSERT INTO t VALUES (44, NULL, 0.1, 'B', NULL, NULL);
INSERT INTO t VALUES (69, 1, NULL, NULL, 'c', x'00ff61');
INSERT INTO t VALUES (17, NULL, 0.0, '5', 'b', x'');
INSERT INTO t VALUES (64, 2, 2.3468021142268825, 'B', 'a', NULL);
INSERT INTO t VALUES (28, NULL, -1.5, 'ab c', 'b', x'00ff61');
INSERT INTO t VALUES (83, NULL, -1.5, 'b%', 'b', x'00ff61');
INSERT INTO t VALUES (5, 6, NULL, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', NULL, NULL);
INSERT INTO t VALUES (37, NULL, -1.5, '日本b', NULL, x'00ff61');
INSERT INTO t VALUES (121, 1, 0.1, '日本b', NULL, NULL);
INSERT INTO t VALUES (94, NULL, NULL, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'a', x'');
INSERT INTO t VALUES (30, 5, 0.0, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'a', x'00ff61');
INSERT INTO t VALUES (95, NULL, NULL, '日本b', NULL, x'');
INSERT INTO t VALUES (12, 6, 0.1, 'a', 'a', NULL);
INSERT INTO t VALUES (4, 4, NULL, 'B', 'b', x'00ff61');
INSERT INTO t VALUES (78, NULL, -1.5, 'it''s', 'b', x'');
INSERT INTO t VALUES (15, 0, NULL, 'ab c', NULL, x'00ff61');
INSERT INTO t VALUES (16, -3, 0.1, 'b%', 'a', x'00ff61');
INSERT INTO t VALUES (32, NULL, -1.5, 'a', 'b', NULL);
INSERT INTO t VALUES (39, 6, -5.214041372470513, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'c', x'00ff61');
INSERT INTO u VALUES (1, 110, 5);
INSERT INTO u VALUES (2, 32, NULL);
INSERT INTO u VALUES (3, 57, NULL);
INSERT INTO u VALUES (4, 7, NULL);
INSERT INTO u VALUES (5, 56, NULL);
INSERT INTO u VALUES (6, 24, 2);
INSERT INTO u VALUES (7, 13, 4);
INSERT INTO u VALUES (8, 111, 9);
INSERT INTO u VALUES (9, 49, NULL);
INSERT INTO u VALUES (10, 114, NULL);
INSERT INTO u VALUES (11, 87, NULL);
INSERT INTO u VALUES (12, 82, NULL);
INSERT INTO u VALUES (13, 70, NULL);
INSERT INTO u VALUES (14, 48, NULL);
INSERT INTO u VALUES (15, 40, NULL);
INSERT INTO u VALUES (16, 70, NULL);
INSERT INTO u VALUES (17, 56, NULL);
INSERT INTO u VALUES (18, 43, 4);
INSERT INTO u VALUES (19, 62, NULL);
INSERT INTO u VALUES (20, 101, 2);
INSERT INTO u VALUES (21, 35, NULL);
INSERT INTO u VALUES (22, 60, NULL);
INSERT INTO u VALUES (23, 105, 5);
INSERT INTO u VALUES (24, 91, 3);
INSERT INTO u VALUES (25, 88, 7);
INSERT INTO u VALUES (26, 65, 5);
INSERT INTO u VALUES (27, 118, NULL);
INSERT INTO u VALUES (28, 117, 3);
INSERT INTO u VALUES (29, 61, 1);
INSERT INTO u VALUES (30, 1, NULL);
INSERT INTO x VALUES ('key0', 'v');
INSERT INTO x VALUES ('key1', NULL);
INSERT INTO x VALUES ('key2', NULL);
INSERT INTO x VALUES ('key3', 'v');
INSERT INTO x VALUES ('key4', NULL);
INSERT INTO x VALUES ('key5', 'v');
.print # 1
SELECT count(*), count(n), sum(n), total(n), avg(n), min(n), max(n) FROM t;
.print # 2
SELECT sum(r), avg(r), min(r), max(r) FROM t;
.print # 3
SELECT sum(n) FROM t WHERE n > 100000000;
.print # 4
SELECT max(s), min(s) FROM t;
.print # 5
SELECT c, count(*), sum(n) FROM t GROUP BY c;
.print # 6
SELECT c, n, count(*) FROM t GROUP BY c, n HAVING count(*) > 1;
.print # 7
SELECT c, count(DISTINCT n) FROM t GROUP BY c;
.print # 8
SELECT c, group_concat(id) FROM (SELECT c, id FROM t ORDER BY id) GROUP BY c;
.print # 9
SELECT DISTINCT n FROM t;
.print # 10
SELECT DISTINCT c, n FROM t WHERE n IS NOT NULL;
.print # 11 in order
SELECT id, n FROM t ORDER BY n, id;
.print # 12 in order
SELECT id, n FROM t ORDER BY n DESC, id;
.print # 13 in order
SELECT id, n FROM t ORDER BY n DESC, id DESC LIMIT 5;
.print # 14 in order
SELECT id, n FROM t ORDER BY n, id LIMIT 4 OFFSET 3;
.print # 15 in order
SELECT id, r FROM t ORDER BY r, id;
.print # 16 in order
SELECT id, s FROM t ORDER BY s, id;
.print # 17 in order
SELECT id, s FROM t ORDER BY s COLLATE NOCASE, id;
.print # 18 in order
SELECT id, c, n FROM t ORDER BY c DESC, n ASC, id;
.print # 19 in order
SELECT id FROM t ORDER BY id LIMIT 0;
.print # 20 in order
SELECT id FROM t ORDER BY id LIMIT -1 OFFSET 2;
.print # 21 in order
SELECT id FROM t ORDER BY id LIMIT 5 OFFSET 1000;
.print # 22 in order
SELECT id, n FROM t WHERE n > 0 ORDER BY n, id;
.print # 23 in order
SELECT id, n FROM t WHERE n < 4 ORDER BY n DESC, id;
.print # 24 in order
SELECT id, n FROM t WHERE n >= 1 AND n <= 4 ORDER BY n, id;
.print # 25
SELECT id FROM t WHERE n = 4;
.print # 26
SELECT id FROM t WHERE n != 5;
.print # 27
SELECT id FROM t WHERE n IS NULL;
.print # 28
SELECT id FROM t WHERE n IS NOT NULL AND r IS NULL;
.print # 29
SELECT id FROM t WHERE n IN (0, 5, 3);
.print # 30
SELECT id FROM t WHERE n NOT IN (2, 5);
.print # 31
SELECT id FROM t WHERE n IN (SELECT v FROM u);
.print # 32
SELECT id FROM t WHERE n NOT IN (SELECT v FROM u WHERE v IS NOT NULL);
.print # 33
SELECT id FROM t WHERE n BETWEEN 1 AND 4;
.print # 34
SELECT id FROM t WHERE NOT (n BETWEEN 6 AND 7);
.print # 35
SELECT id FROM t WHERE n = 4 OR c = 'b';
.print # 36
SELECT id FROM t WHERE (n > 2 OR r > 0) AND c != 'a';
.print # 37
SELECT id FROM t WHERE c = 'a' AND n > 3;
.print # 38
SELECT id FROM t WHERE c = 'a' AND n = 1;
.print # 39
SELECT id FROM t WHERE s LIKE 'a%';
.print # 40
SELECT id FROM t WHERE s LIKE '%b%';
.print # 41
SELECT id FROM t WHERE s LIKE 'A_%';
.print # 42
SELECT id FROM t WHERE s LIKE '%!%%' ESCAPE '!';
.print # 43
SELECT id FROM t WHERE s NOT LIKE '%a%';
.print # 44
SELECT id FROM t WHERE s GLOB '*b*';
.print # 45
SELECT id FROM t WHERE s = '';
.print # 46
SELECT id FROM t WHERE s > 'b';
.print # 47
SELECT id, length(s), upper(s), lower(s), substr(s, 2, 3), trim(s), replace(s, 'a', 'XY'), instr(s, 'b') FROM t;
.print # 48
SELECT id, s || '-' || n, coalesce(n, -1), ifnull(r, 0.0), nullif(n, 3), abs(n), typeof(n), typeof(r), typeof(s) FROM t;
.print # 49
SELECT id, CASE WHEN n > 3 THEN 'big' WHEN n IS NULL THEN 'none' ELSE 'small' END FROM t;
.print # 50
SELECT id, CASE c WHEN 'a' THEN 1 WHEN 'b' THEN 2 END FROM t;
.print # 51
SELECT id, n / 2, n % 3, n * 2 - 1, -n, n / 0, r / 0, n + r FROM t;
.print # 52
SELECT id, cast(n AS TEXT), cast(r AS INTEGER), cast(s AS INTEGER), cast('12abc' AS INTEGER), cast(n AS REAL) FROM t;
.print # 53
SELECT id, round(r, 1), round(r), max(n, 3), min(n, 3, 5) FROM t;
.print # 54
SELECT t.id, u.id, u.v FROM t JOIN u ON u.t_id = t.id;
.print # 55
SELECT t.id, u.id FROM t LEFT JOIN u ON u.t_id = t.id;
.print # 56
SELECT t.id, u.id FROM t LEFT JOIN u ON u.t_id = t.id AND u.v > 2;
.print # 57
SELECT t.id FROM t LEFT JOIN u ON u.t_id = t.id WHERE u.id IS NULL;
.print # 58
SELECT t.id, u.id FROM t LEFT JOIN u ON u.t_id = t.id WHERE u.v = 3;
.print # 59
SELECT t.c, count(u.id), sum(u.v) FROM t LEFT JOIN u ON u.t_id = t.id GROUP BY t.c;
.print # 60
SELECT t.id, count(u.id) FROM t LEFT JOIN u ON u.t_id = t.id GROUP BY t.id HAVING count(u.id) = 0;
.print # 61
SELECT a.id, b.id FROM t a JOIN t b ON a.n = b.n AND a.id < b.id;
.print # 62
SELECT t.id, u.id FROM t, u WHERE t.n = u.v AND t.c = 'a';
.print # 63 in order
SELECT t.id, u.v FROM t JOIN u ON u.t_id = t.id ORDER BY u.v DESC, t.id, u.id LIMIT 6;
.print # 64
SELECT id FROM t WHERE EXISTS (SELECT 1 FROM u WHERE u.t_id = t.id AND u.v > 6);
.print # 65
SELECT id FROM t WHERE NOT EXISTS (SELECT 1 FROM u WHERE u.t_id = t.id);
.print # 66
SELECT id, (SELECT count(*) FROM u WHERE u.t_id = t.id) FROM t;
.print # 67
SELECT id, (SELECT max(v) FROM u WHERE u.t_id = t.id) FROM t;
.print # 68
SELECT id FROM t WHERE n = (SELECT max(n) FROM t);
.print # 69
SELECT x.c, x.k FROM (SELECT c, count(*) AS k FROM t GROUP BY c) AS x WHERE x.k > 2;
.print # 70
WITH q AS (SELECT c, sum(n) AS m FROM t GROUP BY c) SELECT t.id, q.m FROM t JOIN q ON q.c = t.c;
.print # 71
WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < 7) SELECT i FROM k;
.print # 72
SELECT n FROM t UNION SELECT v FROM u;
.print # 73
SELECT n FROM t UNION ALL SELECT v FROM u;
.print # 74
SELECT n FROM t INTERSECT SELECT v FROM u;
.print # 75
SELECT n FROM t EXCEPT SELECT v FROM u;
.print # 76 in order
SELECT id, row_number() OVER (ORDER BY n, id) FROM t ORDER BY id;
.print # 77 in order
SELECT id, sum(n) OVER (PARTITION BY c ORDER BY id) FROM t ORDER BY id;
.print # 78
SELECT date('2026-12-25', '-1 month'), datetime('2026-12-25 08:30:00', '+36 hours'), strftime('%Y-%m-%d %H:%M:%S', 0, 'unixepoch'), julianday('2026-12-25'), strftime('%s', '2026-12-25');
.print # 79
SELECT json_extract('{"a":{"b":[1,2,3]}}', '$.a.b[1]'), json_extract('{"a":"x"}', '$.a'), json_type('[1]'), json_array_length('[1,2,3]');
.print # 80
SELECT id FROM t WHERE json_extract('{"k":' || coalesce(n, 0) || '}', '$.k') > 4;
.print # 81
SELECT count(*) FROM t WHERE id > 5;
.print # 82
SELECT id FROM t WHERE id >= 5 AND id < 18;
.print # 83 in order
SELECT id FROM t WHERE id > 1 ORDER BY id DESC;
.print # 84 in order
SELECT id FROM t WHERE id < 1 ORDER BY id DESC LIMIT 3;
.print # 85
SELECT k, v FROM x WHERE k = 'key3';
.print # 86
SELECT k FROM x WHERE k > 'key2';
.print # 87 in order
SELECT k FROM x ORDER BY k DESC;
.print # 88
SELECT count(*) FROM x WHERE v IS NULL;
.print # 89
SELECT 1 = 1.0, '1' = 1, 1 < 'a', NULL = NULL, NULL IS NULL, 'a' < 'B', x'61' = 'a';
.print # 90
SELECT n FROM t WHERE s = 5;
.print # 91
SELECT id FROM t WHERE n = '3';
.print # 92
SELECT id FROM t WHERE n > '3';
.print # 93
SELECT id, b, length(b), hex(b) FROM t;
.print # 94
SELECT count(*) FILTER (WHERE n > 2), sum(n) FILTER (WHERE c = 'a') FROM t;
.print # 95
SELECT c, min(id), max(id), count(*) FROM t WHERE n > 0 GROUP BY c HAVING max(id) > 10;
.print # 96
SELECT c, sum(n) + count(*) * 2, group_concat(DISTINCT c) FROM t GROUP BY c;
.print # 97
SELECT n % 3, count(*) FROM t WHERE n IS NOT NULL GROUP BY n % 3;
.print # 98
SELECT count(*) FROM t WHERE n > 100 GROUP BY c;
.print # 99
SELECT max(n), s IS NOT NULL FROM t;
.print # 100 in order
SELECT c, n FROM t WHERE c IS NOT NULL GROUP BY c, n ORDER BY c DESC, n;
.print # 101 in order
SELECT id FROM t ORDER BY c IS NULL, c, id;
.print # 102 in order
SELECT id, n FROM t ORDER BY n NULLS LAST, id;
.print # 103 in order
SELECT id, n FROM t ORDER BY n DESC NULLS FIRST, id LIMIT 9;
.print # 104 in order
SELECT id FROM t WHERE c = 'a' ORDER BY n DESC, id DESC;
.print # 105 in order
SELECT id FROM t WHERE c IN ('a', 'c') AND n >= 2 ORDER BY n, id;
.print # 106 in order
SELECT DISTINCT c FROM t ORDER BY c;
.print # 107 in order
SELECT n FROM t UNION SELECT v FROM u ORDER BY 1 DESC;
.print # 108 in order
SELECT id FROM t WHERE id > 20 AND id <= 60 AND id <> 33 ORDER BY id DESC LIMIT 4 OFFSET 1;
.print # 109
SELECT id FROM t WHERE id BETWEEN 50 AND 20;
.print # 110
SELECT id FROM t WHERE id > 20.5 AND id < '60';
.print # 111
SELECT id FROM t WHERE n > 1.5 AND n < 4.5;
.print # 112
SELECT id FROM t WHERE r > 0 AND r < 5;
.print # 113
SELECT id FROM t WHERE r = 0;
.print # 114
SELECT id FROM t WHERE c > 'a' AND c <= 'c' AND n IS NULL;
.print # 115
SELECT id FROM t WHERE (c, n) = ('a', 1);
.print # 116
SELECT id FROM t WHERE (c, n) IN (SELECT c, n FROM t WHERE id < 30);
.print # 117
SELECT id FROM t WHERE c IS NOT 'a';
.print # 118
SELECT id FROM t WHERE s >= 'a' AND s < 'c';
.print # 119
SELECT id FROM t WHERE s = 'B' COLLATE NOCASE;
.print # 120
SELECT id FROM t WHERE b = x'00ff61';
.print # 121
SELECT id FROM t WHERE b = x'';
.print # 122
SELECT t.id, u.v, x.k FROM t JOIN u ON u.t_id = t.id JOIN x ON x.k = 'key' || u.v;
.print # 123
SELECT t.id, u.id, a.id FROM t LEFT JOIN u ON u.t_id = t.id LEFT JOIN t a ON a.id = u.v;
.print # 124
SELECT u.id, t.id FROM t RIGHT JOIN u ON u.t_id = t.id;
.print # 125
SELECT count(*) FROM t CROSS JOIN x;
.print # 126
SELECT id FROM t WHERE id IN (SELECT t_id FROM u WHERE v IS NOT NULL ORDER BY v LIMIT 5) OR id = 1;
.print # 127
SELECT (SELECT count(*) FROM u WHERE v = t.n), count(*) FROM t GROUP BY 1;
.print # 128 in order
SELECT id, rank() OVER (ORDER BY c), dense_rank() OVER (ORDER BY c) FROM t WHERE c IS NOT NULL ORDER BY id;
.print # 129 in order
SELECT id, lag(id) OVER (ORDER BY id), lead(id, 2, -1) OVER (ORDER BY id) FROM t ORDER BY id;
.print # 130
SELECT 9223372036854775807, -9223372036854775808, 9223372036854775807 + 1, 1e308 * 10, 0.1 + 0.2, 1 / 3.0;
.print # 131
SELECT 7 / 2, -7 / 2, 7 % -3, -7 % 3, 7.5 % 2, 5 & 3, 5 | 3, ~5, 1 << 3, -8 >> 1;
.print # 132
SELECT 'a' || 1 || 2.5 || NULL, 'a' || x'62', typeof(1 || 2), typeof('1' + 2), '3x' + 4, 'x' + 1;
.print # 133
SELECT typeof(NULL), typeof(1), typeof(1.0), typeof('1'), typeof(x'31');
.print # 134
SELECT NULL AND 0, NULL AND 1, NULL OR 1, NOT NULL, NULL IS NOT 1, 1 IS TRUE, 2 IS TRUE;
.print # 135
SELECT length('日本'), length(x'000102'), substr('日本語', 2, 1), substr('abc', -2), substr('abc', 0, 2), hex('日'), unicode('日'), char(26085);
.print # 136
SELECT printf('%05d|%.3f|%s|%x|%q', 42, 3.14159, 'é', 255, 'it''s'), quote('it''s'), quote(NULL), quote(x'01'), quote(1);
.print # 137
SELECT ltrim('  a '), rtrim('xxaxx', 'x'), trim('xyaxy', 'xy'), replace('aaa', 'a', ''), instr('日本', '本'), upper('äb'), lower('ÄB');
.print # 138
SELECT iif(1 > 2, 'a', 'b'), nullif(1, 1), coalesce(NULL, NULL, 3), ifnull(NULL, 'x'), max(1, 'a', NULL), max(1, 'a', 2.5), min(1, 'a', 2.5);
.print # 139
SELECT round(2.5), round(-2.5), round(1.005, 2), round(1234.567, -2), abs(-3.5), sign(-2), cast(-1.9 AS INTEGER), cast('1e3' AS INTEGER), cast('0x10' AS INTEGER);
.print # 140
SELECT date('2024-02-29', '+1 year'), date('2024-01-31', '+1 month'), date('now', 'start of year') = strftime('%Y-01-01', 'now'), time('12:00', '-1 minute'), date('nonsense');
.print # 141
SELECT json('{"a" : [1, 2.5, null, "é"]}'), json_array(1, 'a', NULL), json_object('k', 1), '{"a":{"b":2}}' -> '$.a', '{"a":{"b":2}}' ->> '$.a.b', json_valid('{x');
.print # 142
SELECT json_set('{"a":1}', '$.b', 2), json_remove('[1,2,3]', '$[1]'), json_group_array(n) FROM (SELECT n FROM t WHERE n > 5 ORDER BY id);
.print # 143
SELECT key, value, type FROM json_each('{"a":1,"b":[2],"c":null}');
.print # 144
SELECT value FROM json_each('[5,6,7]') WHERE value > 5;
.print # 145
SELECT 'abc' LIKE 'ABC', 'abc' GLOB 'ABC', 'a%c' LIKE 'a!%c' ESCAPE '!', 'ä' LIKE 'Ä', NULL LIKE 'a', 'a' BETWEEN 'A' AND 'b';
