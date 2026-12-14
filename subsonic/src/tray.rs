//! System tray icon (StatusNotifierItem over D-Bus, via `ksni`).
//!
//! Left click shows / hides the window; right click opens Play/Pause, Next,
//! Previous, Show/Hide and Quit.

use ksni::menu::StandardItem;
use ksni::{MenuItem, ToolTip, Tray};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    PlayPause,
    Next,
    Prev,
    ToggleWindow,
    Quit,
}

/// What the tray shows; updated from the app as playback changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrayState {
    pub playing: bool,
    pub now_playing: String,
    pub window_hidden: bool,
}

pub struct PlayerTray {
    pub state: TrayState,
    send: Box<dyn Fn(TrayCmd) + Send>,
}

impl PlayerTray {
    pub fn new(send: impl Fn(TrayCmd) + Send + 'static) -> Self {
        Self { state: TrayState::default(), send: Box::new(send) }
    }

    fn item(label: impl Into<String>, icon: &str, cmd: TrayCmd) -> MenuItem<Self> {
        StandardItem {
            label: label.into(),
            icon_name: icon.into(),
            activate: Box::new(move |t: &mut Self| (t.send)(cmd)),
            ..Default::default()
        }
        .into()
    }
}

impl Tray for PlayerTray {
    fn id(&self) -> String {
        "subsonicsuckless".into()
    }

    fn title(&self) -> String {
        "subsonicsuckless".into()
    }

    fn icon_name(&self) -> String {
        if self.state.playing { "media-playback-start".into() } else { "audio-x-generic".into() }
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "subsonicsuckless".into(),
            description: if self.state.now_playing.is_empty() { "stopped".into() } else { self.state.now_playing.clone() },
            ..Default::default()
        }
    }

    /// Left click: show or hide the window.
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.send)(TrayCmd::ToggleWindow);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let (pp, pp_icon) = if self.state.playing { ("Pause", "media-playback-pause") } else { ("Play", "media-playback-start") };
        let window = if self.state.window_hidden { "Show window" } else { "Hide window" };
        vec![
            Self::item(pp, pp_icon, TrayCmd::PlayPause),
            Self::item("Next", "media-skip-forward", TrayCmd::Next),
            Self::item("Previous", "media-skip-backward", TrayCmd::Prev),
            MenuItem::Separator,
            Self::item(window, "window", TrayCmd::ToggleWindow),
            Self::item("Quit", "application-exit", TrayCmd::Quit),
        ]
    }
}
