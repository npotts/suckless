mod plot;
mod send;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{self, Color32, Key, RichText, TextStyle};
use egui_extras::{Column, TableBuilder};

use crate::config::{self, BottomTab, Config, Profile, Subscription, Tab};
use crate::ansi;
use crate::decode::{Palette, topic_matches, validate_filter};
use crate::dialog::{self, ConnDialog, DialogEvent};
use crate::format;
use crate::log::{Level, Log};
use crate::mqtt::{Connection, Envelope, Event, Message, Protocol};
use crate::export;
use crate::filter::{self, Filtered};
use crate::series::Series;
use crate::store::Store;
use crate::stream::{Line, TextStream};
use crate::textview::{self, LineSelection};
use crate::keys::{self, Action};
use crate::{icons, theme};
use crate::viewer::{PayloadView, Save};
use send::SendState;

const MAX_DRAIN_PER_FRAME: usize = 200_000;
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// Height of the custom title bar.
const TITLE_BAR_HEIGHT: f32 = 30.0;
/// Messages held while paused; beyond this they are dropped (and counted).
const PAUSE_QUEUE_LIMIT: usize = 200_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
}

/// A line for the log from a background task.
type Note = (Level, String);

/// Which topic filters each view takes messages from.
struct Routes {
    monitor: Vec<String>,
    watch: Option<String>,
    stream: Option<String>,
    plot: Option<String>,
}

/// The Watch, Text Stream and Plot tabs each follow one topic filter of their own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Plane {
    Watch,
    Stream,
    Plot,
}

impl Plane {
    fn of(tab: Tab) -> Option<Plane> {
        match tab {
            Tab::Monitor => None,
            Tab::Watch => Some(Plane::Watch),
            Tab::Stream => Some(Plane::Stream),
            Tab::Plot => Some(Plane::Plot),
        }
    }
}

/// The tabs, in order, with their icons and names.
const TABS: [(Tab, &str, &str); 4] = [
    (Tab::Monitor, icons::OBSERVE, "Observe"),
    (Tab::Watch, icons::MONITOR, "Monitor Topic"),
    (Tab::Stream, icons::STREAM, "Text Stream"),
    (Tab::Plot, icons::PLOT, "Plot"),
];

/// A topic filter field: typed into, or picked from the subscriptions.
#[derive(Default)]
struct TopicField {
    input: String,
    editing: bool,
    /// Rejected input stays in the field with this shown under it.
    error: Option<String>,
}

/// Something picked in the message table (click or right-click menu).
enum RowAction {
    Select(u64),
    CopyTopic(u64),
    CopyText(u64),
    CopyHex(u64),
    Save(u64, Save),
    ShowIn(Tab, String),
    /// Filter the table to this topic, or leave it out.
    OnlyTopic(String),
    HideTopic(String),
}

const FILTER_HELP: &str = "Space-separated terms; a message must match all of them.\n\
    word — topic or payload contains it (any case)\n\
    topic:sensors/+/temp — topic matches this MQTT filter (exact without + or #)\n\
    payload:offline — payload contains it\n\
    /regex/ — a regex; also topic:/regex/ and payload:/regex/\n\
    -term — leave out what the term matches\n\
    \"two words\" — quotes keep spaces in one term\n\n\
    Payloads are searched in their first 64 KiB; binary ones only match on topic.\n\
    Right-click a row for Only this topic / Hide this topic.";

pub struct App {
    config: Config,
    /// The config as last loaded or saved; any difference means unsaved edits.
    saved_config: Config,
    config_path: Option<PathBuf>,
    dirty_since: Option<Instant>,
    last_save_error: Option<String>,
    /// Index of the selected (and, when connected, in-use) connection.
    active: usize,
    dialog: ConnDialog,
    new_sub: String,
    new_sub_qos: u8,

    conn: Option<Connection>,
    generation: u64,
    state: State,
    /// Topic filter -> QoS as last sent to the broker; `None` until connected.
    applied_subs: Option<HashMap<String, u8>>,
    tx: Sender<Envelope>,
    rx: Receiver<Envelope>,

    store: Store,
    /// The Observe table's rows, as its filter leaves them.
    filtered: Filtered,
    selected: Option<u64>,
    autoscroll: bool,
    selected_view: PayloadView,

    /// Newest message for the Watch tab's subscription, kept apart from the
    /// Monitor store, numbered by `watch_count` for the viewer's cache.
    watch_msg: Option<(u64, Message)>,
    watch_count: u64,
    watch_view: PayloadView,
    watch_field: TopicField,

    stream: TextStream,
    stream_field: TopicField,
    stream_follow: bool,
    stream_lines: LineSelection,

    /// Pause holds incoming messages here instead of showing them.
    paused: bool,
    paused_queue: VecDeque<Message>,
    paused_dropped: u64,
    send: SendState,
    plot: Series,
    plot_field: TopicField,
    /// The app icon, for the custom title bar.
    app_icon: egui::TextureHandle,
    /// A text field had the keyboard focus at the end of the last frame.
    was_typing: bool,
    /// Whether the window has the system's title bar (the custom one's off).
    window_decorated: bool,
    /// The theme and opacity last applied, to reapply on change.
    applied_look: (String, f32),
    /// Results of background saves, for the log.
    notes: (Sender<Note>, Receiver<Note>),

    log: Log,

    total_received: u64,
    rate: f64,
    rate_count: u64,
    rate_since: Instant,
}

impl App {
    /// `arg` is an optional connection name or `host[:port]` from the command
    /// line; when given, the app connects right away.
    #[cfg(test)]
    pub fn with_config_path(cc: &eframe::CreationContext<'_>, arg: Option<String>, path: Option<PathBuf>) -> Self {
        Self::new(cc, arg, config::load(path))
    }

    /// `loaded` is the config as `config::load` found it (main reads it
    /// first, to set up the window to match).
    pub fn new(cc: &eframe::CreationContext<'_>, arg: Option<String>, loaded: config::Loaded) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut log = Log::new(10_000);
        for (level, text) in loaded.messages {
            log.push(level, text);
        }
        let config = loaded.config;
        if let Err(e) = theme::apply(&cc.egui_ctx, &config) {
            log.push(Level::Error, format!("{e}; using the system theme"));
        }
        let look = (config.ui.theme.clone(), config.ui.opacity);
        let last = config.last_connection.as_ref().and_then(|name| config.connections.iter().position(|p| &p.name == name));
        let active = config.default_index().or(last).unwrap_or(0);
        let mut app = Self {
            saved_config: config.clone(),
            config,
            config_path: loaded.path,
            dirty_since: None,
            last_save_error: None,
            active,
            dialog: ConnDialog::new(),
            new_sub: String::new(),
            new_sub_qos: 0,
            conn: None,
            generation: 0,
            state: State::Disconnected,
            applied_subs: None,
            tx,
            rx,
            store: Store::new(200_000, 512 * 1024 * 1024),
            filtered: Filtered::new(),
            selected: None,
            autoscroll: true,
            selected_view: PayloadView::new("selected"),
            watch_msg: None,
            watch_count: 0,
            watch_view: PayloadView::new("watch").with_details(),
            watch_field: TopicField::default(),
            stream: TextStream::new(100_000),
            stream_field: TopicField::default(),
            stream_follow: true,
            stream_lines: LineSelection::default(),
            paused: false,
            paused_queue: VecDeque::new(),
            paused_dropped: 0,
            notes: mpsc::channel(),
            applied_look: look,
            window_decorated: true,
            was_typing: false,
            app_icon: load_app_icon(&cc.egui_ctx),
            send: SendState::new(),
            plot: Series::new(),
            plot_field: TopicField::default(),
            log,
            total_received: 0,
            rate: 0.0,
            rate_count: 0,
            rate_since: Instant::now(),
        };
        app.window_decorated = !app.config.ui.custom_title_bar;
        if let Some(arg) = arg {
            app.open_from_arg(&arg, &cc.egui_ctx);
        } else if app.config.default_index() == Some(active) && app.profile().auto_connect {
            app.log.push(Level::Info, format!("auto-connecting to default connection '{}'", app.profile().name));
            app.connect(&cc.egui_ctx);
        }
        app
    }

    fn open_from_arg(&mut self, arg: &str, ctx: &egui::Context) {
        if let Some(i) = self.config.connections.iter().position(|p| p.name == arg) {
            self.active = i;
        } else {
            let (host, port) = match arg.rsplit_once(':') {
                Some((h, p)) => match p.parse::<u16>() {
                    Ok(port) => (h, port),
                    Err(_) => {
                        self.log.push(Level::Error, format!("'{arg}' is not a connection name or host:port"));
                        return;
                    }
                },
                None => (arg, 1883),
            };
            let existing = self.config.connections.iter().position(|p| p.broker.host == host && p.broker.port == port);
            self.active = existing.unwrap_or_else(|| {
                let mut profile = Profile::new(&format!("{host}:{port}"));
                profile.broker.host = host.to_string();
                profile.broker.port = port;
                self.config.connections.push(profile);
                self.log.push(Level::Info, format!("added connection '{host}:{port}'"));
                self.config.connections.len() - 1
            });
        }
        self.connect(ctx);
    }

    fn profile(&self) -> &Profile {
        &self.config.connections[self.active]
    }

    fn connect(&mut self, ctx: &egui::Context) {
        self.disconnect();
        self.generation += 1;
        self.watch_msg = None;
        self.stream.clear();
        self.plot.clear();
        self.config.last_connection = Some(self.profile().name.clone());
        let profile = self.profile();
        let (name, settings) = (profile.name.clone(), profile.broker.clone());
        match Connection::start(self.generation, &settings, self.tx.clone(), ctx.clone()) {
            Ok(conn) => {
                self.log.push(Level::Info, format!("connecting to '{name}' at {}", settings.describe()));
                self.conn = Some(conn);
                self.state = State::Connecting;
            }
            Err(e) => self.log.push(Level::Error, format!("cannot connect to '{name}': {e}")),
        }
    }

