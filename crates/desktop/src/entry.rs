//! One desktop entry of type `Application`, as the launcher needs it.

use std::path::{Path, PathBuf};

use crate::keyfile::KeyFile;
use crate::locale::Locales;

/// An application entry with the values already unescaped and translated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    /// The desktop file ID (`org.gnome.Nautilus.desktop`, `kde4-foo.desktop`).
    pub id: String,
    pub path: PathBuf,
    /// `Name` in the best matching locale.
    pub name: String,
    /// `Name` without a locale, so the untranslated name is searchable too.
    pub untranslated_name: String,
    pub generic_name: Option<String>,
    pub untranslated_generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub untranslated_keywords: Vec<String>,
    pub categories: Vec<String>,
    pub icon: Option<String>,
    /// The `Exec` value as a string, not yet split (see [`crate::exec`]).
    pub exec: Option<String>,
    pub try_exec: Option<String>,
    /// The `Path` key: the working directory to start in.
    pub working_dir: Option<String>,
    pub terminal: bool,
    pub dbus_activatable: bool,
    pub startup_wm_class: Option<String>,
    pub no_display: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub actions: Vec<Action>,
}

/// A `[Desktop Action …]` listed in `Actions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub exec: Option<String>,
}

/// Why a file yields no entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// `Hidden=true`: the entry counts as deleted (and still shadows lower ones).
    Hidden,
    /// Not `Type=Application` (a `Link`, a `Directory`, or no type).
    NotAnApplication,
    /// No `[Desktop Entry]` group, no `Name`, or neither `Exec` nor `DBusActivatable`.
    Invalid(&'static str),
}

impl DesktopEntry {
    pub fn parse(
        text: &str,
        id: &str,
        path: &Path,
        locales: &Locales,
    ) -> Result<DesktopEntry, Skip> {
        let file = KeyFile::parse(text);
        let group = file.group("Desktop Entry").ok_or(Skip::Invalid("no [Desktop Entry] group"))?;
        if group.boolean("Hidden") == Some(true) {
            return Err(Skip::Hidden);
        }
        if group.string("Type").as_deref() != Some("Application") {
            return Err(Skip::NotAnApplication);
        }
        let name = group.locale_string("Name", locales).ok_or(Skip::Invalid("no Name"))?;
        let untranslated_name =
            group.string("Name").ok_or(Skip::Invalid("no untranslated Name"))?;
        let exec = group.string("Exec").filter(|exec| !exec.trim().is_empty());
        let dbus_activatable = group.boolean("DBusActivatable") == Some(true);
        if exec.is_none() && !dbus_activatable {
            return Err(Skip::Invalid("no Exec"));
        }
        let actions = group
            .strings("Actions")
            .into_iter()
            .filter_map(|action_id| {
                let action = file.group(&format!("Desktop Action {action_id}"))?;
                Some(Action {
                    name: action.locale_string("Name", locales)?,
                    icon: non_empty(action.string("Icon")),
                    exec: non_empty(action.string("Exec")),
                    id: action_id,
                })
            })
            .collect();
        Ok(DesktopEntry {
            id: id.to_string(),
            path: path.to_path_buf(),
            name,
            untranslated_name,
            generic_name: non_empty(group.locale_string("GenericName", locales)),
            untranslated_generic_name: non_empty(group.string("GenericName")),
            comment: non_empty(group.locale_string("Comment", locales)),
            keywords: group.locale_strings("Keywords", locales),
            untranslated_keywords: group.strings("Keywords"),
            categories: group.strings("Categories"),
            icon: non_empty(group.string("Icon")),
            exec,
            try_exec: non_empty(group.string("TryExec")),
            working_dir: non_empty(group.string("Path")),
            terminal: group.boolean("Terminal") == Some(true),
            dbus_activatable,
            startup_wm_class: non_empty(group.string("StartupWMClass")),
            no_display: group.boolean("NoDisplay") == Some(true),
            only_show_in: group.strings("OnlyShowIn"),
            not_show_in: group.strings("NotShowIn"),
            actions,
        })
    }

