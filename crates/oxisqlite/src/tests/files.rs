//! Files: who can use one at the same time, what stays in it, and what happens when the system refuses something.

use crate::tests::support::{ints, on_disk, one, run, Directory, Other};
use crate::{Builder, Connection, Error, Result, Value};
use std::path::Path;
use std::time::{Duration, Instant};

async fn open(path: &str) -> Result<Connection> {
    Builder::new_local(path).build().await?.connect()
}

/// A file with a table `t` of three rows, closed again.
fn three_rows() -> (Directory, String) {
    let (dir, path) = on_disk();
    let made = run(async {
        let conn = open(&path).await?;
        conn.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v)", ())
            .await?;
        conn.execute("INSERT INTO t(v) VALUES (10), (20), (30)", ())
            .await?;
        Ok::<_, Error>(())
    });
    made.expect("a database");
    (dir, path)
}

/// The same as a SQLite program writes it that has never heard of WAL mode.
fn in_rollback_mode() -> (Directory, String) {
    let (dir, path) = three_rows();
    let mut bytes = std::fs::read(&path).expect("a file");
    bytes[18..20].copy_from_slice(&[1, 1]);
    for at in [24, 92] {
        bytes[at..at + 4].copy_from_slice(&7u32.to_be_bytes());
    }
    std::fs::write(&path, bytes).expect("a file");
    (dir, path)
}

fn head(path: &str) -> Vec<u8> {
    std::fs::read(path).expect("a file")[..100].to_vec()
}

fn exists(path: &str, end: &str) -> bool {
    Path::new(&format!("{path}{end}")).exists()
}

fn locked(answer: &str) -> bool {
    answer.contains("database is locked") && answer.contains("another program")
}

/// That the check behind every test with a file notices something.
#[test]
#[should_panic(expected = "holds \"NOT (NOT (\"")]
fn a_file_with_a_text_that_belongs_into_the_memory_is_noticed() {
    let (_directory, path) = on_disk();
    let made = run(async {
        open(&path)
            .await?
            .execute("CREATE TABLE t (a, CHECK (NOT (NOT (a))))", ())
            .await
    });
    made.expect("a table");
}

#[test]
fn a_new_file_stays_empty_until_something_is_written() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let conn = open(&path).await?;
        assert_eq!(
            ints(&conn, "SELECT count(*) FROM sqlite_schema").await?,
            [0]
        );
        assert_eq!(std::fs::metadata(&path).expect("a file").len(), 0);
        assert!(!exists(&path, "-wal"));
        conn.execute("PRAGMA page_size = 8192", ()).await?;
        conn.execute("CREATE TABLE t(a)", ()).await?;
        assert_eq!(one(&conn, "PRAGMA page_size").await?, Value::Integer(8192));
        Ok(())
    })
}

/// The file alone is the database as soon as nobody uses it any more: it can be copied and sent.
#[test]
fn everything_is_in_the_file_after_the_last_handle() -> Result<()> {
    let (_dir, path) = on_disk();
    run(async {
        let database = Builder::new_local(&path).build().await?;
        let (one, two) = (database.connect()?, database.connect()?);
        one.execute("CREATE TABLE t(v)", ()).await?;
        two.execute(
            "INSERT INTO t SELECT value FROM generate_series(1, 5000)",
            (),
        )
        .await?;
        let mut stmt = two.prepare("SELECT v FROM t").await?;
        let mut rows = stmt.query(()).await?;
        rows.next().await?;
        drop((one, two, database));
        assert!(
            exists(&path, "-wal"),
            "a statement still has the database open"
        );
        drop((stmt, rows));
        assert!(!exists(&path, "-wal"));
        let copy = format!("{path}.copy");
        std::fs::copy(&path, &copy).expect("a copy");
        assert_eq!(
            ints(&open(&copy).await?, "SELECT count(*) FROM t").await?,
            [5000]
        );
        Ok(())
    })
}

