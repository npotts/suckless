//! Application state, background work and actions. Rendering lives in `app/ui.rs`.
//!
//! Panes push [`Action`]s while drawing; they're applied after the frame. Network
//! and database work runs on a tokio runtime and reports back as [`Msg`]s.

mod ui;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use opensubsonic::data::{AlbumId3, ArtistId3, Child, Playlist, SearchResult3};

use crate::config::{self, Config, Prefer};
use crate::db::{Db, PlaybackState};
use crate::download::{self, Cancel, Fetch, Gate};
use crate::keys::{Cmd, Keymap};
use crate::db::TreeHits;
use crate::library::{Backend, Entry, Res, Sel, SyncEvent};
use crate::net::{self, Connection, Link};
use crate::player::{Audio, StreamBuf, StreamReader, decode};
use crate::theme::{self, Theme, ThemeConfig};
use crate::tray::{PlayerTray, TrayCmd, TrayState};

// ── Model ───────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Tab {
    Files,
    Artists,
    Albums,
    Playlists,
    Search,
}

impl Tab {
    fn icon(self) -> &'static str {
        match self {
            Tab::Files => "📁",
            Tab::Artists => "👤",
            Tab::Albums => "💿",
            Tab::Playlists => "🎶",
            Tab::Search => "🔍",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Files => "files",
            Tab::Artists => "artists",
            Tab::Albums => "albums",
            Tab::Playlists => "playlists",
            Tab::Search => "search",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Servers,
    Theme,
    Keys,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Off,
    Queue,
    One,
}

impl Repeat {
    fn next(self) -> Self {
        match self {
            Repeat::Off => Repeat::Queue,
            Repeat::Queue => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
    fn describe(self) -> &'static str {
        match self {
            Repeat::Off => "don't repeat",
            Repeat::Queue => "repeat queue",
            Repeat::One => "repeat song",
        }
    }
    fn to_u8(self) -> u8 {
        self as u8
    }
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Repeat::Queue,
            2 => Repeat::One,
            _ => Repeat::Off,
        }
    }
}

/// A lazily loaded listing.
/// Files-tab filter results from the local DB, for `query`.
struct FileHits {
    query: String,
    hits: Load<TreeHits>,
}

/// State of the background library sync, for the bottom bar and settings.
#[derive(Clone)]
enum SyncState {
    Idle,
    Running { done: usize, total: usize },
    Done(Instant),
    Failed,
}

enum Load<T> {
    Idle,
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    fn is_idle(&self) -> bool {
        matches!(self, Load::Idle)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Info,
    Error,
}

struct LogLine {
    at: Duration,
    level: Level,
    text: String,
}

#[derive(Clone, Copy)]
enum Purpose {
    Play,
    Queue,
    Cache,
    Uncache,
}

enum Msg {
    Connected(u64, Box<Connection>, Vec<Child>, Vec<Child>, PlaybackState),
    Roots(u64, Res<Vec<(String, String)>>),
    Dir(u64, String, Res<Vec<Entry>>),
    /// Files-filter results for a query.
    TreeHits(u64, String, Res<TreeHits>),
    Sync(u64, SyncEvent),
    Artists(u64, Res<Vec<ArtistId3>>),
    ArtistAlbums(u64, String, Res<Vec<AlbumId3>>),
    Albums(u64, Res<Vec<AlbumId3>>),
    Playlists(u64, Res<Vec<Playlist>>),
    Search(u64, Res<SearchResult3>),
    Resolved(u64, Purpose, String, Res<Vec<Child>>),
    Decoded(u64, Res<rodio::Decoder<StreamReader>>),
    Cached(String, Box<Child>),
    /// The playing track is fully downloaded; the queue prefetch may start.
    StreamDone(u64),
    PrefetchDone(u64),
    Uncached(String, Vec<String>),
    CacheStats((u64, u64)),
    Cover(u64, String, Res<egui::ColorImage>),
    PlaylistsChanged,
    Tray(TrayCmd),
    Log(bool, String),
}

enum Action {
    Select(Sel),
    PlayFrom(Vec<Child>, usize),
    Play(Sel),
    Queue(Sel),
    Cache(Sel),
    Uncache(Sel),
    LoadDir(String),
    /// Sync the library now, walking the folder tree even if nothing seems changed.
    Resync,
    LoadArtistAlbums(String),
    LoadCover(String),
    /// Clear the queue selection (closes the song info panel).
    QueueDeselect,
    /// Row clicked with (ctrl/cmd, shift).
    QueueClick(usize, bool, bool),
    /// Move the selection by n rows; `true` extends it (shift).
    QueueMove(i32, bool),
    QueuePlay(usize),
    QueueRemove(usize),
    /// Move these rows (kept in order) to before this index.
    QueueReorder(BTreeSet<usize>, usize),
    QueueRemoveSelected,
    QueueClear,
    Toggle,
    Next,
    Prev,
    Seek(f64),
    Volume(f32),
    ToggleShuffle,
    CycleRepeat,
    SetTab(Tab),
    Search,
    ClearSearch,
    Connect(String),
    SetConn(Prefer),
    SaveAsPlaylist,
    OverwritePlaylist(String, String),
    ToggleLog,
    OpenSettings(SettingsTab),
    CloseSettings,
    AddServer,
    DeleteServer(usize),
    TestServer(usize),
    SetPreset(String),
    ResetTheme,
}

// ── App state ───────────────────────────────────────────────────────────────

pub struct App {
    rt: tokio::runtime::Runtime,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    started: Instant,
    rng: u64,

    theme: Theme,
    applied_theme: ThemeConfig,
    /// Whether the OS title bar is currently on (follows `cfg.system_titlebar`).
    applied_decorations: bool,
    /// The cherry, for the custom title bar.
    icon_tex: egui::TextureHandle,
    keymap: Keymap,
    applied_keys: std::collections::BTreeMap<String, String>,
    /// Settings → keys: the command waiting for a key press.
    capturing: Option<Cmd>,

    cfg_path: PathBuf,
    cfg: Config,
    saved_cfg: Config,
    cfg_changed: Option<Instant>,
    db: Option<Db>,

    show_settings: bool,
    settings_tab: SettingsTab,
    server_sel: usize,
    cache_stats: Option<(u64, u64)>,

    // Connection
    active: Option<String>,
    conn: Prefer,
    link: Link,
    url: String,
    backend: Option<Backend>,
    connecting: bool,
    /// Bumped on every (re)connect so stale responses are dropped.
    epoch: u64,

    // Browse
    tab: Tab,
    query: String,
    last_query: String,
    /// Filter text per browse tab; each tab keeps its own.
    filters: HashMap<Tab, String>,
    /// Files filter typed but not yet queried (debounce).
    filter_typed: Option<(String, Instant)>,
    sel: Option<Sel>,
    roots: Load<Vec<(String, String)>>,
    dirs: HashMap<String, Load<Vec<Entry>>>,
    file_hits: Option<FileHits>,
    sync: SyncState,
    sync_cancel: Option<Cancel>,
    artists: Load<Vec<ArtistId3>>,
    artist_albums: HashMap<String, Load<Vec<AlbumId3>>>,
    albums: Load<Vec<AlbumId3>>,
    playlists: Load<Vec<Playlist>>,
    search: Load<SearchResult3>,

    /// Cover art textures by cover id.
    covers: HashMap<String, Load<egui::TextureHandle>>,

    // Local cache (for markers and offline playback)
    cached: HashMap<String, Child>,
    cached_by_album: HashMap<String, usize>,
    cached_by_parent: HashMap<String, usize>,
    cached_by_artist: HashMap<String, usize>,