    /// Whether the entry belongs in the launcher's list for these desktops
    /// (`XDG_CURRENT_DESKTOP`, split on `:`). `TryExec` is checked elsewhere: it needs
    /// the file system.
    pub fn is_shown(&self, desktops: &[&str]) -> bool {
        let listed = |list: &[String]| list.iter().any(|item| desktops.contains(&item.as_str()));
        if self.no_display || listed(&self.not_show_in) {
            return false;
        }
        self.only_show_in.is_empty() || listed(&self.only_show_in)
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

/// The desktop file ID of `file` found under `applications_dir`: the relative path
/// with `/` replaced by `-`.
pub fn desktop_file_id(applications_dir: &Path, file: &Path) -> Option<String> {
    let relative = file.strip_prefix(applications_dir).ok()?;
    let parts: Option<Vec<&str>> =
        relative.components().map(|part| part.as_os_str().to_str()).collect();
    Some(parts?.join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: &str = "\
[Desktop Entry]
Type=Application
Name=Files
Name[ru]=Файлы
GenericName=File Manager
GenericName[ru]=Файловый менеджер
Comment=Access and organize files
Keywords=folder;manager;
Keywords[ru]=папка;проводник;
Categories=GNOME;Utility;Core;
Icon=org.gnome.Nautilus
Exec=nautilus --new-window %U
TryExec=nautilus
Path=/tmp
StartupWMClass=org.gnome.Nautilus
Actions=new-window;missing;nameless;

[Desktop Action new-window]
Name=New Window
Name[ru]=Новое окно
Exec=nautilus --new-window

[Desktop Action nameless]
Exec=nautilus
";

    fn parse(text: &str) -> Result<DesktopEntry, Skip> {
        let locales = Locales::new(vec!["ru_RU".into(), "ru".into()]);
        DesktopEntry::parse(
            text,
            "org.gnome.Nautilus.desktop",
            Path::new("/a/org.gnome.Nautilus.desktop"),
            &locales,
        )
    }

    #[test]
    fn reads_an_application() {
        let entry = parse(FILES).expect("valid entry");
        assert_eq!(entry.id, "org.gnome.Nautilus.desktop");
        assert_eq!(entry.name, "Файлы");
        assert_eq!(entry.untranslated_name, "Files");
        assert_eq!(entry.generic_name.as_deref(), Some("Файловый менеджер"));
        assert_eq!(entry.untranslated_generic_name.as_deref(), Some("File Manager"));
        assert_eq!(entry.keywords, ["папка", "проводник"]);
        assert_eq!(entry.untranslated_keywords, ["folder", "manager"]);
        assert_eq!(entry.categories, ["GNOME", "Utility", "Core"]);
        assert_eq!(entry.icon.as_deref(), Some("org.gnome.Nautilus"));
        assert_eq!(entry.exec.as_deref(), Some("nautilus --new-window %U"));
        assert_eq!(entry.try_exec.as_deref(), Some("nautilus"));
        assert_eq!(entry.working_dir.as_deref(), Some("/tmp"));
        assert_eq!(entry.startup_wm_class.as_deref(), Some("org.gnome.Nautilus"));
        assert!(!entry.terminal && !entry.dbus_activatable && !entry.no_display);
    }

    #[test]
    fn keeps_only_actions_that_exist_and_have_a_name() {
        let entry = parse(FILES).expect("valid entry");
        assert_eq!(
            entry.actions,
            [Action {
                id: "new-window".into(),
                name: "Новое окно".into(),
                icon: None,
                exec: Some("nautilus --new-window".into()),
            }]
        );
    }

    #[test]
    fn skips_what_is_not_a_launchable_application() {
        assert_eq!(
            parse("[Desktop Entry]\nType=Application\nName=X\nExec=x\nHidden=true\n"),
            Err(Skip::Hidden)
        );
        assert_eq!(
            parse("[Desktop Entry]\nType=Link\nName=X\nURL=https://example.org\n"),
            Err(Skip::NotAnApplication)
        );
        assert_eq!(parse("[Desktop Entry]\nName=X\nExec=x\n"), Err(Skip::NotAnApplication));
        assert!(matches!(parse("[Other]\nType=Application\n"), Err(Skip::Invalid(_))));
        assert!(matches!(
            parse("[Desktop Entry]\nType=Application\nExec=x\n"),
            Err(Skip::Invalid(_))
        ));
        assert!(matches!(
            parse("[Desktop Entry]\nType=Application\nName=X\n"),
            Err(Skip::Invalid(_))
        ));
    }

    #[test]
    fn dbus_activatable_needs_no_exec() {
        let entry = parse("[Desktop Entry]\nType=Application\nName=X\nDBusActivatable=true\n")
            .expect("valid entry");
        assert!(entry.dbus_activatable);
        assert_eq!(entry.exec, None);
    }

    #[test]
    fn hides_no_display_entries() {
        let entry = parse("[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n")
            .expect("valid entry");
        assert!(entry.no_display);
        assert!(!entry.is_shown(&["niri"]));
    }

    #[test]
    fn honours_only_show_in_and_not_show_in() {
        let only =
            parse("[Desktop Entry]\nType=Application\nName=X\nExec=x\nOnlyShowIn=GNOME;KDE;\n")
                .expect("valid entry");
        assert!(!only.is_shown(&["niri"]));
        assert!(only.is_shown(&["ubuntu", "GNOME"]));
        assert!(!only.is_shown(&[]));
        let not = parse("[Desktop Entry]\nType=Application\nName=X\nExec=x\nNotShowIn=KDE;\n")
            .expect("valid entry");
        assert!(not.is_shown(&["niri"]));
        assert!(!not.is_shown(&["KDE"]));
        assert!(not.is_shown(&[]));
    }

    #[test]
    fn builds_desktop_file_ids_from_subdirectories() {
        let dir = Path::new("/usr/share/applications");
        assert_eq!(
            desktop_file_id(dir, Path::new("/usr/share/applications/firefox.desktop")).as_deref(),
            Some("firefox.desktop")
        );
        assert_eq!(
            desktop_file_id(dir, Path::new("/usr/share/applications/kde4/kate.desktop")).as_deref(),
            Some("kde4-kate.desktop")
        );
        assert_eq!(desktop_file_id(dir, Path::new("/elsewhere/firefox.desktop")), None);
    }
}