#[test]
fn a_file_that_is_only_read_keeps_every_byte() -> Result<()> {
    for (_dir, path) in [three_rows(), in_rollback_mode()] {
        let before = std::fs::read(&path).expect("a file");
        run(async {
            let conn = open(&path).await?;
            assert_eq!(ints(&conn, "SELECT v FROM t").await?, [10, 20, 30]);
            for sql in [
                "CREATE TABLE IF NOT EXISTS t(id INTEGER PRIMARY KEY, v)",
                "PRAGMA foreign_keys = ON",
                "PRAGMA synchronous = NORMAL",
                "PRAGMA busy_timeout = 100",
                "PRAGMA user_version",
                "PRAGMA cache_size = -4000",
                "PRAGMA journal_mode",
                "BEGIN",
                "SELECT count(*) FROM t",
                "COMMIT",
            ] {
                conn.execute(sql, ()).await?;
                assert!(!exists(&path, "-wal"), "{sql}");
            }
            Ok::<_, Error>(())
        })?;
        assert!(before == std::fs::read(&path).expect("a file"));
        assert!(!exists(&path, "-wal"));
    }
    Ok(())
}

/// A SQLite connection that is open meanwhile looks at the counter in order to know whether its pages are still right.
#[test]
fn a_file_in_rollback_mode_stays_in_it_and_counts_its_changes() -> Result<()> {
    let (_dir, path) = in_rollback_mode();
    run(async {
        for counter in [8u8, 9] {
            let conn = open(&path).await?;
            assert_eq!(
                one(&conn, "PRAGMA journal_mode").await?,
                Value::Text("delete".into())
            );
            conn.execute(
                "INSERT INTO t(v) SELECT value FROM generate_series(1, 1000)",
                (),
            )
            .await?;
            drop(conn);
            let head = head(&path);
            assert_eq!(head[18..20], [1, 1]);
            assert_eq!(head[24..28], [0, 0, 0, counter]);
            assert_eq!(head[92..96], [0, 0, 0, counter]);
            let pages = u32::from_be_bytes([head[28], head[29], head[30], head[31]]);
            let length = std::fs::metadata(&path).expect("a file").len();
            assert_eq!(u64::from(pages) * 4096, length);
            assert!(!exists(&path, "-wal"));
        }
        assert_eq!(
            ints(&open(&path).await?, "SELECT count(*) FROM t").await?,
            [2003]
        );
        Ok(())
    })
}

#[test]
fn the_journal_mode_is_that_of_the_file() -> Result<()> {
    let (_dir, path) = in_rollback_mode();
    run(async {
        let conn = open(&path).await?;
        let text = |text: &str| Value::Text(text.into());
        assert_eq!(one(&conn, "PRAGMA journal_mode = WAL").await?, text("wal"));
        assert_eq!(head(&path)[18..20], [2, 2]);
        assert_eq!(one(&conn, "PRAGMA main.journal_mode").await?, text("wal"));
        conn.execute("INSERT INTO t(v) VALUES (40)", ()).await?;
        // Names that SQLite does not know change nothing.
        assert_eq!(one(&conn, "PRAGMA journal_mode = mvcc").await?, text("wal"));
        conn.execute("BEGIN", ()).await?;
        let error = one(&conn, "PRAGMA journal_mode = DELETE")
            .await
            .expect_err("a transaction");
        assert!(
            error.to_string().contains("within a transaction"),
            "{error}"
        );
        conn.execute("COMMIT", ()).await?;
        assert_eq!(
            one(&conn, "PRAGMA journal_mode = TRUNCATE").await?,
            text("delete")
        );
        assert_eq!(head(&path)[18..20], [1, 1]);
        assert_eq!(ints(&conn, "SELECT v FROM t").await?, [10, 20, 30, 40]);
        drop(conn);
        assert_eq!(
            ints(&open(&path).await?, "SELECT v FROM t").await?,
            [10, 20, 30, 40]
        );
        let memory = Builder::new_local(":memory:").build().await?.connect()?;
        assert_eq!(
            one(&memory, "PRAGMA journal_mode = WAL").await?,
            text("memory")
        );
        Ok(())
    })
}