    fn disconnect(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.disconnect();
            self.log.push(Level::Info, "disconnected");
        }
        self.state = State::Disconnected;
        self.applied_subs = None;
        // The total counts this connection's messages; a new one starts over.
        self.total_received = 0;
    }

    /// What the broker should be subscribed to: the subscriptions ticked for
    /// Monitor plus those of the Watch and Text Stream tabs and the Send
    /// pane's reply topic, at the highest QoS asked for.
    fn wanted_subs(&self) -> HashMap<String, u8> {
        let profile = self.profile();
        let mut wanted: HashMap<String, u8> = HashMap::new();
        let followed = |t: &String| [&profile.watch, &profile.stream, &profile.plot].iter().any(|f| f.as_ref() == Some(t));
        let watched = profile.subscriptions.iter().filter(|s| followed(&s.topic));
        for sub in profile.subscriptions.iter().filter(|s| s.enabled).chain(watched) {
            let qos = wanted.entry(sub.topic.clone()).or_default();
            *qos = (*qos).max(sub.qos);
        }
        // The Send pane's reply topic, while replies are awaited.
        if let Some(w) = &self.send.waiting {
            let qos = wanted.entry(w.filter.clone()).or_default();
            *qos = (*qos).max(1);
        }
        wanted
    }

    /// Brings the broker in line with `wanted_subs`, however the subscriptions
    /// were edited. Called every frame; cheap when nothing changed.
    fn sync_subscriptions(&mut self) {
        if self.state != State::Connected {
            return;
        }
        let new = self.wanted_subs();
        if self.applied_subs.as_ref() == Some(&new) {
            return;
        }
        let Some(conn) = &self.conn else { return };
        // Right after (re)connecting nothing is subscribed yet.
        let old = self.applied_subs.take().unwrap_or_default();
        for topic in old.keys().filter(|t| !new.contains_key(*t)) {
            match conn.unsubscribe(topic) {
                Ok(()) => self.log.push(Level::Info, format!("unsubscribe '{topic}'")),
                Err(e) => self.log.push(Level::Error, e),
            }
        }
        for (topic, qos) in new.iter().filter(|(t, q)| old.get(*t) != Some(q)) {
            match conn.subscribe(topic, *qos) {
                Ok(()) => self.log.push(Level::Info, format!("subscribe '{topic}' qos {qos}")),
                Err(e) => self.log.push(Level::Error, e),
            }
        }
        self.applied_subs = Some(new);
    }

    /// Picks the Watch tab's subscription; starts it off with the newest
    /// matching message Monitor already has, if any.
    fn set_watch(&mut self, watch: Option<String>) {
        if watch == self.profile().watch {
            return;
        }
        let found = watch.as_ref().and_then(|filter| {
            (0..self.store.len())
                .rev()
                .find_map(|i| self.store.by_index(i).filter(|m| topic_matches(filter, &m.topic)))
                .cloned()
        });
        self.watch_msg = found.map(|m| (self.next_watch_id(), m));
        self.config.connections[self.active].watch = watch;
    }

    /// Picks the Text Stream tab's subscription; starts it off with the text
    /// messages Monitor already has on it.
    fn set_stream(&mut self, stream: Option<String>) {
        if stream == self.profile().stream {
            return;
        }
        self.stream.clear();
        if let Some(filter) = &stream {
            for i in 0..self.store.len() {
                if let Some(m) = self.store.by_index(i).filter(|m| topic_matches(filter, &m.topic)) {
                    self.stream.push(m);
                }
            }
        }
        self.config.connections[self.active].stream = stream;
    }

    fn plane_topic(&self, plane: Plane) -> Option<&String> {
        let profile = self.profile();
        match plane {
            Plane::Watch => profile.watch.as_ref(),
            Plane::Stream => profile.stream.as_ref(),
            Plane::Plot => profile.plot.as_ref(),
        }
    }

    fn set_plane_topic(&mut self, plane: Plane, topic: Option<String>) {
        match plane {
            Plane::Watch => self.set_watch(topic),
            Plane::Stream => self.set_stream(topic),
            Plane::Plot => self.set_plot(topic),
        }
    }

    fn field(&mut self, plane: Plane) -> &mut TopicField {
        match plane {
            Plane::Watch => &mut self.watch_field,
            Plane::Stream => &mut self.stream_field,
            Plane::Plot => &mut self.plot_field,
        }
    }

    /// The Watch and Text Stream subscriptions must still exist in the in-use
    /// connection's list, and what they show must match them (connections
    /// can switch).
    fn tidy_planes(&mut self) {
        let profile = &mut self.config.connections[self.active];
        let subs = &profile.subscriptions;
        for topic in [&mut profile.watch, &mut profile.stream, &mut profile.plot] {
            if topic.as_ref().is_some_and(|t| !subs.iter().any(|s| &s.topic == t)) {
                *topic = None;
            }
        }
        let shows = |filter: &Option<String>, m: &Message| filter.as_ref().is_some_and(|f| topic_matches(f, &m.topic));
        if self.watch_msg.as_ref().is_some_and(|(_, m)| !shows(&profile.watch, m)) {
            self.watch_msg = None;
        }
        if self.stream.last.as_ref().is_some_and(|m| !shows(&profile.stream, m)) {
            self.stream.clear();
        }
        if profile.plot.is_none() && !self.plot.lines.is_empty() {
            self.plot.clear();
        }
    }

    fn next_watch_id(&mut self) -> u64 {
        self.watch_count += 1;
        self.watch_count
    }

    /// Hands a message to each view whose subscription it matches.
    fn take_message(&mut self, msg: Message, routes: &Routes) {
        self.send.offer(&msg);
        if routes.watch.as_ref().is_some_and(|w| topic_matches(w, &msg.topic)) {
            let id = self.next_watch_id();
            self.watch_msg = Some((id, msg.clone()));
        }
        if routes.stream.as_ref().is_some_and(|s| topic_matches(s, &msg.topic)) {
            self.stream.push(&msg);
        }
        if routes.plot.as_ref().is_some_and(|p| topic_matches(p, &msg.topic)) {
            self.plot.push(&msg);
        }
        if routes.monitor.iter().any(|f| topic_matches(f, &msg.topic)) {
            self.store.push(msg);
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok((level, text)) = self.notes.1.try_recv() {
            self.log.push(level, text);
        }
        let mut drained = 0;
        let profile = &self.config.connections[self.active];
        // Messages also arrive for the Watch and Text Stream subscriptions;
        // Monitor only takes those matching its own ticked subscriptions.
        let routes = Routes {
            monitor: profile.subscriptions.iter().filter(|s| s.enabled).map(|s| s.topic.clone()).collect(),
            watch: profile.watch.clone(),
            stream: profile.stream.clone(),
            plot: profile.plot.clone(),
        };
        // After a pause, catch up on what was held first.
        while !self.paused && drained < MAX_DRAIN_PER_FRAME {
            let Some(msg) = self.paused_queue.pop_front() else { break };
            drained += 1;
            self.take_message(msg, &routes);
        }
        while drained < MAX_DRAIN_PER_FRAME {
            let Ok(env) = self.rx.try_recv() else { break };
            drained += 1;
            if env.generation != self.generation {
                continue;
            }
            match env.event {
                Event::Message(msg) => {
                    self.total_received += 1;
                    self.rate_count += 1;
                    if !self.paused {
                        self.take_message(msg, &routes);
                    } else if self.paused_queue.len() < PAUSE_QUEUE_LIMIT {
                        self.paused_queue.push_back(msg);
                    } else {
                        self.paused_dropped += 1;
                    }
                }
                Event::Connected { session_present } => {
                    self.state = State::Connected;
                    self.applied_subs = None;
                    self.log.push(Level::Info, format!("connected (session present: {session_present})"));
                    self.sync_subscriptions();
                }
                Event::ConnectionLost { reason, retry_in } => {
                    self.state = State::Reconnecting;
                    self.applied_subs = None;
                    self.log.push(Level::Error, format!("connection: {reason}; retrying in {}s", retry_in.as_secs()));
                }
                Event::Stopped => {
                    self.state = State::Disconnected;
                    self.conn = None;
                }
                Event::Log(level, text) => self.log.push(level, text),
            }
        }
        if drained == MAX_DRAIN_PER_FRAME {
            ctx.request_repaint();
        }

        let elapsed = self.rate_since.elapsed();
        if elapsed >= Duration::from_secs(1) {
            self.rate = self.rate_count as f64 / elapsed.as_secs_f64();
            self.rate_count = 0;
            self.rate_since = Instant::now();
        }
        if self.rate > 0.0 || self.rate_count > 0 {
            // Keep the msg/s readout honest when traffic stops.
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn save_config_if_due(&mut self, ctx: &egui::Context, force: bool) {
        let Some(since) = self.dirty_since else { return };
        if !force && since.elapsed() < SAVE_DELAY {
            ctx.request_repaint_after(SAVE_DELAY);
            return;
        }
        self.dirty_since = None;
        let Some(path) = &self.config_path else { return };
        match config::save(&self.config, path) {
            Ok(()) => {
                self.last_save_error = None;
                self.saved_config = self.config.clone();
            }
            Err(e) => {
                // Log each distinct failure once, not on every save attempt.
                if self.last_save_error.as_ref() != Some(&e) {
                    self.log.push(Level::Error, e.clone());
                    self.last_save_error = Some(e);
                }
            }
        }
    }

    /// Whether `action`'s shortcut was pressed (and takes it, so nothing
    /// else acts on it).
    fn pressed(&self, ctx: &egui::Context, action: Action) -> bool {
        let Some(shortcut) = self.config.keys.shortcut(action) else { return false };
        // Plain keys (Escape, letters) belong to a text field being typed in.
        // (As of last frame: egui drops the focus on Escape before we look.)
        if self.was_typing && !keys::works_while_typing(&shortcut) {
            return false;
        }
        // Escape closes an open drop-down or menu first.
        if shortcut.logical_key == Key::Escape && ctx.any_popup_open() {
            return false;
        }
        ctx.input_mut(|i| i.consume_shortcut(&shortcut))
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Clear if self.dialog.open => self.dialog.open = false,
            Action::Clear => self.clear_current(),
            Action::TogglePane => self.toggle_log(),
            Action::ToggleProps => self.toggle_props(),
            Action::Pause => self.paused = !self.paused,
            Action::Connect if self.conn.is_some() => self.disconnect(),
            Action::Connect => self.connect(ctx),
            Action::Settings => self.open_dialog(),
            Action::TabObserve => self.config.ui.tab = Tab::Monitor,
            Action::TabMonitor => self.config.ui.tab = Tab::Watch,
            Action::TabStream => self.config.ui.tab = Tab::Stream,
            Action::TabPlot => self.config.ui.tab = Tab::Plot,
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Clears what the current tab shows, the messages held while paused,
    /// and the visible bottom pane (the log, or the Send pane's replies).
    fn clear_current(&mut self) {
        self.paused_queue.clear();
        self.paused_dropped = 0;
        match self.config.ui.tab {
            Tab::Monitor => {
                self.store.clear();
                self.selected = None;
            }
            Tab::Watch => self.watch_msg = None,
            Tab::Stream => {
                self.stream.clear();
                self.stream_lines.clear();
            }
            Tab::Plot => self.plot.clear(),
        }
        if self.config.ui.show_log {
            match self.config.ui.bottom {
                BottomTab::Log => self.log.clear(),
                BottomTab::Send => self.send.clear_replies(),
            }
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) -> Option<usize> {
        // While Settings records a new shortcut, keys go to it.
        if !self.dialog.is_recording() {
            for action in Action::ALL {
                if self.pressed(ctx, action) {
                    self.run(ctx, action);
                }
            }
        }
        let monitor = self.config.ui.tab == Tab::Monitor;
        let rows = self.filtered.len(&self.store);
        if !monitor || ctx.memory(|m| m.focused().is_some()) || rows == 0 {
            return None;
        }
        let (up, down, home, end) = ctx.input(|i| {
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::End),
            )
        });
        // Through the rows shown, which the filter may thin out.
        let last = rows - 1;
        let current = self.selected.and_then(|seq| self.filtered.row(&self.store, seq));
        let target = if home {
            0
        } else if end {
            last
        } else if up {
            current.map_or(last, |r| r.saturating_sub(1))
        } else if down {
            current.map_or(0, |r| (r + 1).min(last))
        } else {
            return None;
        };
        self.selected = self.filtered.seq(&self.store, target);
        self.autoscroll = false;
        Some(target)
    }

    /// A file dropped anywhere on the window becomes the Send pane's payload.
    fn take_dropped_files(&mut self, ctx: &egui::Context) {
        let (hovering, dropped) = ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));
        if hovering {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            let rect = ctx.content_rect();
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(160));
            let font = egui::FontId::proportional(22.0);
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, "Drop to send this file", font, Color32::WHITE);
        }
        if dropped.len() > 1 {
            self.log.push(Level::Warn, format!("{} files dropped; sending takes one, using the first", dropped.len()));
        }
        if let Some(file) = dropped.first() {
            self.load_send_path(file.path().to_path_buf());
        }
    }

    fn toggle_log(&mut self) {
        self.config.ui.show_log = !self.config.ui.show_log;
        if self.config.ui.show_log {
            self.log.unseen = 0;
        }
    }

    /// Whether the in-use connection speaks MQTT 5 (the properties pane needs it).
    fn is_v5(&self) -> bool {
        self.profile().broker.protocol == Protocol::V5
    }

    fn toggle_props(&mut self) {
        if self.is_v5() {
            self.config.ui.show_props = !self.config.ui.show_props;
        } else {
            self.log.push(Level::Info, "the MQTT 5 properties pane needs an MQTT 5 connection");
        }
    }

    /// The message the current tab is showing, if any.
    fn shown_message(&self) -> Option<&Message> {
        match self.config.ui.tab {
            Tab::Monitor => self.selected.and_then(|seq| self.store.by_seq(seq)),
            Tab::Watch => self.watch_msg.as_ref().map(|(_, m)| m),
            Tab::Stream => self.stream.last.as_ref(),
            Tab::Plot => None,
        }
    }

    /// The floating MQTT 5 properties pane: those of the message the current
    /// tab shows. Only on MQTT 5 connections.
    fn props_pane(&mut self, ctx: &egui::Context) {
        if !(self.config.ui.show_props && self.is_v5()) {
            return;
        }
        let mut open = true;
        let title = format!("MQTT 5 properties ({})", self.config.keys.text(Action::ToggleProps));
        egui::Window::new(icons::label(ctx, icons::PROPS, &title))
            .id(egui::Id::unique("props_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([380.0, 300.0])
            .show(ctx, |ui| match self.shown_message() {
                Some(msg) => {
                    ui.add(egui::Label::new(RichText::new(&msg.topic).monospace().strong()).truncate().selectable(true));
                    ui.separator();
                    crate::viewer::properties(ui, msg);
                }
                None if self.config.ui.tab == Tab::Plot => {
                    ui.weak("The Plot tab shows no single message.");
                }
                None => {
                    ui.weak("No message shown in this tab.");
                }
            });
        if !open {
            self.config.ui.show_props = false;
        }
    }

    /// The bar across the top: everything about the connection, then View.
    /// With the custom title bar on, it is also the window's title bar: icon
    /// and name first, window buttons last, and dragging it moves the window.
    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let custom = self.config.ui.custom_title_bar;
        if custom {
            // Registered before the items, so they take clicks over it.
            let bar = ui.interact(ui.max_rect(), egui::Id::unique("title_bar_drag"), egui::Sense::click_and_drag());
            let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
            if bar.double_clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            } else if bar.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }
        egui::MenuBar::new().ui(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            if custom {
                ui.add(egui::Image::new((self.app_icon.id(), egui::vec2(18.0, 18.0))));
                ui.strong("sucklessMqtt");
                ui.weak(egui::RichText::new(crate::VERSION).small());
                ui.separator();
            }
            let settings = ui.button(icons::label(ui.ctx(), icons::SETTINGS, "Settings…"));
            if settings.on_hover_text(self.config.keys.text(Action::Settings)).clicked() {
                self.open_dialog();
            }
            let mut picked = None;
            egui::ComboBox::from_id_salt("active_conn")
                .width(220.0)
                .selected_text(&self.profile().name)
                .show_ui(ui, |ui| {
                    for (i, p) in self.config.connections.iter().enumerate() {
                        if ui.selectable_label(i == self.active, &p.name).clicked() {
                            picked = Some(i);
                        }
                    }
                })
                .response
                .on_hover_text(self.profile().broker.describe())
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, "Connection"));
            if let Some(i) = picked.filter(|i| *i != self.active) {
                self.active = i;
                self.config.last_connection = Some(self.profile().name.clone());
                if self.conn.is_some() {
                    self.connect(ui.ctx());
                }
            }
            if self.conn.is_none() {
                let connect = ui.button(icons::label(ui.ctx(), icons::CONNECT, "Connect"));
                if connect.on_hover_text(self.config.keys.text(Action::Connect)).clicked() {
                    self.connect(ui.ctx());
                }
            } else if ui
                .button(icons::label(ui.ctx(), icons::DISCONNECT, "Disconnect"))
                .on_hover_text(self.config.keys.text(Action::Connect))
                .clicked()
            {
                self.disconnect();
            }
            let label = if self.paused {
                RichText::new(icons::label(ui.ctx(), icons::PAUSE, "Paused")).color(ui.visuals().warn_fg_color)
            } else {
                RichText::new(icons::label(ui.ctx(), icons::PAUSE, "Pause"))
            };
            ui.toggle_value(&mut self.paused, label)
                .on_hover_text(format!(
                    "Hold incoming messages without showing them; release to catch up ({})",
                    self.config.keys.text(Action::Pause)
                ));
            ui.menu_button(icons::label(ui.ctx(), icons::VIEW, "View"), |ui| {
                ui.menu_button(icons::label(ui.ctx(), icons::APPEARANCE, "Theme"), |ui| {
                    for name in theme::names(&self.config) {
                        ui.selectable_value(&mut self.config.ui.theme, name.clone(), name);
                    }
                });
                ui.checkbox(&mut self.config.ui.icons, "Icons");
                ui.separator();
                let mut show = self.config.ui.show_log;
                let pane = format!("Log / Send pane ({})", self.config.keys.text(Action::TogglePane));
                if ui.checkbox(&mut show, pane).clicked() {
                    self.toggle_log();
                }
                let v5 = self.is_v5();
                let mut show = self.config.ui.show_props && v5;
                let pane = format!("MQTT 5 properties ({})", self.config.keys.text(Action::ToggleProps));
                if ui.add_enabled(v5, egui::Checkbox::new(&mut show, pane)).on_disabled_hover_text("Only on MQTT 5 connections").clicked() {
                    self.toggle_props();
                }
                ui.checkbox(&mut self.autoscroll, "Auto-scroll message list");
                ui.separator();
                let clear = egui::Button::new(icons::label(ui.ctx(), icons::CLEAR, "Clear this tab and the log"))
                    .shortcut_text(self.config.keys.text(Action::Clear));
                if ui.add(clear).clicked() {
                    self.clear_current();
                    ui.close();
                }
                if ui.button(icons::label(ui.ctx(), icons::CLEAR, "Clear messages (all tabs)")).clicked() {
                    self.clear_messages();
                }
                if ui.button(icons::label(ui.ctx(), icons::CLEAR, "Clear log")).clicked() {
                    self.log.clear();
                }
                ui.separator();
                if ui.add(egui::Button::new("Quit").shortcut_text(self.config.keys.text(Action::Quit))).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            if custom {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), window_buttons);
            }
        });
    }

    fn open_dialog(&mut self) {
        self.dialog.open = true;
        self.dialog.page = crate::dialog::Page::Connections;
        self.dialog.selected = self.active;
    }

    fn save(&self, ctx: &egui::Context, what: Save, msg: &Message) {
        let (name, data) = match what {
            Save::Payload => (export::payload_file_name(msg), msg.payload.to_vec()),
            Save::Message => (export::message_file_name(msg), export::message_json(msg)),
        };
        export::save_in_background(ctx, &self.notes.0, name, data);
    }

    fn clear_messages(&mut self) {
        self.store.clear();
        self.selected = None;
        self.watch_msg = None;
        self.stream.clear();
        self.plot.clear();
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (text, color) = match self.state {
                State::Disconnected => ("disconnected", ui.visuals().weak_text_color()),
                State::Connecting => ("connecting…", ui.visuals().warn_fg_color),
                State::Connected => ("connected", Color32::from_rgb(0x2e, 0x9e, 0x44)),
                State::Reconnecting => ("reconnecting…", ui.visuals().error_fg_color),
            };
            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.5, color);
            ui.label(format!("{text}  {}", self.profile().name));
            ui.separator();
            ui.label(format!(
                "Total #{} msgs  ({} held, {})",
                self.total_received,
                self.store.len(),
                format::human_bytes(self.store.bytes())
            ));
            ui.separator();
            ui.label(format!("{:.0} msg/s", self.rate));
            let log_visible = self.config.ui.show_log && self.config.ui.bottom == BottomTab::Log;
            if !log_visible && self.log.unseen > 0 {
                ui.separator();
                let key = self.config.keys.text(Action::TogglePane);
                let label = RichText::new(format!("{} new warnings/errors ({key})", self.log.unseen))
                    .color(ui.visuals().warn_fg_color);
                if ui.add(egui::Label::new(label).sense(egui::Sense::click())).clicked() {
                    self.config.ui.show_log = true;
                    self.config.ui.bottom = BottomTab::Log;
                }
            }
            if self.paused || !self.paused_queue.is_empty() {
                ui.separator();
                let mut text = format!("{} held", self.paused_queue.len());
                if self.paused_dropped > 0 {
                    text += &format!(", {} dropped (queue full)", self.paused_dropped);
                }
                let prefix = if self.paused { "paused: " } else { "catching up: " };
                ui.colored_label(ui.visuals().warn_fg_color, format!("{prefix}{text}"));
            }
            // Right end: the message the current tab is showing.
            if let Some(msg) = self.shown_message() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(format!("Size {}", format::human_bytes(msg.payload.len())));
                    ui.separator();
                    ui.label(format!("R {}", if msg.retain { "yes" } else { "no" }));
                    ui.separator();
                    ui.label(format!("QoS {}", msg.qos));
                });
            }
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        // Long topics truncate rather than widening the panel.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        ui.strong("Subscriptions");
        let profile = &mut self.config.connections[self.active];
        let mut picked = None;
        let mut menu = |ui: &mut egui::Ui, topic: &str| show_in_menu(ui, topic, Tab::Monitor, &mut picked);
        let error = dialog::subscriptions_editor(
            ui,
            &mut profile.subscriptions,
            &mut self.new_sub,
            &mut self.new_sub_qos,
            Some(&mut menu),
        );
        if let Some(e) = error {
            self.log.push(Level::Error, e);
        }
        if let Some((tab, topic)) = picked {
            self.show_topic_in(tab, topic);
        }
    }

    fn message_table(&mut self, ui: &mut egui::Ui, scroll_to: Option<usize>) {
        let row_height = ui.text_style_height(&TextStyle::Monospace) + 2.0;
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .stick_to_bottom(self.autoscroll)
            .animate_scrolling(false)
            .column(Column::initial(100.0).at_least(60.0).clip(true))
            .column(Column::initial(240.0).at_least(60.0).clip(true))
            .column(Column::initial(70.0))
            .column(Column::remainder().clip(true))
            .min_scrolled_height(0.0);
        if let Some(row) = scroll_to {
            table = table.scroll_to_row(row, None);
        }
        let mut action = None;
        table
            .header(row_height, |mut header| {
                for title in ["Time", "Topic", "Size", "Payload"] {
                    header.col(|ui| {
                        ui.strong(title);
                    });
                }
            })
            .body(|body| {
                body.rows(row_height, self.filtered.len(&self.store), |mut row| {
                    let Some(seq) = self.filtered.seq(&self.store, row.index()) else { return };
                    let Some(msg) = self.store.by_seq(seq) else { return };
                    row.set_selected(self.selected == Some(seq));
                    let cells = [
                        msg.time.format("%H:%M:%S%.3f").to_string(),
                        msg.topic.clone(),
                        format::human_bytes(msg.payload.len()),
                        format::preview(&msg.payload, 160),
                    ];
                    for text in cells {
                        row.col(|ui| {
                            // Cell text is selectable for copying; a plain click still picks the row.
                            let resp = ui.add(egui::Label::new(RichText::new(text).monospace()).selectable(true));
                            if resp.clicked() {
                                action = Some(RowAction::Select(seq));
                            }
                            resp.context_menu(|ui| row_menu(ui, seq, &msg.topic, &mut action));
                        });
                    }
                    let resp = row.response();
                    if resp.clicked() {
                        action = Some(RowAction::Select(seq));
                    }
                    resp.context_menu(|ui| row_menu(ui, seq, &msg.topic, &mut action));
                });
            });

        let Some(action) = action else { return };
        let ctx = ui.ctx().clone();
        let msg = |seq| self.store.by_seq(seq);
        match action {
            RowAction::Select(seq) => self.selected = Some(seq),
            RowAction::CopyTopic(seq) => {
                if let Some(m) = msg(seq) {
                    ctx.copy_text(m.topic.clone());
                }
            }
            RowAction::CopyText(seq) => {
                if let Some(m) = msg(seq) {
                    ctx.copy_text(String::from_utf8_lossy(&m.payload).into_owned());
                }
            }
            RowAction::Save(seq, what) => {
                if let Some(m) = msg(seq).cloned() {
                    self.save(&ctx, what, &m);
                }
            }
            RowAction::CopyHex(seq) => {
                if let Some(m) = msg(seq) {
                    ctx.copy_text(m.payload.iter().map(|b| format!("{b:02x}")).collect());
                }
            }
            RowAction::ShowIn(tab, topic) => self.show_topic_in(tab, topic),
            RowAction::OnlyTopic(topic) => self.config.connections[self.active].table_filter = filter::topic_term(&topic),
            RowAction::HideTopic(topic) => {
                let f = &mut self.config.connections[self.active].table_filter;
                let term = format!("-{}", filter::topic_term(&topic));
                *f = if f.trim().is_empty() { term } else { format!("{} {term}", f.trim_end()) };
            }
        }
    }

    /// The query field above the Observe table, with how many rows it leaves.
    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let text = &mut self.config.connections[self.active].table_filter;
            let label = ui.label("Filter");
            let width = (ui.available_width() - 260.0).clamp(160.0, 640.0);
            ui.add(
                egui::TextEdit::singleline(text)
                    .hint_text("word  topic:a/+/b  payload:/regex/  -exclude")
                    .desired_width(width)
                    .font(TextStyle::Monospace),
            )
            .labelled_by(label.id)
            .on_hover_text(FILTER_HELP);
            let clear = egui::Button::new(icons::label(ui.ctx(), icons::CLEAR, "Clear"));
            if ui.add_enabled(!text.is_empty(), clear).on_hover_text("Clear the filter").clicked() {
                text.clear();
            }
            self.filtered.sync(text, &self.store);
            if let Some(e) = &self.filtered.error {
                ui.add(egui::Label::new(RichText::new(e).color(ui.visuals().error_fg_color)).truncate());
            } else if self.filtered.active() {
                ui.weak(format!("showing {} of {}", self.filtered.len(&self.store), self.store.len()));
            }
        });
    }

    fn monitor_tab(&mut self, ui: &mut egui::Ui, scroll_to: Option<usize>) {
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .show(ui, |ui| {
                fixed_pane(ui, "sidebar", |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| self.sidebar(ui));
                });
            });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::Panel::top("filter_bar").show(ui, |ui| self.filter_bar(ui));
            egui::Panel::bottom("viewer")
                .resizable(true)
                .default_size(300.0)
                .min_size(80.0)
                .show(ui, |ui| {
                    let save = fixed_pane(ui, "viewer", |ui| {
                        let msg = self.selected.and_then(|seq| self.store.by_seq(seq).map(|m| (seq, m)));
                        let empty = match self.selected {
                            Some(_) => "That message was dropped from the buffer.",
                            None => "Select a message (click, or arrow keys).",
                        };
                        self.selected_view.show(ui, msg, empty, &self.config.decoders)
                    });
                    if let Some(what) = save
                        && let Some(msg) = self.selected.and_then(|seq| self.store.by_seq(seq))
                    {
                        self.save(ui.ctx(), what, msg);
                    }
                });
            egui::CentralPanel::no_frame().show(ui, |ui| self.message_table(ui, scroll_to));
        });
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        // A rule along the bottom that the selected tab breaks, so it reads
        // as part of the content below. Placed now so the tabs paint over it.
        let rule = ui.painter().add(egui::Shape::Noop);
        let strip = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            ui.add_space(6.0);
            for (tab, icon, label) in TABS {
                let label = icons::label(ui.ctx(), icon, label);
                if tab_button(ui, self.config.ui.tab == tab, &label).clicked() {
                    self.config.ui.tab = tab;
                }
            }
        });
        let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
        let bottom = strip.response.rect.bottom() - stroke.width / 2.0;
        ui.painter().set(rule, egui::Shape::hline(ui.max_rect().x_range(), bottom, stroke));
    }

    /// Follow a typed topic filter, adding it to the connection's list
    /// (unticked, so Monitor is unaffected) when it is new.
    fn topic_typed(&mut self, plane: Plane) {
        let topic = self.field(plane).input.trim().to_string();
        if topic.is_empty() {
            return;
        }
        if let Err(e) = validate_filter(&topic) {
            self.field(plane).error = Some(format!("invalid topic filter '{topic}': {e}"));
            return;
        }
        self.list_topic(&topic);
        self.field(plane).error = None;
        self.set_plane_topic(plane, Some(topic));
    }

    /// Adds a topic filter to the connection's list (unticked, so Observe is
    /// unaffected) if it isn't there yet.
    fn list_topic(&mut self, topic: &str) {
        let subs = &mut self.config.connections[self.active].subscriptions;
        if !subs.iter().any(|s| s.topic == topic) {
            subs.push(Subscription { topic: topic.to_string(), qos: 0, enabled: false });
            self.log.push(Level::Info, format!("added '{topic}' to '{}'", self.profile().name));
        }
    }

    /// Shows a topic (or filter) in another tab, from a right-click menu:
    /// ticks it in Observe, or makes it that tab's topic, and goes there.
    fn show_topic_in(&mut self, tab: Tab, topic: String) {
        if let Err(e) = validate_filter(&topic) {
            self.log.push(Level::Error, format!("invalid topic filter '{topic}': {e}"));
            return;
        }
        self.list_topic(&topic);
        match Plane::of(tab) {
            Some(plane) => {
                *self.field(plane) = TopicField::default();
                self.set_plane_topic(plane, Some(topic));
            }
            None => {
                let subs = &mut self.config.connections[self.active].subscriptions;
                subs.iter_mut().filter(|s| s.topic == topic).for_each(|s| s.enabled = true);
            }
        }
        self.config.ui.tab = tab;
    }

    /// The topic field across the top of the Watch and Text Stream tabs.
    fn topic_bar(&mut self, ui: &mut egui::Ui, plane: Plane) {
        let id = match plane {
            Plane::Watch => "watch_bar",
            Plane::Stream => "stream_bar",
            Plane::Plot => "plot_bar",
        };
        egui::Panel::top(id).show(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            ui.add_space(2.0);
            let mut field = std::mem::take(self.field(plane));
            // Keep rejected text in the field so it can be corrected.
            if !field.editing && field.error.is_none() {
                field.input = self.plane_topic(plane).cloned().unwrap_or_default();
            }
            let mut picked = None;
            let mut typed = false;
            let mut show_in = None;
            dialog::right_to_left_row(ui, |ui| {
                egui::ComboBox::from_id_salt((id, "pick"))
                    .width(0.0)
                    .selected_text("")
                    .show_ui(ui, |ui| {
                        for sub in &self.profile().subscriptions {
                            let current = self.plane_topic(plane) == Some(&sub.topic);
                            if ui.selectable_label(current, RichText::new(&sub.topic).monospace()).clicked() {
                                picked = Some(sub.topic.clone());
                            }
                        }
                    })
                    .response
                    .on_hover_text("Pick from this connection's subscriptions")
                    .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, "Subscriptions"));
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut field.input)
                        .hint_text("topic/filter/# (Enter to follow; new topics join this connection's list)")
                        .desired_width(f32::INFINITY)
                        .font(TextStyle::Monospace),
                );
                field.editing = edit.has_focus();
                typed = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if let Some(topic) = self.plane_topic(plane) {
                    let from = TABS.iter().map(|t| t.0).find(|t| Plane::of(*t) == Some(plane)).unwrap_or_default();
                    edit.context_menu(|ui| show_in_menu(ui, topic, from, &mut show_in));
                }
            });
            *self.field(plane) = field;
            if let Some(topic) = picked {
                self.field(plane).error = None;
                self.set_plane_topic(plane, Some(topic));
            } else if typed {
                self.topic_typed(plane);
            }
            if let Some((tab, topic)) = show_in {
                self.show_topic_in(tab, topic);
            }
            if let Some(err) = &self.field(plane).error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
            ui.add_space(2.0);
        });
    }

    fn watch_tab(&mut self, ui: &mut egui::Ui) {
        self.topic_bar(ui, Plane::Watch);
        egui::CentralPanel::default().show(ui, |ui| {
            let msg = self.watch_msg.as_ref().map(|(id, m)| (*id, m));
            let empty = match &self.profile().watch {
                Some(w) => format!("Waiting for a message on '{w}'."),
                None => "Type a topic filter above, or pick one of this connection's subscriptions.".to_string(),
            };
            if let Some(what) = self.watch_view.show(ui, msg, &empty, &self.config.decoders)
                && let Some((_, msg)) = &self.watch_msg
            {
                self.save(ui.ctx(), what, msg);
            }
        });
    }

    fn stream_tab(&mut self, ui: &mut egui::Ui) {
        self.topic_bar(ui, Plane::Stream);
        egui::Panel::top("stream_tools").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.config.ui.stream_time, "Time");
                ui.checkbox(&mut self.config.ui.stream_topic, "Topic");
                ui.checkbox(&mut self.stream_follow, "Follow");
                if ui.button(icons::label(ui.ctx(), icons::CLEAR, "Clear")).clicked() {
                    self.stream.clear();
                }
                let save = ui.add_enabled(self.stream.len() > 0, egui::Button::new(icons::label(ui.ctx(), icons::SAVE, "Save…")));
                if save.on_hover_text("The stream as plain text, as shown").clicked() {
                    let (time, topic) = (self.config.ui.stream_time, self.config.ui.stream_topic);
                    let mut text: String = (0..self.stream.len())
                        .filter_map(|i| self.stream.line(i))
                        .map(|line| stream_line_text(line, time, topic))
                        .collect::<Vec<_>>()
                        .join("\n");
                    text.push('\n');
                    export::save_in_background(ui.ctx(), &self.notes.0, export::stream_file_name(), text.into_bytes());
                }
                ui.separator();
                let s = &self.stream;
                ui.weak(format!("{} messages, {} lines", s.messages, s.len()));
                if s.skipped > 0 {
                    ui.weak(format!("({} non-text skipped)", s.skipped));
                }
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            if self.stream.len() == 0 {
                ui.weak(match &self.profile().stream {
                    Some(s) => format!("Waiting for text messages on '{s}'."),
                    None => "Type a topic filter above, or pick one of this connection's subscriptions.".to_string(),
                });
                return;
            }
            let dark = ui.visuals().dark_mode;
            let palette = Palette::for_dark_mode(dark);
            let font = TextStyle::Monospace.resolve(ui.style());
            let (show_time, show_topic) = (self.config.ui.stream_time, self.config.ui.stream_topic);
            let stream = &self.stream;
            let paint = |ui: &mut egui::Ui, i: usize| {
                let Some(line) = stream.line(i) else { return };
                let mut job = LayoutJob::default();
                job.wrap.max_width = f32::INFINITY;
                let mut prefix = |text: String, color| job.append(&text, 0.0, TextFormat::simple(font.clone(), color));
                // Continuation lines leave time and topic blank, keeping the text aligned.
                if show_time {
                    let time = line.time.format("%H:%M:%S%.3f  ").to_string();
                    prefix(if line.first { time } else { " ".repeat(14) }, palette.comment);
                }
                if show_topic {
                    let width = line.topic.chars().count() + 2;
                    prefix(if line.first { format!("{}  ", line.topic) } else { " ".repeat(width) }, palette.key);
                }
                ansi::append(&mut job, &line.text, &font, &palette, dark);
                if job.text.is_empty() {
                    job.append(" ", 0.0, TextFormat::simple(font.clone(), palette.text));
                }
                ui.add(egui::Label::new(job).extend().selectable(false));
            };
            let text = |i: usize| stream.line(i).map(|l| stream_line_text(l, show_time, show_topic)).unwrap_or_default();
            let id = ui.make_persistent_id("stream_lines");
            textview::line_view(ui, id, &mut self.stream_lines, stream.len(), self.stream_follow, paint, text);
        });
    }

    /// The bottom pane: Log and Send tabs.
    fn bottom_pane(&mut self, ui: &mut egui::Ui) {
        let tab = self.config.ui.bottom;
        ui.horizontal(|ui| {
            let unseen = if tab == BottomTab::Log { 0 } else { self.log.unseen };
            let log = icons::label(ui.ctx(), icons::LOG, "Log");
            let log = if unseen > 0 { format!("{log} ({unseen})") } else { log };
            ui.selectable_value(&mut self.config.ui.bottom, BottomTab::Log, log);
            ui.selectable_value(&mut self.config.ui.bottom, BottomTab::Send, icons::label(ui.ctx(), icons::SEND, "Send"));
            ui.separator();
            if tab == BottomTab::Log && ui.small_button(icons::label(ui.ctx(), icons::CLEAR, "Clear")).clicked() {
                self.log.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let hide = ui.small_button(icons::label(ui.ctx(), icons::HIDE, "Hide"));
                if hide.on_hover_text(self.config.keys.text(Action::TogglePane)).clicked() {
                    self.toggle_log();
                }
            });
        });
        match tab {
            BottomTab::Log => {
                self.log.unseen = 0;
                self.log_pane(ui);
            }
            BottomTab::Send => self.send_pane(ui),
        }
    }

    fn log_pane(&mut self, ui: &mut egui::Ui) {
        let entries = self.log.entries();
        let row_height = ui.text_style_height(&TextStyle::Monospace);
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show_rows(ui, row_height, entries.len(), |ui, range| {
                for e in entries.range(range) {
                    let color = match e.level {
                        Level::Info => ui.visuals().text_color(),
                        Level::Warn => ui.visuals().warn_fg_color,
                        Level::Error => ui.visuals().error_fg_color,
                    };
                    let line = format!("{}  {:<5}  {}", e.time.format("%H:%M:%S%.3f"), e.level.label(), e.text);
                    ui.add(egui::Label::new(RichText::new(line).monospace().color(color)).selectable(true));
                }
            });
    }
}

