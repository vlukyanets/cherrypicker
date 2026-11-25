//! `config.toml`: optional settings, every key with a default.

use std::path::{Path, PathBuf};

use cherrypicker_launch::power::PowerAction;
use cherrypicker_ui::launcher::Style;
use egui::Color32;
use serde::Deserialize;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub window: Window,
    pub text: Text,
    pub list: List,
    pub colors: Colors,
    pub icons: Icons,
    pub fonts: Fonts,
    pub launch: Launch,
    pub power: Power,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Window {
    pub width: u32,
    pub height: u32,
    pub corner_radius: u8,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Text {
    pub query_size: f32,
    pub title_size: f32,
    pub detail_size: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct List {
    pub row_height: f32,
    pub icon_size: f32,
    pub rows_per_notch: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub background: Color,
    pub border: Color,
    pub selected: Color,
    pub hovered: Color,
    pub text: Color,
    pub dim_text: Color,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Icons {
    /// The icon theme; detected from GTK's settings when unset.
    pub theme: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fonts {
    /// The font for characters the built-in fonts lack (CJK, …); found with
    /// `fc-match` when unset.
    pub fallback: Option<PathBuf>,
    /// The face inside `fallback` when it is a collection (`.ttc`).
    pub fallback_index: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Launch {
    /// The command terminal apps run in, e.g. `["foot"]` or `["alacritty", "-e"]`.
    pub terminal: Option<Vec<String>>,
}

/// Commands of one's own for the power tab, each run instead of asking logind. One that
/// is set is offered even when logind would not allow the action.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Power {
    /// Locks the screen, e.g. `["swaylock", "-f"]`; logind's lock signal when unset
    /// (which a locker has to listen for, as swayidle and hypridle do).
    pub lock: Option<Vec<String>>,
    /// Ends the session, e.g. `["niri", "msg", "action", "quit"]`.
    pub logout: Option<Vec<String>>,
    pub suspend: Option<Vec<String>>,
    pub hibernate: Option<Vec<String>>,
    pub reboot: Option<Vec<String>>,
    pub poweroff: Option<Vec<String>>,
}

impl Power {
    /// The command set for `action`, if any (an empty one counts as unset).
    pub fn command(&self, action: PowerAction) -> Option<&[String]> {
        let command = match action {
            PowerAction::Lock => &self.lock,
            PowerAction::LogOut => &self.logout,
            PowerAction::Suspend => &self.suspend,
            PowerAction::Hibernate => &self.hibernate,
            PowerAction::Restart => &self.reboot,
            PowerAction::ShutDown => &self.poweroff,
        };
        command.as_deref().filter(|argv| !argv.is_empty())
    }

    /// The actions that have a command set.
    pub fn own(&self) -> Vec<PowerAction> {
        PowerAction::ALL.into_iter().filter(|&action| self.command(action).is_some()).collect()
    }
}

/// A colour written as `#rrggbb` or `#rrggbbaa`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Color(pub Color32);

impl TryFrom<String> for Color {
    type Error = String;

    fn try_from(text: String) -> Result<Color, String> {
        let invalid = || format!("{text:?} is not a colour; write it as #rrggbb or #rrggbbaa");
        let hex = text.strip_prefix('#').ok_or_else(invalid)?;
        if !(hex.len() == 6 || hex.len() == 8) || !hex.is_ascii() {
            return Err(invalid());
        }
        let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).map_err(|_| invalid());
        let alpha = if hex.len() == 8 { byte(6)? } else { 255 };
        Ok(Color(Color32::from_rgba_unmultiplied(byte(0)?, byte(2)?, byte(4)?, alpha)))
    }
}

impl Default for Window {
    fn default() -> Window {
        Window { width: 640, height: 440, corner_radius: Style::default().corner_radius }
    }
}

impl Default for Text {
    fn default() -> Text {
        let style = Style::default();
        Text {
            query_size: style.query_size,
            title_size: style.title_size,
            detail_size: style.detail_size,
        }
    }
}

impl Default for List {
    fn default() -> List {
        let style = Style::default();
        List {
            row_height: style.row_height,
            icon_size: style.icon_size,
            rows_per_notch: style.rows_per_notch,
        }
    }
}

impl Default for Colors {
    fn default() -> Colors {
        let style = Style::default();
        Colors {
            background: Color(style.background),
            border: Color(style.border),
            selected: Color(style.selected),
            hovered: Color(style.hovered),
            text: Color(style.text),
            dim_text: Color(style.dim_text),
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        toml::from_str(text).map_err(|error| error.to_string())
    }

    /// The config at `path`. A missing file gives the defaults; a broken one too, with
    /// the reason returned so it can be reported: the launcher must still open.
    pub fn load(path: &Path) -> (Config, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => match Config::parse(&text) {
                Ok(config) => (config, None),
                Err(error) => (Config::default(), Some(error)),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
            Err(error) => (Config::default(), Some(error.to_string())),
        }
    }

    pub fn fallback_font(&self) -> Option<(PathBuf, u32)> {
        Some((self.fonts.fallback.clone()?, self.fonts.fallback_index))
    }

    /// The window size, never smaller than what fits the search field and a few rows.
    pub fn window_size(&self) -> (u32, u32) {
        (self.window.width.max(240), self.window.height.max(160))
    }

    /// The style, with sizes kept in a range that can still be drawn.
    pub fn style(&self) -> Style {
        let size = |value: f32, min: f32, max: f32| {
            if value.is_finite() { value.clamp(min, max) } else { min }
        };
        let title_size = size(self.text.title_size, 6.0, 96.0);
        let detail_size = size(self.text.detail_size, 6.0, 96.0);
        let icon_size = size(self.list.icon_size, 0.0, 256.0);
        Style {
            row_height: size(self.list.row_height, title_size + detail_size, 512.0).max(icon_size),
            icon_size,
            query_size: size(self.text.query_size, 6.0, 96.0),
            title_size,
            detail_size,
            rows_per_notch: size(self.list.rows_per_notch, 0.1, 50.0),
            corner_radius: self.window.corner_radius,
            background: self.colors.background.0,
            border: self.colors.border.0,
            selected: self.colors.selected.0,
            hovered: self.colors.hovered.0,
            text: self.colors.text.0,
            dim_text: self.colors.dim_text.0,
        }
    }
}

/// `<config home>/cherrypicker/config.toml`.
pub fn path(config_home: &Path) -> PathBuf {
    config_home.join("cherrypicker/config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_gives_the_defaults() {
        assert_eq!(Config::parse(""), Ok(Config::default()));
        assert_eq!(Config::default().style(), Style::default());
        assert_eq!(Config::default().window_size(), (640, 440));
    }

    #[test]
    fn reads_every_section() {
        let config = Config::parse(
            r##"
            [window]
            width = 800
            height = 500
            corner_radius = 0

            [text]
            title_size = 18

            [list]
            row_height = 56
            rows_per_notch = 3

            [colors]
            background = "#000000cc"
            selected = "#ff8800"

            [icons]
            theme = "Papirus-Dark"

            [fonts]
            fallback = "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"
            fallback_index = 6

            [launch]
            terminal = ["foot"]

            [power]
            lock = ["swaylock", "-f"]
            poweroff = ["systemctl", "poweroff"]
            reboot = []
            "##,
        )
        .expect("valid config");
        assert_eq!(config.window_size(), (800, 500));
        let style = config.style();
        assert_eq!(style.title_size, 18.0);
        assert_eq!(style.row_height, 56.0);
        assert_eq!(style.rows_per_notch, 3.0);
        assert_eq!(style.corner_radius, 0);
        assert_eq!(style.background, Color32::from_rgba_unmultiplied(0, 0, 0, 0xcc));
        assert_eq!(style.selected, Color32::from_rgb(0xff, 0x88, 0x00));
        assert_eq!(style.text, Style::default().text);
        assert_eq!(config.icons.theme.as_deref(), Some("Papirus-Dark"));
        assert_eq!(config.launch.terminal, Some(vec!["foot".to_string()]));
        let command = |action| config.power.command(action).map(<[String]>::to_vec);
        assert_eq!(command(PowerAction::Lock), Some(vec!["swaylock".into(), "-f".into()]));
        assert_eq!(
            command(PowerAction::ShutDown),
            Some(vec!["systemctl".into(), "poweroff".into()])
        );
        assert_eq!(command(PowerAction::LogOut), None);
        assert_eq!(command(PowerAction::Restart), None, "an empty command is no command");
        assert_eq!(config.power.own(), [PowerAction::Lock, PowerAction::ShutDown]);
        assert_eq!(
            config.fallback_font(),
            Some((PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"), 6))
        );
    }

    #[test]
    fn rejects_typos_and_bad_colours_with_a_reason() {
        let typo = Config::parse("[window]\nwidht = 800\n").expect_err("unknown key");
        assert!(typo.contains("widht"), "{typo}");
        let colour = Config::parse("[colors]\ntext = \"white\"\n").expect_err("bad colour");
        assert!(colour.contains("#rrggbb"), "{colour}");
        assert!(Config::parse("[colors]\ntext = \"#12345\"\n").is_err());
        assert!(Config::parse("[colors]\ntext = \"#ggg000\"\n").is_err());
    }

    #[test]
    fn keeps_sizes_drawable() {
        let config = Config::parse(
            "[window]\nwidth = 10\nheight = 0\n[text]\ntitle_size = -5\n[list]\nrow_height = 1\nicon_size = 900\n",
        )
        .expect("valid config");
        assert_eq!(config.window_size(), (240, 160));
        let style = config.style();
        assert_eq!(style.title_size, 6.0);
        assert_eq!(style.icon_size, 256.0);
        assert!(style.row_height >= style.icon_size);
    }

    /// The README shows every key with its default; keep it true.
    #[test]
    fn the_readme_example_is_the_default_config() {
        let readme = include_str!("../../../README.md");
        let start = readme.find("```toml\n").expect("a toml block") + "```toml\n".len();
        let end = start + readme[start..].find("```").expect("the block ends");
        assert_eq!(Config::parse(&readme[start..end]), Ok(Config::default()));
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let root = tempfile::tempdir().expect("temp dir");
        assert_eq!(Config::load(&root.path().join("none.toml")), (Config::default(), None));
        let broken = root.path().join("broken.toml");
        std::fs::write(&broken, "[window\n").expect("write file");
        let (config, error) = Config::load(&broken);
        assert_eq!(config, Config::default());
        assert!(error.is_some());
    }
}