#[test]
fn programs_read_together_and_write_alone() -> Result<()> {
    for (_dir, path) in [three_rows(), in_rollback_mode()] {
        run(async {
            let conn = open(&path).await?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [3]);
            let (mut other, opened) = Other::start(&path);
            assert_eq!(opened, "open");
            assert_eq!(other.ask("SELECT v FROM t"), "10,20,30");
            // As long as we have it open, nobody else can change it, and the refusal leaves no trace.
            let answer = other.ask("INSERT INTO t(v) VALUES (40)");
            assert!(locked(&answer), "{answer}");
            assert_eq!(other.ask("SELECT count(*) FROM t"), "3");
            drop(conn);
            assert_eq!(other.ask("INSERT INTO t(v) VALUES (40)"), "changed 1");
            // From its first change on the other program has the file for itself.
            let error = open(&path).await.err().expect("it is locked").to_string();
            assert!(locked(&error), "{error}");
            other.end();
            assert_eq!(
                ints(&open(&path).await?, "SELECT v FROM t").await?,
                [10, 20, 30, 40]
            );
            Ok::<_, Error>(())
        })?;
    }
    Ok(())
}

/// Nearly every program begins with its schema. Where that changes nothing it does not stand in the way of another one.
#[test]
fn a_setup_that_changes_nothing_needs_no_lock() -> Result<()> {
    let (_dir, path) = three_rows();
    let setup = [
        "PRAGMA journal_mode = WAL",
        "PRAGMA synchronous = NORMAL",
        "PRAGMA foreign_keys = ON",
        "PRAGMA busy_timeout = 0",
        "PRAGMA page_size = 4096",
        "PRAGMA cache_size = -2000",
        "PRAGMA temp_store = MEMORY",
        "PRAGMA mmap_size = 268435456",
        "PRAGMA wal_autocheckpoint = 1000",
        "PRAGMA encoding = 'UTF-8'",
        "PRAGMA auto_vacuum = INCREMENTAL",
        "PRAGMA not_known = 1",
        "CREATE TABLE IF NOT EXISTS t(id INTEGER PRIMARY KEY, v)",
        "CREATE INDEX IF NOT EXISTS tv ON t(v)",
        "CREATE VIEW IF NOT EXISTS tw AS SELECT v FROM t",
        "PRAGMA user_version",
    ];
    run(async {
        let conn = open(&path).await?;
        for sql in setup {
            conn.execute(sql, ()).await?;
        }
        drop(conn);
        let conn = open(&path).await?;
        let (mut other, _) = Other::start(&path);
        for sql in setup {
            conn.execute(sql, ()).await?;
            let answer = other.ask(sql);
            assert!(!answer.contains("locked"), "{sql}: {answer}");
        }
        assert_eq!(ints(&conn, "SELECT count(*) FROM tw").await?, [3]);
        assert_eq!(other.ask("SELECT count(*) FROM tw"), "3");
        other.end();
        Ok(())
    })
}

/// A program next to a service takes its turn when the service is done, if it is ready to wait.
#[test]
fn who_waits_gets_the_file_when_it_is_free() -> Result<()> {
    let (_dir, path) = three_rows();
    run(async {
        let conn = open(&path).await?;
        conn.set_busy_timeout(Duration::from_secs(20))?;
        let (mut other, _) = Other::start(&path);
        assert_eq!(other.ask("SELECT count(*) FROM t"), "3");
        let end = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            other.end();
        });
        conn.execute("INSERT INTO t(v) VALUES (40)", ()).await?;
        end.join().expect("no panic");
        drop(conn);
        // The same for the one who opens it.
        let (mut other, _) = Other::start(&path);
        assert_eq!(other.ask("INSERT INTO t(v) VALUES (50)"), "changed 1");
        let end = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            other.end();
        });
        let patient = Builder::new_local(&path).busy_timeout(Duration::from_secs(20));
        let conn = patient.build().await?.connect()?;
        end.join().expect("no panic");
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [5]);
        Ok(())
    })
}

/// Both have read and want to write: each waits for the other to close the file. The second one hears it at once.
#[test]
fn two_programs_that_both_want_to_write_do_not_wait_for_each_other() -> Result<()> {
    let (_dir, path) = three_rows();
    run(async {
        let conn = open(&path).await?;
        let (mut other, _) = Other::start(&path);
        assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [3]);
        other.ask("PRAGMA busy_timeout = 60000");
        other.tell("INSERT INTO t(v) VALUES (40)");
        std::thread::sleep(Duration::from_millis(200));
        conn.set_busy_timeout(Duration::from_secs(60))?;
        let begin = Instant::now();
        let error = conn
            .execute("INSERT INTO t(v) VALUES (50)", ())
            .await
            .expect_err("crossed");
        assert!(locked(&error.to_string()), "{error}");
        assert!(begin.elapsed() < Duration::from_secs(10));
        drop(conn);
        assert_eq!(other.answer(), "changed 1");
        other.end();
        assert_eq!(
            ints(&open(&path).await?, "SELECT v FROM t").await?,
            [10, 20, 30, 40]
        );
        Ok(())
    })
}