fn row_menu(ui: &mut egui::Ui, seq: u64, topic: &str, action: &mut Option<RowAction>) {
    let items = [
        (icons::COPY, "Copy topic", RowAction::CopyTopic as fn(u64) -> RowAction),
        (icons::COPY, "Copy payload as text", RowAction::CopyText),
        (icons::COPY, "Copy payload as hex", RowAction::CopyHex),
        (icons::SAVE, "Save payload…", |seq| RowAction::Save(seq, Save::Payload)),
        (icons::SAVE, "Save message…", |seq| RowAction::Save(seq, Save::Message)),
    ];
    for (icon, label, make) in items {
        if ui.button(icons::label(ui.ctx(), icon, label)).clicked() {
            *action = Some(make(seq));
            ui.close();
        }
    }
    ui.separator();
    if ui.button("Only this topic").on_hover_text("Filter the table to this topic").clicked() {
        *action = Some(RowAction::OnlyTopic(topic.to_string()));
        ui.close();
    }
    if ui.button("Hide this topic").on_hover_text("Add this topic to the filter's exclusions").clicked() {
        *action = Some(RowAction::HideTopic(topic.to_string()));
        ui.close();
    }
    ui.separator();
    let mut picked = None;
    show_in_menu(ui, topic, Tab::Monitor, &mut picked);
    if let Some((tab, topic)) = picked {
        *action = Some(RowAction::ShowIn(tab, topic));
    }
}

