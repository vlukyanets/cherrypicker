//! Finding `.desktop` files in the XDG data directories.

use std::path::{Path, PathBuf};

use crate::entry::desktop_file_id;

fn set(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// Data directories that hold exported apps but are often missing from `XDG_DATA_DIRS`
/// when the session environment is incomplete (a compositor started without the
/// distribution's profile scripts). Appended last, so they never shadow anything.
const FALLBACK_DATA_DIRS: [&str; 3] = [
    "~/.local/share/flatpak/exports/share",
    "/var/lib/flatpak/exports/share",
    "/var/lib/snapd/desktop",
];

/// Data directories in precedence order: `XDG_DATA_HOME`, then `XDG_DATA_DIRS`, then the
/// Flatpak and Snap exports when they are not listed. Empty values count as unset.
pub fn data_dirs(
    xdg_data_home: Option<&str>,
    home: Option<&str>,
    xdg_data_dirs: Option<&str>,
) -> Vec<PathBuf> {
    let home = set(home).map(Path::new);
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |dir: PathBuf| {
        // The spec ignores relative paths in these variables.
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    match set(xdg_data_home) {
        Some(data_home) => add(PathBuf::from(data_home)),
        None => {
            if let Some(home) = home {
                add(home.join(".local/share"));
            }
        }
    }
    for dir in set(xdg_data_dirs).unwrap_or("/usr/local/share:/usr/share").split(':') {
        add(PathBuf::from(dir));
    }
    for dir in FALLBACK_DATA_DIRS {
        match dir.strip_prefix("~/") {
            Some(rest) => {
                if let Some(home) = home {
                    add(home.join(rest));
                }
            }
            None => add(PathBuf::from(dir)),
        }
    }
    dirs
}

/// Every `.desktop` file under `<data dir>/applications`, keyed by desktop file ID.
/// When several files share an ID, only the first in precedence order is returned,
/// whatever it contains: a user's copy with `Hidden=true` must hide the system one.
pub fn find_desktop_files(data_dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for data_dir in data_dirs {
        let applications = data_dir.join("applications");
        let mut files = Vec::new();
        walk(&applications, 0, &mut files);
        for file in files {
            let Some(id) = desktop_file_id(&applications, &file) else { continue };
            if seen.insert(id.clone()) {
                found.push((id, file));
            }
        }
    }
    found
}

/// Deep enough for any real layout; stops symlink loops.
const MAX_DEPTH: usize = 8;

/// Collects `.desktop` files: the files of a dir sorted by name, then its subdirectories,
/// so the result does not depend on the file system's order. Unreadable dirs are skipped.
fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> =
        read.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect();
    paths.sort();
    let mut subdirs = Vec::new();
    for path in paths {
        // `metadata` follows symlinks: distributions link entries into place.
        let Ok(metadata) = std::fs::metadata(&path) else { continue };
        if metadata.is_dir() {
            subdirs.push(path);
        } else if metadata.is_file() && path.extension().is_some_and(|ext| ext == "desktop") {
            out.push(path);
        }
    }
    if depth < MAX_DEPTH {
        for subdir in subdirs {
            walk(&subdir, depth + 1, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_home_comes_first_then_data_dirs_then_fallbacks() {
        let dirs = data_dirs(Some("/h/data"), Some("/h"), Some("/usr/local/share:/usr/share"));
        assert_eq!(
            dirs,
            [
                "/h/data",
                "/usr/local/share",
                "/usr/share",
                "/h/.local/share/flatpak/exports/share",
                "/var/lib/flatpak/exports/share",
                "/var/lib/snapd/desktop",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn uses_spec_defaults_for_unset_or_empty_variables() {
        let dirs = data_dirs(Some(""), Some("/h"), None);
        assert_eq!(
            dirs[..3],
            ["/h/.local/share", "/usr/local/share", "/usr/share"].map(PathBuf::from)
        );
    }

    #[test]
    fn does_not_repeat_listed_dirs_or_add_relative_ones() {
        let dirs = data_dirs(
            None,
            Some("/h"),
            Some("/var/lib/flatpak/exports/share/:relative:/usr/share:/usr/share"),
        );
        assert_eq!(
            dirs,
            [
                "/h/.local/share",
                "/var/lib/flatpak/exports/share",
                "/usr/share",
                "/h/.local/share/flatpak/exports/share",
                "/var/lib/snapd/desktop",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn without_home_skips_what_needs_it() {
        let dirs = data_dirs(None, None, Some("/usr/share"));
        assert_eq!(
            dirs,
            ["/usr/share", "/var/lib/flatpak/exports/share", "/var/lib/snapd/desktop"]
                .map(PathBuf::from)
        );
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("create dirs");
        std::fs::write(path, text).expect("write file");
    }

    #[test]
    fn finds_files_and_lets_the_first_dir_win() {
        let root = tempfile::tempdir().expect("temp dir");
        let user = root.path().join("user");
        let system = root.path().join("system");
        write(&user.join("applications/firefox.desktop"), "user");
        write(&system.join("applications/firefox.desktop"), "system");
        write(&system.join("applications/kde4/kate.desktop"), "kate");
        write(&system.join("applications/kde4-kate.desktop"), "flat duplicate id");
        write(&system.join("applications/notes.txt"), "not an entry");
        write(&system.join("applications/mimeinfo.cache"), "not an entry");

        let found =
            find_desktop_files(&[user.clone(), root.path().join("missing"), system.clone()]);
        let ids: Vec<&str> = found.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["firefox.desktop", "kde4-kate.desktop"]);
        assert_eq!(found[0].1, user.join("applications/firefox.desktop"));
        // The files of a dir come before its subdirectories, so the flat name wins here.
        assert_eq!(found[1].1, system.join("applications/kde4-kate.desktop"));
    }
}