/// What the documents tell a service that wants to be sure of the file for as long as it runs.
#[test]
fn a_service_takes_the_file_at_its_start() -> Result<()> {
    let (_dir, path) = three_rows();
    run(async {
        let conn = open(&path).await?;
        conn.execute("BEGIN IMMEDIATE", ()).await?;
        conn.execute("COMMIT", ()).await?;
        let (_, opened) = Other::start(&path);
        assert!(locked(&opened), "{opened}");
        conn.execute("INSERT INTO t(v) VALUES (40)", ()).await?;
        Ok(())
    })
}

/// Reading the file by other means, as a backup does, must not take our lock away.
#[test]
fn a_copy_of_an_open_file_does_not_open_it_to_others() -> Result<()> {
    let (_dir, path) = three_rows();
    run(async {
        let conn = open(&path).await?;
        conn.execute("INSERT INTO t(v) VALUES (40)", ()).await?;
        std::fs::copy(&path, format!("{path}.copy")).expect("a copy");
        std::fs::read(&path).expect("its bytes");
        let (_, opened) = Other::start(&path);
        assert!(locked(&opened), "{opened}");
        Ok(())
    })
}

#[test]
fn what_was_committed_survives_the_sudden_end_of_a_program() -> Result<()> {
    for (_dir, path) in [three_rows(), in_rollback_mode()] {
        let (mut other, _) = Other::start(&path);
        assert_eq!(other.ask("INSERT INTO t(v) VALUES (40)"), "changed 1");
        other.ask("BEGIN");
        assert_eq!(other.ask("DELETE FROM t"), "changed 4");
        other.kill();
        assert!(exists(&path, "-wal"));
        run(async {
            assert_eq!(
                ints(&open(&path).await?, "SELECT v FROM t").await?,
                [10, 20, 30, 40]
            );
            // Who only reads moves it into the file all the same, as SQLite does.
            assert!(!exists(&path, "-wal"));
            Ok::<_, Error>(())
        })?;
    }
    Ok(())
}

/// Files that nobody but us touches, but not the way that we expect.
mod unusual {
    use super::*;

    #[test]
    fn a_file_that_is_no_database() -> Result<()> {
        let (_dir, path) = on_disk();
        for bytes in [
            b"no database, but text".repeat(300),
            vec![0; 4096],
            vec![b'x'; 50],
        ] {
            std::fs::write(&path, &bytes).expect("a file");
            run(async {
                let error =
                    async { ints(&open(&path).await?, "SELECT 1 FROM sqlite_schema").await };
                let error = error.await.expect_err("no database").to_string();
                assert!(error.to_lowercase().contains("not a database"), "{error}");
            });
            assert!(bytes == std::fs::read(&path).expect("a file"));
            assert!(!exists(&path, "-wal"));
        }
        Ok(())
    }

    #[test]
    fn a_path_that_leads_nowhere() {
        run(async {
            let (dir, path) = on_disk();
            for path in [
                "",
                &format!("{path}/no/such/directory"),
                dir.path().to_str().expect("a path"),
            ] {
                let error = open(path).await.err().expect("an error").to_string();
                assert!(error.contains("cannot open"), "{path:?}: {error}");
            }
        });
    }

    /// A SQLite program was interrupted in the middle of a change: the file holds a part of it.
    #[test]
    fn a_change_that_sqlite_has_to_take_back() -> Result<()> {
        let (_dir, path) = in_rollback_mode();
        let journal = format!("{path}-journal");
        run(async {
            let sure = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
            std::fs::write(&journal, sure.repeat(100)).expect("a file");
            let error = open(&path).await.err().expect("an error").to_string();
            assert!(
                error.contains("-journal") && error.contains("SQLite"),
                "{error}"
            );
            // One whose beginning is zero is over, and so is an empty one.
            for bytes in [vec![], vec![0; 512]] {
                std::fs::write(&journal, bytes).expect("a file");
                assert_eq!(
                    ints(&open(&path).await?, "SELECT count(*) FROM t").await?,
                    [3]
                );
            }
            Ok(())
        })
    }