/// "Show in <tab>" for each tab but `from`, setting `picked` when one is clicked.
fn show_in_menu(ui: &mut egui::Ui, topic: &str, from: Tab, picked: &mut Option<(Tab, String)>) {
    for (tab, icon, name) in TABS {
        if tab != from && ui.button(icons::label(ui.ctx(), icon, &format!("Show in {name}"))).clicked() {
            *picked = Some((tab, topic.to_string()));
            ui.close();
        }
    }
}

impl eframe::App for App {
    /// See-through when the opacity setting is below 1 (the panels then
    /// paint partly transparent over this).
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.config.ui.opacity < 1.0 { [0.0; 4] } else { visuals.panel_fill.to_normalized_gamma_f32() }
    }

    /// Runs before each `ui`, and also on its own while the window isn't
    /// being painted (e.g. covered, on Wayland). Anything that must keep
    /// going then (taking in messages, repeating sends) goes here, or it
    /// stalls until the next input event.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);
        self.tick_send(ctx);
        self.filtered.sync(&self.config.connections[self.active].table_filter, &self.store);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if (&self.config.ui.theme, self.config.ui.opacity) != (&self.applied_look.0, self.applied_look.1) {
            if let Err(e) = theme::apply(&ctx, &self.config) {
                self.log.push(Level::Error, format!("{e}; using the system theme"));
            }
            self.applied_look = (self.config.ui.theme.clone(), self.config.ui.opacity);
        }
        icons::set_enabled(&ctx, self.config.ui.icons);
        self.take_dropped_files(&ctx);
        let scroll_to = self.handle_keys(&ctx);

        let custom_title = self.config.ui.custom_title_bar;
        if custom_title == self.window_decorated {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(!custom_title));
            self.window_decorated = !custom_title;
        }
        let mut menu = egui::Panel::top("menu");
        if custom_title {
            // A fixed height, so the whole bar can be grabbed to move the window.
            menu = menu.exact_size(TITLE_BAR_HEIGHT);
        }
        menu.show(ui, |ui| self.menu_bar(ui));
        // Tabs sit above the content they switch.
        let tab_frame = egui::Frame::new()
            .fill(tab_shade(ui.visuals(), TabShade::Strip))
            .inner_margin(egui::Margin { left: 0, right: 0, top: 4, bottom: 0 });
        egui::Panel::top("tabs")
            .frame(tab_frame)
            .show_separator_line(false)
            .show(ui, |ui| self.tab_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.config.ui.show_log {
            egui::Panel::bottom("log")
                .resizable(true)
                .default_size(280.0)
                .min_size(60.0)
                .show(ui, |ui| fixed_pane(ui, "log", |ui| self.bottom_pane(ui)));
        }
        match self.config.ui.tab {
            Tab::Monitor => self.monitor_tab(ui, scroll_to),
            Tab::Watch => self.watch_tab(ui),
            Tab::Stream => self.stream_tab(ui),
            Tab::Plot => self.plot_tab(ui),
        }
        self.props_pane(&ctx);

        let events = self.dialog.show(&ctx, &mut self.config, self.conn.is_some().then_some(self.active));
        for event in events {
            match event {
                DialogEvent::Connect(i) => {
                    self.active = i;
                    self.connect(&ctx);
                }
                DialogEvent::Removed(i) => {
                    if self.active > i || self.active >= self.config.connections.len() {
                        self.active = self.active.saturating_sub(1);
                    }
                }
            }
        }

        if custom_title {
            resize_from_edges(&ctx);
        }
        self.was_typing =
            ctx.memory(|m| m.focused()).is_some_and(|id| egui::text_edit::TextEditState::load(&ctx, id).is_some());
        self.tidy_planes();
        self.sync_subscriptions();
        if self.config != self.saved_config && self.dirty_since.is_none() {
            self.dirty_since = Some(Instant::now());
        }
        let closing = ctx.input(|i| i.viewport().close_requested());
        self.save_config_if_due(&ctx, closing);
    }
}

