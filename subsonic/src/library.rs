//! Library access, local DB first. On connect a background sync stores the
//! big listings and the whole folder tree in the DB; browsing reads from there,
//! and only goes to the server for what hasn't been stored yet.

use std::collections::VecDeque;
use std::future::Future;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;

use opensubsonic::data::{AlbumId3, ArtistId3, Child, Playlist, SearchResult3};
use opensubsonic::{AlbumListOptions, AlbumListType, Client, Search3Options, StreamOptions};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::config::ServerConfig;
use crate::db::{Db, TreeHits};
use crate::download::{self, Cancel, Fetch, Gate};

pub type Res<T> = Result<T, String>;

/// Something selectable in the browse pane.
#[derive(Clone, Debug, PartialEq)]
pub enum Sel {
    /// `key` is `mf:<id>` for a music folder root, otherwise a directory id.
    Folder { key: String, name: String },
    Artist { id: String, name: String },
    Album { id: String, name: String },
    Playlist { id: String, name: String },
    Song(Box<Child>),
}

impl Sel {
    pub fn name(&self) -> &str {
        match self {
            Sel::Folder { name, .. } | Sel::Artist { name, .. } | Sel::Album { name, .. } | Sel::Playlist { name, .. } => name,
            Sel::Song(c) => &c.title,
        }
    }
}

/// One entry in the server's folder tree.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Entry {
    Dir { id: String, name: String },
    File(Box<Child>),
}

impl Entry {
    fn from_child(c: Child) -> Self {
        if c.is_dir { Entry::Dir { id: c.id, name: c.title } } else { Entry::File(Box::new(c)) }
    }
}

/// Progress of the background library sync.
#[derive(Debug, Clone)]
pub enum SyncEvent {
    Roots(Res<Vec<(String, String)>>),
    Artists(Res<Vec<ArtistId3>>),
    Albums(Res<Vec<AlbumId3>>),
    Playlists(Res<Vec<Playlist>>),
    /// Folder tree walk: folders listed so far, folders known so far.
    Walking { done: usize, total: usize },
    /// Finished. `walked` is None when the tree was unchanged and skipped.
    Done { walked: Option<usize>, failed: usize, removed: usize },
    Failed(String),
}

/// Meta keys for the tree sync state.
const TREE_GEN: &str = "tree:generation";
const TREE_DONE: &str = "tree:done";
const WALK_PARALLEL: usize = 4;

/// A folder from `getIndexes` as a `Child`, so roots and folders store alike.
fn dir_child(id: String, name: String) -> Child {
    serde_json::from_value(serde_json::json!({ "id": id, "title": name, "isDir": true })).expect("minimal Child")
}

/// Everything a background task needs to talk to the server and the cache.
#[derive(Clone)]
pub struct Backend {
    pub server: ServerConfig,
    pub client: Option<Client>,
    pub db: Option<Db>,
}

impl Backend {
    pub fn online(&self) -> bool {
        self.client.is_some()
    }

    pub fn stream_options(&self) -> StreamOptions {
        let mut o = StreamOptions::new();
        if self.server.max_bitrate > 0 {
            o = o.max_bit_rate(self.server.max_bitrate as i32);
        }
        let f = self.server.format.trim();
        if !f.is_empty() {
            o = o.format(f);
        }
        o
    }

