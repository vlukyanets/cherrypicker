//! Finding icon files by name, following the freedesktop Icon Theme spec.
//!
//! The directories of the whole theme chain are listed once when the lookup is built;
//! each lookup is then answered from memory. The spec's algorithm stats every
//! candidate path instead, which for `hicolor` (hundreds of directories) costs
//! thousands of syscalls per missing icon.
//!
//! Only PNG and SVG files are found: nothing here can draw XPM, and an entry without an
//! icon is better than one with a broken icon.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::keyfile::KeyFile;

/// Extensions in the spec's order of preference.
const EXTENSIONS: [&str; 2] = ["png", "svg"];

/// Guards against absurdly deep or cyclic `Inherits` chains.
const MAX_THEMES: usize = 32;

/// Icon base directories in precedence order: `~/.icons`, `<data dir>/icons` for each
/// data dir (see [`crate::scan::data_dirs`]), then `/usr/share/pixmaps`.
pub fn icon_dirs(home: Option<&Path>, data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let candidates = home
        .map(|home| home.join(".icons"))
        .into_iter()
        .chain(data_dirs.iter().map(|dir| dir.join("icons")))
        .chain([PathBuf::from("/usr/share/pixmaps")]);
    for dir in candidates {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Icon lookup in one theme, its parents and `hicolor`.
#[derive(Debug, Default)]
pub struct IconLookup {
    /// The search order: the theme, its parents depth first, `hicolor` last.
    themes: Vec<Theme>,
    /// Where unthemed icons are looked for when no theme has the icon.
    base_dirs: Vec<PathBuf>,
}

impl IconLookup {
    /// Reads the theme chain of `theme` from `base_dirs` (see [`icon_dirs`]). A theme
    /// that is not installed is skipped; `hicolor` is still searched.
    pub fn new(base_dirs: Vec<PathBuf>, theme: &str) -> IconLookup {
        let mut themes = Vec::new();
        let mut visited: Vec<String> = Vec::new();
        // Depth-first, parents in their listed order: the spec's recursive order.
        let mut stack = vec![theme.to_string(), "hicolor".to_string()];
        stack.reverse();
        while let Some(name) = stack.pop() {
            if visited.contains(&name) || visited.len() >= MAX_THEMES {
                continue;
            }
            visited.push(name.clone());
            let Some((theme, parents)) = Theme::load(&base_dirs, &name) else { continue };
            themes.push(theme);
            stack.extend(parents.into_iter().rev());
        }
        IconLookup { themes, base_dirs }
    }

    /// The file for `icon` (an `Icon` value) closest to `size` × `scale` pixels.
    /// An absolute path is returned as it is when the file exists. A name with a
    /// `.png`, `.svg` or `.xpm` extension (not allowed by the spec, but common) is
    /// looked up without it.
    pub fn find(&self, icon: &str, size: u32, scale: u32) -> Option<PathBuf> {
        if icon.starts_with('/') {
            let path = Path::new(icon);
            return path.is_file().then(|| path.to_path_buf());
        }
        let name =
            [".png", ".svg", ".xpm"].iter().find_map(|ext| icon.strip_suffix(ext)).unwrap_or(icon);
        if name.is_empty() || name.contains('/') {
            return None;
        }
        if let Some(path) = self.themes.iter().find_map(|theme| theme.find(name, size, scale)) {
            return Some(path.clone());
        }
        self.base_dirs
            .iter()
            .flat_map(|dir| EXTENSIONS.map(|ext| dir.join(format!("{name}.{ext}"))))
            .find(|path| path.is_file())
    }
}

#[derive(Debug)]
struct Theme {
    dirs: Vec<ThemeDir>,
}

#[derive(Debug)]
struct ThemeDir {
    size: u32,
    scale: u32,
    kind: Kind,
    /// Icon name to file; an earlier base dir wins, then PNG over SVG.
    files: HashMap<String, PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fixed,
    Scalable { min: u32, max: u32 },
    Threshold { threshold: u32 },
}

impl Theme {
    /// The theme and its parents, or `None` when it has no readable `index.theme`.
    fn load(base_dirs: &[PathBuf], name: &str) -> Option<(Theme, Vec<String>)> {
        let roots: Vec<PathBuf> =
            base_dirs.iter().map(|dir| dir.join(name)).filter(|dir| dir.is_dir()).collect();
        let index =
            roots.iter().find_map(|root| std::fs::read_to_string(root.join("index.theme")).ok())?;
        let index = KeyFile::parse(&index);
        let group = index.group("Icon Theme")?;
        let parents = comma_list(group.string("Inherits"));
        let names = comma_list(group.string("Directories"))
            .into_iter()
            .chain(comma_list(group.string("ScaledDirectories")));
        let mut dirs = Vec::new();
        for dir_name in names {
            let Some(group) = index.group(&dir_name) else { continue };
            let number =
                |key: &str| group.string(key).and_then(|value| value.trim().parse::<u32>().ok());
            let Some(size) = number("Size") else { continue };
            let kind = match group.string("Type").as_deref() {
                Some("Fixed") => Kind::Fixed,
                Some("Scalable") => Kind::Scalable {
                    min: number("MinSize").unwrap_or(size),
                    max: number("MaxSize").unwrap_or(size),
                },
                _ => Kind::Threshold { threshold: number("Threshold").unwrap_or(2) },
            };
            let mut files = HashMap::new();
            for root in &roots {
                for (icon, path) in list_icons(&root.join(&dir_name)) {
                    files.entry(icon).or_insert(path);
                }
            }
            dirs.push(ThemeDir { size, scale: number("Scale").unwrap_or(1).max(1), kind, files });
        }
        Some((Theme { dirs }, parents))
    }

    /// A directory matching the size wins; otherwise the closest one, first on ties.
    fn find(&self, name: &str, size: u32, scale: u32) -> Option<&PathBuf> {
        if let Some(path) = self
            .dirs
            .iter()
            .filter(|dir| dir.matches(size, scale))
            .find_map(|dir| dir.files.get(name))
        {
            return Some(path);
        }
        let mut best: Option<(u32, &PathBuf)> = None;
        for dir in &self.dirs {
            if let Some(path) = dir.files.get(name) {
                let distance = dir.distance(size, scale);
                if best.is_none_or(|(best_distance, _)| distance < best_distance) {
                    best = Some((distance, path));
                }
            }
        }
        best.map(|(_, path)| path)
    }
}

impl ThemeDir {
    fn matches(&self, size: u32, scale: u32) -> bool {
        if self.scale != scale {
            return false;
        }
        match self.kind {
            Kind::Fixed => self.size == size,
            Kind::Scalable { min, max } => (min..=max).contains(&size),
            Kind::Threshold { threshold } => (self.size.saturating_sub(threshold)
                ..=self.size.saturating_add(threshold))
                .contains(&size),
        }
    }

    /// How far the directory's pixel range is from the wanted one. The spec's
    /// pseudo-code uses MinSize and MaxSize for threshold directories too, which do not
    /// apply to them; the threshold range is used instead, as GTK does.
    fn distance(&self, size: u32, scale: u32) -> u32 {
        let wanted = size.saturating_mul(scale);
        let (low, high) = match self.kind {
            Kind::Fixed => (self.size, self.size),
            Kind::Scalable { min, max } => (min, max),
            Kind::Threshold { threshold } => {
                (self.size.saturating_sub(threshold), self.size.saturating_add(threshold))
            }
        };
        let (low, high) = (low.saturating_mul(self.scale), high.saturating_mul(self.scale));
        if wanted < low { low - wanted } else { wanted.saturating_sub(high) }
    }
}

/// `Inherits` and `Directories` are comma-separated, unlike the usual `;` lists.
fn comma_list(value: Option<String>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// The icons in one directory by name, PNG preferred over SVG. Missing dirs are empty:
/// themes list far more directories than they install.
fn list_icons(dir: &Path) -> HashMap<String, PathBuf> {
    let mut icons: HashMap<String, (usize, PathBuf)> = HashMap::new();
    let Ok(read) = std::fs::read_dir(dir) else { return HashMap::new() };
    for entry in read.flatten() {
        let path = entry.path();
        let (Some(stem), Some(ext)) = (path.file_stem().and_then(|s| s.to_str()), path.extension())
        else {
            continue;
        };
        let Some(rank) = EXTENSIONS.iter().position(|known| ext == *known) else { continue };
        let stem = stem.to_string();
        if icons.get(&stem).is_none_or(|(best, _)| rank < *best) {
            icons.insert(stem, (rank, path));
        }
    }
    icons.into_iter().map(|(name, (_, path))| (name, path)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _root: tempfile::TempDir,
        base: PathBuf,
        user: PathBuf,
        pixmaps: PathBuf,
    }

    impl Fixture {
        fn new() -> Fixture {
            let root = tempfile::tempdir().expect("temp dir");
            let base = root.path().join("share/icons");
            let user = root.path().join("home/icons");
            let pixmaps = root.path().join("pixmaps");
            Fixture { base, user, pixmaps, _root: root }
        }

        fn theme(&self, name: &str, index: &str) {
            write(&self.base.join(name).join("index.theme"), index);
        }

        fn icon(&self, path: &str) -> PathBuf {
            let path = self.base.join(path);
            write(&path, "icon");
            path
        }

        fn lookup(&self, theme: &str) -> IconLookup {
            IconLookup::new(vec![self.user.clone(), self.base.clone(), self.pixmaps.clone()], theme)
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("create dirs");
        std::fs::write(path, text).expect("write file");
    }

    const HICOLOR: &str = "\
[Icon Theme]
Name=Hicolor
Directories=16x16/apps,48x48/apps,48x48@2/apps,scalable/apps

[16x16/apps]
Size=16
Type=Threshold

[48x48/apps]
Size=48
Type=Fixed

[48x48@2/apps]
Size=48
Scale=2
Type=Fixed

[scalable/apps]
Size=128
MinSize=8
MaxSize=512
Type=Scalable
";

    #[test]
    fn prefers_a_directory_matching_the_size() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        fixture.icon("hicolor/16x16/apps/kitty.png");
        let exact = fixture.icon("hicolor/48x48/apps/kitty.png");
        assert_eq!(fixture.lookup("hicolor").find("kitty", 48, 1), Some(exact));
    }

    #[test]
    fn falls_back_to_the_closest_size() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        let small = fixture.icon("hicolor/16x16/apps/kitty.png");
        let large = fixture.icon("hicolor/48x48/apps/kitty.png");
        let lookup = fixture.lookup("hicolor");
        assert_eq!(lookup.find("kitty", 24, 1), Some(small));
        assert_eq!(lookup.find("kitty", 40, 1), Some(large));
    }

    #[test]
    fn scalable_directories_match_their_range() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        fixture.icon("hicolor/16x16/apps/vlc.png");
        let svg = fixture.icon("hicolor/scalable/apps/vlc.svg");
        assert_eq!(fixture.lookup("hicolor").find("vlc", 256, 1), Some(svg));
    }

    #[test]
    fn honours_the_scale() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        let normal = fixture.icon("hicolor/48x48/apps/mpv.png");
        let double = fixture.icon("hicolor/48x48@2/apps/mpv.png");
        let lookup = fixture.lookup("hicolor");
        assert_eq!(lookup.find("mpv", 48, 2), Some(double));
        assert_eq!(lookup.find("mpv", 48, 1), Some(normal));
    }

    #[test]
    fn prefers_png_and_earlier_base_dirs() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        fixture.icon("hicolor/48x48/apps/a.svg");
        let png = fixture.icon("hicolor/48x48/apps/a.png");
        assert_eq!(fixture.lookup("hicolor").find("a", 48, 1), Some(png));

        let users = fixture.user.join("hicolor/48x48/apps/steam_icon_440.png");
        write(&users, "user icon");
        fixture.icon("hicolor/48x48/apps/steam_icon_440.png");
        assert_eq!(fixture.lookup("hicolor").find("steam_icon_440", 48, 1), Some(users));
    }

    #[test]
    fn walks_the_inheritance_chain_then_hicolor() {
        let fixture = Fixture::new();
        let apps = "Directories=apps\n\n[apps]\nSize=48\n";
        fixture.theme("Child", &format!("[Icon Theme]\nInherits=Parent,Other\n{apps}"));
        fixture.theme("Parent", &format!("[Icon Theme]\nInherits=Grandparent\n{apps}"));
        fixture.theme("Grandparent", &format!("[Icon Theme]\n{apps}"));
        fixture.theme("Other", &format!("[Icon Theme]\n{apps}"));
        fixture.theme("hicolor", HICOLOR);
        let own = fixture.icon("Child/apps/firefox.png");
        fixture.icon("Parent/apps/firefox.png");
        let deep = fixture.icon("Grandparent/apps/files.png");
        fixture.icon("Other/apps/files.png");
        let from_hicolor = fixture.icon("hicolor/48x48/apps/discord.png");

        let lookup = fixture.lookup("Child");
        assert_eq!(lookup.find("firefox", 48, 1), Some(own));
        // Depth first: the parent's parent comes before the next parent.
        assert_eq!(lookup.find("files", 48, 1), Some(deep));
        assert_eq!(lookup.find("discord", 48, 1), Some(from_hicolor));
    }

    #[test]
    fn a_theme_earlier_in_the_chain_wins_even_with_a_worse_size() {
        let fixture = Fixture::new();
        fixture.theme(
            "Adwaita",
            "[Icon Theme]\nDirectories=16x16/apps\n\n[16x16/apps]\nSize=16\nType=Fixed\n",
        );
        fixture.theme("hicolor", HICOLOR);
        let themed = fixture.icon("Adwaita/16x16/apps/nautilus.png");
        fixture.icon("hicolor/48x48/apps/nautilus.png");
        assert_eq!(fixture.lookup("Adwaita").find("nautilus", 48, 1), Some(themed));
    }

    #[test]
    fn survives_inheritance_cycles_and_missing_themes() {
        let fixture = Fixture::new();
        fixture.theme("A", "[Icon Theme]\nInherits=B,Missing\nDirectories=\n");
        fixture.theme("B", "[Icon Theme]\nInherits=A\nDirectories=\n");
        fixture.theme("hicolor", HICOLOR);
        let icon = fixture.icon("hicolor/48x48/apps/x.png");
        assert_eq!(fixture.lookup("A").find("x", 48, 1), Some(icon.clone()));
        assert_eq!(fixture.lookup("NotInstalled").find("x", 48, 1), Some(icon));
    }

    #[test]
    fn falls_back_to_unthemed_icons() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        let pixmap = fixture.pixmaps.join("nvim.png");
        write(&pixmap, "icon");
        assert_eq!(fixture.lookup("hicolor").find("nvim", 48, 1), Some(pixmap));
        assert_eq!(fixture.lookup("hicolor").find("missing", 48, 1), None);
    }

    #[test]
    fn accepts_paths_and_names_with_extensions() {
        let fixture = Fixture::new();
        fixture.theme("hicolor", HICOLOR);
        let icon = fixture.icon("hicolor/48x48/apps/kitty.png");
        let lookup = fixture.lookup("hicolor");
        assert_eq!(lookup.find("kitty.png", 48, 1), Some(icon.clone()));
        let absolute = icon.to_str().expect("utf-8 path");
        assert_eq!(lookup.find(absolute, 48, 1), Some(icon));
        assert_eq!(lookup.find("/no/such/file.png", 48, 1), None);
        assert_eq!(lookup.find("", 48, 1), None);
    }

    #[test]
    fn lists_icon_dirs_in_precedence_order() {
        let dirs = icon_dirs(
            Some(Path::new("/h")),
            &[PathBuf::from("/h/.local/share"), PathBuf::from("/usr/share")],
        );
        assert_eq!(
            dirs,
            ["/h/.icons", "/h/.local/share/icons", "/usr/share/icons", "/usr/share/pixmaps"]
                .map(PathBuf::from)
        );
        assert_eq!(icon_dirs(None, &[]), [PathBuf::from("/usr/share/pixmaps")]);
    }
}
