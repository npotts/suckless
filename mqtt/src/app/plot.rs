//! The Plot tab: numbers from one subscription over time, one line per topic.

use std::time::Duration;

use chrono::{DateTime, Local};
use eframe::egui::{self, TextStyle};
use egui_plot::{GridInput, GridMark, HoverPosition, Legend, Line, Plot, PlotPoints};

use super::{App, Plane};
use crate::config::PlotWindow;
use crate::decode::topic_matches;
use crate::series;
use crate::icons;

/// Drawn per line at most; longer series are thinned (keeping extremes).
const MAX_DRAWN: usize = 4000;

/// Grid steps that read well as times, in seconds.
const TIME_STEPS: [f64; 17] = [
    0.001, 0.01, 0.1, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0, 6.0 * 3600.0, 86_400.0,
];

fn local(secs: f64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp_micros((secs * 1e6) as i64).map(|t| t.with_timezone(&Local))
}

/// An axis label for `secs`, as precise as the grid step needs.
fn time_label(secs: f64, step: f64) -> String {
    let format = if step < 1.0 {
        "%H:%M:%S%.3f"
    } else if step < 86_400.0 {
        "%H:%M:%S"
    } else {
        "%m-%d %H:%M"
    };
    local(secs).map(|t| t.format(format).to_string()).unwrap_or_default()
}

/// Grid lines at whole seconds, minutes and hours rather than decimal steps:
/// three levels, like egui_plot's own spacer (about 1×, 10× and 100× the
/// smallest step that fits).
fn time_grid(input: GridInput) -> Vec<GridMark> {
    let (min, max) = input.bounds;
    let step_at_least = |s: f64| TIME_STEPS.iter().copied().find(|t| *t >= s).unwrap_or(TIME_STEPS[TIME_STEPS.len() - 1]);
    let mut steps = vec![step_at_least(input.base_step_size)];
    for factor in [10.0, 100.0] {
        let s = step_at_least(input.base_step_size * factor);
        if !steps.contains(&s) {
            steps.push(s);
        }
    }
    let mut marks = Vec::new();
    for step in steps {
        let mut v = (min / step).ceil() * step;
        while v <= max {
            marks.push(GridMark { value: v, step_size: step });
            v += step;
        }
    }
    marks
}

impl App {
    /// Picks the Plot tab's subscription and replots from what Observe holds.
    pub(super) fn set_plot(&mut self, topic: Option<String>) {
        if topic == self.profile().plot {
            return;
        }
        self.config.connections[self.active].plot = topic;
        self.rebuild_plot();
    }

    /// Replots from scratch: from the Observe list, for the current topic and pattern.
    pub(super) fn rebuild_plot(&mut self) {
        let pattern = self.profile().plot_options.regex.clone();
        self.plot.set_pattern(&pattern);
        let Some(filter) = self.profile().plot.clone() else { return };
        for i in 0..self.store.len() {
            if let Some(m) = self.store.by_index(i).filter(|m| topic_matches(&filter, &m.topic)) {
                self.plot.push(m);
            }
        }
    }

