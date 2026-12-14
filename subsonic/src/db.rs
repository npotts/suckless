//! Local SQLite database: the persistent queue and playback state, cached audio
//! files (keyed by server + song id), and cached API listings for offline browsing.
//!
//! Calls are blocking; run them off the UI thread (`tokio::task::spawn_blocking`).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use opensubsonic::data::Child;
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA_VERSION: i64 = 3;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS schema_version (v INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS queue (
    server    TEXT NOT NULL,
    pos       INTEGER NOT NULL,
    song_json TEXT NOT NULL,
    PRIMARY KEY (server, pos)
);
CREATE TABLE IF NOT EXISTS playback_state (
    server        TEXT PRIMARY KEY,
    current_index INTEGER,
    position_secs REAL NOT NULL DEFAULT 0,
    shuffle       INTEGER NOT NULL DEFAULT 0,
    repeat        INTEGER NOT NULL DEFAULT 0,
    playing       INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS files (
    server    TEXT NOT NULL,
    song_id   TEXT NOT NULL,
    song_json TEXT NOT NULL,
    path      TEXT,
    suffix    TEXT,
    size      INTEGER NOT NULL,
    data      BLOB NOT NULL,
    cached_at INTEGER NOT NULL,
    pinned    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (server, song_id)
);
CREATE TABLE IF NOT EXISTS covers (
    server     TEXT NOT NULL,
    id         TEXT NOT NULL,
    data       BLOB NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (server, id)
);
CREATE TABLE IF NOT EXISTS meta (
    server     TEXT NOT NULL,
    key        TEXT NOT NULL,
    json       TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (server, key)
);
-- The folder tree, one row per folder or song, filled by the background sync.
-- `parent` is a folder id, or `mf:<id>` for a music folder root. `search` is the
-- lowercased name and file name, for filtering with LIKE.
CREATE TABLE IF NOT EXISTS nodes (
    server    TEXT NOT NULL,
    id        TEXT NOT NULL,
    parent    TEXT NOT NULL,
    pos       INTEGER NOT NULL,
    is_dir    INTEGER NOT NULL,
    name      TEXT NOT NULL,
    search    TEXT NOT NULL,
    song_json TEXT,
    sync_gen  INTEGER NOT NULL,
    PRIMARY KEY (server, id)
);
CREATE INDEX IF NOT EXISTS nodes_parent ON nodes (server, parent, pos);
-- Folders whose children are in `nodes` (an empty folder has no rows there).
CREATE TABLE IF NOT EXISTS listed (
    server   TEXT NOT NULL,
    id       TEXT NOT NULL,
    sync_gen INTEGER NOT NULL,
    PRIMARY KEY (server, id)
);
";

/// Result of a folder-tree filter: matching ids, and every folder (or root key)
/// on the path down to one.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TreeHits {
    pub hits: std::collections::HashSet<String>,
    pub below: std::collections::HashSet<String>,
    /// More matches than the limit; only the first ones are shown.
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaybackState {
    pub current: Option<usize>,
    pub position: f64,
    pub shuffle: bool,
    /// 0 = off, 1 = queue, 2 = song.
    pub repeat: u8,
    /// Was playing (not paused) when saved; playback resumes on restore.
    pub playing: bool,
}

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        let v: Option<i64> = conn.query_row("SELECT v FROM schema_version", [], |r| r.get(0)).optional()?;
        match v {
            None => {
                conn.execute("INSERT INTO schema_version (v) VALUES (?1)", [SCHEMA_VERSION])?;
            }
            Some(v) if v < SCHEMA_VERSION => {
                // v1 → v2: remember whether playback was running.
                if v < 2 {
                    conn.execute_batch("ALTER TABLE playback_state ADD COLUMN playing INTEGER NOT NULL DEFAULT 0;")?;
                }
                // v2 → v3: `nodes`/`listed` are created by SCHEMA; the old per-folder
                // JSON copies are superseded by them.
                if v < 3 {
                    conn.execute_batch("DELETE FROM meta WHERE key LIKE 'dir:%' OR key LIKE 'indexes:%';")?;
                }
                conn.execute("UPDATE schema_version SET v = ?1", [SCHEMA_VERSION])?;
            }
            Some(_) => {}
        }
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ── Queue & playback state ──────────────────────────────────────────────

    pub fn save_queue(&self, server: &str, songs: &[Child], state: &PlaybackState) -> Result<()> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM queue WHERE server = ?1", [server])?;
        {
            let mut ins = tx.prepare("INSERT INTO queue (server, pos, song_json) VALUES (?1, ?2, ?3)")?;
            for (i, s) in songs.iter().enumerate() {
                ins.execute(params![server, i as i64, serde_json::to_string(s)?])?;
            }
        }
        tx.execute(
            "INSERT INTO playback_state (server, current_index, position_secs, shuffle, repeat, playing)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(server) DO UPDATE SET current_index = ?2, position_secs = ?3, shuffle = ?4, repeat = ?5, playing = ?6",
            params![server, state.current.map(|i| i as i64), state.position, state.shuffle, state.repeat, state.playing],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_queue(&self, server: &str) -> Result<(Vec<Child>, PlaybackState)> {
        let c = self.conn();
        let mut q = c.prepare("SELECT song_json FROM queue WHERE server = ?1 ORDER BY pos")?;
        let songs = q
            .query_map([server], |r| r.get::<_, String>(0))?
            .filter_map(|j| j.ok().and_then(|j| serde_json::from_str(&j).ok()))
            .collect::<Vec<Child>>();
        let state = c
            .query_row(
                "SELECT current_index, position_secs, shuffle, repeat, playing FROM playback_state WHERE server = ?1",
                [server],
                |r| {
                    Ok(PlaybackState {
                        current: r.get::<_, Option<i64>>(0)?.map(|i| i as usize),
                        position: r.get(1)?,
                        shuffle: r.get(2)?,
                        repeat: r.get(3)?,
                        playing: r.get(4)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        let state = PlaybackState { current: state.current.filter(|i| *i < songs.len()), ..state };
        Ok((songs, state))
    }

    // ── Cached files ────────────────────────────────────────────────────────

    pub fn put_file(&self, server: &str, song: &Child, suffix: Option<&str>, data: &[u8], pinned: bool) -> Result<()> {
        self.conn().execute(
            "INSERT INTO files (server, song_id, song_json, path, suffix, size, data, cached_at, pinned)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(server, song_id) DO UPDATE SET
               song_json = ?3, path = ?4, suffix = ?5, size = ?6, data = ?7, cached_at = ?8,
               pinned = MAX(pinned, ?9)",
            params![
                server,
                song.id,
                serde_json::to_string(song)?,
                song.path,
                suffix,
                data.len() as i64,
                data,
                now(),
                pinned
            ],
        )?;
        Ok(())
    }

    /// The cached bytes and their suffix (format hint for the decoder).
    pub fn get_file(&self, server: &str, song_id: &str) -> Result<Option<(Vec<u8>, Option<String>)>> {
        Ok(self
            .conn()
            .query_row("SELECT data, suffix FROM files WHERE server = ?1 AND song_id = ?2", params![server, song_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    pub fn delete_files(&self, server: &str, song_ids: &[String]) -> Result<usize> {
        let c = self.conn();
        let mut del = c.prepare("DELETE FROM files WHERE server = ?1 AND song_id = ?2")?;
        let mut n = 0;
        for id in song_ids {
            n += del.execute(params![server, id])?;
        }
        Ok(n)
    }

    /// Every cached song for a server (metadata only, not the audio).
    pub fn cached_songs(&self, server: &str) -> Result<Vec<Child>> {
        let c = self.conn();
        let mut q = c.prepare("SELECT song_json FROM files WHERE server = ?1")?;
        let v = q
            .query_map([server], |r| r.get::<_, String>(0))?
            .filter_map(|j| j.ok().and_then(|j| serde_json::from_str(&j).ok()))
            .collect();
        Ok(v)
    }

    /// (files, bytes) across all servers.
    pub fn cache_stats(&self) -> Result<(u64, u64)> {
        Ok(self.conn().query_row("SELECT COUNT(*), COALESCE(SUM(size), 0) FROM files", [], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
        })?)
    }

    // ── Cover art ───────────────────────────────────────────────────────────

    pub fn put_cover(&self, server: &str, id: &str, data: &[u8]) -> Result<()> {
        self.conn().execute(
            "INSERT INTO covers (server, id, data, fetched_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(server, id) DO UPDATE SET data = ?3, fetched_at = ?4",
            params![server, id, data, now()],
        )?;
        Ok(())
    }

    pub fn get_cover(&self, server: &str, id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn()
            .query_row("SELECT data FROM covers WHERE server = ?1 AND id = ?2", params![server, id], |r| r.get(0))
            .optional()?)
    }

    // ── Cached listings ─────────────────────────────────────────────────────

    pub fn put_meta(&self, server: &str, key: &str, json: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO meta (server, key, json, fetched_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(server, key) DO UPDATE SET json = ?3, fetched_at = ?4",
            params![server, key, json, now()],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, server: &str, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT json FROM meta WHERE server = ?1 AND key = ?2", params![server, key], |r| r.get(0))
            .optional()?)
    }

    // ── Folder tree ─────────────────────────────────────────────────────────

    /// Replace the children of folder `parent` (in order).
    pub fn put_children(&self, server: &str, parent: &str, children: &[Child], generation: i64) -> Result<()> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM nodes WHERE server = ?1 AND parent = ?2", params![server, parent])?;
        {
            let mut ins = tx.prepare(
                "INSERT OR REPLACE INTO nodes (server, id, parent, pos, is_dir, name, search, song_json, sync_gen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for (i, ch) in children.iter().enumerate() {
                let file = ch.path.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("");
                let search = format!("{}\n{}", ch.title, file).to_lowercase();
                let json = if ch.is_dir { None } else { Some(serde_json::to_string(ch)?) };
                ins.execute(params![server, ch.id, parent, i as i64, ch.is_dir, ch.title, search, json, generation])?;
            }
        }
        tx.execute(
            "INSERT INTO listed (server, id, sync_gen) VALUES (?1, ?2, ?3)
             ON CONFLICT(server, id) DO UPDATE SET sync_gen = ?3",
            params![server, parent, generation],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Children of `parent` in order, or None if that folder hasn't been listed yet.
    /// Folders come back as `Child` with `is_dir` set and only id/title filled.
    pub fn children(&self, server: &str, parent: &str) -> Result<Option<Vec<Child>>> {
        let c = self.conn();
        let listed: Option<i64> =
            c.query_row("SELECT 1 FROM listed WHERE server = ?1 AND id = ?2", params![server, parent], |r| r.get(0)).optional()?;
        if listed.is_none() {
            return Ok(None);
        }
        let mut st = c.prepare("SELECT id, is_dir, name, song_json FROM nodes WHERE server = ?1 AND parent = ?2 ORDER BY pos")?;
        let rows = st.query_map(params![server, parent], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, is_dir, name, json) = row?;
            let child = match json {
                Some(j) if !is_dir => serde_json::from_str(&j)?,
                _ => serde_json::from_value(serde_json::json!({ "id": id, "title": name, "isDir": true }))?,
            };
            out.push(child);
        }
        Ok(Some(out))
    }

    /// Folders and songs whose name or file name contains `query` (any case),
    /// plus every folder on the path to them. At most `limit` matches.
    pub fn search_tree(&self, server: &str, query: &str, limit: usize) -> Result<TreeHits> {
        let q = query.trim().to_lowercase();
        let mut out = TreeHits::default();
        if q.is_empty() {
            return Ok(out);
        }
        let esc = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{esc}%");
        let c = self.conn();
        let mut st = c.prepare("SELECT id FROM nodes WHERE server = ?1 AND search LIKE ?2 ESCAPE '\\' LIMIT ?3")?;
        for id in st.query_map(params![server, pattern, limit as i64 + 1], |r| r.get::<_, String>(0))? {
            out.hits.insert(id?);
        }
        if out.hits.len() > limit {
            out.truncated = true;
            let extra = out.hits.iter().next().cloned();
            if let Some(e) = extra {
                out.hits.remove(&e);
            }
        }
        // Walk up from every hit; roots (`mf:…`) have no row of their own.
        let mut up = c.prepare("SELECT parent FROM nodes WHERE server = ?1 AND id = ?2")?;
        let mut todo: Vec<String> = out.hits.iter().cloned().collect();
        while let Some(id) = todo.pop() {
            let Some(parent) = up.query_row(params![server, id], |r| r.get::<_, String>(0)).optional()? else { continue };
            if out.below.insert(parent.clone()) {
                todo.push(parent);
            }
        }
        Ok(out)
    }

    /// Drop folders and songs not seen by sync generation `generation` (removed on the server).
    pub fn sweep_tree(&self, server: &str, generation: i64) -> Result<usize> {
        let c = self.conn();
        let n = c.execute("DELETE FROM nodes WHERE server = ?1 AND sync_gen < ?2", params![server, generation])?;
        c.execute("DELETE FROM listed WHERE server = ?1 AND sync_gen < ?2", params![server, generation])?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str) -> Child {
        serde_json::from_value(serde_json::json!({ "id": id, "title": format!("t{id}"), "path": format!("a/{id}.flac") })).unwrap()
    }

    #[test]
    fn queue_roundtrip_per_server() {
        let db = Db::memory().unwrap();
        let st = PlaybackState { current: Some(1), position: 42.5, shuffle: true, repeat: 2, playing: true };
        db.save_queue("home", &[song("1"), song("2")], &st).unwrap();
        db.save_queue("work", &[song("9")], &PlaybackState::default()).unwrap();
        let (q, s) = db.load_queue("home").unwrap();
        assert_eq!(q.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(s, st);
        // Saving again replaces, and an out-of-range index is dropped on load.
        db.save_queue("home", &[song("3")], &st).unwrap();
        let (q, s) = db.load_queue("home").unwrap();
        assert_eq!(q.len(), 1);
        assert_eq!(s.current, None);
        assert_eq!(db.load_queue("nobody").unwrap().0.len(), 0);
    }

    #[test]
    fn migrates_v1_database() {
        let path = std::env::temp_dir().join(format!("sss-mig-{}.db", std::process::id()));
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE schema_version (v INTEGER NOT NULL); INSERT INTO schema_version VALUES (1);
                 CREATE TABLE playback_state (server TEXT PRIMARY KEY, current_index INTEGER,
                   position_secs REAL NOT NULL DEFAULT 0, shuffle INTEGER NOT NULL DEFAULT 0, repeat INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO playback_state VALUES ('home', 0, 12.0, 0, 1);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let (_, st) = db.load_queue("home").unwrap();
        assert_eq!((st.position, st.repeat, st.playing), (12.0, 1, false));
        db.save_queue("home", &[song("1")], &PlaybackState { current: Some(0), playing: true, ..st }).unwrap();
        assert!(db.load_queue("home").unwrap().1.playing);
        drop(db);
        for ext in ["", "-wal", "-shm"] {
            std::fs::remove_file(format!("{}{ext}", path.display())).ok();
        }
    }

    fn dir(id: &str, name: &str) -> Child {
        serde_json::from_value(serde_json::json!({ "id": id, "title": name, "isDir": true })).unwrap()
    }

    #[test]
    fn folder_tree_filter_and_sweep() {
        let db = Db::memory().unwrap();
        assert!(db.children("home", "mf:1").unwrap().is_none(), "not listed yet");
        db.put_children("home", "mf:1", &[dir("a", "Small Artist"), dir("b", "Other")], 1).unwrap();
        db.put_children("home", "a", &[dir("a1", "First Album")], 1).unwrap();
        let mut s1 = song("s1");
        s1.title = "Fall Away".into();
        db.put_children("home", "a1", &[s1, song("s2")], 1).unwrap();
        db.put_children("home", "b", &[], 1).unwrap();

        let kids = db.children("home", "mf:1").unwrap().unwrap();
        assert_eq!(kids.iter().map(|c| (c.id.as_str(), c.is_dir)).collect::<Vec<_>>(), [("a", true), ("b", true)]);
        assert_eq!(db.children("home", "b").unwrap().unwrap().len(), 0, "listed but empty");
        assert_eq!(db.children("home", "a1").unwrap().unwrap()[0].title, "Fall Away");

        // "ALL" matches the folder "Small Artist" and the song "Fall Away", any case.
        let h = db.search_tree("home", "ALL", 100).unwrap();
        assert_eq!(h.hits, ["a", "s1"].map(String::from).into());
        assert_eq!(h.below, ["mf:1", "a", "a1"].map(String::from).into());
        assert!(!h.truncated);
        // File names match too; LIKE wildcards are literal.
        assert_eq!(db.search_tree("home", "s2.flac", 100).unwrap().hits.len(), 1);
        assert!(db.search_tree("home", "%", 100).unwrap().hits.is_empty());
        assert!(db.search_tree("home", "a", 1).unwrap().truncated);
        assert!(db.search_tree("work", "all", 100).unwrap().hits.is_empty());

        // A later walk that no longer sees folder b removes it.
        db.put_children("home", "mf:1", &[dir("a", "Small Artist")], 2).unwrap();
        db.put_children("home", "a", &[dir("a1", "First Album")], 2).unwrap();
        db.put_children("home", "a1", &[song("s2")], 2).unwrap();
        db.sweep_tree("home", 2).unwrap();
        assert!(db.children("home", "b").unwrap().is_none());
        assert!(db.search_tree("home", "fall", 100).unwrap().hits.is_empty());
    }

    #[test]
    fn files_and_meta() {
        let db = Db::memory().unwrap();
        db.put_file("home", &song("1"), Some("flac"), b"abc", false).unwrap();
        db.put_file("home", &song("2"), Some("mp3"), b"defg", true).unwrap();
        assert_eq!(db.get_file("home", "1").unwrap().unwrap(), (b"abc".to_vec(), Some("flac".into())));
        assert!(db.get_file("work", "1").unwrap().is_none());
        assert_eq!(db.cached_songs("home").unwrap().len(), 2);
        assert_eq!(db.cache_stats().unwrap(), (2, 7));
        assert_eq!(db.delete_files("home", &["1".into()]).unwrap(), 1);
        assert_eq!(db.cache_stats().unwrap(), (1, 4));

        db.put_cover("home", "al-1", b"img").unwrap();
        assert_eq!(db.get_cover("home", "al-1").unwrap().as_deref(), Some(&b"img"[..]));
        assert!(db.get_cover("work", "al-1").unwrap().is_none());

        db.put_meta("home", "artists", "[1]").unwrap();
        db.put_meta("home", "artists", "[2]").unwrap();
        assert_eq!(db.get_meta("home", "artists").unwrap().as_deref(), Some("[2]"));
        assert!(db.get_meta("home", "albums").unwrap().is_none());
    }
}