    // Queue & playback
    queue: Vec<Child>,
    queue_sel: BTreeSet<usize>,
    /// Where shift-click / shift-arrow ranges start.
    queue_anchor: Option<usize>,
    /// The moving end of the selection (last row clicked or moved to).
    queue_cursor: Option<usize>,
    /// Row to scroll into view (after keyboard moves).
    queue_scroll_to: Option<usize>,
    /// Rows drawn last frame, (first, end).
    queue_visible: (usize, usize),
    /// Rows being dragged (picked up by a long press), and where they'd drop:
    /// the index they'd be inserted before.
    queue_drag: Option<BTreeSet<usize>>,
    queue_drop: Option<usize>,
    current: Option<usize>,
    audio: Option<Audio>,
    volume: f32,
    shuffle: bool,
    repeat: Repeat,
    played: HashSet<usize>,
    history: Vec<usize>,
    track_seq: u64,
    track_buf: Option<StreamBuf>,
    track_loading: bool,
    /// Queue downloads hold this; background caching waits on it.
    gate: Gate,
    /// Cancels the playing track's download.
    stream_cancel: Option<Cancel>,
    /// The playing track is fully available (cached or downloaded).
    stream_done: bool,
    /// Prefetch of the next queue tracks: its plan (song ids), token and id.
    prefetch: Option<(Vec<String>, Cancel, u64)>,
    prefetch_seq: u64,
    /// Where to resume the current track (restored queue, or seek before load).
    resume_at: Option<f64>,
    scrobbled: bool,
    seek_drag: Option<f64>,
    queue_changed: Option<Instant>,
    last_state_save: Instant,
    playlist_name: String,

    log: Vec<LogLine>,
    show_log: bool,
    unseen_errors: usize,

    // System tray
    tray: Option<ksni::Handle<PlayerTray>>,
    tray_shown: TrayState,
    window_hidden: bool,
    /// Ignore "minimized" briefly after showing (the flag lags a frame).
    shown_at: Instant,
}

/// With the tray on under Wayland, the window must run through XWayland to be hideable.
pub fn tray_needs_x11(cfg: &Config) -> bool {
    cfg.tray && std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var_os("DISPLAY").is_some()
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, cfg_path: PathBuf, cfg: Config, server: Option<String>, open_settings: Option<String>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime");
        let (tx, rx) = channel();
        let (theme, theme_errs) = Theme::from_config(&cfg.theme);
        theme.apply(&cc.egui_ctx);
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;

        let mut app = Self {
            rt,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            started: Instant::now(),
            rng: seed,
            theme,
            applied_theme: cfg.theme.clone(),
            applied_decorations: cfg.system_titlebar,
            icon_tex: {
                let i = crate::app_icon();
                let img = egui::ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
                let opts = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
                cc.egui_ctx.load_texture("app_icon", img, opts)
            },
            keymap: Keymap::default(),
            applied_keys: Default::default(),
            capturing: None,
            cfg_path,
            saved_cfg: cfg.clone(),
            volume: cfg.volume,
            cfg,
            cfg_changed: None,
            db: None,
            show_settings: false,
            settings_tab: SettingsTab::General,
            server_sel: 0,
            cache_stats: None,
            active: None,
            conn: Prefer::Auto,
            link: Link::Offline,
            url: String::new(),
            backend: None,
            connecting: false,
            epoch: 0,
            tab: Tab::Files,
            query: String::new(),
            last_query: String::new(),
            filters: HashMap::new(),
            filter_typed: None,
            sel: None,
            roots: Load::Idle,
            dirs: HashMap::new(),
            file_hits: None,
            sync: SyncState::Idle,
            sync_cancel: None,
            artists: Load::Idle,
            artist_albums: HashMap::new(),
            albums: Load::Idle,
            playlists: Load::Idle,
            search: Load::Idle,
            covers: HashMap::new(),
            cached: HashMap::new(),
            cached_by_album: HashMap::new(),
            cached_by_parent: HashMap::new(),
            cached_by_artist: HashMap::new(),
            queue: Vec::new(),
            queue_sel: BTreeSet::new(),
            queue_anchor: None,
            queue_drag: None,
            queue_drop: None,
            queue_cursor: None,
            queue_scroll_to: None,
            queue_visible: (0, 0),
            current: None,
            audio: None,
            shuffle: false,
            repeat: Repeat::Off,
            played: HashSet::new(),
            history: Vec::new(),
            track_seq: 0,
            track_buf: None,
            track_loading: false,
            gate: Gate::default(),
            stream_cancel: None,
            stream_done: false,
            prefetch: None,
            prefetch_seq: 0,
            resume_at: None,
            scrobbled: false,
            seek_drag: None,
            queue_changed: None,
            last_state_save: Instant::now(),
            playlist_name: String::new(),
            log: Vec::new(),
            show_log: false,
            unseen_errors: 0,
            tray: None,
            tray_shown: TrayState::default(),
            window_hidden: false,
            shown_at: Instant::now(),
        };
        for e in theme_errs {
            app.error(e);
        }
        app.apply_keys();
        if app.cfg.tray {
            app.start_tray();
        }

        let db_path = config::expand(&app.cfg.cache);
        match Db::open(&db_path) {
            Ok(db) => {
                app.info(format!("cache database: {}", db_path.display()));
                app.db = Some(db);
            }
            Err(e) => app.error(format!("cache database unavailable ({e:#}); queue won't persist, no offline music")),
        }
        match Audio::open(app.volume) {
            Ok(a) => app.audio = Some(a),
            Err(e) => app.error(format!("{e:#}")),
        }

        let start = server
            .or_else(|| Some(app.cfg.default_server.clone()).filter(|s| !s.is_empty()))
            .or_else(|| app.cfg.servers.first().map(|s| s.name.clone()));
        match start {
            Some(name) => app.apply(Action::Connect(name)),
            None => {
                app.info(format!("no servers configured — add one in settings ({})", app.cfg_path.display()));
                app.cfg.servers.push(config::ServerConfig::named("home"));
                app.apply(Action::OpenSettings(SettingsTab::Servers));
            }
        }
        if let Some(section) = open_settings {
            let tab = match section.as_str() {
                "general" => SettingsTab::General,
                "theme" => SettingsTab::Theme,
                "keys" => SettingsTab::Keys,
                _ => SettingsTab::Servers,
            };
            app.apply(Action::OpenSettings(tab));
        }
        app
    }

    fn start_tray(&mut self) {
        use ksni::TrayMethods;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let tray = PlayerTray::new(move |cmd| {
            let _ = tx.send(Msg::Tray(cmd));
            ctx.request_repaint();
        });
        match self.rt.block_on(tray.spawn()) {
            Ok(h) => {
                self.tray = Some(h);
                let how = if tray_needs_x11(&self.cfg) { " (window via XWayland so it can hide)" } else { "" };
                self.info(format!("system tray icon active{how}; minimizing hides to the tray"));
            }
            Err(e) => self.error(format!("system tray unavailable: {e}")),
        }
    }

    fn set_window_hidden(&mut self, hide: bool) {
        use egui::ViewportCommand as V;
        self.window_hidden = hide;
        if hide {
            self.ctx.send_viewport_cmd(V::Visible(false));
        } else {
            self.shown_at = Instant::now();
            self.ctx.send_viewport_cmd(V::Visible(true));
            self.ctx.send_viewport_cmd(V::Minimized(false));
            self.ctx.send_viewport_cmd(V::Focus);
        }
    }

    /// Hide to the tray on minimize, and keep the tray's menu/tooltip current.
    fn sync_tray(&mut self, ctx: &egui::Context) {
        let Some(h) = self.tray.clone() else { return };
        if h.is_closed() {
            return;
        }
        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        if minimized && !self.window_hidden && self.shown_at.elapsed() > Duration::from_secs(1) {
            self.set_window_hidden(true);
        }
        let state = TrayState {
            playing: self.playing(),
            now_playing: self.current_song().map(|s| format!("{} — {}", s.artist.clone().unwrap_or_default(), s.title)).unwrap_or_default(),
            window_hidden: self.window_hidden,
        };
        if state != self.tray_shown {
            self.tray_shown = state.clone();
            self.rt.spawn(async move {
                h.update(move |t: &mut PlayerTray| t.state = state).await;
            });
        }
    }

