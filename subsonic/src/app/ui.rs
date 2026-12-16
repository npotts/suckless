//! Drawing. Every pane reads `App` state and pushes `Action`s; nothing here
//! mutates playback or library state directly.

use eframe::egui::{self, Align, CornerRadius, Key, Layout, RichText, Stroke, TextEdit, vec2};
use egui::collapsing_header::CollapsingState;
use opensubsonic::data::Child;

use super::{Action, App, FILE_HITS_LIMIT, Level, Load, Repeat, SettingsTab, SyncState, Tab};
use crate::config::Prefer;
use crate::keys::{self, Cmd};
use crate::library::{Entry, Sel};
use crate::net::Link;
use crate::theme::{self, Theme};

impl App {
    pub(super) fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let width = ctx.content_rect().width();
        let mut acts = Vec::new();

        // Live theme: re-apply whenever the theme config changes and parses cleanly.
        if self.cfg.theme != self.applied_theme {
            let (theme, errs) = Theme::from_config(&self.cfg.theme);
            if errs.is_empty() {
                self.theme = theme;
                self.theme.apply(&ctx);
                self.applied_theme = self.cfg.theme.clone();
            }
        }

        if self.cfg.system_titlebar != self.applied_decorations {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(self.cfg.system_titlebar));
            self.applied_decorations = self.cfg.system_titlebar;
        }
        let own_titlebar = !self.cfg.system_titlebar;

        if self.cfg.keys != self.applied_keys {
            self.apply_keys();
        }
        self.keys(&ctx, &mut acts);

        // Our title bar stays up in settings too, so the window can always be moved and closed.
        if own_titlebar {
            egui::Panel::top("titlebar").show_separator_line(false).show(ui, |ui| self.title_row(ui));
        }

        // Settings draw over the whole window instead of the normal UI.
        if self.show_settings {
            egui::Panel::bottom("settings_footer").show(ui, |ui| self.settings_footer(ui, &mut acts));
            egui::CentralPanel::default().show(ui, |ui| self.settings_body(ui, &mut acts));
        } else {
            egui::Panel::top("top").show(ui, |ui| self.transport(ui, &mut acts));
            egui::Panel::bottom("bottom").show(ui, |ui| self.bottom_bar(ui, &mut acts));
            if self.show_log {
                egui::Panel::bottom("log").resizable(true).default_size(140.0).show(ui, |ui| self.log_pane(ui));
            }
            // Browse is the smaller pane: ~40% of the window; the queue takes the rest.
            egui::Panel::left("browse").resizable(true).default_size(width * 0.4).show(ui, |ui| self.browse_pane(ui, &mut acts));
            egui::CentralPanel::default().show(ui, |ui| self.queue_pane(ui, &mut acts));
        }

        if own_titlebar {
            resize_edges(&ctx);
        }

        for a in acts {
            self.apply(a);
        }
    }

    /// Custom title bar: cherry and now playing (drag to move, double-click to
    /// maximize), window buttons on the right.
    fn title_row(&mut self, ui: &mut egui::Ui) {
        use egui::ViewportCommand as V;
        let t = self.theme;
        let ctx = ui.ctx().clone();
        let maximized = ctx.input(|i| i.viewport().maximized == Some(true));

        // Sensed first, so every widget added after it takes priority.
        let bar = ui.interact(ui.max_rect(), ui.scope_id().with("drag"), egui::Sense::click_and_drag());
        if bar.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(V::StartDrag);
        }
        if bar.double_clicked() {
            ctx.send_viewport_cmd(V::Maximized(!maximized));
        }

        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.icon_tex).fit_to_exact_size(vec2(18.0, 18.0)));
            ui.add_space(4.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if window_button(ui, t, WinButton::Close, "close") {
                    ctx.send_viewport_cmd(V::Close);
                }
                let (kind, hint) = if maximized { (WinButton::Restore, "restore") } else { (WinButton::Maximize, "maximize") };
                if window_button(ui, t, kind, hint) {
                    ctx.send_viewport_cmd(V::Maximized(!maximized));
                }
                if window_button(ui, t, WinButton::Minimize, "minimize") {
                    ctx.send_viewport_cmd(V::Minimized(true));
                }
                ui.add_space(12.0);
                // Fills the rest left-to-right; not selectable, so dragging it moves the window.
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    match self.current_song() {
                        Some(s) => {
                            let artist = s.artist.clone().unwrap_or_default();
                            let title = RichText::new(format!("{artist} — {}", s.title)).strong().color(t.text_strong);
                            ui.add(egui::Label::new(title).selectable(false).truncate());
                            let fmt = s.suffix.clone().unwrap_or_default();
                            let album = RichText::new(format!("{}  ·  {fmt}", s.album.clone().unwrap_or_default())).color(t.text_weak);
                            ui.add(egui::Label::new(album).selectable(false).truncate());
                        }
                        None => {
                            ui.add(egui::Label::new(RichText::new("sucklessSubsonic").color(t.text_weak)).selectable(false));
                            ui.add(egui::Label::new(RichText::new(crate::VERSION).small().color(t.text_weak)).selectable(false));
                        }
                    }
                });
            });
        });
    }

    // ── Bars ────────────────────────────────────────────────────────────────

    fn icon(&self, ui: &mut egui::Ui, glyph: &str, on: bool, hint: &str) -> bool {
        let color = if on { self.theme.accent } else { self.theme.text_weak };
        ui.add(egui::Button::new(RichText::new(glyph).size(17.0).color(color)).frame_when_inactive(false).min_size(vec2(30.0, 26.0)))
            .on_hover_text(hint)
            .clicked()
    }

    /// Top bar: media controls across the full width.
    fn transport(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        let dur = self.duration();
        let pos = self.position();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let hint = |c| self.keymap.hint(c);
            if self.icon(ui, "⏮", true, &format!("previous ({})", hint(Cmd::Prev))) {
                acts.push(Action::Prev);
            }
            let (g, h) = if self.playing() { ("⏸", "pause") } else { ("▶", "play") };
            if self.icon(ui, g, true, &format!("{h} ({})", hint(Cmd::PlayPause))) {
                acts.push(Action::Toggle);
            }
            if self.icon(ui, "⏭", true, &format!("next ({})", hint(Cmd::Next))) {
                acts.push(Action::Next);
            }
            ui.separator();
            let sh = format!("shuffle: {} ({})", if self.shuffle { "on" } else { "off" }, hint(Cmd::Shuffle));
            if self.icon(ui, "🔀", self.shuffle, &sh) {
                acts.push(Action::ToggleShuffle);
            }
            let rg = if self.repeat == Repeat::One { "🔂" } else { "🔁" };
            if self.icon(ui, rg, self.repeat != Repeat::Off, &format!("{} ({})", self.repeat.describe(), hint(Cmd::Repeat))) {
                acts.push(Action::CycleRepeat);
            }
            ui.separator();

            let shown = self.seek_drag.unwrap_or(pos).min(dur.max(0.0));
            let time = if self.track_loading {
                match self.track_buf.as_ref().map(|b| b.progress()) {
                    Some((got, Some(total))) if total > 0 => format!("buffering {}%", got * 100 / total),
                    Some((got, None)) => format!("buffering {} KB", got / 1024),
                    _ => "buffering…".to_string(),
                }
            } else {
                format!("{} / {}", fmt_dur(shown), fmt_dur(dur))
            };
            ui.label(RichText::new(time).monospace().color(t.text_weak));

            // Seek bar fills the space left of the volume control.
            let vol_w = 100.0;
            ui.spacing_mut().slider_width = (ui.available_width() - vol_w - 40.0).max(80.0);
            let mut p = shown;
            let r = ui.add_enabled(dur > 0.0, egui::Slider::new(&mut p, 0.0..=dur.max(1.0)).show_value(false));
            if r.dragged() {
                self.seek_drag = Some(p);
            }
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                self.seek_drag = None;
                acts.push(Action::Seek(p));
            }

            let vg = if self.volume == 0.0 { "🔇" } else if self.volume < 0.5 { "🔈" } else { "🔊" };
            ui.label(RichText::new(vg).color(t.text_weak));
            ui.spacing_mut().slider_width = vol_w;
            let mut v = self.volume;
            if ui.add(egui::Slider::new(&mut v, 0.0..=1.0).show_value(false)).changed() {
                acts.push(Action::Volume(v));
            }
        });
    }

    /// Bottom bar: now playing on the left; server, connection, log, settings on the right.
    fn bottom_bar(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        ui.horizontal(|ui| {
            // With our own title bar, now playing lives up there instead.
            let song = if self.cfg.system_titlebar { self.current_song() } else { None };
            match song {
                _ if !self.cfg.system_titlebar => {}
                Some(s) => {
                    let artist = s.artist.clone().unwrap_or_default();
                    ui.label(RichText::new(format!("{artist} — {}", s.title)).strong().color(t.text_strong));
                    let fmt = s.suffix.clone().unwrap_or_default();
                    ui.label(RichText::new(format!("{}  ·  {fmt}", s.album.clone().unwrap_or_default())).color(t.text_weak));
                }
                None => {
                    ui.label(RichText::new("stopped").color(t.text_weak));
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.icon(ui, "⚙", false, "settings") {
                    acts.push(Action::OpenSettings(SettingsTab::General));
                }

                let errs = self.unseen_errors;
                let lk = self.keymap.hint(Cmd::Log);
                let hint = match (self.show_log, errs) {
                    (true, _) => format!("hide log ({lk})"),
                    (false, 0) => format!("show log ({lk})"),
                    (false, n) => format!("show log ({lk}) · {n} new error(s)"),
                };
                let color = if errs > 0 { t.error } else if self.show_log { t.accent } else { t.text_weak };
                let r = ui.add(egui::Button::new(RichText::new("📄").size(16.0).color(color)).frame_when_inactive(false).min_size(vec2(30.0, 24.0)));
                if r.on_hover_text(hint).clicked() {
                    acts.push(Action::ToggleLog);
                }
                if errs > 0 {
                    ui.label(RichText::new(errs.to_string()).small().color(t.error));
                }

                // Connection: one icon showing the active choice; click opens the list.
                let srv = self.active.as_ref().and_then(|n| self.cfg.server(n)).cloned();
                let link = self.link;
                let connecting = self.connecting;
                let describe = |p: Prefer| match (p, &srv) {
                    (Prefer::Auto, _) if connecting => "auto: connecting…".to_string(),
                    (Prefer::Auto, _) => format!("auto: internal, then external, then offline — now {}", link.label()),
                    (Prefer::Internal, Some(s)) => format!("internal: {}", or_unset(&s.internal_url)),
                    (Prefer::External, Some(s)) => format!("external: {}", or_unset(&s.external_url)),
                    (Prefer::Offline, _) => "offline: cached music only".to_string(),
                    (p, None) => p.label().to_string(),
                };
                let color = if connecting { t.text_weak } else if link == Link::Offline { t.offline } else { t.accent };
                let r = ui.add(
                    egui::Button::new(RichText::new(self.conn.icon()).size(15.0).color(color)).frame_when_inactive(false).min_size(vec2(28.0, 24.0)),
                );
                let r = r.on_hover_text(describe(self.conn));
                egui::Popup::menu(&r).show(|ui| {
                    for p in Prefer::ALL {
                        if ui.selectable_label(self.conn == p, format!("{}  {}", p.icon(), p.label())).on_hover_text(describe(p)).clicked() {
                            acts.push(Action::SetConn(p));
                        }
                    }
                });
                ui.add_space(4.0);

                let active = self.active.clone().unwrap_or_else(|| "no server".into());
                egui::ComboBox::from_id_salt("server").selected_text(active.clone()).width(120.0).show_ui(ui, |ui| {
                    for s in &self.cfg.servers {
                        if ui.selectable_label(s.name == active, &s.name).clicked() {
                            acts.push(Action::Connect(s.name.clone()));
                        }
                    }
                });

                if let SyncState::Running { done, total } = self.sync {
                    let text = if total == 0 { "syncing library…".to_string() } else { format!("syncing library {done}/{total}") };
                    ui.label(RichText::new(text).small().color(t.text_weak))
                        .on_hover_text("downloading the library into the local database; browsing and filtering use it");
                }
            });
        });
    }

    fn log_pane(&self, ui: &mut egui::Ui) {
        let t = self.theme;
        egui::ScrollArea::vertical().id_salt("log").stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
            for l in &self.log {
                let secs = l.at.as_secs();
                let ts = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
                let color = if l.level == Level::Error { t.error } else { t.text_weak };
                ui.label(RichText::new(format!("{ts}  {}", l.text)).monospace().small().color(color));
            }
        });
    }

    // ── Browse ──────────────────────────────────────────────────────────────

    /// Browse tabs with the search box filling the rest of the row.
    fn tabs(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let mut tabs = vec![Tab::Files, Tab::Artists, Tab::Albums, Tab::Playlists];
        if !self.last_query.is_empty() {
            tabs.push(Tab::Search);
        }
        let labels: Vec<(String, bool, String)> = tabs
            .iter()
            .map(|tab| {
                let l = if *tab == Tab::Search { format!("{} {}", tab.icon(), self.last_query) } else { tab.icon().into() };
                let hint = match tab {
                    Tab::Files => format!("files ({})", self.keymap.hint(Cmd::Files)),
                    Tab::Search => format!("search results for '{}'", self.last_query),
                    t => t.label().to_string(),
                };
                (l, self.tab == *tab, hint)
            })
            .collect();
        let searching = self.tab == Tab::Search;
        let search_hint = format!("search  {}", self.keymap.hint(Cmd::Search));
        let (mut close, mut submit) = (false, false);
        let query = &mut self.query;
        let clicked = tab_strip(ui, self.theme, &labels, |ui| {
            if searching && ui.small_button("x").on_hover_text("close search").clicked() {
                close = true;
            }
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let r = ui.add(
                    TextEdit::singleline(query).id(egui::Id::unique("search")).hint_text(search_hint).desired_width(ui.available_width().max(80.0)),
                );
                submit = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            });
        });
        if let Some(i) = clicked {
            acts.push(Action::SetTab(tabs[i]));
        }
        if close {
            acts.push(Action::ClearSearch);
        }
        if submit {
            acts.push(Action::Search);
        }
        ui.add_space(4.0);
    }

    fn browse_pane(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        self.tabs(ui, acts);
        if self.tab != Tab::Search {
            let hint = format!("filter {}", self.tab.label());
            let filter = self.filters.entry(self.tab).or_default();
            ui.horizontal(|ui| {
                if !filter.is_empty() && ui.small_button("x").on_hover_text("clear filter").clicked() {
                    filter.clear();
                }
                ui.add(TextEdit::singleline(filter).hint_text(hint).desired_width(f32::INFINITY));
            });
        }
        if self.backend.is_none() {
            ui.label(RichText::new(if self.connecting { "connecting…" } else { "not connected" }).color(self.theme.text_weak));
            return;
        }
        let f = self.filters.get(&self.tab).map(|s| s.trim().to_lowercase()).unwrap_or_default();
        let deep = self.tab == Tab::Files && !f.is_empty();
        if deep {
            self.update_file_hits(&f);
        }
        let keep = |s: &str| f.is_empty() || s.to_lowercase().contains(&f);
        let v = View { app: self };
        egui::ScrollArea::vertical().id_salt("browse").auto_shrink(false).show(ui, |ui| match self.tab {
            Tab::Files => {
                if let Some(roots) = v.status(ui, &self.roots) {
                    if deep {
                        if !v.filter_status(ui) {
                            return;
                        }
                        match roots.as_slice() {
                            [(key, _)] => v.children_matching(ui, key, &f, acts),
                            _ => {
                                for (key, name) in roots {
                                    if v.is_hit(key) {
                                        v.dir(ui, key, name, acts);
                                    } else if v.has_hits_below(key) {
                                        v.dir_matching(ui, key, name, &f, acts);
                                    }
                                }
                            }
                        }
                        return;
                    }
                    match roots.as_slice() {
                        // One music folder: show its contents directly, no root row.
                        [(key, _)] => v.children(ui, key, &keep, acts),
                        _ => {
                            for (key, name) in roots {
                                if keep(name) {
                                    v.dir(ui, key, name, acts);
                                }
                            }
                        }
                    }
                }
            }
            Tab::Artists => {
                if let Some(list) = v.status(ui, &self.artists) {
                    for a in list.iter().filter(|a| keep(&a.name)) {
                        v.artist(ui, &a.id, &a.name, a.album_count, acts);
                    }
                }
            }
            Tab::Albums => {
                if let Some(list) = v.status(ui, &self.albums) {
                    let rows: Vec<_> = list
                        .iter()
                        .filter(|a| keep(&a.name) || a.artist.as_deref().is_some_and(&keep))
                        .collect();
                    let h = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
                    egui::ScrollArea::vertical().id_salt("albums_rows").auto_shrink(false).show_rows(ui, h, rows.len(), |ui, range| {
                        for a in &rows[range] {
                            v.album(ui, a, true, acts);
                        }
                    });
                }
            }
            Tab::Playlists => {
                if let Some(list) = v.status(ui, &self.playlists) {
                    for p in list.iter().filter(|p| keep(&p.name)) {
                        let text = format!("{}   {} · {}", p.name, p.song_count.unwrap_or(0), fmt_dur(p.duration.unwrap_or(0) as f64));
                        ui.horizontal(|ui| {
                            v.row(ui, RichText::new(text), Sel::Playlist { id: p.id.clone(), name: p.name.clone() }, None, None, acts)
                        });
                    }
                }
            }
            Tab::Search => {
                if let Some(res) = v.status(ui, &self.search) {
                    let head = |ui: &mut egui::Ui, s: &str, n: usize| {
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("{s} ({n})")).strong().color(self.theme.accent));
                    };
                    head(ui, "artists", res.artist.len());
                    for a in &res.artist {
                        v.artist(ui, &a.id, &a.name, a.album_count, acts);
                    }
                    head(ui, "albums", res.album.len());
                    for a in &res.album {
                        v.album(ui, a, true, acts);
                    }
                    head(ui, "songs", res.song.len());
                    for s in &res.song {
                        v.song(ui, s, &res.song, song_line(s), acts);
                    }
                }
            }
        });
    }

    // ── Queue ───────────────────────────────────────────────────────────────

    fn queue_pane(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        ui.horizontal(|ui| {
            ui.label(RichText::new("🎼").size(17.0)).on_hover_text("queue");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let total: i64 = self.queue.iter().map(|s| s.duration.unwrap_or(0)).sum();
                ui.label(RichText::new(format!("{} tracks · {}", self.queue.len(), fmt_dur(total as f64))).weak());
            });
        });
        ui.separator();

        // Playlist and clear controls along the bottom (below the song info).
        egui::Panel::bottom("queue_actions").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.playlist_name).hint_text("playlist name").desired_width(140.0));
                if ui.small_button("save as playlist").clicked() {
                    acts.push(Action::SaveAsPlaylist);
                }
                let pls: Vec<(String, String)> = match &self.playlists {
                    Load::Ready(p) => p.iter().map(|p| (p.id.clone(), p.name.clone())).collect(),
                    _ => Vec::new(),
                };
                egui::ComboBox::from_id_salt("overwrite").selected_text("overwrite playlist").show_ui(ui, |ui| {
                    if pls.is_empty() {
                        ui.label(RichText::new("open the playlists tab to load them").color(t.text_weak));
                    }
                    for (id, name) in pls {
                        if ui.button(&name).clicked() {
                            acts.push(Action::OverwritePlaylist(id, name));
                        }
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.queue.is_empty() && ui.small_button("clear").clicked() {
                        acts.push(Action::QueueClear);
                    }
                });
            });
        });

        // Song info: shown while exactly one queue row is selected.
        if let [i] = self.queue_sel.iter().copied().collect::<Vec<_>>()[..] {
            if let Some(song) = self.queue.get(i).cloned() {
                egui::Panel::bottom("song_info").resizable(true).default_size(170.0).show(ui, |ui| self.song_info(ui, &song, acts));
            }
        }

        let h = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let playing = self.playing();
        // Cached rows in normal text; not-yet-downloaded rows slightly grey.
        let not_cached = mix(t.text, t.text_weak, 0.55);
        let mut area = egui::ScrollArea::vertical().id_salt("queue").auto_shrink(false);
        if let Some(i) = self.queue_scroll_to.take() {
            // Keep the keyboard cursor in view: scroll only if it left the visible rows.
            let (first, last) = self.queue_visible;
            if i < first {
                area = area.vertical_scroll_offset(i as f32 * h);
            } else if i + 1 >= last {
                let rows = last.saturating_sub(first).max(2);
                area = area.vertical_scroll_offset((i + 2).saturating_sub(rows) as f32 * h);
            }
        }
        let pointer = ui.ctx().pointer_latest_pos();
        let dragging = self.queue_drag.is_some();
        let mut drop_at = None;
        let mut picked_up = None;
        let out = area.show_rows(ui, h, self.queue.len(), |ui, range| {
            let mut last_rect = None;
            for i in range.clone() {
                let s = &self.queue[i];
                let cur = self.current == Some(i);
                let mut text = RichText::new(format!("{:>3}  {}", i + 1, song_line(s)));
                let moving = self.queue_drag.as_ref().is_some_and(|d| d.contains(&i));
                text = if moving {
                    text.color(t.text_weak).italics()
                } else if cur {
                    text.strong().color(t.accent)
                } else if self.cached.contains_key(&s.id) {
                    text.color(t.text)
                } else {
                    text.color(not_cached)
                };
                let row = ui.horizontal(|ui| {
                    let marker = match (cur, playing) {
                        (true, true) => "▶",
                        (true, false) => "⏸",
                        _ => " ",
                    };
                    ui.label(RichText::new(marker).color(t.accent).monospace());
                    // Senses drags too: a long press then a move picks the row up. (A separate
                    // drag-only overlay would swallow clicks and start dragging on press.)
                    let r = ui.add(egui::Button::selectable(self.queue_sel.contains(&i), text).truncate().sense(egui::Sense::click_and_drag()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(fmt_dur(s.duration.unwrap_or(0) as f64)).monospace().color(t.text_weak));
                    });
                    // Long press picks the row up for dragging; a quick press-and-move
                    // does nothing, so clicks and selection stay as they were.
                    let held = ui.input(|inp| inp.pointer.press_start_time().map(|t| inp.time - t)).unwrap_or(0.0);
                    if !dragging && r.is_pointer_button_down_on() {
                        if held >= QUEUE_HOLD {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                        } else {
                            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(QUEUE_HOLD - held));
                        }
                    }
                    if !dragging && r.drag_started() && held >= QUEUE_HOLD {
                        picked_up = Some(i);
                    }
                    if r.double_clicked() {
                        acts.push(Action::QueuePlay(i));
                    } else if r.clicked() {
                        let m = ui.input(|i| i.modifiers);
                        acts.push(Action::QueueClick(i, m.command, m.shift));
                    }
                    let song = s.clone();
                    r.context_menu(|ui| {
                        if ui.button("play").clicked() {
                            acts.push(Action::QueuePlay(i));
                        }
                        if ui.button(format!("remove  ({})", self.keymap.hint(Cmd::Remove))).clicked() {
                            acts.push(Action::QueueRemove(i));
                        }
                        if ui.button("cache for offline").clicked() {
                            acts.push(Action::Cache(Sel::Song(Box::new(song.clone()))));
                        }
                    });
                });
                // While dragging: the drop goes above or below the row under the pointer.
                let rect = row.response.rect;
                if let (true, Some(p)) = (dragging, pointer) {
                    if p.y >= rect.top() && p.y < rect.bottom() {
                        let below = p.y >= rect.center().y;
                        drop_at = Some(if below { i + 1 } else { i });
                        let y = if below { rect.bottom() } else { rect.top() };
                        ui.painter().hline(rect.x_range(), y, Stroke::new(2.0, t.accent));
                    }
                }
                last_rect = Some(rect);
            }
            if let (true, Some(p), Some(rect)) = (dragging, pointer, last_rect) {
                // Past the last row: drop at the end.
                if range.end == self.queue.len() && p.y >= rect.bottom() && ui.clip_rect().contains(p) {
                    drop_at = Some(self.queue.len());
                    ui.painter().hline(rect.x_range(), rect.bottom(), Stroke::new(2.0, t.accent));
                }
                // Near the top or bottom edge: scroll so rows out of view can be reached.
                let clip = ui.clip_rect();
                let speed = 6.0;
                if p.y < clip.top() + h {
                    ui.scroll_with_delta(vec2(0.0, speed));
                    ui.ctx().request_repaint();
                } else if p.y > clip.bottom() - h {
                    ui.scroll_with_delta(vec2(0.0, -speed));
                    ui.ctx().request_repaint();
                }
            }
            (range.start, range.end)
        });
        self.queue_visible = out.inner;

        if let Some(i) = picked_up {
            // A selected row carries the whole selection with it.
            let rows = if self.queue_sel.contains(&i) { self.queue_sel.clone() } else { std::collections::BTreeSet::from([i]) };
            self.queue_sel = rows.clone();
            self.queue_drag = Some(rows);
        }
        if let Some(rows) = self.queue_drag.clone() {
            self.queue_drop = drop_at;
            let ctx = ui.ctx().clone();
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            if let Some(p) = pointer {
                let what = if rows.len() == 1 { "1 track".to_string() } else { format!("{} tracks", rows.len()) };
                let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("queue_drag_label"));
                ctx.layer_painter(layer).text(p + vec2(14.0, 4.0), egui::Align2::LEFT_TOP, what, egui::FontId::proportional(13.0), t.text_strong);
            }
            let (released, esc) = ctx.input(|i| (!i.pointer.primary_down(), i.key_pressed(Key::Escape)));
            if released || esc {
                if let (false, Some(before)) = (esc, self.queue_drop) {
                    acts.push(Action::QueueReorder(rows, before));
                }
                self.queue_drag = None;
                self.queue_drop = None;
            }
        }
    }


    /// Cover art plus the song's tag and audio details.
    fn song_info(&self, ui: &mut egui::Ui, s: &Child, acts: &mut Vec<Action>) {
        let t = self.theme;
        const COVER: f32 = 140.0;
        ui.add_space(6.0);
        ui.horizontal_top(|ui| {
            // Cover
            let (rect, _) = ui.allocate_exact_size(vec2(COVER, COVER), egui::Sense::hover());
            match s.cover_art.as_ref().map(|id| (id, self.covers.get(id))) {
                Some((_, Some(Load::Ready(tex)))) => {
                    egui::Image::new(tex).corner_radius(3).paint_at(ui, rect);
                }
                Some((id, None)) => {
                    acts.push(Action::LoadCover(id.clone()));
                    no_cover(ui, rect, t, "loading…");
                }
                Some((_, Some(Load::Loading))) => no_cover(ui, rect, t, "loading…"),
                _ => no_cover(ui, rect, t, "no cover"),
            }
            ui.add_space(8.0);

            egui::ScrollArea::vertical().id_salt("song_info").auto_shrink([false, false]).show(ui, |ui| {
                ui.label(RichText::new(&s.title).strong().size(15.0).color(t.text_strong));
                let artist = s.display_artist.clone().or_else(|| s.artist.clone()).unwrap_or_default();
                ui.label(RichText::new(artist).color(t.text));
                ui.add_space(4.0);

                let opt = |v: Option<String>| v.filter(|v| !v.is_empty());
                let mut rows: Vec<(&str, String)> = Vec::new();
                let mut push = |k, v: Option<String>| {
                    if let Some(v) = opt(v) {
                        rows.push((k, v));
                    }
                };
                push("album", s.album.clone());
                push("album artist", s.display_album_artist.clone());
                push(
                    "track",
                    match (s.track, s.disc_number) {
                        (Some(tr), Some(d)) => Some(format!("{tr} · disc {d}")),
                        (Some(tr), None) => Some(tr.to_string()),
                        (None, Some(d)) => Some(format!("disc {d}")),
                        _ => None,
                    },
                );
                push("year", s.year.map(|y| y.to_string()));
                let genres = s.genres.as_ref().map(|g| g.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", "));
                push("genre", genres.filter(|g| !g.is_empty()).or_else(|| s.genre.clone()));
                push("composer", s.display_composer.clone());
                push("length", s.duration.map(|d| fmt_dur(d as f64)));
                push("bpm", s.bpm.filter(|b| *b > 0).map(|b| b.to_string()));

                // Audio
                let fmt = match (&s.suffix, &s.content_type) {
                    (Some(x), Some(ct)) => Some(format!("{x}  ({ct})")),
                    (Some(x), None) => Some(x.clone()),
                    (None, ct) => ct.clone(),
                };
                push("format", fmt);
                push("bitrate", s.bit_rate.filter(|b| *b > 0).map(|b| format!("{b} kbps")));
                let mut detail = Vec::new();
                if let Some(r) = s.sampling_rate.filter(|r| *r > 0) {
                    detail.push(format!("{:.1} kHz", r as f64 / 1000.0));
                }
                if let Some(d) = s.bit_depth.filter(|d| *d > 0) {
                    detail.push(format!("{d}-bit"));
                }
                if let Some(c) = s.channel_count.filter(|c| *c > 0) {
                    detail.push(match c {
                        1 => "mono".to_string(),
                        2 => "stereo".to_string(),
                        n => format!("{n} ch"),
                    });
                }
                push("audio", Some(detail.join(" · ")));
                push("size", s.size.map(|b| super::size(b as u64)));

                // What this client actually receives.
                let stream = match self.backend.as_ref().map(|b| &b.server) {
                    Some(srv) if srv.transcodes() => {
                        let f = s.transcoded_suffix.clone().unwrap_or_else(|| {
                            let f = srv.format.trim();
                            if f.is_empty() { "server default".to_string() } else { f.to_string() }
                        });
                        let br = if srv.max_bitrate > 0 { format!(" @ {} kbps", srv.max_bitrate) } else { String::new() };
                        format!("transcoded → {f}{br}")
                    }
                    _ => "original file".to_string(),
                };
                push("stream", Some(stream));
                push(
                    "local",
                    Some(if self.cached.contains_key(&s.id) { "cached".to_string() } else { "not downloaded".to_string() }),
                );

                if let Some(rg) = &s.replay_gain {
                    let mut g = Vec::new();
                    if let Some(v) = rg.track_gain {
                        g.push(format!("track {v:+.2} dB"));
                    }
                    if let Some(v) = rg.album_gain {
                        g.push(format!("album {v:+.2} dB"));
                    }
                    push("replay gain", Some(g.join(" · ")));
                }
                push("plays", s.play_count.map(|p| p.to_string()));
                push("rating", s.user_rating.filter(|r| *r > 0).map(|r| "★".repeat(r as usize)));
                push("starred", s.starred.as_ref().map(|_| "yes".to_string()));
                push("comment", s.comment.clone());
                push("isrc", s.isrc.as_ref().map(|v| v.join(", ")));
                push("musicbrainz", s.music_brainz_id.clone());
                push("path", s.path.clone());

                egui::Grid::new("song_info_grid").num_columns(2).spacing([12.0, 2.0]).striped(false).show(ui, |ui| {
                    for (k, v) in rows {
                        ui.label(RichText::new(k).color(t.text_weak));
                        ui.add(egui::Label::new(RichText::new(v).color(t.text)).wrap());
                        ui.end_row();
                    }
                });
            });
        });
    }

    // ── Settings overlay ────────────────────────────────────────────────────

    fn settings_footer(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), Layout::right_to_left(Align::Center), |ui| {
            if ui.button("close").on_hover_text("esc").clicked() {
                acts.push(Action::CloseSettings);
            }
            ui.label(RichText::new(self.cfg_path.display().to_string()).small().color(t.text_weak));
        });
        ui.add_space(2.0);
    }

    fn settings_body(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        egui::Panel::left("settings_nav").resizable(false).exact_size(140.0).show(ui, |ui| {
            ui.add_space(4.0);
            for (tab, label) in [(SettingsTab::General, "general"), (SettingsTab::Servers, "servers"), (SettingsTab::Theme, "theme"), (SettingsTab::Keys, "keys")] {
                let on = self.settings_tab == tab;
                let text = RichText::new(label).color(if on { t.text_strong } else { t.text });
                if ui.add(egui::Button::selectable(on, text).min_size(vec2(ui.available_width(), 24.0))).clicked() {
                    acts.push(Action::OpenSettings(tab));
                }
            }
        });
        ui.add_space(4.0);
        match self.settings_tab {
            SettingsTab::General => self.settings_general(ui, acts),
            SettingsTab::Servers => self.settings_servers(ui, acts),
            SettingsTab::Theme => self.settings_theme(ui, acts),
            SettingsTab::Keys => self.settings_keys(ui),
        }
    }

    fn settings_general(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        egui::Grid::new("general").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("config file");
            ui.label(RichText::new(self.cfg_path.display().to_string()).color(t.text_weak));
            ui.end_row();

            ui.label("cache database");
            ui.vertical(|ui| {
                ui.add(TextEdit::singleline(&mut self.cfg.cache).desired_width(360.0));
                ui.label(RichText::new("takes effect on restart").small().color(t.text_weak));
            });
            ui.end_row();

            ui.label("library");
            ui.horizontal(|ui| {
                let (status, can) = match &self.sync {
                    SyncState::Idle => ("not synced this session".to_string(), true),
                    SyncState::Running { done, total } => (format!("syncing… {done}/{total} folders"), false),
                    SyncState::Done(at) => (format!("synced {} ago", fmt_dur(at.elapsed().as_secs_f64())), true),
                    SyncState::Failed => ("last sync failed (see log)".to_string(), true),
                };
                ui.label(RichText::new(status).color(t.text_weak));
                let online = self.backend.as_ref().is_some_and(|b| b.online());
                if ui.add_enabled(can && online, egui::Button::new("resync now")).on_hover_text("walk the whole folder tree again").clicked() {
                    acts.push(Action::Resync);
                }
            });
            ui.end_row();

            ui.label("cache contents");
            let stats = match self.cache_stats {
                Some((files, bytes)) => format!("{files} files · {} MB · no size cap", bytes / 1_000_000),
                None if self.db.is_none() => "database unavailable".to_string(),
                None => "…".to_string(),
            };
            ui.label(RichText::new(stats).color(t.text_weak));
            ui.end_row();

            ui.label("system tray");
            ui.vertical(|ui| {
                ui.checkbox(&mut self.cfg.tray, "show a tray icon; minimizing hides to the tray");
                let note = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    "takes effect on restart · on Wayland the window then runs via XWayland (windows can't hide on Wayland)"
                } else {
                    "takes effect on restart"
                };
                ui.label(RichText::new(note).small().color(t.text_weak));
            });
            ui.end_row();

            ui.label("title bar");
            ui.checkbox(&mut self.cfg.system_titlebar, "use the system title bar instead of the built-in one");
            ui.end_row();

            ui.label("default server");
            let names: Vec<String> = self.cfg.servers.iter().map(|s| s.name.clone()).collect();
            let shown = if self.cfg.default_server.is_empty() { "(first)".to_string() } else { self.cfg.default_server.clone() };
            egui::ComboBox::from_id_salt("default_server").selected_text(shown).show_ui(ui, |ui| {
                for n in names {
                    ui.selectable_value(&mut self.cfg.default_server, n.clone(), n);
                }
            });
            ui.end_row();
        });
    }

    fn settings_servers(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        egui::Panel::left("srv_list").resizable(false).exact_size(160.0).show(ui, |ui| {
            for (i, s) in self.cfg.servers.iter().enumerate() {
                let label = if s.name == self.cfg.default_server { format!("{}  (default)", s.name) } else { s.name.clone() };
                if ui.add(egui::Button::selectable(self.server_sel == i, label).truncate()).clicked() {
                    self.server_sel = i;
                }
            }
            ui.add_space(6.0);
            if ui.button("+ add server").clicked() {
                acts.push(Action::AddServer);
            }
        });
        let i = self.server_sel;
        let Some(s) = self.cfg.servers.get_mut(i) else {
            ui.label(RichText::new("no servers — add one").color(t.text_weak));
            return;
        };
        let was_active = self.active.as_deref() == Some(s.name.as_str());
        let was_default = self.cfg.default_server == s.name;
        egui::ScrollArea::vertical().id_salt("srv_edit").show(ui, |ui| {
            egui::Grid::new("srv_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                field(ui, "name", &mut s.name, false, "");
                section(ui, "addresses", t);
                field(ui, "internal url", &mut s.internal_url, false, "http://192.168.1.10:4747");
                field(ui, "external url", &mut s.external_url, false, "https://music.example.com");
                ui.label("prefer");
                ui.horizontal(|ui| {
                    for p in Prefer::ALL {
                        ui.selectable_value(&mut s.prefer, p, p.label());
                    }
                });
                ui.end_row();
                ui.label("tls");
                ui.checkbox(&mut s.insecure, "accept self-signed / invalid certificates");
                ui.end_row();

                section(ui, "login", t);
                field(ui, "username", &mut s.username, false, "");
                field(ui, "password", &mut s.password, true, "");
                field(ui, "password cmd", &mut s.password_cmd, false, "pass show music  (instead of password)");
                field(ui, "api key", &mut s.api_key, true, "OpenSubsonic, instead of user/pass");

                section(ui, "streaming", t);
                ui.label("max bitrate");
                ui.add(egui::DragValue::new(&mut s.max_bitrate).range(0..=1411).suffix(" kbps")).on_hover_text("0 = no limit (original quality)");
                ui.end_row();
                field(ui, "format", &mut s.format, false, "raw / mp3 / opus");
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("test connection").clicked() {
                    acts.push(Action::TestServer(i));
                }
                if ui.button("delete server").clicked() {
                    acts.push(Action::DeleteServer(i));
                }
            });
            ui.label(RichText::new("address and login changes apply on the next connect").small().color(t.text_weak));
        });
        // Renaming follows through to the active and default server.
        let name = s.name.clone();
        if was_active {
            self.active = Some(name.clone());
        }
        if was_default {
            self.cfg.default_server = name;
        }
    }

    fn settings_theme(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Action>) {
        let t = self.theme;
        ui.horizontal(|ui| {
            ui.label("theme");
            let cur = self.cfg.theme.preset.clone();
            egui::ComboBox::from_id_salt("theme_preset").selected_text(theme::preset_label(&cur)).width(180.0).show_ui(ui, |ui| {
                for (id, label) in theme::PRESETS {
                    if ui.selectable_label(cur == id, label).clicked() {
                        acts.push(Action::SetPreset(id.to_string()));
                    }
                }
            });
            if self.cfg.theme.modified() {
                ui.label(RichText::new("modified").color(t.warning));
                if ui.small_button("reset").on_hover_text("restore the preset's colors").clicked() {
                    acts.push(Action::ResetTheme);
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("opacity");
            ui.add(egui::Slider::new(&mut self.cfg.theme.opacity, 0.2..=1.0).fixed_decimals(2))
                .on_hover_text("window background opacity; needs a compositor");
        });
        ui.add_space(6.0);
        ui.label(RichText::new("individual colors override the preset (#RRGGBB)").color(t.text_weak));
        ui.add_space(4.0);
        egui::ScrollArea::vertical().id_salt("theme_edit").show(ui, |ui| {
            egui::Grid::new("theme_grid").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                for (key, what, value) in self.cfg.theme.fields_mut() {
                    ui.label(key);
                    match theme::parse_hex(value) {
                        Some(mut c) => {
                            if ui.color_edit_button_srgba(&mut c).changed() {
                                *value = theme::to_hex(c);
                            }
                        }
                        None => {
                            ui.label(RichText::new("invalid").color(t.error));
                        }
                    }
                    ui.add(TextEdit::singleline(value).desired_width(80.0).font(egui::TextStyle::Monospace));
                    ui.label(RichText::new(what).color(t.text_weak));
                    ui.end_row();
                }
            });
        });
    }

    // ── Keys ────────────────────────────────────────────────────────────────

    fn keys(&mut self, ctx: &egui::Context, acts: &mut Vec<Action>) {
        if self.show_settings {
            // Settings → keys is waiting for a key: the next press becomes the binding.
            if let Some(cmd) = self.capturing {
                let got = ctx.input_mut(|i| {
                    let mut got = None;
                    i.events.retain(|e| match e {
                        egui::Event::Key { key, pressed: true, modifiers, .. } if got.is_none() => {
                            got = Some((*key, *modifiers));
                            false
                        }
                        egui::Event::Text(_) => false,
                        _ => true,
                    });
                    got
                });
                if let Some((key, m)) = got {
                    self.capturing = None;
                    if key != Key::Escape {
                        let b = keys::Binding { key, ctrl: m.command, alt: m.alt, shift: m.shift };
                        set_binding(&mut self.cfg.keys, cmd, keys::format(&b));
                    }
                }
                return;
            }
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                acts.push(Action::CloseSettings);
            }
            return;
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let km = &self.keymap;
        let pos = self.position();
        let mut cmds: Vec<(Cmd, Action)> = vec![
            (Cmd::PlayPause, Action::Toggle),
            (Cmd::Next, Action::Next),
            (Cmd::Prev, Action::Prev),
            (Cmd::SeekForward, Action::Seek(pos + 10.0)),
            (Cmd::SeekBack, Action::Seek(pos - 10.0)),
            (Cmd::Shuffle, Action::ToggleShuffle),
            (Cmd::Repeat, Action::CycleRepeat),
            (Cmd::Remove, Action::QueueRemoveSelected),
            (Cmd::SelectDown, Action::QueueMove(1, false)),
            (Cmd::SelectUp, Action::QueueMove(-1, false)),
            (Cmd::ExtendDown, Action::QueueMove(1, true)),
            (Cmd::ExtendUp, Action::QueueMove(-1, true)),
            (Cmd::Files, Action::SetTab(Tab::Files)),
            (Cmd::Log, Action::ToggleLog),
        ];
        if !self.queue_sel.is_empty() {
            cmds.push((Cmd::Deselect, Action::QueueDeselect));
        }
        // Commands on the browse selection.
        if let Some(sel) = &self.sel {
            cmds.push((Cmd::Add, Action::Queue(sel.clone())));
            cmds.push((Cmd::Replace, Action::Play(sel.clone())));
            cmds.push((Cmd::Cache, Action::Cache(sel.clone())));
            cmds.push((Cmd::Uncache, Action::Uncache(sel.clone())));
        }
        ctx.input(|i| {
            for (cmd, act) in cmds {
                if km.pressed(i, cmd) {
                    acts.push(act);
                }
            }
        });
        // Focus search, dropping the typed character so it doesn't land in the box.
        let search = ctx.input_mut(|i| {
            let hit = km.consume(i, Cmd::Search);
            if hit {
                i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
            }
            hit
        });
        if search {
            ctx.memory_mut(|m| m.request_focus(egui::Id::unique("search")));
        }
    }

    fn settings_keys(&mut self, ui: &mut egui::Ui) {
        let t = self.theme;
        ui.label(RichText::new("type keys (comma-separated), or press set and hit a key · empty disables").color(t.text_weak));
        ui.add_space(6.0);
        // Which commands share a key (shown as a warning).
        let mut by_key: std::collections::HashMap<String, Vec<&str>> = Default::default();
        for (cmd, id, _, _) in keys::CMDS {
            for b in self.keymap.bindings(cmd) {
                by_key.entry(keys::format(b)).or_default().push(id);
            }
        }
        egui::ScrollArea::vertical().id_salt("keys_edit").show(ui, |ui| {
            egui::Grid::new("keys_grid").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                for (cmd, id, what, def) in keys::CMDS {
                    ui.label(what);
                    let mut v = self.cfg.keys.get(id).cloned().unwrap_or_else(|| def.to_string());
                    let bad = keys::parse(&v).is_err();
                    let mut edit = TextEdit::singleline(&mut v).desired_width(140.0).font(egui::TextStyle::Monospace);
                    if bad {
                        edit = edit.text_color(t.error);
                    }
                    if ui.add_sized([150.0, 20.0], edit).changed() {
                        set_binding(&mut self.cfg.keys, cmd, v.clone());
                    }
                    ui.horizontal(|ui| {
                        let capturing = self.capturing == Some(cmd);
                        let label = if capturing { "press a key… (esc cancels)" } else { "set" };
                        if ui.selectable_label(capturing, label).clicked() {
                            self.capturing = if capturing { None } else { Some(cmd) };
                        }
                        if self.cfg.keys.contains_key(id) && ui.small_button("reset").on_hover_text(format!("default: {def}")).clicked() {
                            self.cfg.keys.remove(id);
                        }
                    });
                    let clash: Vec<&str> = self
                        .keymap
                        .bindings(cmd)
                        .iter()
                        .flat_map(|b| by_key.get(&keys::format(b)).into_iter().flatten().copied())
                        .filter(|other| *other != id)
                        .collect();
                    if bad {
                        ui.label(RichText::new("invalid").color(t.error));
                    } else if !clash.is_empty() {
                        ui.label(RichText::new(format!("also: {}", clash.join(", "))).color(t.warning));
                    } else {
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
        });
    }
}

/// Store a binding override, or drop it when it matches the default.
fn set_binding(over: &mut std::collections::BTreeMap<String, String>, cmd: Cmd, v: String) {
    if v.trim() == keys::default_binding(cmd) {
        over.remove(keys::id(cmd));
    } else {
        over.insert(keys::id(cmd).to_string(), v.trim().to_string());
    }
}

// ── Browse tree rendering ───────────────────────────────────────────────────

/// Read-only view over the app used while drawing the browse pane.
struct View<'a> {
    app: &'a App,
}

