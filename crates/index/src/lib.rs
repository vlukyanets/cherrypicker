//! The entry list: building it, the on-disk cache and its invalidation.
//!
//! For now the list is built on every start; the cache comes when startup is measured.

use std::path::{Path, PathBuf};

use cherrypicker_desktop::entry::DesktopEntry;
use cherrypicker_desktop::keyfile::KeyFile;
use cherrypicker_desktop::locale::Locales;
use cherrypicker_desktop::program::find_program;
use cherrypicker_desktop::scan;
use cherrypicker_match::frecency::History;

/// The environment variables the entry list depends on.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    pub home: Option<String>,
    pub xdg_data_home: Option<String>,
    pub xdg_data_dirs: Option<String>,
    pub xdg_config_home: Option<String>,
    pub xdg_state_home: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub xdg_current_desktop: Option<String>,
    pub path: Option<String>,
    pub language: Option<String>,
    pub lc_all: Option<String>,
    pub lc_messages: Option<String>,
    pub lang: Option<String>,
}

impl Environment {
    pub fn from_process() -> Environment {
        let var = |name: &str| std::env::var(name).ok();
        Environment {
            home: var("HOME"),
            xdg_data_home: var("XDG_DATA_HOME"),
            xdg_data_dirs: var("XDG_DATA_DIRS"),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            xdg_state_home: var("XDG_STATE_HOME"),
            xdg_runtime_dir: var("XDG_RUNTIME_DIR"),
            xdg_current_desktop: var("XDG_CURRENT_DESKTOP"),
            path: var("PATH"),
            language: var("LANGUAGE"),
            lc_all: var("LC_ALL"),
            lc_messages: var("LC_MESSAGES"),
            lang: var("LANG"),
        }
    }

    pub fn data_dirs(&self) -> Vec<PathBuf> {
        scan::data_dirs(
            self.xdg_data_home.as_deref(),
            self.home.as_deref(),
            self.xdg_data_dirs.as_deref(),
        )
    }

    pub fn locales(&self) -> Locales {
        Locales::from_env(
            self.language.as_deref(),
            self.lc_all.as_deref(),
            self.lc_messages.as_deref(),
            self.lang.as_deref(),
        )
    }

    pub fn desktops(&self) -> Vec<&str> {
        self.xdg_current_desktop
            .as_deref()
            .unwrap_or("")
            .split(':')
            .filter(|name| !name.is_empty())
            .collect()
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref().filter(|home| !home.is_empty()).map(Path::new)
    }

    /// Where the launch history lives: `$XDG_STATE_HOME/cherrypicker/history`, or
    /// `~/.local/state/cherrypicker/history`.
    pub fn history_path(&self) -> Option<PathBuf> {
        let state = match self.xdg_state_home.as_deref().filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => self.home()?.join(".local/state"),
        };
        Some(state.join("cherrypicker/history"))
    }

    /// `XDG_RUNTIME_DIR`: private to the user, emptied at logout. It has no fallback; a
    /// relative path is invalid and ignored, as the base directory spec says.
    pub fn runtime_dir(&self) -> Option<PathBuf> {
        self.xdg_runtime_dir.as_deref().map(PathBuf::from).filter(|dir| dir.is_absolute())
    }

    /// `XDG_CONFIG_HOME`, or `~/.config` when it is unset or empty.
    pub fn config_home(&self) -> Option<PathBuf> {
        match self.xdg_config_home.as_deref().filter(|dir| !dir.is_empty()) {
            Some(dir) => Some(PathBuf::from(dir)),
            None => self.home().map(|home| home.join(".config")),
        }
    }
}

/// The launch history at `path`; empty when the file is missing or unreadable, so a
/// first start or a damaged file never stops the launcher.
pub fn load_history(path: &Path) -> History {
    std::fs::read_to_string(path).map(|text| History::parse(&text)).unwrap_or_default()
}

/// Writes the history through a temporary file and a rename, so a crash mid-write
/// leaves the old file intact.
pub fn save_history(path: &Path, history: &History, now: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, history.to_text(now))?;
    std::fs::rename(&temporary, path)
}

/// The icon theme to use: `gtk-icon-theme-name` from GTK's `settings.ini` (GTK 4, then
/// GTK 3), then what `gsettings` reports, then `hicolor`. The file comes first because it
/// is what users of standalone compositors edit; GNOME-style setups keep the theme in
/// gsettings only. `gsettings` is a function so it runs only when needed (it starts a
/// process).
pub fn icon_theme(
    config_home: Option<&Path>,
    gsettings: impl FnOnce() -> Option<String>,
) -> String {
    let from_file = config_home.and_then(|config| {
        ["gtk-4.0", "gtk-3.0"].iter().find_map(|gtk| {
            let text = std::fs::read_to_string(config.join(gtk).join("settings.ini")).ok()?;
            KeyFile::parse(&text).group("Settings")?.string("gtk-icon-theme-name")
        })
    });
    from_file
        .or_else(gsettings)
        .map(|theme| theme.trim().to_string())
        .filter(|theme| !theme.is_empty())
        .unwrap_or_else(|| "hicolor".to_string())
}