    /// Rebuild the keymap from the config's overrides (reporting bad entries).
    fn apply_keys(&mut self) {
        let (km, errs) = Keymap::from_config(&self.cfg.keys);
        self.keymap = km;
        self.applied_keys = self.cfg.keys.clone();
        for e in errs {
            self.error(e);
        }
    }

    fn rand(&mut self, n: usize) -> usize {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % n.max(1) as u64) as usize
    }

    // ── Log ─────────────────────────────────────────────────────────────────

    fn push_log(&mut self, level: Level, text: String) {
        if level == Level::Error && !self.show_log {
            self.unseen_errors += 1;
        }
        self.log.push(LogLine { at: self.started.elapsed(), level, text });
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }
    fn info(&mut self, s: impl Into<String>) {
        self.push_log(Level::Info, s.into());
    }
    fn error(&mut self, s: impl Into<String>) {
        self.push_log(Level::Error, s.into());
    }

    // ── Background work ─────────────────────────────────────────────────────

    fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = Msg> + Send + 'static,
    {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let _ = tx.send(fut.await);
            ctx.request_repaint();
        });
    }

    fn online(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.online())
    }

    fn server_name(&self) -> Option<String> {
        self.backend.as_ref().map(|b| b.server.name.clone())
    }

    /// Start loading whatever the current tab shows, if it isn't loaded yet.
    fn ensure_tab_loaded(&mut self) {
        let Some(b) = self.backend.clone() else { return };
        let g = self.epoch;
        match self.tab {
            Tab::Files if self.roots.is_idle() => {
                self.roots = Load::Loading;
                self.spawn(async move { Msg::Roots(g, b.music_folders().await) });
            }
            Tab::Artists if self.artists.is_idle() => {
                self.artists = Load::Loading;
                self.spawn(async move { Msg::Artists(g, b.artists().await) });
            }
            Tab::Albums if self.albums.is_idle() => {
                self.albums = Load::Loading;
                self.spawn(async move { Msg::Albums(g, b.albums().await) });
            }
            Tab::Playlists if self.playlists.is_idle() => {
                self.playlists = Load::Loading;
                self.spawn(async move { Msg::Playlists(g, b.playlists(false).await) });
            }
            _ => {}
        }
    }

    /// Sync the library into the local DB in the background (online only).
    fn start_sync(&mut self, force: bool) {
        let Some(b) = self.backend.clone().filter(|b| b.online()) else { return };
        if let Some(c) = self.sync_cancel.take() {
            c.cancel();
        }
        let cancel = Cancel::default();
        self.sync_cancel = Some(cancel.clone());
        self.sync = SyncState::Running { done: 0, total: 0 };
        let (g, tx, ctx) = (self.epoch, self.tx.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            b.sync(force, &cancel, |ev| {
                let _ = tx.send(Msg::Sync(g, ev));
                ctx.request_repaint();
            })
            .await;
        });
    }

    fn on_sync(&mut self, ev: SyncEvent) {
        // Refreshed lists replace what's shown; a failed refresh keeps the stored copy.
        fn take<T>(slot: &mut Load<T>, r: Res<T>, what: &str, errs: &mut Vec<String>) {
            match r {
                Ok(v) => *slot = Load::Ready(v),
                Err(e) => errs.push(format!("sync {what}: {e}")),
            }
        }
        let mut errs = Vec::new();
        match ev {
            SyncEvent::Roots(r) => take(&mut self.roots, r, "music folders", &mut errs),
            SyncEvent::Artists(r) => take(&mut self.artists, r, "artists", &mut errs),
            SyncEvent::Albums(r) => take(&mut self.albums, r, "albums", &mut errs),
            SyncEvent::Playlists(r) => take(&mut self.playlists, r.map(sort_playlists), "playlists", &mut errs),
            SyncEvent::Walking { done, total } => self.sync = SyncState::Running { done, total },
            SyncEvent::Done { walked, failed, removed } => {
                self.sync = SyncState::Done(Instant::now());
                self.sync_cancel = None;
                if let Some(n) = walked {
                    // Folders shown so far may be stale: reload them from the DB.
                    self.dirs.clear();
                    self.file_hits = None;
                    let gone = if removed > 0 { format!(", {removed} entries removed") } else { String::new() };
                    self.info(format!("library synced: {n} folders{gone}"));
                    if failed > 0 {
                        self.error(format!("library sync: {failed} folders failed to load; will retry on next connect"));
                    }
                }
            }
            SyncEvent::Failed(e) => {
                self.sync = SyncState::Failed;
                self.sync_cancel = None;
                errs.push(e);
            }
        }
        for e in errs {
            self.error(e);
        }
    }

    /// Query the DB for the Files filter `f` (lowercase), 150 ms after typing stops.
    pub(super) fn update_file_hits(&mut self, f: &str) {
        if self.file_hits.as_ref().is_some_and(|h| h.query == f) {
            self.filter_typed = None;
            return;
        }
        let wait = Duration::from_millis(150);
        match &self.filter_typed {
            Some((q, at)) if q == f && at.elapsed() >= wait => {}
            Some((q, at)) if q == f => {
                self.ctx.request_repaint_after(wait - at.elapsed());
                return;
            }
            _ => {
                self.filter_typed = Some((f.to_string(), Instant::now()));
                self.ctx.request_repaint_after(wait);
                return;
            }
        }
        self.filter_typed = None;
        let Some(b) = self.backend.clone() else { return };
        self.file_hits = Some(FileHits { query: f.to_string(), hits: Load::Loading });
        let (g, q) = (self.epoch, f.to_string());
        self.spawn(async move {
            let r = b.search_tree(&q, FILE_HITS_LIMIT).await;
            Msg::TreeHits(g, q, r)
        });
    }

    fn reset_browse(&mut self) {
        self.roots = Load::Idle;
        self.dirs.clear();
        self.file_hits = None;
        self.filter_typed = None;
        if let Some(c) = self.sync_cancel.take() {
            c.cancel();
        }
        self.sync = SyncState::Idle;
        self.artists = Load::Idle;
        self.artist_albums.clear();
        self.albums = Load::Idle;
        self.playlists = Load::Idle;
        self.search = Load::Idle;
        self.sel = None;
        self.covers.clear();
    }

    fn set_cached(&mut self, songs: Vec<Child>) {
        self.cached = songs.into_iter().map(|c| (c.id.clone(), c)).collect();
        self.reindex_cached();
    }

    fn reindex_cached(&mut self) {
        self.cached_by_album.clear();
        self.cached_by_parent.clear();
        self.cached_by_artist.clear();
        for c in self.cached.values() {
            if let Some(a) = &c.album_id {
                *self.cached_by_album.entry(a.clone()).or_default() += 1;
            }
            if let Some(p) = &c.parent {
                *self.cached_by_parent.entry(p.clone()).or_default() += 1;
            }
            if let Some(a) = &c.artist_id {
                *self.cached_by_artist.entry(a.clone()).or_default() += 1;
            }
        }
    }

    fn refresh_cache_stats(&self) {
        if let Some(db) = self.db.clone() {
            let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
            self.rt.spawn_blocking(move || {
                if let Ok(s) = db.cache_stats() {
                    let _ = tx.send(Msg::CacheStats(s));
                    ctx.request_repaint();
                }
            });
        }
    }

    // ── Queue persistence ───────────────────────────────────────────────────

    fn queue_touched(&mut self) {
        self.queue_changed = Some(Instant::now());
        self.schedule_prefetch();
    }

    /// Download every queue track into the cache in the background, starting
    /// after the playing track and wrapping around. Waits while the playing track
    /// is still streaming (it has priority); restarts when the queue changes.
    fn schedule_prefetch(&mut self) {
        let streaming = self.track_buf.is_some() && !self.stream_done;
        let mut plan: Vec<Child> = Vec::new();
        if !streaming && self.online() && !self.queue.is_empty() {
            let n = self.queue.len();
            let start = self.current.map(|c| c + 1).unwrap_or(0);
            for k in 0..n {
                let i = (start + k) % n;
                let s = &self.queue[i];
                if Some(i) != self.current || !self.stream_done {
                    if !self.cached.contains_key(&s.id) && !plan.iter().any(|p| p.id == s.id) {
                        plan.push(s.clone());
                    }
                }
            }
        }
        let ids: Vec<String> = plan.iter().map(|s| s.id.clone()).collect();
        // Keep a running job whose plan still covers what's needed.
        if let Some((old, cancel, _)) = &self.prefetch {
            if !cancel.is_cancelled() && !ids.is_empty() && ids.iter().all(|id| old.contains(id)) {
                return;
            }
            cancel.cancel();
        }
        self.prefetch = None;
        let Some(b) = self.backend.clone() else { return };
        if plan.is_empty() {
            return;
        }
        self.prefetch_seq += 1;
        let (seq, cancel, gate) = (self.prefetch_seq, Cancel::default(), self.gate.clone());
        self.prefetch = Some((ids, cancel.clone(), seq));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let total = plan.len();
        self.info(format!("background: {total} queue track(s) to download"));
        self.rt.spawn(async move {
            let _hold = gate.hold();
            for (k, s) in plan.into_iter().enumerate() {
                let _ = tx.send(Msg::Log(false, format!("background {}/{total}: downloading '{}'", k + 1, s.title)));
                ctx.request_repaint();
                match b.cache_song(&s, false, &cancel, None).await {
                    Ok(Some(n)) => {
                        let _ = tx.send(Msg::Log(false, format!("background {}/{total}: downloaded '{}' ({}) → cached", k + 1, s.title, size(n))));
                        let _ = tx.send(Msg::Cached(b.server.name.clone(), Box::new(s)));
                    }
                    Ok(None) => {
                        let _ = tx.send(Msg::Log(false, format!("background: stopped at '{}' (queue changed)", s.title)));
                        break;
                    }
                    Err(e) => {
                        let _ = tx.send(Msg::Log(true, format!("prefetch '{}': {e}", s.title)));
                    }
                }
                ctx.request_repaint();
            }
            let _ = tx.send(Msg::PrefetchDone(seq));
            ctx.request_repaint();
        });
    }

    fn playback_state(&self) -> PlaybackState {
        PlaybackState {
            current: self.current,
            position: self.position(),
            shuffle: self.shuffle,
            repeat: self.repeat.to_u8(),
            // A track that is still loading counts as playing.
            playing: self.playing() || (self.track_loading && self.current.is_some()),
        }
    }

    /// Save the queue and playback state; `blocking` for shutdown.
    fn save_queue(&mut self, blocking: bool) {
        self.queue_changed = None;
        self.last_state_save = Instant::now();
        let (Some(db), Some(server)) = (self.db.clone(), self.server_name()) else { return };
        let (songs, state) = (self.queue.clone(), self.playback_state());
        let job = move || db.save_queue(&server, &songs, &state);
        if blocking {
            if let Err(e) = job() {
                eprintln!("saving queue: {e:#}");
            }
        } else {
            let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
            self.rt.spawn_blocking(move || {
                if let Err(e) = job() {
                    let _ = tx.send(Msg::Log(true, format!("saving queue: {e:#}")));
                    ctx.request_repaint();
                }
            });
        }
    }

    fn save_config(&mut self) {
        self.cfg_changed = None;
        match self.cfg.save(&self.cfg_path) {
            Ok(()) => self.saved_cfg = self.cfg.clone(),
            Err(e) => self.error(format!("saving config: {e:#}")),
        }
    }

    // ── Playback ────────────────────────────────────────────────────────────

    fn playable(&self, song: &Child) -> bool {
        self.online() || self.cached.contains_key(&song.id)
    }

    fn current_song(&self) -> Option<&Child> {
        self.current.and_then(|i| self.queue.get(i))
    }

    fn duration(&self) -> f64 {
        self.current_song().and_then(|s| s.duration).unwrap_or(0) as f64
    }

    fn has_track(&self) -> bool {
        self.audio.as_ref().is_some_and(|a| a.has_track())
    }

    fn playing(&self) -> bool {
        self.has_track() && !self.audio.as_ref().is_some_and(|a| a.is_paused())
    }

    fn position(&self) -> f64 {
        if self.has_track() && !self.track_loading {
            self.audio.as_ref().map(|a| a.position().as_secs_f64()).unwrap_or(0.0)
        } else {
            self.resume_at.unwrap_or(0.0)
        }
    }

    fn stop_audio(&mut self) {
        if let Some(c) = self.stream_cancel.take() {
            c.cancel();
        }
        if let Some(b) = self.track_buf.take() {
            b.cancel();
        }
        self.stream_done = false;
        if let Some(a) = &mut self.audio {
            a.stop();
        }
        self.track_loading = false;
    }

    /// Load and play queue entry `i`, from the local cache or by streaming.
    fn start(&mut self, i: usize) {
        let Some(song) = self.queue.get(i).cloned() else { return };
        let Some(b) = self.backend.clone() else {
            self.error("not connected to a server");
            return;
        };
        if self.audio.is_none() {
            self.error("no audio output available");
            return;
        }
        self.stop_audio();
        self.current = Some(i);
        self.played.insert(i);
        if self.history.last() != Some(&i) {
            self.history.push(i);
        }
        self.track_seq += 1;
        self.track_loading = true;
        self.scrobbled = false;
        let (seq, tx, ctx) = (self.track_seq, self.tx.clone(), self.ctx.clone());

        if self.cached.contains_key(&song.id) {
            self.stream_done = true;
            self.info(format!("playing '{}' from cache", song.title));
            // Play from the local DB.
            self.rt.spawn(async move {
                let r = match b.load_cached(&song.id).await {
                    Ok(Some((data, suffix))) => {
                        let buf = StreamBuf::from_bytes(data);
                        tokio::task::spawn_blocking(move || decode(&buf, suffix.as_deref()).map_err(|e| format!("{e:#}")))
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                    }
                    Ok(None) => Err(format!("'{}' vanished from the cache", song.title)),
                    Err(e) => Err(e),
                };
                let _ = tx.send(Msg::Decoded(seq, r));
                ctx.request_repaint();
            });
        } else if let Some(client) = b.client.clone() {
            // Stream progressively under the queue's priority; keep the file once complete.
            let transcoding = b.server.transcodes();
            let total = if transcoding { None } else { song.size.map(|s| s as u64) };
            let suffix = if transcoding { song.transcoded_suffix.clone() } else { song.suffix.clone() };
            let buf = StreamBuf::new(total);
            let cancel = Cancel::default();
            self.track_buf = Some(buf.clone());
            let what = match (suffix.as_deref(), total) {
                (Some(f), Some(t)) => format!("{f}, {}", size(t)),
                (Some(f), None) => format!("{f}, transcoded"),
                (None, Some(t)) => size(t),
                (None, None) => "size unknown".to_string(),
            };
            self.info(format!("streaming '{}' ({what})", song.title));
            self.stream_cancel = Some(cancel.clone());

            let (dl_buf, dl_song, dl_b, dl_tx, dl_ctx, gate) = (buf.clone(), song.clone(), b.clone(), tx.clone(), ctx.clone(), self.gate.clone());
            let (opts, dl_client) = (b.stream_options(), client.clone());
            self.rt.spawn(async move {
                let hold = gate.hold();
                let r = download::fetch(&dl_client, &dl_song.id, &opts, &cancel, None, |c| dl_buf.push(c)).await;
                match r {
                    Ok(Fetch::Cancelled) => {
                        let (got, _) = dl_buf.progress();
                        dl_buf.cancel();
                        let _ = dl_tx.send(Msg::Log(false, format!("stopped downloading '{}' at {} (track or queue changed)", dl_song.title, size(got))));
                    }
                    Err(e) => {
                        dl_buf.finish(Some(e.clone()));
                        let _ = dl_tx.send(Msg::Log(true, format!("'{}': {e}", dl_song.title)));
                    }
                    Ok(Fetch::Done) => {
                        dl_buf.finish(None);
                        drop(hold);
                        if let Some(data) = dl_buf.complete_data() {
                            let n = data.len() as u64;
                            match dl_b.store(&dl_song, data, false).await {
                                Ok(()) => {
                                    let _ = dl_tx.send(Msg::Log(false, format!("downloaded '{}' ({}) → cached", dl_song.title, size(n))));
                                    let _ = dl_tx.send(Msg::Cached(dl_b.server.name.clone(), Box::new(dl_song)));
                                }
                                Err(e) => {
                                    let _ = dl_tx.send(Msg::Log(true, format!("caching '{}': {e}", dl_song.title)));
                                }
                            }
                        }
                        let _ = dl_tx.send(Msg::StreamDone(seq));
                    }
                }
                dl_ctx.request_repaint();
            });

            self.rt.spawn_blocking(move || {
                let r = decode(&buf, suffix.as_deref()).map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::Decoded(seq, r));
                ctx.request_repaint();
            });

            let id = song.id.clone();
            self.rt.spawn(async move {
                let _ = client.scrobble(&id, None, Some(false)).await;
            });
        } else {
            self.track_loading = false;
            self.error(format!("offline: '{}' is not cached", song.title));
        }
        self.queue_touched();
    }

    /// The track that follows `base`, honoring shuffle and repeat.
    fn next_index(&mut self, base: Option<usize>, ended: bool) -> Option<usize> {
        let n = self.queue.len();
        if n == 0 {
            return None;
        }
        if ended && self.repeat == Repeat::One {
            return base;
        }
        if self.shuffle {
            let mut pool: Vec<usize> = (0..n).filter(|i| !self.played.contains(i) && Some(*i) != base).collect();
            if pool.is_empty() {
                if self.repeat == Repeat::Off {
                    return None;
                }
                self.played.clear();
                pool = (0..n).filter(|i| Some(*i) != base).collect();
                if pool.is_empty() {
                    pool = vec![0];
                }
            }
            let k = self.rand(pool.len());
            return Some(pool[k]);
        }
        match base {
            Some(i) if i + 1 < n => Some(i + 1),
            Some(_) if self.repeat != Repeat::Off => Some(0),
            Some(_) => None,
            None => Some(0),
        }
    }

    /// Play `first`, skipping tracks that can't play (uncached while offline).
    fn play_or_skip(&mut self, first: Option<usize>) {
        self.resume_at = None;
        let mut cand = first;
        for _ in 0..=self.queue.len() {
            let Some(i) = cand else { break };
            if self.playable(&self.queue[i]) {
                self.start(i);
                return;
            }
            let t = self.queue[i].title.clone();
            self.error(format!("offline: '{t}' is not cached, skipped"));
            self.played.insert(i);
            cand = self.next_index(Some(i), false);
        }
        self.stop_audio();
        self.current = None;
        self.queue_touched();
        self.info("end of queue");
    }

    fn tick_playback(&mut self) {
        if self.track_loading || self.current.is_none() {
            return;
        }
        if self.audio.as_ref().is_some_and(|a| a.finished()) {
            let next = self.next_index(self.current, true);
            self.play_or_skip(next);
            return;
        }
        // Scrobble once half the track (or 4 minutes) has played.
        if !self.scrobbled && self.has_track() {
            let dur = self.duration();
            if dur > 0.0 && self.position() >= (dur / 2.0).min(240.0) {
                self.scrobbled = true;
                if let (Some(c), Some(s)) = (self.backend.as_ref().and_then(|b| b.client.clone()), self.current_song()) {
                    let id = s.id.clone();
                    self.rt.spawn(async move {
                        let _ = c.scrobble(&id, None, Some(true)).await;
                    });
                }
            }
        }
    }

    fn reset_order(&mut self) {
        self.played.clear();
        self.history.clear();
    }

    // ── Messages ────────────────────────────────────────────────────────────

    fn handle(&mut self, msg: Msg) {
        let g = self.epoch;
        match msg {
            Msg::Connected(epoch, conn, cached, queue, state) if epoch == g => {
                self.connecting = false;
                for (err, n) in &conn.notes {
                    if *err { self.error(n.clone()) } else { self.info(n.clone()) }
                }
                self.link = conn.link;
                self.url = conn.url.clone();
                self.backend = Some(Backend { server: conn.server.clone(), client: conn.client.clone(), db: self.db.clone() });
                self.set_cached(cached);
                if !queue.is_empty() {
                    self.info(format!("restored queue ({} tracks)", queue.len()));
                }
                self.queue = queue;
                self.current = state.current;
                self.resume_at = state.current.map(|_| state.position);
                self.shuffle = state.shuffle;
                self.repeat = Repeat::from_u8(state.repeat);
                self.reset_order();
                self.queue_sel.clear();
                self.reset_browse();
                self.ensure_tab_loaded();
                self.start_sync(false);
                if let (true, Some(i)) = (state.playing, state.current) {
                    let at = self.resume_at;
                    self.info(format!("resuming '{}' at {}", self.queue[i].title, ui::fmt_dur(at.unwrap_or(0.0))));
                    self.play_or_skip(Some(i));
                    self.resume_at = at;
                }
                self.schedule_prefetch();
                if self.tab == Tab::Search {
                    self.apply(Action::Search);
                }
            }
            Msg::Roots(epoch, r) if epoch == g => self.roots = load(r),
            Msg::Dir(epoch, key, r) if epoch == g => {
                self.dirs.insert(key, load(r));
            }
            Msg::TreeHits(epoch, q, r) if epoch == g => {
                let mut err = None;
                if let Some(h) = self.file_hits.as_mut().filter(|h| h.query == q) {
                    err = r.as_ref().err().cloned();
                    h.hits = load(r);
                }
                if let Some(e) = err {
                    self.error(format!("filter: {e}"));
                }
            }
            Msg::Sync(epoch, ev) if epoch == g => self.on_sync(ev),
            Msg::Artists(epoch, r) if epoch == g => self.artists = load(r),
            Msg::ArtistAlbums(epoch, id, r) if epoch == g => {
                self.artist_albums.insert(id, load(r));
            }
            Msg::Albums(epoch, r) if epoch == g => self.albums = load(r),
            Msg::Playlists(epoch, r) if epoch == g => self.playlists = load(r.map(sort_playlists)),
            Msg::Search(epoch, r) if epoch == g => {
                if let Err(e) = &r {
                    self.error(format!("search: {e}"));
                }
                self.search = load(r);
            }
            Msg::Resolved(epoch, purpose, name, r) if epoch == g => match r {
                Err(e) => self.error(format!("'{name}': {e}")),
                Ok(songs) => self.resolved(purpose, name, songs),
            },
            Msg::Decoded(seq, r) if seq == self.track_seq => {
                self.track_loading = false;
                match r {
                    Ok(dec) => {
                        let buffered = self.track_buf.as_ref().map(|b| b.progress().0);
                        if let Some(s) = self.current_song() {
                            let line = match buffered {
                                Some(b) => format!("decoder ready for '{}' after {} — playing", s.title, size(b)),
                                None => format!("decoder ready for '{}' — playing", s.title),
                            };
                            self.info(line);
                        }
                        if let Some(a) = &mut self.audio {
                            a.play(dec);
                            if let Some(p) = self.resume_at.take().filter(|p| *p > 1.0) {
                                a.seek(Duration::from_secs_f64(p));
                            }
                        }
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) => {
                        let title = self.current_song().map(|s| s.title.clone()).unwrap_or_default();
                        self.error(format!("'{title}': {e}"));
                        let next = self.next_index(self.current, false);
                        self.play_or_skip(next);
                    }
                }
            }
            Msg::Cached(server, song) => {
                if self.server_name().as_deref() == Some(server.as_str()) {
                    self.cached.insert(song.id.clone(), *song);
                    self.reindex_cached();
                }
            }
            Msg::Uncached(server, ids) => {
                if self.server_name().as_deref() == Some(server.as_str()) {
                    for id in &ids {
                        self.cached.remove(id);
                    }
                    self.reindex_cached();
                }
                self.refresh_cache_stats();
            }
            Msg::StreamDone(seq) if seq == self.track_seq => {
                self.stream_done = true;
                self.schedule_prefetch();
            }
            Msg::PrefetchDone(seq) => {
                if self.prefetch.as_ref().is_some_and(|(_, _, s)| *s == seq) {
                    self.prefetch = None;
                    self.schedule_prefetch();
                }
            }
            Msg::CacheStats(s) => self.cache_stats = Some(s),
            Msg::Cover(epoch, id, r) if epoch == g => {
                let l = match r {
                    Ok(img) => Load::Ready(self.ctx.load_texture(format!("cover:{id}"), img, egui::TextureOptions::LINEAR)),
                    Err(e) => Load::Failed(e),
                };
                self.covers.insert(id, l);
            }
            Msg::PlaylistsChanged => {
                if let Some(b) = self.backend.clone() {
                    let g = self.epoch;
                    self.spawn(async move { Msg::Playlists(g, b.playlists(true).await) });
                }
            }
            Msg::Tray(cmd) => match cmd {
                TrayCmd::PlayPause => self.apply(Action::Toggle),
                TrayCmd::Next => self.apply(Action::Next),
                TrayCmd::Prev => self.apply(Action::Prev),
                TrayCmd::ToggleWindow => {
                    let hide = !self.window_hidden;
                    self.set_window_hidden(hide);
                }
                TrayCmd::Quit => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            },
            Msg::Log(err, text) => {
                if err { self.error(text) } else { self.info(text) }
            }
            _ => {} // stale
        }
    }

    fn resolved(&mut self, purpose: Purpose, name: String, songs: Vec<Child>) {
        match purpose {
            Purpose::Play => {
                // Replace: clear the queue, add these, start playing.
                if songs.is_empty() {
                    self.info(format!("'{name}' has no tracks"));
                    return;
                }
                let start = if self.shuffle { self.rand(songs.len()) } else { 0 };
                self.info(format!("replaced queue with {} track(s) from '{name}'", songs.len()));
                self.apply(Action::PlayFrom(songs, start));
            }
            Purpose::Queue => {
                let n = songs.len();
                self.queue.extend(songs);
                self.queue_touched();
                self.info(format!("queued {n} track(s) from '{name}'"));
            }
            Purpose::Cache => {
                let todo: Vec<Child> = songs.into_iter().filter(|s| !self.cached.contains_key(&s.id)).collect();
                if todo.is_empty() {
                    self.info(format!("'{name}' is already cached"));
                    return;
                }
                let Some(b) = self.backend.clone().filter(|b| b.online()) else {
                    self.error(format!("offline: can't download '{name}'"));
                    return;
                };
                self.info(format!("caching '{name}': {} file(s)…", todo.len()));
                let (tx, ctx, gate) = (self.tx.clone(), self.ctx.clone(), self.gate.clone());
                self.rt.spawn(async move {
                    let (mut ok, mut bytes, total) = (0, 0u64, todo.len());
                    let cancel = Cancel::default();
                    for s in todo {
                        // Yields to the queue: pauses while queue tracks are downloading.
                        match b.cache_song(&s, true, &cancel, Some(&gate)).await {
                            Ok(None) => break,
                            Ok(Some(n)) => {
                                ok += 1;
                                bytes += n;
                                let _ = tx.send(Msg::Log(false, format!("cache '{name}' {ok}/{total}: '{}' ({})", s.title, size(n))));
                                let _ = tx.send(Msg::Cached(b.server.name.clone(), Box::new(s)));
                            }
                            Err(e) => {
                                let _ = tx.send(Msg::Log(true, format!("caching '{}': {e}", s.title)));
                            }
                        }
                        ctx.request_repaint();
                    }
                    let _ = tx.send(Msg::Log(false, format!("cached '{name}': {ok}/{total} file(s), {}", size(bytes))));
                    ctx.request_repaint();
                });
            }
            Purpose::Uncache => {
                let ids: Vec<String> = songs.into_iter().map(|s| s.id).filter(|id| self.cached.contains_key(id)).collect();
                let (Some(db), Some(server)) = (self.db.clone(), self.server_name()) else { return };
                let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                self.rt.spawn_blocking(move || {
                    match db.delete_files(&server, &ids) {
                        Ok(n) => {
                            let _ = tx.send(Msg::Log(false, format!("removed {n} file(s) of '{name}' from cache")));
                            let _ = tx.send(Msg::Uncached(server, ids));
                        }
                        Err(e) => {
                            let _ = tx.send(Msg::Log(true, format!("removing '{name}' from cache: {e:#}")));
                        }
                    }
                    ctx.request_repaint();
                });
            }
        }
    }

    /// Resolve a selection to songs in the background, then act on them.
    fn resolve(&mut self, sel: Sel, purpose: Purpose) {
        let Some(b) = self.backend.clone() else { return };
        let g = self.epoch;
        let name = sel.name().to_string();
        self.spawn(async move { Msg::Resolved(g, purpose, name, b.resolve(&sel).await) });
    }

    // ── Actions ─────────────────────────────────────────────────────────────

    fn apply(&mut self, a: Action) {
        match a {
            Action::Select(s) => self.sel = Some(s),
            Action::PlayFrom(list, start) => {
                self.stop_audio();
                self.queue = list;
                self.queue_sel.clear();
                self.queue_anchor = None;
                self.queue_cursor = None;
                self.reset_order();
                self.queue_touched();
                self.play_or_skip(Some(start));
            }
            Action::Play(sel) => self.resolve(sel, Purpose::Play),
            Action::Queue(sel) => self.resolve(sel, Purpose::Queue),
            Action::Cache(sel) => self.resolve(sel, Purpose::Cache),
            Action::Uncache(sel) => self.resolve(sel, Purpose::Uncache),
            Action::Resync => self.start_sync(true),
            Action::LoadDir(key) => {
                if self.dirs.contains_key(&key) {
                    return;
                }
                let Some(b) = self.backend.clone() else { return };
                self.dirs.insert(key.clone(), Load::Loading);
                let g = self.epoch;
                self.spawn(async move {
                    let r = b.dir(&key).await;
                    Msg::Dir(g, key, r)
                });
            }
            Action::LoadArtistAlbums(id) => {
                if self.artist_albums.contains_key(&id) {
                    return;
                }
                let Some(b) = self.backend.clone() else { return };
                self.artist_albums.insert(id.clone(), Load::Loading);
                let g = self.epoch;
                self.spawn(async move {
                    let r = b.artist_albums(&id).await;
                    Msg::ArtistAlbums(g, id, r)
                });
            }
            Action::LoadCover(id) => {
                if self.covers.contains_key(&id) {
                    return;
                }
                let Some(b) = self.backend.clone() else { return };
                self.covers.insert(id.clone(), Load::Loading);
                let g = self.epoch;
                self.spawn(async move {
                    let r = match b.cover(&id).await {
                        Ok(bytes) => tokio::task::spawn_blocking(move || decode_image(&bytes)).await.unwrap_or_else(|e| Err(e.to_string())),
                        Err(e) => Err(e),
                    };
                    Msg::Cover(g, id, r)
                });
            }
            Action::QueueDeselect => {
                self.queue_sel.clear();
                self.queue_anchor = None;
                self.queue_cursor = None;
            }
            Action::QueueClick(i, ctrl, shift) => {
                self.queue_cursor = Some(i);
                match (ctrl, shift, self.queue_anchor) {
                    (_, true, Some(a)) => {
                        let range: BTreeSet<usize> = (a.min(i)..=a.max(i)).collect();
                        if ctrl {
                            self.queue_sel.extend(range);
                        } else {
                            self.queue_sel = range;
                        }
                    }
                    (true, _, _) => {
                        if !self.queue_sel.remove(&i) {
                            self.queue_sel.insert(i);
                        }
                        self.queue_anchor = Some(i);
                    }
                    _ => {
                        self.queue_sel = BTreeSet::from([i]);
                        self.queue_anchor = Some(i);
                    }
                }
            }
            Action::QueueMove(delta, extend) => {
                let n = self.queue.len();
                if n == 0 {
                    return;
                }
                // The moving end: the last row touched, else the playing track, else the top.
                let from = self.queue_cursor.or(self.queue_anchor).or(self.current);
                let to = match from {
                    Some(f) => (f as i64 + delta as i64).clamp(0, n as i64 - 1) as usize,
                    None => 0,
                };
                if extend {
                    let a = self.queue_anchor.unwrap_or(to);
                    self.queue_sel = (a.min(to)..=a.max(to)).collect();
                    self.queue_anchor = Some(a);
                } else {
                    self.queue_sel = BTreeSet::from([to]);
                    self.queue_anchor = Some(to);
                }
                self.queue_cursor = Some(to);
                self.queue_scroll_to = Some(to);
            }
            Action::QueuePlay(i) => self.play_or_skip(Some(i)),
            Action::QueueReorder(rows, before) => {
                let Some(map) = reorder(&mut self.queue, &rows, before) else { return };
                let m = |i: usize| map.get(i).copied().unwrap_or(i);
                self.current = self.current.map(m);
                self.queue_sel = rows.iter().map(|&i| m(i)).collect();
                self.queue_anchor = self.queue_sel.first().copied();
                self.queue_cursor = self.queue_sel.last().copied();
                self.played = self.played.iter().map(|&i| m(i)).collect();
                self.history = self.history.iter().map(|&i| m(i)).collect();
                self.queue_touched();
            }
            Action::QueueRemove(i) => {
                // Right-click "remove" on a selected row removes the whole selection.
                if !self.queue_sel.contains(&i) {
                    self.queue_sel = BTreeSet::from([i]);
                }
                self.apply(Action::QueueRemoveSelected);
            }
            Action::QueueRemoveSelected => {
                // Destructive actions just happen — no confirmation.
                let sel: Vec<usize> = self.queue_sel.iter().rev().copied().collect();
                for i in sel {
                    if i >= self.queue.len() {
                        continue;
                    }
                    self.queue.remove(i);
                    match self.current {
                        Some(c) if c == i => {
                            self.stop_audio();
                            self.current = None;
                        }
                        Some(c) if c > i => self.current = Some(c - 1),
                        _ => {}
                    }
                }
                self.queue_sel.clear();
                self.queue_anchor = None;
                self.queue_cursor = None;
                self.queue_scroll_to = None;
                self.reset_order();
                self.queue_touched();
            }
            Action::QueueClear => {
                self.stop_audio();
                self.queue.clear();
                self.queue_sel.clear();
                self.queue_anchor = None;
                self.queue_cursor = None;
                self.reset_order();
                self.current = None;
                self.resume_at = None;
                self.queue_touched();
            }
            Action::Toggle => {
                if self.has_track() {
                    if let Some(a) = &self.audio {
                        a.toggle_pause();
                    }
                    self.queue_touched();
                } else if self.track_loading {
                } else if let Some(i) = self.current {
                    // Restored or stopped: start the current track (resuming if known).
                    let resume = self.resume_at;
                    self.play_or_skip(Some(i));
                    self.resume_at = resume;
                } else if !self.queue.is_empty() {
                    let first = self.next_index(None, false);
                    self.play_or_skip(first);
                }
            }
            Action::Next => {
                let next = self.next_index(self.current, false);
                self.play_or_skip(next);
            }
            Action::Prev => {
                if self.position() > 3.0 {
                    self.apply(Action::Seek(0.0));
                } else if self.shuffle {
                    self.history.pop();
                    if let Some(&p) = self.history.last() {
                        self.play_or_skip(Some(p));
                    }
                } else if let Some(i) = self.current.filter(|i| *i > 0) {
                    self.play_or_skip(Some(i - 1));
                }
            }
            Action::Seek(p) => {
                let p = p.clamp(0.0, self.duration().max(0.0));
                if self.has_track() && !self.track_loading {
                    if let Some(a) = &self.audio {
                        a.seek(Duration::from_secs_f64(p));
                    }
                } else if self.current.is_some() {
                    self.resume_at = Some(p);
                }
                self.queue_touched();
            }
            Action::Volume(v) => {
                self.volume = v;
                if let Some(a) = &mut self.audio {
                    a.set_volume(v);
                }
                self.cfg.volume = v;
            }
            Action::ToggleShuffle => {
                self.shuffle = !self.shuffle;
                self.played = self.current.into_iter().collect();
                self.queue_touched();
            }
            Action::CycleRepeat => {
                self.repeat = self.repeat.next();
                self.queue_touched();
            }
            Action::SetTab(t) => {
                self.tab = t;
                self.ensure_tab_loaded();
            }
            Action::Search => {
                self.last_query = self.query.trim().to_string();
                if self.last_query.is_empty() {
                    return;
                }
                self.tab = Tab::Search;
                let Some(b) = self.backend.clone() else { return };
                self.search = Load::Loading;
                let (g, q) = (self.epoch, self.last_query.clone());
                self.spawn(async move { Msg::Search(g, b.search(&q).await) });
            }
            Action::ClearSearch => {
                self.last_query.clear();
                self.query.clear();
                self.search = Load::Idle;
                if self.tab == Tab::Search {
                    self.tab = Tab::Files;
                }
            }
            Action::Connect(name) => {
                let Some(srv) = self.cfg.server(&name).cloned() else {
                    self.error(format!("no server named '{name}'"));
                    return;
                };
                if self.active.is_some() {
                    self.save_queue(true);
                }
                self.stop_audio();
                self.conn = srv.prefer;
                self.active = Some(name);
                self.connect(srv);
            }
            Action::SetConn(p) => {
                self.conn = p;
                if let Some(srv) = self.active.as_ref().and_then(|n| self.cfg.server(n)).cloned() {
                    self.save_queue(true);
                    self.stop_audio();
                    self.connect(srv);
                }
            }
            Action::SaveAsPlaylist => {
                let name = self.playlist_name.trim().to_string();
                if name.is_empty() {
                    self.error("playlist needs a name");
                    return;
                }
                self.playlist_name.clear();
                self.save_playlist(None, name);
            }
            Action::OverwritePlaylist(id, name) => self.save_playlist(Some(id), name),
            Action::ToggleLog => {
                self.show_log = !self.show_log;
                self.unseen_errors = 0;
            }
            Action::OpenSettings(tab) => {
                self.show_settings = true;
                self.settings_tab = tab;
                if tab == SettingsTab::Servers {
                    if let Some(i) = self.active.as_ref().and_then(|a| self.cfg.servers.iter().position(|s| &s.name == a)) {
                        self.server_sel = i;
                    }
                }
                self.refresh_cache_stats();
            }
            Action::CloseSettings => {
                self.show_settings = false;
                self.capturing = None;
            }
            Action::AddServer => {
                let name = format!("server{}", self.cfg.servers.len() + 1);
                self.cfg.servers.push(config::ServerConfig::named(name));
                self.server_sel = self.cfg.servers.len() - 1;
            }
            Action::DeleteServer(i) => {
                if i < self.cfg.servers.len() {
                    let name = self.cfg.servers.remove(i).name;
                    self.server_sel = self.server_sel.min(self.cfg.servers.len().saturating_sub(1));
                    if self.cfg.default_server == name {
                        self.cfg.default_server.clear();
                    }
                    self.info(format!("deleted server '{name}'"));
                }
            }
            Action::TestServer(i) => {
                if let Some(srv) = self.cfg.servers.get(i).cloned() {
                    let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                    self.rt.spawn(async move {
                        for (err, line) in net::test(srv).await {
                            let _ = tx.send(Msg::Log(err, line));
                        }
                        ctx.request_repaint();
                    });
                    self.show_log = true;
                    self.unseen_errors = 0;
                }
            }
            Action::SetPreset(id) => {
                if let Some(p) = theme::preset(&id) {
                    self.cfg.theme = ThemeConfig { opacity: self.cfg.theme.opacity, ..p };
                }
            }
            Action::ResetTheme => {
                if let Some(p) = theme::preset(&self.cfg.theme.preset) {
                    self.cfg.theme = ThemeConfig { opacity: self.cfg.theme.opacity, ..p };
                }
            }
        }
    }

    fn connect(&mut self, srv: config::ServerConfig) {
        self.epoch += 1;
        self.connecting = true;
        self.backend = None;
        self.link = Link::Offline;
        self.url.clear();
        self.queue.clear();
        self.current = None;
        self.reset_browse();
        let (g, prefer, db) = (self.epoch, self.conn, self.db.clone());
        self.info(format!("connecting to {} ({})…", srv.name, prefer.label()));
        self.spawn(async move {
            let name = srv.name.clone();
            let conn = net::connect(srv, prefer).await;
            let (cached, (queue, state)) = match db {
                Some(db) => tokio::task::spawn_blocking(move || {
                    (db.cached_songs(&name).unwrap_or_default(), db.load_queue(&name).unwrap_or_default())
                })
                .await
                .unwrap_or_default(),
                None => Default::default(),
            };
            Msg::Connected(g, Box::new(conn), cached, queue, state)
        });
    }

    fn save_playlist(&mut self, id: Option<String>, name: String) {
        let Some(c) = self.backend.as_ref().and_then(|b| b.client.clone()) else {
            self.error("saving a playlist needs a connection");
            return;
        };
        let ids: Vec<String> = self.queue.iter().map(|s| s.id.clone()).collect();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.rt.spawn(async move {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            let r = match &id {
                // createPlaylist with an id replaces that playlist's songs.
                Some(id) => c.create_playlist(Some(id), None, &refs).await,
                None => c.create_playlist(None, Some(&name), &refs).await,
            };
            let verb = if id.is_some() { "overwrote" } else { "created" };
            let _ = tx.send(match r {
                Ok(_) => Msg::Log(false, format!("{verb} playlist '{name}' ({} tracks)", ids.len())),
                Err(e) => Msg::Log(true, format!("playlist '{name}': {e}")),
            });
            let _ = tx.send(Msg::PlaylistsChanged);
            ctx.request_repaint();
        });
    }
}