/// A Text Stream line as plain text: what is shown, without colours.
fn stream_line_text(line: &Line, time: bool, topic: bool) -> String {
    let mut out = String::new();
    if time {
        out += &if line.first { line.time.format("%H:%M:%S%.3f  ").to_string() } else { " ".repeat(14) };
    }
    if topic {
        out += &if line.first { format!("{}  ", line.topic) } else { " ".repeat(line.topic.chars().count() + 2) };
    }
    out + &ansi::strip(&line.text)
}

enum TabShade {
    /// Behind the tabs: recessed.
    Strip,
    Idle,
    Hovered,
}

fn load_app_icon(ctx: &egui::Context) -> egui::TextureHandle {
    let png = image::load_from_memory(include_bytes!("../assets/icon-32.png")).expect("bundled icon is a valid PNG");
    let rgba = png.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
    ctx.load_texture("app_icon", image, egui::TextureOptions::LINEAR)
}

/// Paints a window button's symbol into the given square.
type Glyph = dyn Fn(&egui::Painter, egui::Rect, egui::Stroke);

/// Minimise, maximise/restore and close, for the custom title bar (laid out
/// right to left). Drawn as lines rather than glyphs, to stay crisp.
fn window_buttons(ui: &mut egui::Ui) {
    let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    let size = egui::vec2(40.0, ui.available_height());
    let button = |ui: &mut egui::Ui, name: &str, danger: bool, draw: &Glyph| {
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
        let visuals = ui.visuals();
        let mut color = visuals.text_color();
        if response.hovered() {
            let fill = if danger { Color32::from_rgb(0xc4, 0x2b, 0x1c) } else { visuals.widgets.hovered.weak_bg_fill };
            ui.painter().rect_filled(rect, 0.0, fill);
            if danger {
                color = Color32::WHITE;
            }
        }
        let glyph = egui::Rect::from_center_size(rect.center(), egui::vec2(10.0, 10.0));
        draw(ui.painter(), glyph, egui::Stroke::new(1.2, color));
        response.on_hover_text(name).clicked()
    };
    if button(ui, "Close", true, &|p, r, s| {
        p.line_segment([r.left_top(), r.right_bottom()], s);
        p.line_segment([r.right_top(), r.left_bottom()], s);
    }) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
    }
    let (name, draw): (&str, &Glyph) = if maximized {
        ("Restore", &|p, r, s| {
            p.rect_stroke(r.translate(egui::vec2(2.0, -2.0)).shrink(1.0), 0.0, s, egui::StrokeKind::Inside);
            p.rect_stroke(r.translate(egui::vec2(-1.0, 1.0)).shrink(1.0), 0.0, s, egui::StrokeKind::Inside);
        })
    } else {
        ("Maximize", &|p, r, s| {
            p.rect_stroke(r, 0.0, s, egui::StrokeKind::Inside);
        })
    };
    if button(ui, name, false, draw) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    if button(ui, "Minimize", false, &|p, r, s| {
        p.hline(r.x_range(), r.center().y, s);
    }) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

/// Without the system's frame, the window's edges resize it: the cursor
/// shows the direction near an edge, and pressing there starts the resize.
fn resize_from_edges(ctx: &egui::Context) {
    const EDGE: f32 = 5.0;
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let rect = ctx.content_rect();
    let (left, right) = (p.x - rect.left() < EDGE, rect.right() - p.x < EDGE);
    let (top, bottom) = (p.y - rect.top() < EDGE, rect.bottom() - p.y < EDGE);
    use egui::{CursorIcon as C, ResizeDirection as D};
    let (direction, cursor) = match (left, right, top, bottom) {
        (true, _, true, _) => (D::NorthWest, C::ResizeNwSe),
        (_, true, _, true) => (D::SouthEast, C::ResizeNwSe),
        (_, true, true, _) => (D::NorthEast, C::ResizeNeSw),
        (true, _, _, true) => (D::SouthWest, C::ResizeNeSw),
        (true, ..) => (D::West, C::ResizeHorizontal),
        (_, true, ..) => (D::East, C::ResizeHorizontal),
        (_, _, true, _) => (D::North, C::ResizeVertical),
        (_, _, _, true) => (D::South, C::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
}

/// Tab strip colours from the theme: the strip recessed toward the field
/// colour, the tabs in button colours.
fn tab_shade(visuals: &egui::Visuals, shade: TabShade) -> Color32 {
    match shade {
        TabShade::Strip => visuals.panel_fill.lerp_to_gamma(visuals.extreme_bg_color, 0.6),
        TabShade::Idle => visuals.widgets.inactive.weak_bg_fill,
        TabShade::Hovered => visuals.widgets.hovered.weak_bg_fill,
    }
}

/// A classic tab standing on the content below: bordered, rounded at the
/// top, the selected one filled like the content and joined to it.
fn tab_button(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let font = TextStyle::Button.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::PLACEHOLDER);
    let padding = egui::vec2(14.0, 5.0);
    let (rect, response) = ui.allocate_exact_size(galley.size() + 2.0 * padding, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label));
    if ui.is_rect_visible(rect) {
        let visuals = ui.visuals();
        let border = visuals.widgets.noninteractive.bg_stroke;
        let (fill, text, shape) = if selected {
            // Reaches down over the rule so it joins the content.
            (visuals.panel_fill, visuals.strong_text_color(), rect.with_max_y(rect.bottom() + 1.0))
        } else if response.hovered() {
            (tab_shade(visuals, TabShade::Hovered), visuals.text_color(), rect.with_min_y(rect.top() + 2.0))
        } else {
            (tab_shade(visuals, TabShade::Idle), visuals.weak_text_color(), rect.with_min_y(rect.top() + 2.0))
        };
        let corners = egui::CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 };
        let painter = ui.painter();
        painter.rect(shape, corners, fill, border, egui::StrokeKind::Inside);
        if selected {
            painter.hline(shape.x_range().shrink(border.width), shape.bottom(), egui::Stroke::new(2.0, fill));
        }
        let text_pos = rect.center() - galley.size() / 2.0 + egui::vec2(0.0, if selected { 0.0 } else { 1.0 });
        painter.galley(text_pos, galley, text);
    }
    response
}

/// Lays out a resizable pane's contents in exactly the space the pane already
/// has, clipped to it. Panels otherwise grow to fit whatever they contain;
/// this way only the user's dragging changes a pane's size.
/// `name` identifies the pane to tests, which read back its rect.
fn fixed_pane<R>(ui: &mut egui::Ui, name: &'static str, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let rect = ui.available_rect_before_wrap();
    #[cfg(test)]
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("pane", name)), rect));
    #[cfg(not(test))]
    let _ = name;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(*ui.layout()));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let inner = add_contents(&mut child);
    ui.allocate_rect(rect, egui::Sense::hover());
    inner
}

#[cfg(test)]
mod ui_tests {
    //! Renders the real UI off-screen. Needs a GPU, so: `cargo test -- --ignored`.
    //! PNGs land in `target/ui-snapshots/` for eyeballing.

    use super::*;
    use crate::config::Subscription;
    use crate::mqtt::Message;
    use crate::viewer::Mode;
    use crate::decode::Kind;
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;

    fn msg(topic: &str, payload: impl Into<bytes::Bytes>) -> Event {
        Event::Message(Message {
            time: chrono::Local::now(),
            topic: topic.into(),
            qos: 0,
            retain: false,
            dup: false,
            payload: payload.into(),
            props: None,
        })
    }