    /// Upstream #14117: a program that did not keep the number of pages was the last to write.
    #[test]
    fn a_number_of_pages_that_is_out_of_date() -> Result<()> {
        let (_dir, path) = in_rollback_mode();
        run(async {
            let conn = open(&path).await?;
            conn.execute(
                "INSERT INTO t(v) SELECT value FROM generate_series(1, 3000)",
                (),
            )
            .await?;
            drop(conn);
            let mut bytes = std::fs::read(&path).expect("a file");
            bytes[28..32].copy_from_slice(&2u32.to_be_bytes());
            bytes[92..96].copy_from_slice(&3u32.to_be_bytes());
            let conn = crate::Database::open_from_bytes(&bytes)?.connect()?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM t").await?, [3003]);
            std::fs::write(&path, &bytes).expect("a file");
            let conn = open(&path).await?;
            conn.execute("CREATE TABLE u AS SELECT * FROM t", ())
                .await?;
            drop(conn);
            let conn = open(&path).await?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM u").await?, [3003]);
            assert_eq!(
                one(&conn, "PRAGMA integrity_check").await?,
                Value::Text("ok".into())
            );
            Ok(())
        })
    }

    #[test]
    fn a_format_that_nobody_knows() {
        let (_dir, path) = three_rows();
        let mut bytes = std::fs::read(&path).expect("a file");
        bytes[18..20].copy_from_slice(&[255, 255]);
        std::fs::write(&path, &bytes).expect("a file");
        let error = run(open(&path)).err().expect("an error").to_string();
        assert!(error.contains("format version 255"), "{error}");
        let error = crate::Database::open_from_bytes(&bytes)
            .expect_err("an error")
            .to_string();
        assert!(error.contains("format version 255"), "{error}");
        assert!(bytes == std::fs::read(&path).expect("a file"));
    }

    #[test]
    fn a_name_with_all_kinds_of_signs() -> Result<()> {
        let (dir, _) = on_disk();
        run(async {
            for name in [
                "データ.db",
                "with space.db",
                "a'b\"c.db",
                "100%.db",
                "x?mode=ro",
                "-wal",
            ] {
                let path = dir.path().join(name);
                let path = path.to_str().expect("a path");
                let conn = open(path).await?;
                conn.execute("CREATE TABLE t(v)", ()).await?;
                conn.execute("INSERT INTO t VALUES ('é')", ()).await?;
                drop(conn);
                assert!(!exists(path, "-wal"), "{name}");
                assert_eq!(
                    one(&open(path).await?, "SELECT v FROM t").await?,
                    Value::Text("é".into())
                );
            }
            Ok(())
        })
    }
}

/// `ATTACH` opens a file as well, and what holds for the first one has to hold for it.
mod attached {
    use super::*;

    async fn check(conn: &Connection, path: &str) -> Result<()> {
        assert_eq!(ints(conn, "SELECT count(*) FROM a.t").await?, [3]);
        conn.execute("INSERT INTO a.t(v) VALUES (40)", ()).await?;
        conn.execute("DETACH a", ()).await?;
        assert!(!exists(path, "-wal"), "the change is not in the file");
        assert_eq!(
            ints(&open(path).await?, "SELECT v FROM t").await?,
            [10, 20, 30, 40]
        );
        open(path)
            .await?
            .execute("DELETE FROM t WHERE v = 40", ())
            .await?;
        Ok(())
    }

    #[test]
    fn by_every_way_to_name_the_file() -> Result<()> {
        for mode in [three_rows, in_rollback_mode] {
            let ((_dir, path), (_dir2, main)) = (mode(), on_disk());
            run(async {
                for main in [":memory:", &main] {
                    let conn = open(main).await?;
                    conn.execute(&format!("ATTACH '{path}' AS a"), ()).await?;
                    check(&conn, &path).await?;
                    conn.execute(&format!("ATTACH DATABASE \"{path}\" AS a"), ())
                        .await?;
                    check(&conn, &path).await?;
                    for sql in ["ATTACH ?1 AS a", "ATTACH $1 AS a", "ATTACH ($1) AS a"] {
                        conn.execute(sql, [path.as_str()]).await?;
                        check(&conn, &path).await?;
                    }
                    conn.execute("ATTACH :file AS a", [(":file", path.as_str())])
                        .await?;
                    check(&conn, &path).await?;
                    let half = path.len() / 2;
                    conn.execute("ATTACH ?1 || ?2 AS a", [&path[..half], &path[half..]])
                        .await?;
                    check(&conn, &path).await?;
                }
                Ok::<_, Error>(())
            })?;
        }
        Ok(())
    }