fn decode_image(bytes: &[u8]) -> Res<egui::ColorImage> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("cover: {e}"))?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// Human-readable byte count.
fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1_000_000.0),
        b if b >= 1_000 => format!("{} KB", b / 1_000),
        b => format!("{b} B"),
    }
}

fn load<T>(r: Res<T>) -> Load<T> {
    match r {
        Ok(v) => Load::Ready(v),
        Err(e) => Load::Failed(e),
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m);
        }
        self.tick_playback();
        self.sync_tray(ctx);

        // Debounced writes: queue/state after 1 s, position every 10 s while playing,
        // config 500 ms after the last change.
        if self.queue_changed.is_some_and(|t| t.elapsed() > Duration::from_secs(1))
            || (self.playing() && self.last_state_save.elapsed() > Duration::from_secs(10))
        {
            self.save_queue(false);
        }
        if self.cfg != self.saved_cfg {
            let t = *self.cfg_changed.get_or_insert_with(Instant::now);
            if t.elapsed() > Duration::from_millis(500) {
                self.save_config();
            } else {
                ctx.request_repaint_after(Duration::from_millis(550));
            }
        }

        if self.current.is_some() || self.connecting || self.queue_changed.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    /// Clear to nothing so `theme.opacity` shows the desktop through the panels.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_queue(true);
        if self.cfg != self.saved_cfg {
            self.save_config();
        }
    }
}