    async fn db<T: Send + 'static>(&self, f: impl FnOnce(&Db) -> anyhow::Result<T> + Send + 'static) -> Res<T> {
        let Some(db) = self.db.clone() else { return Err("no local database".into()) };
        tokio::task::spawn_blocking(move || f(&db)).await.map_err(|e| e.to_string())?.map_err(|e| format!("{e:#}"))
    }

    async fn get_meta<T: DeserializeOwned + Send + 'static>(&self, key: &str) -> Option<T> {
        let (server, key) = (self.server.name.clone(), key.to_string());
        let json = self.db(move |db| db.get_meta(&server, &key)).await.ok()??;
        serde_json::from_str(&json).ok()
    }

    async fn put_meta<T: Serialize>(&self, key: &str, v: &T) {
        if let Ok(json) = serde_json::to_string(v) {
            let (server, key) = (self.server.name.clone(), key.to_string());
            let _ = self.db(move |db| db.put_meta(&server, &key, &json)).await;
        }
    }

    /// The stored copy if there is one, otherwise fetch (and store) it. The
    /// background sync keeps the stored copy fresh.
    async fn local_first<T, F, Fut>(&self, key: &str, fetch: F) -> Res<T>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce(Client) -> Fut,
        Fut: Future<Output = Result<T, opensubsonic::Error>>,
    {
        if let Some(v) = self.get_meta(key).await {
            return Ok(v);
        }
        self.cached(key, fetch).await
    }

    /// Fetch from the server and store; no fallback (used by the sync).
    async fn refresh<T, F, Fut>(&self, key: &str, fetch: F) -> Res<T>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce(Client) -> Fut,
        Fut: Future<Output = Result<T, opensubsonic::Error>>,
    {
        let Some(c) = &self.client else { return Err("offline".into()) };
        let v = fetch(c.clone()).await.map_err(|e| e.to_string())?;
        self.put_meta(key, &v).await;
        Ok(v)
    }

    /// Fetch from the server and remember the result; fall back to the remembered
    /// copy when offline or when the request fails.
    async fn cached<T, F, Fut>(&self, key: &str, fetch: F) -> Res<T>
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce(Client) -> Fut,
        Fut: Future<Output = Result<T, opensubsonic::Error>>,
    {
        let server = self.server.name.clone();
        let error = match &self.client {
            Some(c) => match fetch(c.clone()).await {
                Ok(v) => {
                    if let Ok(json) = serde_json::to_string(&v) {
                        let (server, key) = (server.clone(), key.to_string());
                        let _ = self.db(move |db| db.put_meta(&server, &key, &json)).await;
                    }
                    return Ok(v);
                }
                Err(e) => e.to_string(),
            },
            None => "offline".to_string(),
        };
        let k = key.to_string();
        match self.db(move |db| db.get_meta(&server, &k)).await {
            Ok(Some(json)) => serde_json::from_str(&json).map_err(|e| e.to_string()),
            _ if error == "offline" => Err("offline — this list hasn't been cached yet".to_string()),
            _ => Err(format!("{error} (and no cached copy)")),
        }
    }

    // ── Listings ────────────────────────────────────────────────────────────

    /// Music folder roots as (key, name).
    pub async fn music_folders(&self) -> Res<Vec<(String, String)>> {
        let folders = self.local_first("folders", |c| async move { c.get_music_folders().await }).await?;
        Ok(roots(folders))
    }

    /// Children of a folder-tree node: from the DB, or fetched and stored if
    /// the sync hasn't reached it yet.
    pub async fn dir(&self, key: &str) -> Res<Vec<Entry>> {
        let (server, k) = (self.server.name.clone(), key.to_string());
        if let Ok(Some(children)) = self.db(move |db| db.children(&server, &k)).await {
            return Ok(children.into_iter().map(Entry::from_child).collect());
        }
        let Some(c) = &self.client else { return Err("offline — this folder hasn't been synced yet".into()) };
        let (children, _) = fetch_dir(c, key).await?;
        let generation = self.get_meta::<i64>(TREE_GEN).await.unwrap_or(0);
        self.store_dir(key, &children, generation).await;
        Ok(children.into_iter().map(Entry::from_child).collect())
    }

    async fn store_dir(&self, key: &str, children: &[Child], generation: i64) {
        let (server, k, ch) = (self.server.name.clone(), key.to_string(), children.to_vec());
        let _ = self.db(move |db| db.put_children(&server, &k, &ch, generation)).await;
    }

    /// Filter the stored folder tree (see `Db::search_tree`).
    pub async fn search_tree(&self, query: &str, limit: usize) -> Res<TreeHits> {
        let (server, q) = (self.server.name.clone(), query.to_string());
        self.db(move |db| db.search_tree(&server, &q, limit)).await
    }

    /// Refresh the big listings, then walk the folder tree into the DB, unless
    /// no music folder's `lastModified` changed since the last complete walk.
    pub async fn sync(&self, force: bool, cancel: &Cancel, report: impl Fn(SyncEvent)) {
        if self.client.is_none() {
            return;
        }
        let folders = self.refresh("folders", |c| async move { c.get_music_folders().await }).await.map(roots);
        report(SyncEvent::Roots(folders.clone()));
        let artists = self.refresh("artists", |c| async move { c.get_artists(None).await }).await;
        report(SyncEvent::Artists(artists.map(|a| a.index.into_iter().flat_map(|i| i.artist).collect())));
        report(SyncEvent::Albums(self.refresh("albums", fetch_all_albums).await));
        report(SyncEvent::Playlists(self.refresh("playlists", |c| async move { c.get_playlists(None).await }).await));
        let folders = match folders {
            Ok(f) => f,
            Err(e) => return report(SyncEvent::Failed(format!("library sync: {e}"))),
        };
        if cancel.is_cancelled() {
            return;
        }
        match self.walk(&folders, force, cancel, &report).await {
            Ok(done) => report(done),
            Err(e) if cancel.is_cancelled() => {
                let _ = e;
            }
            Err(e) => report(SyncEvent::Failed(format!("library sync: {e}"))),
        }
    }

    async fn walk(&self, folders: &[(String, String)], force: bool, cancel: &Cancel, report: &impl Fn(SyncEvent)) -> Res<SyncEvent> {
        let Some(c) = self.client.clone() else { return Err("offline".into()) };
        let generation = self.get_meta::<i64>(TREE_GEN).await.unwrap_or(0);
        let complete = self.get_meta::<i64>(TREE_DONE).await == Some(generation) && generation > 0;

        // Roots first: their lastModified says whether anything changed.
        let mut roots = Vec::new();
        let mut changed = force || !complete;
        for (key, _) in folders {
            let (children, lm) = fetch_dir(&c, key).await?;
            let lm_key = format!("tree:lm:{key}");
            changed |= lm.is_none() || self.get_meta::<i64>(&lm_key).await != lm;
            roots.push((key.clone(), children, lm_key, lm));
        }
        if !changed {
            return Ok(SyncEvent::Done { walked: None, failed: 0, removed: 0 });
        }

        let generation = generation + 1;
        self.put_meta(TREE_GEN, &generation).await;
        let mut queue = VecDeque::new();
        let mut total = 0;
        for (key, children, _, _) in &roots {
            self.store_dir(key, children, generation).await;
            queue.extend(children.iter().filter(|c| c.is_dir).map(|c| c.id.clone()));
            total += 1;
        }
        total += queue.len();
        let mut done = roots.len();
        let mut failed = 0;
        let mut running = FuturesUnordered::new();
        let mut last_report = Instant::now();
        loop {
            while running.len() < WALK_PARALLEL {
                let Some(id) = queue.pop_front() else { break };
                let c = c.clone();
                running.push(async move {
                    let r = fetch_dir(&c, &id).await;
                    (id, r)
                });
            }
            let Some(next) = cancel.run(running.next()).await else { return Err("cancelled".into()) };
            let Some((id, r)) = next else { break };
            done += 1;
            match r {
                Ok((children, _)) => {
                    self.store_dir(&id, &children, generation).await;
                    let dirs: Vec<String> = children.iter().filter(|c| c.is_dir).map(|c| c.id.clone()).collect();
                    total += dirs.len();
                    queue.extend(dirs);
                }
                Err(_) => failed += 1,
            }
            if last_report.elapsed() > Duration::from_millis(250) {
                report(SyncEvent::Walking { done, total });
                last_report = Instant::now();
            }
        }

        // Only a clean walk may delete what it didn't see, and counts as complete.
        let mut removed = 0;
        if failed == 0 {
            let server = self.server.name.clone();
            removed = self.db(move |db| db.sweep_tree(&server, generation)).await?;
            for (_, _, lm_key, lm) in &roots {
                self.put_meta(lm_key, lm).await;
            }
            self.put_meta(TREE_DONE, &generation).await;
        }
        Ok(SyncEvent::Done { walked: Some(done), failed, removed })
    }

    pub async fn artists(&self) -> Res<Vec<ArtistId3>> {
        let a = self.local_first("artists", |c| async move { c.get_artists(None).await }).await?;
        Ok(a.index.into_iter().flat_map(|i| i.artist).collect())
    }

    pub async fn artist_albums(&self, id: &str) -> Res<Vec<AlbumId3>> {
        let id2 = id.to_string();
        Ok(self.cached(&format!("artist:{id}"), |c| async move { c.get_artist(&id2).await }).await?.album)
    }

    /// Every album, A–Z.
    pub async fn albums(&self) -> Res<Vec<AlbumId3>> {
        self.local_first("albums", fetch_all_albums).await
    }

    /// Playlists; `fresh` asks the server (after editing one) instead of the stored copy.
    pub async fn playlists(&self, fresh: bool) -> Res<Vec<Playlist>> {
        let fetch = |c: Client| async move { c.get_playlists(None).await };
        if fresh { self.cached("playlists", fetch).await } else { self.local_first("playlists", fetch).await }
    }

    pub async fn album_songs(&self, id: &str) -> Res<Vec<Child>> {
        let id2 = id.to_string();
        Ok(self.cached(&format!("album:{id}"), |c| async move { c.get_album(&id2).await }).await?.song)
    }

    pub async fn playlist_songs(&self, id: &str) -> Res<Vec<Child>> {
        let id2 = id.to_string();
        Ok(self.cached(&format!("playlist:{id}"), |c| async move { c.get_playlist(&id2).await }).await?.entry)
    }

    pub async fn search(&self, q: &str) -> Res<SearchResult3> {
        let Some(c) = &self.client else { return Err("search needs a connection".into()) };
        let o = Search3Options::new().artist_count(50).album_count(100).song_count(300);
        c.search3(q, &o).await.map_err(|e| e.to_string())
    }

    /// All songs under a selection, in order.
    pub async fn resolve(&self, sel: &Sel) -> Res<Vec<Child>> {
        match sel {
            Sel::Song(c) => Ok(vec![(**c).clone()]),
            Sel::Album { id, .. } => self.album_songs(id).await,
            Sel::Playlist { id, .. } => self.playlist_songs(id).await,
            Sel::Artist { id, .. } => {
                let mut out = Vec::new();
                for a in self.artist_albums(id).await? {
                    out.extend(self.album_songs(&a.id).await?);
                }
                Ok(out)
            }
            Sel::Folder { key, .. } => {
                let mut out = Vec::new();
                self.collect_dir(key.clone(), 0, &mut out).await?;
                Ok(out)
            }
        }
    }

    fn collect_dir<'a>(
        &'a self,
        key: String,
        depth: usize,
        out: &'a mut Vec<Child>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Res<()>> + Send + 'a>> {
        Box::pin(async move {
            if depth > 12 {
                return Ok(());
            }
            for e in self.dir(&key).await? {
                match e {
                    Entry::File(c) => out.push(*c),
                    Entry::Dir { id, .. } => self.collect_dir(id, depth + 1, out).await?,
                }
            }
            Ok(())
        })
    }

    /// Cover art bytes (fetched once, then served from the cache, also offline).
    pub async fn cover(&self, id: &str) -> Res<Vec<u8>> {
        let (server, key) = (self.server.name.clone(), id.to_string());
        if let Ok(Some(data)) = self.db(move |db| db.get_cover(&server, &key)).await {
            return Ok(data);
        }
        let Some(c) = &self.client else { return Err("offline — cover not cached".into()) };
        let data = c.get_cover_art(id, Some(300)).await.map_err(|e| e.to_string())?.to_vec();
        let (server, key, d) = (self.server.name.clone(), id.to_string(), data.clone());
        let _ = self.db(move |db| db.put_cover(&server, &key, &d)).await;
        Ok(data)
    }

    // ── Audio ───────────────────────────────────────────────────────────────

    /// Download a whole track into the cache. Returns `None` if cancelled.
    /// `yield_to` makes it pause while the queue is downloading.
    pub async fn cache_song(&self, song: &Child, pinned: bool, cancel: &Cancel, yield_to: Option<&Gate>) -> Res<Option<u64>> {
        let Some(c) = &self.client else { return Err("offline".into()) };
        let mut data = Vec::new();
        match download::fetch(c, &song.id, &self.stream_options(), cancel, yield_to, |b| data.extend_from_slice(b)).await? {
            Fetch::Cancelled => Ok(None),
            Fetch::Done => {
                let n = data.len() as u64;
                self.store(song, data, pinned).await?;
                Ok(Some(n))
            }
        }
    }

    pub async fn store(&self, song: &Child, data: Vec<u8>, pinned: bool) -> Res<()> {
        let suffix = if self.server.transcodes() {
            song.transcoded_suffix.clone().or_else(|| Some(self.server.format.trim().to_string()).filter(|f| !f.is_empty()))
        } else {
            song.suffix.clone()
        };
        let (server, song) = (self.server.name.clone(), song.clone());
        self.db(move |db| db.put_file(&server, &song, suffix.as_deref(), &data, pinned)).await
    }

    pub async fn load_cached(&self, song_id: &str) -> Res<Option<(Vec<u8>, Option<String>)>> {
        let (server, id) = (self.server.name.clone(), song_id.to_string());
        self.db(move |db| db.get_file(&server, &id)).await
    }
}