    /// Whether `Name` and `name` are two files here. That depends on the disk, not on the system.
    fn tells_cases_apart(dir: &Path) -> bool {
        std::fs::write(dir.join("Probe"), "").expect("a file");
        let other = !dir.join("probe").exists();
        std::fs::remove_file(dir.join("Probe")).expect("no file");
        other
    }

    async fn with_one_text(path: &Path, text: &str) -> Result<()> {
        let conn = open(path.to_str().expect("a path in UTF-8")).await?;
        conn.execute("CREATE TABLE t(v)", ()).await?;
        conn.execute("INSERT INTO t VALUES (?1)", [text]).await?;
        Ok(())
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .expect("a directory")
            .map(|entry| entry.expect("an entry").file_name())
            .map(|name| name.into_string().expect("a name in UTF-8"))
            .collect();
        names.sort();
        names
    }

    /// The engine takes a name in quotes that are not those of a text in small letters. Where there is a file with that name,
    /// it would be the wrong one, and where there is none, it would make it.
    #[test]
    fn with_a_name_that_keeps_its_case_and_its_signs() -> Result<()> {
        let (dir, main) = on_disk();
        let (upper, lower) = (dir.path().join("Dir"), dir.path().join("dir"));
        let twins = tells_cases_apart(dir.path());
        std::fs::create_dir(&upper).expect("a directory");
        if twins {
            std::fs::create_dir(&lower).expect("a directory");
        }
        let mut names = vec!["A.db", "It's.db", "日本 Ä;--B.db", "$C [x.db", "NULL"];
        if cfg!(unix) {
            names.push("Q\"`D.db");
        }
        run(async {
            for name in &names {
                with_one_text(&upper.join(name), name).await?;
                if twins {
                    with_one_text(&lower.join(name.to_ascii_lowercase()), "wrong").await?;
                }
            }
            let conn = open(&main).await?;
            for name in &names {
                let path = upper.join(name);
                let path = path.to_str().expect("a path in UTF-8");
                for (first, last) in [("'", "'"), ("\"", "\""), ("`", "`"), ("[", "]")] {
                    let inside = match last {
                        "]" => path.to_owned(),
                        quote => path.replace(quote, &quote.repeat(2)),
                    };
                    let file = format!("{first}{inside}{last}");
                    for sql in [
                        format!("ATTACH {file} AS a"),
                        format!("/* AS */ attach DATABASE ({file}) as [a] -- AS"),
                    ] {
                        conn.execute(&sql, ()).await?;
                        let text = one(&conn, "SELECT v FROM a.t").await?;
                        assert_eq!(text, Value::Text((*name).into()), "{sql}");
                        conn.execute("UPDATE a.t SET v = v", ()).await?;
                        conn.execute("DETACH a", ()).await?;
                    }
                }
            }
            // One that is not there yet gets the name that is written, too.
            let new = upper.join("New.db");
            let new = new.to_str().expect("a path in UTF-8");
            conn.execute(&format!("ATTACH \"{new}\" AS a"), ()).await?;
            conn.execute("CREATE TABLE a.t(v)", ()).await?;
            conn.execute("DETACH a", ()).await?;
            assert!(files_in(&upper).contains(&"New.db".to_owned()));
            assert_eq!(files_in(&upper).len(), names.len() + 1);
            if twins {
                assert_eq!(files_in(&lower).len(), names.len());
            }
            drop(conn);
            let there: &[&str] = match twins {
                true => &["Dir", "dir", "test.db"],
                false => &["Dir", "test.db"],
            };
            assert_eq!(files_in(dir.path()), there);
            Ok(())
        })
    }

