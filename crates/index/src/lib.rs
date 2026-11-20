//! The entry list: building it, the on-disk cache and its invalidation.
//!
//! For now the list is built on every start; the cache comes when startup is measured.

use std::path::{Path, PathBuf};

use cherrypicker_desktop::entry::DesktopEntry;
use cherrypicker_desktop::locale::Locales;
use cherrypicker_desktop::program::find_program;
use cherrypicker_desktop::scan;

/// The environment variables the entry list depends on.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    pub home: Option<String>,
    pub xdg_data_home: Option<String>,
    pub xdg_data_dirs: Option<String>,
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
}