impl View<'_> {
    /// Show loading / error state; returns the data when ready.
    fn status<'b, T>(&self, ui: &mut egui::Ui, l: &'b Load<T>) -> Option<&'b T> {
        let t = self.app.theme;
        match l {
            Load::Ready(v) => Some(v),
            Load::Failed(e) => {
                ui.label(RichText::new(e).color(t.error));
                None
            }
            _ => {
                ui.label(RichText::new("loading…").color(t.text_weak));
                None
            }
        }
    }

    fn selected(&self, s: &Sel) -> bool {
        self.app.sel.as_ref() == Some(s)
    }

    /// Cache marker: all (●), some (◐) or none cached. `of` = total when known.
    fn mark(&self, ui: &mut egui::Ui, n: usize, of: Option<usize>) {
        let t = self.app.theme;
        let (g, c, h) = match (n, of) {
            (0, _) => (" ", t.text_weak, "not cached"),
            (n, Some(of)) if n >= of => ("●", t.cached, "cached"),
            _ => ("◐", t.partial, "partly cached"),
        };
        ui.label(RichText::new(g).color(c).monospace()).on_hover_text(h);
    }

    /// Selectable row with double-click to play and a right-click menu.
    fn row(&self, ui: &mut egui::Ui, text: RichText, sel: Sel, cached: Option<(usize, Option<usize>)>, dbl: Option<Action>, acts: &mut Vec<Action>) {
        let (n, of) = cached.unwrap_or((0, None));
        self.mark(ui, n, of);
        let r = ui.add(egui::Button::selectable(self.selected(&sel), text).truncate());
        if r.double_clicked() {
            acts.push(dbl.unwrap_or_else(|| Action::Play(sel.clone())));
        } else if r.clicked() {
            acts.push(Action::Select(sel.clone()));
        }
        let all_cached = matches!((n, of), (n, Some(of)) if n > 0 && n >= of);
        if r.secondary_clicked() {
            acts.push(Action::Select(sel.clone()));
        }
        r.context_menu(|ui| {
            let km = &self.app.keymap;
            if ui.button(format!("({}) Add", km.hint(Cmd::Add))).on_hover_text("add to the end of the queue").clicked() {
                acts.push(Action::Queue(sel.clone()));
            }
            if ui.button(format!("({}) Replace", km.hint(Cmd::Replace))).on_hover_text("clear the queue, add this, and play").clicked() {
                acts.push(Action::Play(sel.clone()));
            }
            ui.separator();
            if ui.add_enabled(!all_cached, egui::Button::new(format!("({}) Cache", km.hint(Cmd::Cache)))).on_hover_text("download for offline").clicked() {
                acts.push(Action::Cache(sel.clone()));
            }
            if ui.add_enabled(n > 0, egui::Button::new(format!("({}) Remove from cache", km.hint(Cmd::Uncache)))).clicked() {
                acts.push(Action::Uncache(sel.clone()));
            }
        });
    }

    /// Expandable node: header row plus a body drawn only while open.
    #[allow(clippy::too_many_arguments)]
    fn tree<F>(&self, ui: &mut egui::Ui, id: impl egui::AsIdSalt, text: RichText, sel: Sel, cached: (usize, Option<usize>), acts: &mut Vec<Action>, body: F)
    where
        F: FnOnce(&mut egui::Ui, &mut Vec<Action>),
    {
        self.tree_with(ui, id, false, text, sel, cached, acts, body)
    }

    #[allow(clippy::too_many_arguments)]
    fn tree_with<F>(
        &self,
        ui: &mut egui::Ui,
        id: impl egui::AsIdSalt,
        open: bool,
        text: RichText,
        sel: Sel,
        cached: (usize, Option<usize>),
        acts: &mut Vec<Action>,
        body: F,
    ) where
        F: FnOnce(&mut egui::Ui, &mut Vec<Action>),
    {
        let state = CollapsingState::load_with_default_open(ui.ctx(), ui.make_persistent_id(id), open);
        let mut head = Vec::new();
        state.show_header(ui, |ui| self.row(ui, text, sel, Some(cached), None, &mut head)).body(|ui| body(ui, acts));
        acts.extend(head);
    }

    fn song(&self, ui: &mut egui::Ui, song: &Child, siblings: &[Child], label: String, acts: &mut Vec<Action>) {
        let t = self.app.theme;
        let mut text = RichText::new(format!("{label}   {}", fmt_dur(song.duration.unwrap_or(0) as f64)));
        if !self.app.playable(song) {
            text = text.color(t.text_weak);
        }
        if self.app.current_song().is_some_and(|c| c.id == song.id) {
            text = text.strong().color(t.accent);
        }
        let cached = usize::from(self.app.cached.contains_key(&song.id));
        let start = siblings.iter().position(|x| x.id == song.id).unwrap_or(0);
        ui.horizontal(|ui| {
            self.row(ui, text, Sel::Song(Box::new(song.clone())), Some((cached, Some(1))), Some(Action::PlayFrom(siblings.to_vec(), start)), acts)
        });
    }

    /// A folder-tree directory; children load when first expanded.
    fn dir(&self, ui: &mut egui::Ui, key: &str, name: &str, acts: &mut Vec<Action>) {
        let files = match self.app.dirs.get(key) {
            Some(Load::Ready(v)) => Some(v.iter().filter(|e| matches!(e, Entry::File(_))).count()),
            _ => None,
        };
        let n = self.app.cached_by_parent.get(key).copied().unwrap_or(0);
        let sel = Sel::Folder { key: key.to_string(), name: name.to_string() };
        self.tree(ui, ("dir", key), RichText::new(format!("{name}/")), sel, (n, files.filter(|f| *f > 0)), acts, |ui, acts| {
            self.children(ui, key, &|_| true, acts)
        });
    }

    fn tree_hits(&self) -> Option<&crate::db::TreeHits> {
        match &self.app.file_hits.as_ref()?.hits {
            Load::Ready(h) => Some(h),
            _ => None,
        }
    }

    fn is_hit(&self, id: &str) -> bool {
        self.tree_hits().is_some_and(|h| h.hits.contains(id))
    }

    fn has_hits_below(&self, key: &str) -> bool {
        self.tree_hits().is_some_and(|h| h.below.contains(key))
    }

    /// Notes above the Files-filter results; false while there's nothing to show yet.
    fn filter_status(&self, ui: &mut egui::Ui) -> bool {
        let t = self.app.theme;
        let note = |ui: &mut egui::Ui, s: String| ui.label(RichText::new(s).small().color(t.text_weak));
        let syncing = matches!(self.app.sync, SyncState::Running { .. });
        let Some(h) = self.tree_hits() else {
            note(ui, "searching…".into());
            return false;
        };
        if h.hits.is_empty() {
            let more = if syncing { " yet — the library is still syncing" } else { "" };
            note(ui, format!("no matching folders or songs{more}"));
            return false;
        }
        if h.truncated {
            note(ui, format!("showing the first {FILE_HITS_LIMIT} matches; type more to narrow"));
        } else if syncing {
            note(ui, "library still syncing; more matches may appear".into());
        }
        true
    }

    /// A folder on the way to a Files-filter match: open by default, showing only
    /// what matches. Open state is kept per query, so a new search starts open.
    fn dir_matching(&self, ui: &mut egui::Ui, key: &str, name: &str, f: &str, acts: &mut Vec<Action>) {
        let n = self.app.cached_by_parent.get(key).copied().unwrap_or(0);
        let sel = Sel::Folder { key: key.to_string(), name: name.to_string() };
        self.tree_with(ui, ("fdir", key, f), true, RichText::new(format!("{name}/")), sel, (n, None), acts, |ui, acts| {
            self.children_matching(ui, key, f, acts)
        });
    }

    /// The entries of a directory that match the Files filter `f` (decided by the
    /// DB): matching folders in full, folders with matches inside opened, matching songs.
    fn children_matching(&self, ui: &mut egui::Ui, key: &str, f: &str, acts: &mut Vec<Action>) {
        let entries = match self.app.dirs.get(key) {
            None => {
                acts.push(Action::LoadDir(key.to_string()));
                ui.label(RichText::new("loading…").color(self.app.theme.text_weak));
                return;
            }
            Some(l) => match self.status(ui, l) {
                Some(e) => e,
                None => return,
            },
        };
        let songs: Vec<Child> = entries
            .iter()
            .filter_map(|e| match e {
                Entry::File(c) => Some((**c).clone()),
                _ => None,
            })
            .collect();
        for e in entries {
            match e {
                Entry::Dir { id, name } if self.is_hit(id) => self.dir(ui, id, name, acts),
                Entry::Dir { id, name } if self.has_hits_below(id) => self.dir_matching(ui, id, name, f, acts),
                Entry::File(c) if self.is_hit(&c.id) => self.song(ui, c, &songs, file_name(c), acts),
                _ => {}
            }
        }
    }

    /// The entries of a directory (loading it on first view); `keep` filters them.
    fn children(&self, ui: &mut egui::Ui, key: &str, keep: &dyn Fn(&str) -> bool, acts: &mut Vec<Action>) {
        match self.app.dirs.get(key) {
            None => {
                acts.push(Action::LoadDir(key.to_string()));
                ui.label(RichText::new("loading…").color(self.app.theme.text_weak));
            }
            Some(l) => {
                if let Some(entries) = self.status(ui, l) {
                    let songs: Vec<Child> = entries
                        .iter()
                        .filter_map(|e| match e {
                            Entry::File(c) => Some((**c).clone()),
                            _ => None,
                        })
                        .collect();
                    for e in entries {
                        match e {
                            Entry::Dir { id, name } if keep(name) => self.dir(ui, id, name, acts),
                            Entry::File(c) if keep(&c.title) => self.song(ui, c, &songs, file_name(c), acts),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    fn artist(&self, ui: &mut egui::Ui, id: &str, name: &str, albums: Option<i64>, acts: &mut Vec<Action>) {
        let text = match albums {
            Some(n) => format!("{name}  ({n})"),
            None => name.to_string(),
        };
        let n = self.app.cached_by_artist.get(id).copied().unwrap_or(0);
        let sel = Sel::Artist { id: id.to_string(), name: name.to_string() };
        let loaded = self.app.artist_albums.get(id);
        self.tree(ui, ("artist", id), RichText::new(text), sel, (n, None), acts, |ui, acts| match loaded {
            None => {
                acts.push(Action::LoadArtistAlbums(id.to_string()));
                ui.label(RichText::new("loading…").color(self.app.theme.text_weak));
            }
            Some(l) => {
                if let Some(list) = self.status(ui, l) {
                    for a in list {
                        self.album(ui, a, false, acts);
                    }
                }
            }
        });
    }

    /// Flat album row: double-click plays, `a` / right-click queues.
    fn album(&self, ui: &mut egui::Ui, a: &opensubsonic::data::AlbumId3, with_artist: bool, acts: &mut Vec<Action>) {
        let year = a.year.map(|y| format!(" [{y}]")).unwrap_or_default();
        let label = match (&a.artist, with_artist) {
            (Some(ar), true) => format!("{ar} — {}{year}", a.name),
            _ => format!("{}{year}", a.name),
        };
        let count = a.song_count.unwrap_or(0) as usize;
        let text = RichText::new(format!("{label}   {count} · {}", fmt_dur(a.duration.unwrap_or(0) as f64)));
        let n = self.app.cached_by_album.get(&a.id).copied().unwrap_or(0);
        ui.horizontal(|ui| {
            self.row(ui, text, Sel::Album { id: a.id.clone(), name: a.name.clone() }, Some((n, Some(count).filter(|c| *c > 0))), None, acts)
        });
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Tab strip: rounded-top tabs (label, active, hover hint) on a baseline that
/// opens under the active tab.
/// `extra` draws after the tabs on the same row. Returns the clicked index.
fn tab_strip(ui: &mut egui::Ui, t: Theme, tabs: &[(String, bool, String)], extra: impl FnOnce(&mut egui::Ui)) -> Option<usize> {
    let mut clicked = None;
    let row = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let mut active = None;
        for (i, (label, on, hint)) in tabs.iter().enumerate() {
            let text = RichText::new(label).size(16.0).color(if *on { t.text_strong } else { t.text_weak });
            let b = egui::Button::new(text)
                .corner_radius(CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 })
                .fill(if *on { t.background } else { t.surface })
                .stroke(if *on { Stroke::new(1.0, t.border) } else { Stroke::NONE })
                .min_size(vec2(36.0, 28.0));
            let r = ui.add(b).on_hover_text(hint);
            if r.clicked() {
                clicked = Some(i);
            }
            if *on {
                active = Some(r.rect);
            }
        }
        extra(ui);
        active
    });
    let y = row.response.rect.bottom();
    let p = ui.painter();
    p.hline(ui.max_rect().x_range(), y, Stroke::new(1.0, t.border));
    if let Some(r) = row.inner {
        p.hline(egui::Rangef::new(r.left() + 1.0, r.right() - 1.0), y, Stroke::new(1.0, t.background));
    }
    clicked
}

#[derive(Clone, Copy, PartialEq)]
enum WinButton {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// A title-bar window button, drawn with lines so it stays crisp at any scale.
fn window_button(ui: &mut egui::Ui, t: Theme, kind: WinButton, hint: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(40.0, 26.0), egui::Sense::click());
    let p = ui.painter();
    let hot = r.hovered() || r.has_focus();
    let fg = if hot && kind == WinButton::Close { egui::Color32::WHITE } else if hot { t.text_strong } else { t.text };
    if hot {
        let fill = if kind == WinButton::Close { egui::Color32::from_rgb(0xC4, 0x2B, 0x1C) } else { t.surface_hover };
        p.rect_filled(rect, 3.0, fill);
    }
    let c = rect.center();
    let s = Stroke::new(1.2, fg);
    let h = 5.0;
    match kind {
        WinButton::Minimize => {
            p.hline(egui::Rangef::new(c.x - h, c.x + h), c.y, s);
        }
        WinButton::Maximize => {
            p.rect_stroke(egui::Rect::from_center_size(c, vec2(2.0 * h, 2.0 * h)), 1.0, s, egui::StrokeKind::Middle);
        }
        WinButton::Restore => {
            let back = egui::Rect::from_min_size(c + vec2(-h + 2.0, -h), vec2(2.0 * h - 2.0, 2.0 * h - 2.0));
            let front = egui::Rect::from_min_size(c + vec2(-h, -h + 2.0), vec2(2.0 * h - 2.0, 2.0 * h - 2.0));
            p.line_segment([back.left_top(), back.right_top()], s);
            p.line_segment([back.right_top(), back.right_bottom()], s);
            p.rect_stroke(front, 1.0, s, egui::StrokeKind::Middle);
        }
        WinButton::Close => {
            p.line_segment([c + vec2(-h, -h), c + vec2(h, h)], s);
            p.line_segment([c + vec2(-h, h), c + vec2(h, -h)], s);
        }
    }
    r.on_hover_text(hint).clicked()
}

/// Without OS decorations there are no resize borders, so the outer few pixels
/// of the window start a resize (with the matching cursor).
fn resize_edges(ctx: &egui::Context) {
    use egui::{CursorIcon as C, ResizeDirection as D};
    let (maximized, fullscreen) = ctx.input(|i| (i.viewport().maximized == Some(true), i.viewport().fullscreen == Some(true)));
    let Some(p) = ctx.input(|i| i.pointer.latest_pos()) else { return };
    if maximized || fullscreen {
        return;
    }
    let r = ctx.content_rect();
    let (edge, corner) = (5.0, 12.0);
    let near = |d: f32, m: f32| d >= 0.0 && d < m;
    let (l, rt, tp, b) = (p.x - r.left(), r.right() - p.x, p.y - r.top(), r.bottom() - p.y);
    let (cl, cr, ct, cb) = (near(l, corner), near(rt, corner), near(tp, corner), near(b, corner));
    let dir = if (near(l, edge) || near(tp, edge)) && cl && ct {
        Some((D::NorthWest, C::ResizeNorthWest))
    } else if (near(rt, edge) || near(tp, edge)) && cr && ct {
        Some((D::NorthEast, C::ResizeNorthEast))
    } else if (near(l, edge) || near(b, edge)) && cl && cb {
        Some((D::SouthWest, C::ResizeSouthWest))
    } else if (near(rt, edge) || near(b, edge)) && cr && cb {
        Some((D::SouthEast, C::ResizeSouthEast))
    } else if near(l, edge) {
        Some((D::West, C::ResizeWest))
    } else if near(rt, edge) {
        Some((D::East, C::ResizeEast))
    } else if near(tp, edge) {
        Some((D::North, C::ResizeNorth))
    } else if near(b, edge) {
        Some((D::South, C::ResizeSouth))
    } else {
        None
    };
    if let Some((d, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(d));
        }
    }
}

/// How long a queue row must be held before it can be dragged (seconds).
const QUEUE_HOLD: f64 = 0.35;

fn section(ui: &mut egui::Ui, title: &str, t: Theme) {
    ui.label(RichText::new(title).strong().color(t.accent));
    ui.end_row();
}

fn field(ui: &mut egui::Ui, label: &str, value: &mut String, secret: bool, hint: &str) {
    ui.label(label);
    ui.add(TextEdit::singleline(value).password(secret).hint_text(hint.to_string()).desired_width(260.0));
    ui.end_row();
}

fn or_unset(s: &str) -> String {
    if s.trim().is_empty() { "(not set)".into() } else { s.to_string() }
}

fn song_line(s: &Child) -> String {
    match &s.artist {
        Some(a) => format!("{a} — {}", s.title),
        None => s.title.clone(),
    }
}

/// File name from the server path, falling back to "NN title".
fn file_name(c: &Child) -> String {
    c.path
        .as_deref()
        .and_then(|p| p.rsplit('/').next())
        .map(str::to_string)
        .unwrap_or_else(|| match c.track {
            Some(n) => format!("{n:02} {}", c.title),
            None => c.title.clone(),
        })
}

/// Placeholder square where the cover would be.
fn no_cover(ui: &egui::Ui, rect: egui::Rect, t: Theme, text: &str) {
    let p = ui.painter();
    p.rect_filled(rect, 3.0, t.surface);
    p.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(12.0), t.text_weak);
}

/// Blend two colors: 0.0 = `a`, 1.0 = `b`.
fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    egui::Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

pub(super) fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}
