//! Tests for [`Database::open_from_bytes`] at the engine-wrapper layer,
//! including multi-connection shared visibility over a single preloaded
//! in-memory image.
use crate::*;
use tempfile::NamedTempFile;

/// Produce a populated database image by writing through the engine into a
/// temp file, checkpointing, and reading the bytes back.
async fn build_bytes() -> Result<Vec<u8>> {
    let temp = NamedTempFile::new().expect("temp file");
    let path = temp.path().to_str().expect("utf-8 path").to_string();
    {
        let db = Builder::new_local(&path).build().await?;
        let conn = db.connect()?;
        conn.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);", ())
            .await?;
        conn.execute("INSERT INTO t (id, v) VALUES (1, 'one'), (2, 'two');", ())
            .await?;
        conn.execute("PRAGMA wal_checkpoint;", ()).await?;
    }
    Ok(std::fs::read(&path).expect("read db bytes"))
}

async fn count(conn: &Connection) -> Result<i64> {
    let mut rows = conn.query("SELECT count(*) FROM t;", ()).await?;
    let row = rows.next().await?.expect("count row");
    match row.get_value(0)? {
        Value::Integer(i) => Ok(i),
        other => panic!("expected integer, got {other:?}"),
    }
}

#[tokio::test]
async fn test_open_from_bytes_round_trip() -> Result<()> {
    let bytes = build_bytes().await?;
    let db = Database::open_from_bytes(&bytes)?;
    let conn = db.connect()?;
    assert_eq!(count(&conn).await?, 2);
    Ok(())
}

/// Multiple connections opened from the same preloaded [`Database`] share
/// the underlying in-memory image. A write committed on one connection is
/// visible to every other one, mirroring the shared-storage behavior of the
/// `":memory:"` path. Only a transaction that has already read keeps what it
/// has seen (SQLite-style read isolation) until its end.
#[tokio::test]
async fn test_open_from_bytes_shared_across_connections() -> Result<()> {
    let bytes = build_bytes().await?;
    let db = Database::open_from_bytes(&bytes)?;
    let writer = db.connect()?;
    let reader = db.connect()?;

    // Both connections start from the same 2-row image.
    assert_eq!(count(&reader).await?, 2);

    writer
        .execute("INSERT INTO t (id, v) VALUES (3, 'three');", ())
        .await?;

    // The writer observes its own committed write.
    assert_eq!(count(&writer).await?, 3);

    // So does the reader: its statement is over, and it has no transaction.
    assert_eq!(count(&reader).await?, 3);

    // Within a transaction it keeps what it has seen.
    reader.execute("BEGIN", ()).await?;
    assert_eq!(count(&reader).await?, 3);
    writer
        .execute("INSERT INTO t (id, v) VALUES (4, 'four');", ())
        .await?;
    assert_eq!(count(&writer).await?, 4);
    assert_eq!(
        count(&reader).await?,
        3,
        "an existing read snapshot is isolated from a later commit"
    );
    reader.execute("COMMIT", ()).await?;
    assert_eq!(count(&reader).await?, 4);

    // A freshly opened connection sees the committed write, proving the
    // image is genuinely shared (not a private per-connection copy).
    let fresh = db.connect()?;
    assert_eq!(
        count(&fresh).await?,
        4,
        "a new connection must observe the committed write"
    );
    Ok(())
}

#[tokio::test]
async fn test_open_from_bytes_invalid_is_err() {
    assert!(Database::open_from_bytes(&[]).is_err());
    assert!(Database::open_from_bytes(&[0xFFu8; 4096]).is_err());
}