    fn png() -> Vec<u8> {
        let img = image::RgbImage::from_fn(160, 90, |x, y| image::Rgb([(x * 255 / 160) as u8, (y * 255 / 90) as u8, 160]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn save(harness: &mut Harness<'_, App>, name: &str) {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ui-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        harness.render().unwrap().save(dir.join(format!("{name}.png"))).unwrap();
    }

    #[test]
    #[ignore]
    fn render_views() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-ui-{}", std::process::id()));
        let path = dir.join("config.yaml");
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .wgpu()
            .build_eframe(|cc| App::with_config_path(cc, None, Some(path.clone())));

        {
            let app = harness.state_mut();
            app.config.connections[0].subscriptions.push(Subscription { topic: "camera/#".into(), qos: 1, enabled: true });
            app.config.connections[0].subscriptions.push(Subscription { topic: "plant/building-7/line-3/sensors/vibration/+/raw".into(), qos: 0, enabled: true });
            let events = [
                msg("sensors/livingroom/temp", r#"{"temp": 21.4, "unit": "C", "history": [20.1, 20.9, 21.4], "meta": {"id": "abc", "ok": true, "err": null}}"#),
                msg("plc/line1/status", r#"<?xml version="1.0"?><status line="1"><motor id="m1" rpm="1450">running</motor><!-- note --><alarm/></status>"#),
                msg("camera/front", png()),
                msg("logs/app", "plain text line\nsecond line"),
                msg("raw/blob", vec![0u8, 1, 2, 0xfe, 0xff, b'A', b'B']),
                msg("shell/out", "\x1b[0;36m[D]\x1b[0m starting \x1b[1;32mOK\x1b[0m\n[0;33m[W]]bare codes, no ESC[0m\n\x1b[31;4merror\x1b[0m \x1b[38;5;208m256-colour\x1b[0m \x1b[7m inverse \x1b[0m"),
            ];
            for event in events {
                app.tx.send(Envelope { generation: 0, event }).unwrap();
            }
            app.config.connections[0].subscriptions.push(Subscription { topic: "sensors/#".into(), qos: 0, enabled: false });
            app.set_watch(Some("camera/#".into()));
        }
        harness.run_steps(4);
        // The table starts where the sidebar ends; it must not creep frame to frame.
        let table_left = harness.get_by_label("Time").rect().left();
        harness.run_steps(20);
        assert_eq!(harness.get_by_label("Time").rect().left(), table_left, "sidebar keeps growing");
        assert_eq!(harness.state().store.len(), 6);
        let watched = harness.state().watch_msg.as_ref().map(|(_, m)| m.topic.clone());
        assert_eq!(watched.as_deref(), Some("camera/front"), "watch tab follows camera/#");

        // Auto mode on each kind of payload.
        for (seq, name) in [(0, "json"), (1, "xml"), (3, "text"), (4, "hex")] {
            harness.state_mut().selected = Some(seq);
            harness.run_steps(3);
            save(&mut harness, &format!("auto-{name}"));
        }
        harness.state_mut().selected = Some(0);
        harness.state_mut().selected_view.mode = Mode::Fixed(Kind::Hex);
        harness.run_steps(3);
        save(&mut harness, "forced-hex-on-json");
        harness.state_mut().selected_view.mode = Mode::Fixed(Kind::Json);
        harness.state_mut().selected = Some(1);
        harness.run_steps(3);
        save(&mut harness, "forced-json-on-xml");
        // Binary payload (seq 4) as text: no text painted, just the marker.
        harness.state_mut().selected_view.mode = Mode::Fixed(Kind::Text);
        harness.state_mut().selected = Some(4);
        harness.run_steps(3);
        harness.get_by_label("binary payload");
        save(&mut harness, "binary-as-text");
        harness.state_mut().selected_view.mode = Mode::Fixed(Kind::Base64);
        harness.state_mut().selected = Some(2);
        harness.run_steps(3);
        save(&mut harness, "base64-image");
        harness.state_mut().selected_view.mode = Mode::Auto;
        harness.state_mut().selected = Some(5);
        harness.run_steps(3);
        save(&mut harness, "auto-ansi");

        // Watch tab: camera/#, then sensors/# (not ticked for Monitor, but
        // Monitor already holds a match, which seeds it).
        harness.get_by_label(&icons::label(&harness.ctx, icons::MONITOR, "Monitor Topic")).click();
        harness.run_steps(3);
        save(&mut harness, "watch-image");
        harness.state_mut().set_watch(Some("sensors/#".into()));
        harness.run_steps(3);
        save(&mut harness, "watch-json");

        // Typing a new topic watches it and adds it, unticked, to the list.
        let type_watch = |harness: &mut Harness<'_, App>, text: &str| {
            harness.get_by_role(egui::Role::TextInput).focus();
            harness.run_steps(1);
            harness.state_mut().watch_field.input.clear();
            harness.get_by_role(egui::Role::TextInput).type_text(text);
            harness.run_steps(1);
            harness.key_press(Key::Enter);
            harness.run_steps(3);
        };
        type_watch(&mut harness, "typed/topic/#");
        let app = harness.state();
        assert_eq!(app.profile().watch.as_deref(), Some("typed/topic/#"));
        let added = app.profile().subscriptions.iter().find(|s| s.topic == "typed/topic/#");
        assert!(added.is_some_and(|s| !s.enabled), "added unticked");
        type_watch(&mut harness, "bad/#/x");
        harness.get_by_label_contains("invalid topic filter");
        assert_eq!(harness.state().profile().watch.as_deref(), Some("typed/topic/#"), "bad filter not watched");
        assert_eq!(harness.state().watch_field.input, "bad/#/x", "rejected text stays for correcting");
        save(&mut harness, "watch-typed-error");

        // Status bar follows the newest watched message.
        let mut retained = match msg("typed/topic/x", "hello there") {
            Event::Message(m) => m,
            _ => unreachable!(),
        };
        (retained.qos, retained.retain) = (2, true);
        harness.state_mut().tx.send(Envelope { generation: 0, event: Event::Message(retained) }).unwrap();
        harness.run_steps(3);
        harness.get_by_label("QoS 2");
        harness.get_by_label("R yes");
        harness.get_by_label("Size 11 B");
        save(&mut harness, "watch-status");

        // Text Stream on '#': the text messages so far, binary ones skipped.
        harness.get_by_label(&icons::label(&harness.ctx, icons::STREAM, "Text Stream")).click();
        harness.state_mut().set_stream(Some("#".into()));
        harness.run_steps(3);
        let stream = &harness.state().stream;
        assert_eq!((stream.messages, stream.skipped), (5, 2), "json, xml, text, ansi, hello; png and raw skipped");
        save(&mut harness, "stream");
        harness.get_by_label(&icons::label(&harness.ctx, icons::OBSERVE, "Observe")).click();
        harness.run_steps(2);

        // Each theme from the config, applied for real.
        for name in ["Nord", "Dracula", "Solarized", "Classic", "Light"] {
            harness.state_mut().config.ui.theme = name.into();
            harness.run_steps(3);
            if let Some(t) = harness.state().config.themes.iter().find(|t| t.name == name) {
                let bg = theme::parse_color(&t.background).unwrap();
                assert_eq!(harness.ctx.global_style().visuals.panel_fill, bg, "{name} applied");
            }
            save(&mut harness, &format!("theme-{}", name.to_lowercase()));
        }
        harness.state_mut().config.ui.theme = "System".into();
        harness.run_steps(2);

        // Settings: the Appearance and Plot parsers pages.
        harness.get_by_label(&icons::label(&harness.ctx, icons::SETTINGS, "Settings…")).click();
        harness.run_steps(2);
        harness.get_by_label(&icons::label(&harness.ctx, icons::APPEARANCE, "Appearance")).click();
        harness.run_steps(2);
        save(&mut harness, "settings-appearance");
        harness.get_by_label(&icons::label(&harness.ctx, icons::PARSERS, "Plot parsers")).click();
        harness.run_steps(2);
        harness.get_by_label("21.5"); // "First number" on the sample, as the parsed value
        save(&mut harness, "settings-parsers");
        harness.state_mut().dialog.open = false;
        harness.run_steps(2);

        // Connections dialog: open it, add a connection, and check it reaches disk.
        harness.get_by_label(&icons::label(&harness.ctx, icons::SETTINGS, "Settings…")).click();
        harness.run_steps(3);
        save(&mut harness, "dialog");
        harness.get_by_label(&icons::label(&harness.ctx, icons::NEW, "New")).click();
        harness.run_steps(3);
        assert_eq!(harness.state().config.connections.len(), 2);
        assert_eq!(harness.state().config.connections[1].name, "New connection");
        save(&mut harness, "dialog-new");
        // Only one default: ticking it on the new connection clears the first.
        harness.state_mut().config.connections[0].default = true;
        harness.get_by_label("Default").click();
        harness.run_steps(2);
        let defaults: Vec<bool> = harness.state().config.connections.iter().map(|p| p.default).collect();
        assert_eq!(defaults, [false, true]);
        std::thread::sleep(SAVE_DELAY + Duration::from_millis(100));
        harness.run_steps(2);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("name: New connection"), "{saved}");
        assert!(saved.contains("topic: camera/#"), "{saved}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn run_until(harness: &mut Harness<'_, App>, what: &str, mut done: impl FnMut(&App) -> bool) {
        for _ in 0..100 {
            harness.run_steps(1);
            if done(harness.state()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let log: Vec<_> = harness.state().log.entries().iter().map(|e| format!("{:?} {}", e.level, e.text)).collect();
        panic!("timed out waiting for {what}; log:\n{}", log.join("\n"));
    }

    fn publish(topic: &str) {
        let ok = std::process::Command::new("mosquitto_pub")
            .args(["-p", "18831", "-t", topic, "-m", "x"])
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

/// Text copied to the clipboard in the next few frames, if any.
    fn copied(harness: &mut Harness<'_, App>) -> Option<String> {
        for _ in 0..4 {
            harness.step();
            let commands = &harness.output().platform_output.commands;
            let text = commands.iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t.clone()),
                _ => None,
            });
            if text.is_some() {
                return text;
            }
        }
        None
    }

    #[test]
    #[ignore]
    fn right_click_copy_select_all_and_pause() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-copy-{}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        let json = r#"{"a": 1}"#;
        let events = [msg("j/1", json), msg("log/1", "\x1b[31mred\x1b[0m line\nsecond"), msg("log/2", "third")];
        for event in events {
            harness.state_mut().tx.send(Envelope { generation: 0, event }).unwrap();
        }
        harness.state_mut().selected = Some(0);
        harness.run_steps(3);

        // Payload text: right-click > Select all, then right-click > Copy.
        let text_box = || egui::Role::MultilineTextInput;
        harness.get_by_role(text_box()).click_secondary();
        harness.run_steps(2);
        harness.get_by_label(&icons::label(&harness.ctx, icons::SELECT_ALL, "Select all")).click();
        harness.run_steps(2);
        harness.get_by_role(text_box()).click_secondary();
        harness.run_steps(2);
        harness.get_by_label(&icons::label(&harness.ctx, icons::COPY, "Copy")).click();
        assert_eq!(copied(&mut harness).as_deref(), Some("{\n  \"a\": 1\n}"));

        // Text Stream lines: Ctrl+A over the view, then Ctrl+C; colours stripped.
        harness.state_mut().config.ui.tab = Tab::Stream;
        harness.state_mut().config.ui.stream_time = false;
        harness.state_mut().set_stream(Some("#".into()));
        harness.run_steps(3);
        harness.get_by_label_contains("second").hover();
        harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
        harness.run_steps(1);
        assert_eq!(harness.state().stream_lines.range(), Some(0..=3));
        harness.event(egui::Event::Copy);
        let all = copied(&mut harness).unwrap();
        assert_eq!(all, "j/1  {\"a\": 1}\nlog/1  red line\n       second\nlog/2  third");
        // A click selects one line; right-click > Copy copies it.
        harness.get_by_label_contains("third").click();
        harness.run_steps(1);
        harness.get_by_label_contains("third").click_secondary();
        harness.run_steps(2);
        harness.get_by_label(&icons::label(&harness.ctx, icons::COPY, "Copy")).click();
        assert_eq!(copied(&mut harness).as_deref(), Some("log/2  third"));

        // Pause holds messages; releasing it shows them.
        harness.state_mut().paused = true;
        harness.state_mut().tx.send(Envelope { generation: 0, event: msg("log/3", "held") }).unwrap();
        harness.run_steps(2);
        assert_eq!((harness.state().store.len(), harness.state().paused_queue.len()), (3, 1));
        harness.get_by_label("paused: 1 held"); // the status bar says so
        harness.state_mut().paused = false;
        harness.run_steps(2);
        assert_eq!((harness.state().store.len(), harness.state().paused_queue.len()), (4, 0));
        assert_eq!(harness.state().stream.messages, 4);
        // Esc while paused also drops what is held.
        harness.state_mut().paused = true;
        harness.state_mut().tx.send(Envelope { generation: 0, event: msg("log/4", "held") }).unwrap();
        harness.run_steps(2);
        assert_eq!(harness.state().paused_queue.len(), 1);
        harness.key_press(Key::Escape);
        harness.run_steps(2);
        assert_eq!(harness.state().paused_queue.len(), 0);
        harness.get_by_label("paused: 0 held");
        // Disconnecting starts the message total over.
        assert_eq!(harness.state().total_received, 5);
        harness.state_mut().disconnect();
        harness.run_steps(1);
        assert_eq!(harness.state().total_received, 0);
        harness.get_by_label_contains("Total #0 msgs");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn right_click_shows_a_topic_in_another_tab() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-show-in-{}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        let app = harness.state_mut();
        app.config.connections[app.active].subscriptions =
            vec![Subscription { topic: "sensors/#".into(), qos: 0, enabled: true }];
        app.tx.send(Envelope { generation: 0, event: msg("sensors/a/temp", "21.5") }).unwrap();
        harness.run_steps(3);
        let item = |harness: &Harness<'_, App>, tab: &str| {
            let (_, icon, name) = TABS.into_iter().find(|t| t.2 == tab).unwrap();
            icons::label(&harness.ctx, icon, &format!("Show in {name}"))
        };
        let profile = |harness: &Harness<'_, App>| harness.state().profile().clone();
        fn topic_field<'a>(harness: &'a Harness<'_, App>) -> egui_kittest::Node<'a> {
            harness.get_by(|n| n.role() == egui::accesskit::Role::TextInput && n.value().as_deref() == Some("sensors/a/temp"))
        }

        // A message's topic in the table: plotted, and listed unticked.
        harness.get_by_label("sensors/a/temp").click_secondary();
        harness.run_steps(2);
        assert!(harness.query_by_label(&item(&harness, "Observe")).is_none(), "not the tab it's on");
        harness.get_by_label(&item(&harness, "Plot")).click();
        harness.run_steps(2);
        assert_eq!(harness.state().config.ui.tab, Tab::Plot);
        assert_eq!(profile(&harness).plot.as_deref(), Some("sensors/a/temp"));
        assert_eq!(harness.state().plot.points, 1);
        assert!(profile(&harness).subscriptions.iter().any(|s| s.topic == "sensors/a/temp" && !s.enabled));

        // A tab's own topic field: on to Monitor Topic, then to Observe (ticked).
        topic_field(&harness).click_secondary();
        harness.run_steps(2);
        harness.get_by_label(&item(&harness, "Monitor Topic")).click();
        harness.run_steps(2);
        assert_eq!(harness.state().config.ui.tab, Tab::Watch);
        assert_eq!(profile(&harness).watch.as_deref(), Some("sensors/a/temp"));
        assert!(harness.state().watch_msg.is_some());
        topic_field(&harness).click_secondary();
        harness.run_steps(2);
        harness.get_by_label(&item(&harness, "Observe")).click();
        harness.run_steps(2);
        assert_eq!(harness.state().config.ui.tab, Tab::Monitor);
        assert!(profile(&harness).subscriptions.iter().any(|s| s.topic == "sensors/a/temp" && s.enabled));

        // A subscription in the Observe sidebar.
        harness.get_by_role_and_label(egui::accesskit::Role::CheckBox, "sensors/#").click_secondary();
        harness.run_steps(2);
        harness.get_by_label(&item(&harness, "Text Stream")).click();
        harness.run_steps(2);
        assert_eq!(harness.state().config.ui.tab, Tab::Stream);
        assert_eq!(profile(&harness).stream.as_deref(), Some("sensors/#"));
        assert_eq!(harness.state().stream.messages, 1);
        let _ = std::fs::remove_dir_all(dir);
    }

#[test]
    #[ignore]
    fn plot_tab_plots_values_over_time() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-plot-{}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .wgpu()
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        let now = chrono::Local::now();
        // Twenty minutes of two sensors, one reading every 10 s, plus one non-number.
        for i in (0..120).rev() {
            for (topic, phase) in [("sensors/a/temp", 0.0), ("sensors/b/temp", 1.5)] {
                let v = 20.0 + 3.0 * ((i as f64) / 12.0 + phase).sin();
                let event = Event::Message(Message {
                    time: now - chrono::Duration::seconds(i * 10),
                    topic: topic.into(),
                    qos: 0,
                    retain: false,
                    dup: false,
                    payload: format!("{{\"temp\": {v:.2}}}").into_bytes().into(),
                    props: None,
                });
                harness.state_mut().tx.send(Envelope { generation: 0, event }).unwrap();
            }
        }
        harness.state_mut().tx.send(Envelope { generation: 0, event: msg("sensors/a/temp", "offline") }).unwrap();
        {
            let app = harness.state_mut();
            app.config.ui.tab = Tab::Plot;
            app.config.connections[0].subscriptions.push(Subscription { topic: "sensors/+/temp".into(), qos: 0, enabled: false });
            app.config.connections[0].plot_options.regex = r#""temp":\s*([-\d.]+)"#.into();
        }
        harness.run_steps(2);
        // Picking the topic plots what Observe already has ('#' is ticked).
        harness.state_mut().set_plot(Some("sensors/+/temp".into()));
        harness.run_steps(3);
        let plot = &harness.state().plot;
        assert_eq!((plot.points, plot.unparsed, plot.lines.len()), (240, 1, 2));
        harness.get_by_label("(1 without a number)").hover();
        save(&mut harness, "plot-10m");
        let shown_x = |harness: &Harness<'_, App>| {
            harness.ctx.data(|d| d.get_temp::<std::ops::RangeInclusive<f64>>(egui::Id::unique("plot_x"))).unwrap()
        };
        let secs = |t: chrono::DateTime<chrono::Local>| t.timestamp_micros() as f64 / 1e6;
        let x = shown_x(&harness);
        assert!((x.end() - x.start() - 600.0).abs() < 2.0, "10m window: {x:?}");
        assert!((x.end() - secs(chrono::Local::now())).abs() < 2.0, "ends now");
        // Zoom in, then pick forever: back to autoscale over just the data.
        let centre = harness.get_by_label("sensors/a/temp").rect().center() - egui::vec2(600.0, -200.0);
        harness.hover_at(centre);
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, 5.0),
            modifiers: egui::Modifiers::COMMAND,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        });
        harness.run_steps(3);
        assert!(shown_x(&harness).end() - shown_x(&harness).start() < 590.0, "zoomed in");
        harness.state_mut().config.connections[0].plot_options.window = crate::config::PlotWindow::Forever;
        harness.run_steps(3);
        let x = shown_x(&harness);
        let (first, last) = (secs(now - chrono::Duration::seconds(1190)), secs(now));
        // Within half a percent: egui_plot rounds the edges to pixels.
        let slack = (last - first) * 0.005;
        assert!((x.start() - first).abs() < slack && (x.end() - last).abs() < slack, "forever spans the data: {x:?} vs {first}..={last}");
        save(&mut harness, "plot-forever");
        // A bad regex says so and plots nothing.
        harness.state_mut().config.connections[0].plot_options.regex = "(".into();
        harness.run_steps(2);
        harness.get_by_label_contains("regex:");
        assert_eq!(harness.state().plot.points, 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn table_filter() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-filter-{}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .wgpu()
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        let events = [msg("sensors/a/temp", "20.5"), msg("sensors/b/temp", "offline"), msg("cam/1", "idle"), msg("sensors/a/temp", "20.7")];
        for event in events {
            harness.state_mut().tx.send(Envelope { generation: 0, event }).unwrap();
        }
        harness.run_steps(2);
        harness.state_mut().config.connections[0].table_filter = "topic:sensors/+/temp -offline".into();
        harness.run_steps(2);
        harness.get_by_label("showing 2 of 4");
        assert!(harness.query_by_label("cam/1").is_none(), "filtered out");
        // Arrow keys step through the rows shown: seq 0, then seq 3.
        harness.key_press(Key::Home);
        harness.run_steps(1);
        assert_eq!(harness.state().selected, Some(0));
        harness.key_press(Key::ArrowDown);
        harness.run_steps(1);
        assert_eq!(harness.state().selected, Some(3));
        // New messages are filtered as they come.
        harness.state_mut().tx.send(Envelope { generation: 0, event: msg("sensors/c/temp", "19") }).unwrap();
        harness.run_steps(2);
        harness.get_by_label("showing 3 of 5");
        save(&mut harness, "table-filter");
        // A query that doesn't parse says why and hides nothing.
        harness.state_mut().config.connections[0].table_filter = "topic:a/#/b".into();
        harness.run_steps(2);
        harness.get_by_label_contains("topic filter in 'topic:a/#/b'");
        harness.get_by_label("cam/1");
        // Row menu: Hide this topic, then Only this topic.
        harness.state_mut().config.connections[0].table_filter.clear();
        harness.run_steps(2);
        harness.get_by_label("cam/1").click_secondary();
        harness.run_steps(2);
        harness.get_by_label("Hide this topic").click();
        harness.run_steps(2);
        assert_eq!(harness.state().config.connections[0].table_filter, "-topic:cam/1");
        harness.get_by_label("showing 4 of 5");
        harness.get_all_by_label("sensors/b/temp").next().unwrap().click_secondary();
        harness.run_steps(2);
        harness.get_by_label("Only this topic").click();
        harness.run_steps(2);
        assert_eq!(harness.state().config.connections[0].table_filter, "topic:sensors/b/temp");
        harness.get_by_label("showing 1 of 5");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn props_pane_is_mqtt5_only() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-props-{}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .wgpu()
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        let props = rumqttc::v5::mqttbytes::v5::PublishProperties {
            content_type: Some("application/json".into()),
            user_properties: vec![("origin".into(), "sensor-7".into())],
            ..Default::default()
        };
        let event = Event::Message(Message {
            time: chrono::Local::now(),
            topic: "v5/topic".into(),
            qos: 1,
            retain: false,
            dup: false,
            payload: bytes::Bytes::from_static(b"{\"a\": 1}"),
            props: Some(Box::new(props)),
        });
        harness.state_mut().tx.send(Envelope { generation: 0, event }).unwrap();
        harness.state_mut().selected = Some(0);
        harness.run_steps(2);
        assert!(!harness.state().config.ui.show_props, "hidden by default");

        // 3.1.1 (the default): F11 does nothing but say why.
        harness.key_press(Key::F11);
        harness.run_steps(2);
        assert!(!harness.state().config.ui.show_props);
        assert!(harness.state().log.entries().iter().any(|e| e.text.contains("needs an MQTT 5 connection")));

        // MQTT 5: F11 shows the pane with the selected message's properties, and hides it again.
        harness.state_mut().config.connections[0].broker.protocol = Protocol::V5;
        harness.key_press(Key::F11);
        harness.run_steps(2);
        assert!(harness.state().config.ui.show_props);
        harness.get_by_label_contains("MQTT 5 properties (F11)");
        harness.get_by_label("sensor-7");
        harness.get_by_label("application/json");
        save(&mut harness, "props-pane");
        harness.key_press(Key::F11);
        harness.run_steps(2);
        assert!(!harness.state().config.ui.show_props);

        // Shown, then switched to a 3.1.1 connection: the pane goes away.
        harness.key_press(Key::F11);
        harness.run_steps(1);
        harness.state_mut().config.connections[0].broker.protocol = Protocol::V311;
        harness.run_steps(2);
        assert!(harness.query_by_label_contains("MQTT 5 properties (F11)").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn keybindings() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-keys-{}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .wgpu()
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        for event in [msg("a/1", "one"), msg("a/2", "two")] {
            harness.state_mut().tx.send(Envelope { generation: 0, event }).unwrap();
        }
        harness.run_steps(2);
        assert_eq!(harness.state().store.len(), 2);
        assert!(!harness.state().log.entries().is_empty());

        // Escape while typing in a field leaves the field, nothing else.
        harness.get_by_role_and_label(egui::Role::TextInput, "Filter").focus();
        harness.run_steps(1);
        harness.key_press(Key::Escape);
        harness.run_steps(1);
        assert_eq!(harness.state().store.len(), 2, "typing: Esc didn't clear");
        // Escape otherwise clears the current tab and the log.
        harness.key_press(Key::Escape);
        harness.run_steps(1);
        assert_eq!(harness.state().store.len(), 0);
        assert!(harness.state().log.entries().is_empty());

        harness.key_press(Key::F12);
        harness.run_steps(1);
        assert!(!harness.state().config.ui.show_log, "F12 hides the pane");
        harness.key_press(Key::F12);
        harness.run_steps(1);
        assert!(harness.state().config.ui.show_log);
        harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::Num2);
        harness.run_steps(1);
        assert_eq!(harness.state().config.ui.tab, Tab::Watch);

        // Record a new key for Pause in Settings > Keys; Escape closes Settings.
        harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::Comma);
        harness.run_steps(2);
        assert!(harness.state().dialog.open);
        harness.get_by_label(&icons::label(&harness.ctx, icons::KEYS, "Keys")).click();
        harness.run_steps(2);
        harness.get_all_by_label("Record").nth(3).unwrap().click(); // Pause is fourth
        harness.run_steps(1);
        harness.key_press_modifiers(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, Key::Space);
        harness.run_steps(2);
        assert_eq!(harness.state().config.keys.pause, "Ctrl+Shift+Space");
        assert!(!harness.state().paused, "recorded, not acted on");
        save(&mut harness, "settings-keys");
        harness.key_press(Key::Escape);
        harness.run_steps(1);
        assert!(!harness.state().dialog.open, "Esc closes Settings");
        harness.key_press_modifiers(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, Key::Space);
        harness.run_steps(1);
        assert!(harness.state().paused, "the new key pauses");
        let _ = std::fs::remove_dir_all(dir);
    }

        /// Starts the app on a config with two connections to the local broker.
    fn start_with(name: &str, set: impl FnOnce(&mut Config)) -> (Harness<'static, App>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-{name}-{}", std::process::id()));
        let path = dir.join("config.yaml");
        let mut config = Config::default();
        config.connections[0].broker.port = 18831;
        let mut second = Profile::new("second");
        second.broker.host = "127.0.0.1".into();
        second.broker.port = 18831;
        config.connections.push(second);
        set(&mut config);
        config::save(&config, &path).unwrap();
        let harness = Harness::builder()
            .with_size([1200.0, 800.0])
            .build_eframe(move |cc| App::with_config_path(cc, None, Some(path)));
        (harness, dir)
    }

    /// Needs the local broker on 18831.
    #[test]
    #[ignore]
    fn default_connection_auto_connects() {
        let (mut harness, dir) = start_with("autoconnect", |c| {
            c.connections[1].default = true;
            c.connections[1].auto_connect = true;
            c.last_connection = Some("localhost".into());
        });
        assert_eq!(harness.state().active, 1, "default wins over last used");
        run_until(&mut harness, "auto-connect", |app| app.state == State::Connected);
        harness.state_mut().disconnect();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore]
    fn auto_connect_needs_default() {
        let (mut harness, dir) = start_with("noauto", |c| {
            c.connections[1].auto_connect = true;
        });
        harness.run_steps(2);
        assert_eq!(harness.state().active, 0);
        assert!(harness.state().conn.is_none(), "auto-connect without default must not connect");
        let (mut harness, dir2) = start_with("defaultonly", |c| c.connections[1].default = true);
        harness.run_steps(2);
        assert_eq!(harness.state().active, 1, "default is selected at start");
        assert!(harness.state().conn.is_none(), "default without auto-connect must not connect");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    /// Needs the local broker on 18831. Publishes from the Send pane and
    /// collects a reply, on 3.1.1 and on 5.
    #[test]
    #[ignore]
    fn send_pane_publishes_and_collects_replies() {
        use crate::config::PayloadFormat;
        use crate::mqtt::Protocol;
        for protocol in [Protocol::V311, Protocol::V5] {
            let tag = format!("{}-{:?}", std::process::id(), protocol);
            let dir = std::env::temp_dir().join(format!("sucklessMqtt-send-{tag}"));
            let mut harness = Harness::builder()
                .with_size([1400.0, 900.0])
                .wgpu()
                .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
            {
                let app = harness.state_mut();
                let p = &mut app.config.connections[0];
                p.broker.port = 18831;
                p.broker.protocol = protocol;
                // Observe sees what we send, to check it arrived.
                p.subscriptions = vec![Subscription { topic: format!("req/{tag}/#"), qos: 1, enabled: true }];
                p.publish.topic = format!("req/{tag}/a");
                p.publish.format = PayloadFormat::Json;
                p.publish.text = "{\"ask\": 1".into();
                p.publish.response_topic = format!("resp/{tag}");
                p.publish.retain = false;
                p.publish.qos = 1;
                app.config.ui.bottom = BottomTab::Send;
                let ctx = harness.ctx.clone();
                harness.state_mut().connect(&ctx);
            }
            run_until(&mut harness, "connect", |app| app.state == State::Connected);
            harness.run_steps(2);

            // Bad JSON: an inline error, nothing sent.
            harness.state_mut().send_now(true);
            harness.run_steps(1);
            assert!(harness.state().send.error.as_deref().is_some_and(|e| e.starts_with("not valid JSON")));
            harness.get_by_label_contains("not valid JSON");

            harness.state_mut().config.connections[0].publish.text = "{\"ask\": 1}".into();
            harness.state_mut().send_now(true);
            assert!(harness.state().send.error.is_none());
            run_until(&mut harness, "request echoed to Observe", |app| app.store.len() == 1);
            let sent = harness.state().store.by_index(0).unwrap().clone();
            assert_eq!(&sent.payload[..], b"{\"ask\": 1}");
            if protocol == Protocol::V5 {
                let props = sent.props.as_ref().expect("v5 properties");
                assert_eq!(props.content_type.as_deref(), Some("application/json"));
                assert_eq!(props.response_topic.as_deref(), Some(format!("resp/{tag}").as_str()));
                assert!(props.correlation_data.is_some());
            }
            // A reply arrives within the timeout.
            harness.run_steps(2);
            std::thread::sleep(Duration::from_millis(200));
            publish(&format!("resp/{tag}"));
            run_until(&mut harness, "reply collected", |app| app.send.responses.len() == 1);
            save(&mut harness, &format!("send-{protocol:?}"));

            // A file payload, retained.
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("blob.bin");
            std::fs::write(&file, [0u8, 1, 2, 255]).unwrap();
            harness.state_mut().load_send_path(file);
            harness.state_mut().config.connections[0].publish.retain = true;
            harness.state_mut().send_now(true);
            run_until(&mut harness, "file echoed", |app| app.store.len() == 2);
            let sent = harness.state().store.by_index(1).unwrap();
            assert_eq!(&sent.payload[..], &[0, 1, 2, 255]);

            // Repeat every 50 ms for 0.4 s: stops by itself, each send arrives.
            {
                let p = &mut harness.state_mut().config.connections[0].publish;
                p.format = PayloadFormat::Text;
                p.text = "tick".into();
                p.retain = false;
                p.response_topic.clear();
                (p.repeat, p.interval_secs, p.duration_secs) = (true, 0.05, 0.4);
            }
            harness.state_mut().start_repeat();
            run_until(&mut harness, "repeat to finish", |app| app.send.repeating.is_none());
            let log: Vec<String> = harness.state().log.entries().iter().map(|e| e.text.clone()).collect();
            let done = log.iter().rev().find(|l| l.starts_with("repeat done after")).expect("repeat logged");
            let sends: usize = done.split_whitespace().nth(3).unwrap().parse().unwrap();
            assert!((5..=10).contains(&sends), "{done}");
            run_until(&mut harness, "repeats echoed", |app| app.store.len() == 2 + sends);

            // Until stopped: Stop ends it.
            harness.state_mut().config.connections[0].publish.duration_secs = 0.0;
            harness.state_mut().start_repeat();
            harness.run_steps(3);
            std::thread::sleep(Duration::from_millis(200));
            harness.run_steps(3);
            harness.get_by_label_contains("repeating:");
            harness.get_by_label(&icons::label(&harness.ctx, icons::STOP, "Stop")).click();
            harness.run_steps(2);
            assert!(harness.state().send.repeating.is_none());
            assert!(harness.state().log.entries().iter().any(|e| e.text.starts_with("repeat stopped after")));
            harness.state_mut().disconnect();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Needs the same local broker as `mqtt::tests` (anonymous TCP on 18831).
    #[test]
    #[ignore]
    fn subscription_edits_apply_to_live_connection() {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-live-{}", std::process::id()));
        let path = dir.join("config.yaml");
        let mut harness = Harness::builder()
            .with_size([1200.0, 800.0])
            .wgpu()
            .build_eframe(|cc| App::with_config_path(cc, Some("127.0.0.1:18831".into()), Some(path.clone())));
        {
            // Start with only an unrelated subscription.
            let app = harness.state_mut();
            let subs = &mut app.config.connections[app.active].subscriptions;
            subs.clear();
            subs.push(Subscription { topic: "other/#".into(), qos: 0, enabled: true });
        }
        run_until(&mut harness, "connect", |app| app.state == State::Connected);

        let active = harness.state().active;
        harness.state_mut().config.connections[active]
            .subscriptions
            .push(Subscription { topic: "live/#".into(), qos: 1, enabled: true });
        harness.run_steps(2);
        std::thread::sleep(Duration::from_millis(300));
        // Other tests share the broker, so look for our topics rather than counting.
        let has = |app: &App, topic: &str| (0..app.store.len()).any(|i| app.store.by_index(i).unwrap().topic == topic);
        publish("live/a");
        run_until(&mut harness, "message after subscribing", |app| has(app, "live/a"));

        harness.state_mut().config.connections[active].subscriptions[1].enabled = false;
        harness.run_steps(2);
        std::thread::sleep(Duration::from_millis(300));
        publish("live/b");
        std::thread::sleep(Duration::from_millis(500));
        harness.run_steps(2);
        assert!(!has(harness.state(), "live/b"), "unsubscribed topic still delivered");
        let log: Vec<_> = harness.state().log.entries().iter().map(|e| e.text.clone()).collect();
        assert!(log.iter().any(|l| l == "subscribe 'live/#' qos 1"), "{log:#?}");
        assert!(log.iter().any(|l| l == "unsubscribe 'live/#'"), "{log:#?}");

        // Watching the unticked subscription subscribes it again, for Watch only.
        harness.state_mut().set_watch(Some("live/#".into()));
        harness.run_steps(2);
        std::thread::sleep(Duration::from_millis(300));
        publish("live/c");
        let watched = |app: &App| app.watch_msg.as_ref().is_some_and(|(_, m)| m.topic == "live/c");
        run_until(&mut harness, "watched message", watched);
        assert!(!has(harness.state(), "live/c"), "watch-only message reached the Monitor list");
        harness.state_mut().disconnect();
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod pane_size_tests {
    //! Panes change size only when the user drags them: never creeping frame
    //! by frame, never pushed by long names or wide payloads. Run with `cargo test -- --ignored`.

    use super::*;
    use crate::config::Subscription;
    use egui_kittest::Harness;

    /// Sizes of every resizable panel visible on `tab`, in a fixed order.
    fn panel_sizes(harness: &Harness<'_, App>, tab: Tab) -> Vec<f32> {
        let rect = |name: &'static str| {
            harness.ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::unique(("pane", name)))).unwrap()
        };
        let mut out = vec![rect("log").height()];
        match tab {
            Tab::Monitor => out.extend([rect("sidebar").width(), rect("viewer").height()]),
            Tab::Watch | Tab::Stream | Tab::Plot => {}
        }
        out
    }

    fn pane_sizes(name: &str, ppp: f32, tab: Tab, setup: impl FnOnce(&mut App)) -> (Vec<f32>, Vec<f32>) {
        let dir = std::env::temp_dir().join(format!("sucklessMqtt-width-{}-{name}-{ppp}", std::process::id()));
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .with_pixels_per_point(ppp)
            .build_eframe(|cc| App::with_config_path(cc, None, Some(dir.join("config.yaml"))));
        harness.state_mut().config.ui.tab = tab;
        setup(harness.state_mut());
        harness.run_steps(4);
        let first = panel_sizes(&harness, tab);
        harness.run_steps(60);
        let last = panel_sizes(&harness, tab);
        let _ = std::fs::remove_dir_all(dir);
        (first, last)
    }

    fn wide_message(app: &mut App) {
        let payload = format!("{{\"key\": \"{}\"}}", "x".repeat(5000));
        let message = crate::mqtt::Message {
            time: chrono::Local::now(),
            topic: format!("wide/{}", "segment/".repeat(80)),
            qos: 0,
            retain: false,
            dup: false,
            payload: payload.into(),
            props: None,
        };
        app.tx.send(Envelope { generation: 0, event: Event::Message(message) }).unwrap();
        app.selected = Some(0);
    }

    #[test]
    #[ignore]
    fn panes_keep_their_size() {
        type Setup = fn(&mut App);
        let cases: [(&str, Setup); 6] = [
            ("default", |_| {}),
            ("long_name", |a| a.config.connections[0].name = "a very long connection name for the production broker".into()),
            ("long_sub", |a| a.config.connections[0].subscriptions.push(Subscription { topic: "some/really/long/topic/filter/that/goes/on/and/on/and/on/#".into(), qos: 0, enabled: true })),
            ("many_subs", |a| {
                for i in 0..60 {
                    a.config.connections[0].subscriptions.push(Subscription { topic: format!("t/{i}/#"), qos: 0, enabled: true });
                }
            }),
            ("long_watch", |a| {
                let topic = format!("very/{}#", "long/".repeat(40));
                a.config.connections[0].subscriptions.push(Subscription { topic: topic.clone(), qos: 0, enabled: false });
                a.set_watch(Some(topic));
            }),
            ("wide_message", wide_message),
        ];
        for ppp in [1.0, 1.25, 1.5, 1.75] {
            for tab in [Tab::Monitor, Tab::Watch, Tab::Stream, Tab::Plot] {
                let (baseline, _) = pane_sizes("baseline", ppp, tab, |_| {});
                for (name, setup) in cases {
                    let (first, last) = pane_sizes(name, ppp, tab, setup);
                    assert_eq!(first, last, "{name} @ {ppp}x on {tab:?}: a pane creeps");
                    for (b, f) in baseline.iter().zip(&first) {
                        assert!((b - f).abs() < 1.0, "{name} @ {ppp}x on {tab:?}: content resized a pane ({baseline:?} -> {first:?})");
                    }
                }
            }
        }
    }
}