    /// The name of a database has no case, whatever it was written as.
    #[test]
    fn under_a_name_in_capitals() -> Result<()> {
        let ((_dir, path), (_dir2, main)) = (three_rows(), on_disk());
        run(async {
            let conn = open(&main).await?;
            for (name, used) in [
                ("MyDb", "MyDb"),
                ("'MyDb'", "mydb"),
                ("\"My Db\"", "[MY DB]"),
                ("'My''Db'", "\"my'DB\""),
                ("true", "\"TRUE\""),
                ("'My' || 'Db'", "MyDb"),
            ] {
                for off in [used.to_owned(), format!("DATABASE {used}")] {
                    conn.execute(&format!("ATTACH '{path}' AS {name}"), ())
                        .await?;
                    let sql = format!("SELECT count(*) FROM {used}.t");
                    assert_eq!(ints(&conn, &sql).await?, [3], "{name}");
                    let again = format!("ATTACH ':memory:' AS {used}");
                    assert!(conn.execute(&again, ()).await.is_err(), "{name}");
                    conn.execute(&format!("DETACH {off}"), ()).await?;
                }
            }
            conn.execute("ATTACH ?1 AS ?2", [path.as_str(), "MyDb"])
                .await?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM MyDb.t").await?, [3]);
            conn.execute("DETACH $1", ["MYDB"]).await?;
            // A keyword is none, as in SQLite.
            for sql in ["ATTACH ':memory:' AS select", "ATTACH from AS a", "DETACH"] {
                assert!(conn.execute(sql, ()).await.is_err(), "{sql}");
            }
            assert_eq!(
                ints(&conn, "SELECT count(*) FROM pragma_database_list").await?,
                [1]
            );
            Ok(())
        })
    }

    /// What has to be worked out is worked out, and nothing else is made on the way.
    #[test]
    fn a_copy_goes_where_the_whole_expression_says() -> Result<()> {
        let (dir, main) = on_disk();
        let start = dir.path().join("Copy");
        let start = start.to_str().expect("a path in UTF-8");
        run(async {
            let conn = open(&main).await?;
            conn.execute(
                "CREATE TABLE t(id INTEGER PRIMARY KEY AUTOINCREMENT, v)",
                (),
            )
            .await?;
            conn.execute(&format!("VACUUM INTO '{start}' || '1'"), ())
                .await?;
            conn.execute("VACUUM INTO ?1", [format!("{start}2")])
                .await?;
            conn.execute(&format!("VACUUM INTO 'file:{start}%33?mode=rwc'"), ())
                .await?;
            // What is in double quotes and is no column is a text.
            conn.execute(&format!("VACUUM INTO \"{start}4\""), ())
                .await?;
            for sql in [
                format!("VACUUM INTO [{start}5]"),
                "VACUUM INTO Copy".to_owned(),
            ] {
                assert!(conn.execute(&sql, ()).await.is_err(), "{sql}");
            }
            for number in 1..=4 {
                let copy = open(&format!("{start}{number}")).await?;
                assert_eq!(
                    one(
                        &copy,
                        "SELECT group_concat(name) FROM (SELECT name FROM sqlite_schema ORDER BY name)"
                    )
                    .await?,
                    Value::Text("sqlite_sequence,t".into()),
                    "{number}"
                );
            }
            Ok::<_, Error>(())
        })?;
        assert_eq!(
            files_in(dir.path()),
            ["Copy1", "Copy2", "Copy3", "Copy4", "test.db"]
        );
        Ok(())
    }

    #[test]
    fn with_a_name_that_only_the_engine_reads() -> Result<()> {
        let ((_dir, path), (_dir2, main)) = (three_rows(), on_disk());
        run(async {
            let conn = open(&main).await?;
            conn.execute(&format!("ATTACH 'file:{path}' AS a"), ())
                .await?;
            check(&conn, &path).await?;
            let memory = open(":memory:").await?;
            let error = memory
                .execute(&format!("ATTACH 'file:{path}' AS a"), ())
                .await;
            assert!(error.is_err());
            Ok(())
        })
    }

    /// The same file through its own handle and through `ATTACH`: one database, whoever opens it first.
    #[test]
    fn while_it_is_open_already() -> Result<()> {
        let ((_dir, path), (_dir2, main)) = (three_rows(), on_disk());
        run(async {
            let (conn, own) = (open(&main).await?, open(&path).await?);
            conn.execute(&format!("ATTACH '{path}' AS a"), ()).await?;
            own.execute("INSERT INTO t(v) VALUES (40)", ()).await?;
            conn.execute("INSERT INTO a.t(v) VALUES (50)", ()).await?;
            drop(own);
            let own = open(&path).await?;
            assert_eq!(ints(&own, "SELECT v FROM t").await?, [10, 20, 30, 40, 50]);
            own.execute("DELETE FROM t WHERE v > 30", ()).await?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM a.t").await?, [3]);
            drop(conn);
            drop(own);
            assert!(!exists(&path, "-wal"));
            assert_eq!(
                ints(&open(&path).await?, "SELECT v FROM t").await?,
                [10, 20, 30]
            );
            Ok(())
        })
    }