    pub(super) fn plot_tab(&mut self, ui: &mut egui::Ui) {
        self.topic_bar(ui, Plane::Plot);
        egui::Panel::top("plot_tools").show(ui, |ui| {
            ui.horizontal(|ui| {
                let options = &mut self.config.connections[self.active].plot_options;
                let parsers = &mut self.config.parsers;
                let label = ui.label("Value");
                ui.add(
                    egui::TextEdit::singleline(&mut options.regex)
                        .hint_text("none: the payload is the number")
                        .desired_width(260.0)
                        .font(TextStyle::Monospace),
                )
                .labelled_by(label.id)
                .on_hover_text(
                    "A JSON path when it starts with $, e.g. $.temp or $.sensors[0]['value']\n\
                     (numbers, numeric strings, and true/false as 1/0).\n\
                     Otherwise a regex: the first capture group is the value, or the whole match\n\
                     without one, e.g. \"temp\":\\s*([-\\d.]+)",
                );
                // Saved parsers (Settings > Plot parsers): pick one, or save this one.
                let current = parsers.iter().find(|p| p.regex == options.regex).map(|p| p.name.clone());
                egui::ComboBox::from_id_salt("plot_parser")
                    .selected_text(current.clone().unwrap_or_else(|| "Parsers".into()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut options.regex, String::new(), "(none: the payload is the number)");
                        for p in parsers.iter() {
                            ui.selectable_value(&mut options.regex, p.regex.clone(), &p.name).on_hover_text(&p.regex);
                        }
                    })
                    .response
                    .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, "Saved parsers"));
                let can_save = current.is_none() && !options.regex.trim().is_empty();
                let save = ui.add_enabled(can_save, egui::Button::new(icons::label(ui.ctx(), icons::ADD, "Save as parser")));
                if save.on_hover_text("Add this regex or JSON path to Settings > Plot parsers").clicked() {
                    let name = format!("Parser {}", parsers.len() + 1);
                    parsers.push(crate::config::Parser { name, regex: options.regex.clone() });
                }
                let label = ui.label("Window");
                egui::ComboBox::from_id_salt("plot_window")
                    .selected_text(options.window.label())
                    .show_ui(ui, |ui| {
                        for w in PlotWindow::ALL {
                            ui.selectable_value(&mut options.window, w, w.label());
                        }
                    })
                    .response
                    .labelled_by(label.id);
                if ui.button(icons::label(ui.ctx(), icons::CLEAR, "Clear")).clicked() {
                    self.plot.clear();
                }
                ui.separator();
                let p = &self.plot;
                ui.weak(format!("{} points", p.points));
                if p.unparsed > 0 {
                    let last = p.last_unparsed.as_deref().unwrap_or_default();
                    ui.weak(format!("({} without a number)", p.unparsed)).on_hover_text(format!("last: {last}"));
                }
            });
            if self.profile().plot_options.regex != self.plot.pattern() {
                self.rebuild_plot();
            }
            if let Some(e) = &self.plot.pattern_error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
        });
        egui::CentralPanel::default().show(ui, |ui| {
            if self.plot.lines.is_empty() {
                ui.weak(match &self.profile().plot {
                    Some(t) => format!("Waiting for numbers on '{t}'."),
                    None => "Type a topic filter above, or pick one of this connection's subscriptions.".to_string(),
                });
                return;
            }
            let window = self.profile().plot_options.window.seconds();
            let now = Local::now().timestamp_micros() as f64 / 1e6;
            let start = window.map(|w| now - w);
            let mut plot = Plot::new("plot")
                .legend(Legend::default())
                .x_grid_spacer(time_grid)
                .x_axis_formatter(|mark, _| time_label(mark.value, mark.step_size))
                .label_formatter(|pos| {
                    let (name, p) = match pos {
                        HoverPosition::NearDataPoint { plot_name, position, .. } => (*plot_name, position),
                        HoverPosition::Elsewhere { position } => ("", position),
                    };
                    let time = local(p.x).map(|t| t.format("%H:%M:%S%.3f").to_string()).unwrap_or_default();
                    let name = if name.is_empty() { String::new() } else { format!("{name}\n") };
                    Some(format!("{name}{time}\n{}", p.y))
                });
            // No padding on X: the axis spans exactly the window, or the data.
            plot = plot.set_margin_fraction(egui::vec2(0.0, 0.05));
            match start {
                // The window ends now; while the view is on auto it slides along.
                Some(start) => plot = plot.include_x(start).include_x(now),
                // Forever: from the first point to the last.
                None => {
                    let ends = self.plot.lines.values().filter_map(|l| Some((l.first()?.x, l.last()?.x)));
                    let (first, last) = ends.fold((f64::MAX, f64::MIN), |(a, b), (f, l)| (a.min(f), b.max(l)));
                    if first <= last {
                        plot = plot.include_x(first).include_x(last);
                    }
                }
            }
            // A new window or topic starts from autoscale, whatever zooming came before.
            let view = (self.profile().plot_options.window, self.profile().plot.clone());
            let view_id = egui::Id::unique("plot_view");
            if ui.data(|d| d.get_temp::<(PlotWindow, Option<String>)>(view_id)).as_ref() != Some(&view) {
                plot = plot.reset();
                ui.data_mut(|d| d.insert_temp(view_id, view));
            }
            let lines = &self.plot.lines;
            let response = plot.show(ui, |plot_ui| {
                for (topic, points) in lines {
                    let first = start.map_or(0, |s| points.partition_point(|p| p.x < s));
                    let shown = &points[first..];
                    let series = if shown.len() > MAX_DRAWN {
                        PlotPoints::Owned(series::decimate(shown, MAX_DRAWN))
                    } else {
                        PlotPoints::Borrowed(shown)
                    };
                    plot_ui.line(Line::new(topic.as_str(), series));
                }
            });
            // Tests read back the X range shown.
            #[cfg(test)]
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("plot_x"), response.transform.bounds().range_x()));
            #[cfg(not(test))]
            let _ = response;
            if window.is_some() {
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_grid_uses_clock_steps() {
        let marks = time_grid(GridInput { bounds: (0.0, 3600.0), base_step_size: 4.0 });
        let steps: std::collections::BTreeSet<u64> = marks.iter().map(|m| m.step_size as u64).collect();
        assert_eq!(steps.into_iter().collect::<Vec<_>>(), [5, 60, 600]);
        assert!(marks.iter().all(|m| m.value % m.step_size == 0.0));
    }
}