/// Most Files-filter matches shown at once.
pub(super) const FILE_HITS_LIMIT: usize = 2000;

fn sort_playlists(mut v: Vec<Playlist>) -> Vec<Playlist> {
    v.sort_by_cached_key(|p| p.name.to_lowercase());
    v
}

/// Move the items at `rows` (keeping their order) to just before index `before`
/// (an index in the list as it is now; `len` means the end). Returns each old
/// index's new index, or None when nothing moves.
fn reorder<T>(v: &mut Vec<T>, rows: &BTreeSet<usize>, before: usize) -> Option<Vec<usize>> {
    let n = v.len();
    let rows: Vec<usize> = rows.iter().copied().filter(|&i| i < n).collect();
    if rows.is_empty() {
        return None;
    }
    let before = before.min(n);
    let moving: HashSet<usize> = rows.iter().copied().collect();
    let mut order: Vec<usize> = (0..n).filter(|i| !moving.contains(i)).collect();
    let at = before - rows.iter().filter(|&&i| i < before).count();
    order.splice(at..at, rows.iter().copied());
    if order.iter().enumerate().all(|(new, &old)| new == old) {
        return None;
    }
    let mut map = vec![0; n];
    for (new, &old) in order.iter().enumerate() {
        map[old] = new;
    }
    let mut old: Vec<Option<T>> = v.drain(..).map(Some).collect();
    v.extend(order.iter().map(|&i| old[i].take().expect("each index once")));
    Some(map)
}

