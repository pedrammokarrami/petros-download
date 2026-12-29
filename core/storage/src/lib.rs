//! Persistent state and direct-to-file random access writing.
//!
//! State lives in SQLite so an interrupted download survives a crash or an
//! application restart: task metadata plus one row per byte segment. Data is
//! written straight to the file at predetermined offsets (no concatenation
//! pass) and only renamed to its final name once every byte has arrived.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("storage mutex poisoned")]
    Poisoned,
}

fn lock<T>(m: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, StorageError> {
    m.lock().map_err(|_| StorageError::Poisoned)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub url: String,
    pub final_url: Option<String>,
    pub filename: String,
    pub directory: String,
    pub total_size: Option<u64>,
    pub downloaded: u64,
    /// `queued`, `active`, `paused`, `completed`, `failed`, `canceled`
    pub status: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub range_supported: Option<bool>,
    pub priority: i64,
    pub connections: Option<u32>,
    pub checksum: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentRecord {
    pub idx: u32,
    pub start: u64,
    pub end: u64,
    pub written: u64,
    pub done: bool,
}

impl SegmentRecord {
    pub fn length(&self) -> u64 {
        self.end.saturating_sub(self.start) + 1
    }
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<(), StorageError> {
        let conn = lock(&self.conn)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                final_url TEXT,
                filename TEXT NOT NULL,
                directory TEXT NOT NULL,
                total_size INTEGER,
                downloaded INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                etag TEXT,
                last_modified TEXT,
                range_supported INTEGER,
                priority INTEGER NOT NULL DEFAULT 0,
                connections INTEGER,
                checksum TEXT,
                error TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                completed_at INTEGER
             );
             CREATE TABLE IF NOT EXISTS segments (
                task_id TEXT NOT NULL,
                idx INTEGER NOT NULL,
                start INTEGER NOT NULL,
                end INTEGER NOT NULL,
                written INTEGER NOT NULL DEFAULT 0,
                done INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (task_id, idx),
                FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
             );",
        )?;
        Ok(())
    }

    pub fn upsert_task(&self, rec: &TaskRecord) -> Result<(), StorageError> {
        let conn = lock(&self.conn)?;
        conn.execute(
            "INSERT INTO tasks (id, url, final_url, filename, directory, total_size, downloaded,
                status, etag, last_modified, range_supported, priority, connections, checksum,
                error, created_at, updated_at, completed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
             ON CONFLICT(id) DO UPDATE SET
                url=excluded.url, final_url=excluded.final_url, filename=excluded.filename,
                directory=excluded.directory, total_size=excluded.total_size,
                downloaded=excluded.downloaded, status=excluded.status, etag=excluded.etag,
                last_modified=excluded.last_modified, range_supported=excluded.range_supported,
                priority=excluded.priority, connections=excluded.connections,
                checksum=excluded.checksum, error=excluded.error, updated_at=excluded.updated_at,
                completed_at=excluded.completed_at",
            params![
                rec.id,
                rec.url,
                rec.final_url,
                rec.filename,
                rec.directory,
                rec.total_size.map(|v| v as i64),
                rec.downloaded as i64,
                rec.status,
                rec.etag,
                rec.last_modified,
                rec.range_supported.map(|v| v as i64),
                rec.priority,
                rec.connections.map(|v| v as i64),
                rec.checksum,
                rec.error,
                rec.created_at,
                rec.updated_at,
                rec.completed_at,
            ],
        )?;
        Ok(())
    }

    pub fn load_task(&self, id: &str) -> Result<Option<TaskRecord>, StorageError> {
        let conn = lock(&self.conn)?;
        let rec = conn
            .query_row(
                "SELECT id, url, final_url, filename, directory, total_size, downloaded, status,
                        etag, last_modified, range_supported, priority, connections, checksum,
                        error, created_at, updated_at, completed_at
                 FROM tasks WHERE id = ?1",
                params![id],
                row_to_task,
            )
            .optional()?;
        Ok(rec)
    }

    pub fn list_tasks(&self) -> Result<Vec<TaskRecord>, StorageError> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT id, url, final_url, filename, directory, total_size, downloaded, status,
                    etag, last_modified, range_supported, priority, connections, checksum,
                    error, created_at, updated_at, completed_at
             FROM tasks ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], row_to_task)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_task(&self, id: &str) -> Result<(), StorageError> {
        let conn = lock(&self.conn)?;
        conn.execute("DELETE FROM segments WHERE task_id = ?1", params![id])?;
        conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn replace_segments(
        &self,
        task_id: &str,
        segments: &[SegmentRecord],
    ) -> Result<(), StorageError> {
        let mut conn = lock(&self.conn)?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM segments WHERE task_id = ?1", params![task_id])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments (task_id, idx, start, end, written, done)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for s in segments {
                stmt.execute(params![
                    task_id,
                    s.idx as i64,
                    s.start as i64,
                    s.end as i64,
                    s.written as i64,
                    s.done as i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_segments(
        &self,
        task_id: &str,
        segments: &[SegmentRecord],
    ) -> Result<(), StorageError> {
        let mut conn = lock(&self.conn)?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments (task_id, idx, start, end, written, done)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(task_id, idx) DO UPDATE SET
                    start=excluded.start, end=excluded.end, written=excluded.written,
                    done=excluded.done",
            )?;
            for s in segments {
                stmt.execute(params![
                    task_id,
                    s.idx as i64,
                    s.start as i64,
                    s.end as i64,
                    s.written as i64,
                    s.done as i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_segments(&self, task_id: &str) -> Result<Vec<SegmentRecord>, StorageError> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare(
            "SELECT idx, start, end, written, done FROM segments WHERE task_id = ?1 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![task_id], |row| {
            Ok(SegmentRecord {
                idx: row.get::<_, i64>(0)? as u32,
                start: row.get::<_, i64>(1)?.max(0) as u64,
                end: row.get::<_, i64>(2)?.max(0) as u64,
                written: row.get::<_, i64>(3)?.max(0) as u64,
                done: row.get::<_, i64>(4)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRecord> {
    Ok(TaskRecord {
        id: row.get(0)?,
        url: row.get(1)?,
        final_url: row.get(2)?,
        filename: row.get(3)?,
        directory: row.get(4)?,
        total_size: row.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
        downloaded: row.get::<_, i64>(6)?.max(0) as u64,
        status: row.get(7)?,
        etag: row.get(8)?,
        last_modified: row.get(9)?,
        range_supported: row.get::<_, Option<i64>>(10)?.map(|v| v != 0),
        priority: row.get(11)?,
        connections: row.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u32),
        checksum: row.get(13)?,
        error: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
        completed_at: row.get(17)?,
    })
}

/// Positioned writer for a preallocated file.
///
/// Writes go to an explicit offset so several connections can fill one file
/// concurrently without sharing a seek cursor.
pub struct FileWriter {
    file: File,
    path: PathBuf,
}

impl FileWriter {
    /// Open (creating if needed) at `path`. `preallocate` sets the file length
    /// up front so the filesystem reserves the space and offsets are valid.
    pub fn open(path: &Path, preallocate: Option<u64>) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        if let Some(len) = preallocate {
            file.set_len(len)?;
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write the whole buffer at `offset`, looping over partial writes.
    pub fn write_at(&self, buf: &[u8], offset: u64) -> Result<(), StorageError> {
        let mut written = 0usize;
        while written < buf.len() {
            let n = write_at_once(&self.file, &buf[written..], offset + written as u64)?;
            if n == 0 {
                return Err(StorageError::Io(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short write while filling download file",
                )));
            }
            written += n;
        }
        Ok(())
    }

    pub fn truncate(&self, len: u64) -> Result<(), StorageError> {
        self.file.set_len(len)?;
        Ok(())
    }

    pub fn len(&self) -> Result<u64, StorageError> {
        Ok(self.file.metadata()?.len())
    }

    pub fn is_empty(&self) -> Result<bool, StorageError> {
        Ok(self.len()? == 0)
    }

    pub fn sync(&self) -> Result<(), StorageError> {
        self.file.sync_all()?;
        Ok(())
    }
}

#[cfg(unix)]
fn write_at_once(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.write_at(buf, offset)
}

#[cfg(windows)]
fn write_at_once(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_write(buf, offset)
}

#[cfg(not(any(unix, windows)))]
fn write_at_once(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    use std::io::{Seek, SeekFrom, Write};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.write(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_task(id: &str) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            url: "https://example.com/file.zip".to_string(),
            final_url: None,
            filename: "file.zip".to_string(),
            directory: "/tmp".to_string(),
            total_size: Some(1024),
            downloaded: 0,
            status: "queued".to_string(),
            etag: None,
            last_modified: None,
            range_supported: None,
            priority: 0,
            connections: None,
            checksum: None,
            error: None,
            created_at: 1,
            updated_at: 1,
            completed_at: None,
        }
    }

    #[test]
    fn round_trips_tasks_and_segments() {
        let store = Store::open_in_memory().unwrap();
        let mut rec = sample_task("t1");
        store.upsert_task(&rec).unwrap();
        rec.status = "active".to_string();
        rec.downloaded = 42;
        store.upsert_task(&rec).unwrap();
        let loaded = store.load_task("t1").unwrap().unwrap();
        assert_eq!(loaded.status, "active");
        assert_eq!(loaded.downloaded, 42);
        assert_eq!(loaded.total_size, Some(1024));

        let segs = vec![
            SegmentRecord {
                idx: 0,
                start: 0,
                end: 511,
                written: 100,
                done: false,
            },
            SegmentRecord {
                idx: 1,
                start: 512,
                end: 1023,
                written: 512,
                done: true,
            },
        ];
        store.replace_segments("t1", &segs).unwrap();
        let loaded_segs = store.load_segments("t1").unwrap();
        assert_eq!(loaded_segs, segs);
        assert_eq!(loaded_segs[0].length(), 512);

        store.delete_task("t1").unwrap();
        assert!(store.load_task("t1").unwrap().is_none());
        assert!(store.load_segments("t1").unwrap().is_empty());
    }

    #[test]
    fn writer_writes_at_offsets_without_overlap() {
        let dir = std::env::temp_dir().join("ude-storage-writer-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.bin");
        {
            let w = FileWriter::open(&path, Some(8)).unwrap();
            w.write_at(b"hello", 0).unwrap();
            w.write_at(b"!!!", 5).unwrap();
            w.sync().unwrap();
            assert_eq!(w.len().unwrap(), 8);
        }
        let data = std::fs::read(&path).unwrap();
        assert_eq!(data, b"hello!!!");
        std::fs::remove_file(&path).ok();
    }
}