    #[test]
    fn it_is_locked_like_the_first() -> Result<()> {
        let ((_dir, path), (_dir2, main)) = (three_rows(), on_disk());
        run(async {
            let conn = open(&main).await?;
            conn.execute(&format!("ATTACH '{path}' AS a"), ()).await?;
            let (mut other, opened) = Other::start(&path);
            assert_eq!(opened, "open");
            let answer = other.ask("DELETE FROM t");
            assert!(locked(&answer), "{answer}");
            let error = conn
                .execute("DELETE FROM a.t", ())
                .await
                .expect_err("it is open");
            assert!(locked(&error.to_string()), "{error}");
            // The main database is not concerned.
            conn.execute("CREATE TABLE mine(v)", ()).await?;
            conn.execute("DETACH a", ()).await?;
            assert_eq!(other.ask("DELETE FROM t"), "changed 3");
            let error = conn.execute(&format!("ATTACH '{path}' AS a"), ()).await;
            assert!(locked(&error.expect_err("it is written").to_string()));
            other.end();
            Ok(())
        })
    }

    #[test]
    fn a_change_of_both_files_is_one_change() -> Result<()> {
        let ((_dir, path), (_dir2, main)) = (three_rows(), on_disk());
        run(async {
            let conn = open(&main).await?;
            conn.execute("CREATE TABLE mine(v)", ()).await?;
            conn.execute(&format!("ATTACH '{path}' AS a"), ()).await?;
            conn.execute("BEGIN", ()).await?;
            conn.execute("INSERT INTO mine SELECT v FROM a.t", ())
                .await?;
            conn.execute("DELETE FROM a.t", ()).await?;
            for sql in ["DETACH a", "ATTACH ':memory:' AS b"] {
                let error = conn.execute(sql, ()).await.expect_err("a transaction");
                assert!(
                    error.to_string().contains("within a transaction"),
                    "{error}"
                );
            }
            conn.execute("ROLLBACK", ()).await?;
            assert_eq!(ints(&conn, "SELECT count(*) FROM a.t").await?, [3]);
            assert_eq!(ints(&conn, "SELECT count(*) FROM mine").await?, [0]);
            conn.execute("BEGIN", ()).await?;
            conn.execute("INSERT INTO mine SELECT v FROM a.t", ())
                .await?;
            conn.execute("DELETE FROM a.t", ()).await?;
            conn.execute("COMMIT", ()).await?;
            drop(conn);
            assert_eq!(
                ints(&open(&path).await?, "SELECT count(*) FROM t").await?,
                [0]
            );
            assert_eq!(
                ints(&open(&main).await?, "SELECT v FROM mine").await?,
                [10, 20, 30]
            );
            Ok(())
        })
    }

    #[test]
    fn a_new_file_and_one_in_memory() -> Result<()> {
        let (_dir, path) = on_disk();
        run(async {
            let conn = open(":memory:").await?;
            conn.execute(&format!("ATTACH '{path}' AS a"), ()).await?;
            conn.execute("ATTACH ':memory:' AS b", ()).await?;
            conn.execute("CREATE TABLE a.t(v)", ()).await?;
            conn.execute("CREATE TABLE b.t(v)", ()).await?;
            conn.execute("INSERT INTO b.t VALUES (1), (2)", ()).await?;
            conn.execute("INSERT INTO a.t SELECT v FROM b.t", ())
                .await?;
            assert_eq!(
                one(&conn, "PRAGMA a.journal_mode").await?,
                Value::Text("wal".into())
            );
            assert_eq!(
                one(&conn, "PRAGMA b.journal_mode").await?,
                Value::Text("memory".into())
            );
            drop(conn);
            assert!(!exists(&path, "-wal"));
            assert_eq!(ints(&open(&path).await?, "SELECT v FROM t").await?, [1, 2]);
            Ok(())
        })
    }
}
