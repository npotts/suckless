//! Read-only text views with a selection that right-click can act on:
//! "Copy" and "Select all", plus Ctrl+C / Ctrl+A.
//!
//! - `galley_view` shows laid-out text (Text, ANSI, JSON, XML) in a
//!   read-only text box, so selection is per character.
//! - `line_view` shows a virtualized list of lines (Hex, Base64, the text
//!   stream) and selects whole lines: click, shift+click, or drag.

use std::ops::RangeInclusive;
use std::sync::Arc;

use eframe::egui::text::CCursorRange;
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Galley, PointerButton};

use crate::icons;

/// Laid-out text in a read-only, selectable box filling the available space.
pub fn galley_view(ui: &mut egui::Ui, id: egui::Id, galley: &Arc<Galley>) {
    egui::ScrollArea::both().id_salt(id).auto_shrink(false).show(ui, |ui| {
        let edit_id = id.with("text");
        let before = TextEditState::load(ui.ctx(), edit_id).and_then(|s| s.cursor.char_range());
        let shown = galley.clone();
        let mut text: &str = shown.text();
        let mut layouter = |_: &egui::Ui, _: &dyn egui::TextBuffer, _: f32| shown.clone();
        let output = egui::TextEdit::multiline(&mut text)
            .id(edit_id)
            .layouter(&mut layouter)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .desired_width(f32::INFINITY)
            .show(ui);
        let response = output.response.response;
        // Any mouse button moves a text box's cursor, and clicking the menu
        // takes focus away (clearing the selection); so restore the selection
        // through the right-click and remember its text for the menu.
        let menu_text = edit_id.with("menu_text");
        let right_pressed = ui.input(|i| i.pointer.button_pressed(PointerButton::Secondary));
        if right_pressed && response.hovered() {
            set_range(ui.ctx(), edit_id, before);
            let text = before.filter(|r| !r.is_empty()).map(|r| r.slice_str(galley.text()).to_owned());
            ui.data_mut(|d| d.insert_temp(menu_text, text));
        }
        let selected: Option<String> = ui.data(|d| d.get_temp(menu_text)).flatten();
        response.context_menu(|ui| {
            if ui.add_enabled(selected.is_some(), egui::Button::new(icons::label(ui.ctx(), icons::COPY, "Copy"))).clicked() {
                ui.ctx().copy_text(selected.clone().unwrap_or_default());
                ui.close();
            }
            if ui.button(icons::label(ui.ctx(), icons::SELECT_ALL, "Select all")).clicked() {
                set_range(ui.ctx(), edit_id, Some(CCursorRange::select_all(galley)));
                ui.memory_mut(|m| m.request_focus(edit_id));
                ui.close();
            }
        });
    });
}

fn set_range(ctx: &egui::Context, id: egui::Id, range: Option<CCursorRange>) {
    if let Some(mut state) = TextEditState::load(ctx, id) {
        state.cursor.set_char_range(range);
        state.store(ctx, id);
    }
}

/// Which lines of a `line_view` are selected.
#[derive(Default)]
pub struct LineSelection {
    anchor: Option<usize>,
    end: usize,
    dragging: bool,
}

impl LineSelection {
    pub fn range(&self) -> Option<RangeInclusive<usize>> {
        self.anchor.map(|a| a.min(self.end)..=a.max(self.end))
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn select(&mut self, anchor: usize, end: usize) {
        self.anchor = Some(anchor);
        self.end = end;
    }
}

/// A virtualized list of `count` lines of equal height. `paint` draws line
/// `i`; `text` gives its plain text for copying.
pub fn line_view(
    ui: &mut egui::Ui,
    id: egui::Id,
    selection: &mut LineSelection,
    count: usize,
    follow: bool,
    mut paint: impl FnMut(&mut egui::Ui, usize),
    text: impl Fn(usize) -> String,
) {
    if selection.range().is_some_and(|r| *r.end() >= count) {
        selection.clear();
    }
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
    let (pointer, primary_down, shift) =
        ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down(), i.modifiers.shift));
    if !primary_down {
        selection.dragging = false;
    }
    let mut copy = false;
    let output = egui::ScrollArea::both().id_salt(id).auto_shrink(false).stick_to_bottom(follow).show_rows(
        ui,
        row_height,
        count,
        |ui, rows| {
            // Rows must be exactly `row_height` for the scroll maths to hold.
            ui.spacing_mut().interact_size.y = row_height;
            let left = ui.max_rect().left();
            let min_width = ui.max_rect().width();
            for i in rows {
                // Painted first so the highlight sits under the text.
                let highlight = ui.painter().add(egui::Shape::Noop);
                let line = ui.horizontal(|ui| paint(ui, i)).response.rect;
                let row = egui::Rect::from_min_size(
                    egui::pos2(left, line.top()),
                    egui::vec2(line.right().max(left + min_width) - left, row_height),
                );
                let response = ui.interact(row, id.with(i), egui::Sense::click_and_drag());
                if response.drag_started_by(PointerButton::Primary) || response.clicked() {
                    let anchor = selection.anchor.filter(|_| shift).unwrap_or(i);
                    selection.select(anchor, i);
                    selection.dragging = true;
                } else if selection.dragging && pointer.is_some_and(|p| (row.top()..row.bottom()).contains(&p.y)) {
                    selection.end = i;
                }
                if response.secondary_clicked() && !selection.range().is_some_and(|r| r.contains(&i)) {
                    selection.select(i, i);
                }
                response.context_menu(|ui| {
                    if ui.add_enabled(selection.range().is_some(), egui::Button::new(icons::label(ui.ctx(), icons::COPY, "Copy"))).clicked() {
                        copy = true;
                        ui.close();
                    }
                    if ui.button(icons::label(ui.ctx(), icons::SELECT_ALL, "Select all")).clicked() {
                        selection.select(0, count.saturating_sub(1));
                        ui.close();
                    }
                });
                if selection.range().is_some_and(|r| r.contains(&i)) {
                    ui.painter().set(highlight, egui::Shape::rect_filled(row, 0.0, ui.visuals().selection.bg_fill));
                }
            }
        },
    );

    // Keyboard, while the pointer is over the view and nothing else has focus.
    let over = pointer.is_some_and(|p| output.inner_rect.contains(p));
    if over && count > 0 && ui.memory(|m| m.focused().is_none()) {
        let (select_all, copy_key) = ui.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::A),
                i.events.iter().any(|e| matches!(e, egui::Event::Copy)),
            )
        });
        if select_all {
            selection.select(0, count - 1);
        }
        copy |= copy_key;
    }
    if copy && let Some(range) = selection.range() {
        let lines: Vec<String> = range.map(&text).collect();
        ui.ctx().copy_text(lines.join("\n"));
    }
}