/// The icon theme in the GNOME settings, from `gsettings` (`'Adwaita'` → `Adwaita`).
/// `None` when gsettings is missing or fails.
pub fn gsettings_icon_theme() -> Option<String> {
    let output = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().trim_matches('\'').to_string())
}

/// The applications to show, sorted by name. Entries that fail to read or parse, are
/// hidden for these desktops, or whose `TryExec` program is missing are left out.
pub fn load(
    data_dirs: &[PathBuf],
    locales: &Locales,
    desktops: &[&str],
    path_var: Option<&str>,
) -> Vec<DesktopEntry> {
    let mut entries: Vec<DesktopEntry> = scan::find_desktop_files(data_dirs)
        .into_iter()
        .filter_map(|(id, path)| {
            let text = std::fs::read_to_string(&path).ok()?;
            DesktopEntry::parse(&text, &id, &path, locales).ok()
        })
        .filter(|entry| entry.is_shown(desktops))
        .filter(|entry| {
            entry
                .try_exec
                .as_deref()
                .is_none_or(|program| find_program(program, path_var).is_some())
        })
        .collect();
    entries.sort_by_cached_key(|entry| (entry.name.to_lowercase(), entry.id.clone()));
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("create dirs");
        std::fs::write(path, text).expect("write file");
    }

    fn app(name: &str, extra: &str) -> String {
        format!("[Desktop Entry]\nType=Application\nName={name}\nExec=true\n{extra}")
    }

    #[test]
    fn the_runtime_dir_must_be_absolute() {
        let env =
            |dir: &str| Environment { xdg_runtime_dir: Some(dir.into()), ..Default::default() };
        assert_eq!(env("/run/user/1000").runtime_dir(), Some(PathBuf::from("/run/user/1000")));
        assert_eq!(env("run/user").runtime_dir(), None);
        assert_eq!(env("").runtime_dir(), None);
        assert_eq!(Environment::default().runtime_dir(), None);
    }

    #[test]
    fn keeps_what_should_be_shown_sorted_by_name() {
        let root = tempfile::tempdir().expect("temp dir");
        let (user, system) = (root.path().join("user"), root.path().join("system"));
        write(&system.join("applications/zed.desktop"), &app("zed", ""));
        write(&system.join("applications/alpha.desktop"), &app("Alpha", ""));
        write(&system.join("applications/hidden-by-user.desktop"), &app("Shadowed", ""));
        write(&user.join("applications/hidden-by-user.desktop"), &app("Shadowed", "Hidden=true\n"));
        write(
            &system.join("applications/nodisplay.desktop"),
            &app("NoDisplay", "NoDisplay=true\n"),
        );
        write(
            &system.join("applications/gnome-only.desktop"),
            &app("Gnome Only", "OnlyShowIn=GNOME;\n"),
        );
        write(
            &system.join("applications/missing.desktop"),
            &app("Missing", "TryExec=no-such-program-here\n"),
        );
        write(&system.join("applications/present.desktop"), &app("Present", "TryExec=/bin/sh\n"));
        write(&system.join("applications/broken.desktop"), "not a desktop entry");

        let entries = load(&[user, system], &Locales::default(), &["niri"], Some("/usr/bin:/bin"));
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "Present", "zed"]);
    }

    #[test]
    fn saves_and_loads_the_history() {
        let root = tempfile::tempdir().expect("temp dir");
        let path = root.path().join("state/cherrypicker/history");
        assert_eq!(load_history(&path), History::default());
        let mut history = History::default();
        history.record_launch("kitty.desktop", 10);
        save_history(&path, &history, 10).expect("saved");
        assert_eq!(load_history(&path), history);
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn history_lives_in_the_state_dir() {
        let env = Environment { home: Some("/h".into()), ..Environment::default() };
        assert_eq!(env.history_path(), Some(PathBuf::from("/h/.local/state/cherrypicker/history")));
        let env = Environment { xdg_state_home: Some("/s".into()), ..env };
        assert_eq!(env.history_path(), Some(PathBuf::from("/s/cherrypicker/history")));
    }

    #[test]
    fn icon_theme_prefers_gtk_settings_then_gsettings_then_hicolor() {
        let root = tempfile::tempdir().expect("temp dir");
        let config = root.path();
        let no_gsettings = || None;
        assert_eq!(icon_theme(Some(config), no_gsettings), "hicolor");
        assert_eq!(icon_theme(Some(config), || Some("Adwaita".into())), "Adwaita");
        assert_eq!(icon_theme(None, || Some("  ".into())), "hicolor");

        write(&config.join("gtk-3.0/settings.ini"), "[Settings]\ngtk-icon-theme-name = Papirus\n");
        assert_eq!(icon_theme(Some(config), || Some("Adwaita".into())), "Papirus");
        write(&config.join("gtk-4.0/settings.ini"), "[Settings]\ngtk-theme-name = Adwaita-dark\n");
        assert_eq!(icon_theme(Some(config), no_gsettings), "Papirus");
        write(&config.join("gtk-4.0/settings.ini"), "[Settings]\ngtk-icon-theme-name=Breeze\n");
        assert_eq!(icon_theme(Some(config), no_gsettings), "Breeze");
    }
}