fn roots(folders: Vec<opensubsonic::data::MusicFolder>) -> Vec<(String, String)> {
    folders.into_iter().map(|f| (format!("mf:{}", f.id), f.name.unwrap_or_else(|| format!("folder {}", f.id)))).collect()
}

/// Every album, paged from the server.
async fn fetch_all_albums(c: Client) -> Result<Vec<AlbumId3>, opensubsonic::Error> {
    let mut all = Vec::new();
    loop {
        let page =
            c.get_album_list2(AlbumListType::AlphabeticalByName, &AlbumListOptions::new().size(500).offset(all.len() as i32)).await?;
        let n = page.len();
        all.extend(page);
        if n < 500 {
            return Ok(all);
        }
    }
}

/// A folder's children from the server, with the root's `lastModified` (roots only).
async fn fetch_dir(c: &Client, key: &str) -> Res<(Vec<Child>, Option<i64>)> {
    if let Some(mf) = key.strip_prefix("mf:") {
        let idx = c.get_indexes(Some(mf), None).await.map_err(|e| e.to_string())?;
        let mut out: Vec<Child> = idx.index.into_iter().flat_map(|i| i.artist).map(|a| dir_child(a.id, a.name)).collect();
        out.extend(idx.child);
        Ok((out, idx.last_modified))
    } else {
        let d = c.get_music_directory(key).await.map_err(|e| e.to_string())?;
        Ok((d.child, None))
    }
}