#[cfg(test)]
mod reorder_tests {
    use super::*;

    fn run(rows: &[usize], before: usize) -> (Vec<char>, Option<Vec<usize>>) {
        let mut v: Vec<char> = "abcde".chars().collect();
        let map = reorder(&mut v, &rows.iter().copied().collect(), before);
        (v, map)
    }

    #[test]
    fn moves_down_up_and_to_ends() {
        assert_eq!(run(&[0], 3).0, "bcade".chars().collect::<Vec<_>>());
        assert_eq!(run(&[3], 1).0, "adbce".chars().collect::<Vec<_>>());
        assert_eq!(run(&[1, 3], 5).0, "acebd".chars().collect::<Vec<_>>());
        assert_eq!(run(&[2, 4], 0).0, "ceabd".chars().collect::<Vec<_>>());
        // Non-adjacent rows dropped between them close up around the target.
        assert_eq!(run(&[0, 4], 2).0, "baecd".chars().collect::<Vec<_>>());
    }

    #[test]
    fn map_follows_items() {
        let (v, map) = run(&[0], 3);
        let map = map.unwrap();
        let orig: Vec<char> = "abcde".chars().collect();
        for (old, &new) in map.iter().enumerate() {
            assert_eq!(v[new], orig[old]);
        }
    }

    #[test]
    fn dropping_in_place_is_a_no_op() {
        assert_eq!(run(&[2], 2).1, None);
        assert_eq!(run(&[2], 3).1, None);
        assert_eq!(run(&[1, 2], 1).1, None);
        assert_eq!(run(&[9], 0).1, None);
    }
}
