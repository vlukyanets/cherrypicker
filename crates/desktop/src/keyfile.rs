//! The key-file format shared by `.desktop` files and icon theme indexes.
//!
//! Parsing is lenient: a broken line is skipped instead of rejecting the whole file,
//! because one sloppy line in a third-party file must not hide the app.

use crate::locale::Locales;

/// A parsed key file: groups of raw (still escaped) values.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KeyFile {
    groups: Vec<Group>,
}

/// One `[Group]` of a key file.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Group {
    name: String,
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    key: String,
    locale: Option<String>,
    value: String,
}

impl KeyFile {
    pub fn parse(text: &str) -> KeyFile {
        let mut file = KeyFile::default();
        // Index of the group lines are added to; `None` before the first header.
        let mut current: Option<usize> = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                current = Some(match file.groups.iter().position(|group| group.name == name) {
                    Some(index) => index,
                    None => {
                        file.groups.push(Group { name: name.to_string(), entries: Vec::new() });
                        file.groups.len() - 1
                    }
                });
                continue;
            }
            let (Some(index), Some((key, value))) = (current, line.split_once('=')) else {
                continue;
            };
            let Some((key, locale)) = parse_key(key.trim_end()) else {
                continue;
            };
            file.groups[index].entries.push(Entry {
                key: key.to_string(),
                locale: locale.map(str::to_string),
                value: value.trim_start().to_string(),
            });
        }
        file
    }

    /// The group with this name, if any.
    pub fn group(&self, name: &str) -> Option<&Group> {
        self.groups.iter().find(|group| group.name == name)
    }
}

impl Group {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The unlocalized value with escapes resolved.
    pub fn string(&self, key: &str) -> Option<String> {
        self.raw(key, None).map(unescape)
    }

    /// The value for the best matching locale, falling back to the unlocalized one.
    pub fn locale_string(&self, key: &str, locales: &Locales) -> Option<String> {
        self.raw_localized(key, locales).map(unescape)
    }

    /// Every translation of the key with its locale (`None` for the unlocalized one).
    pub fn all_locale_strings(&self, key: &str) -> Vec<(Option<&str>, String)> {
        let mut out: Vec<(Option<&str>, String)> = Vec::new();
        for entry in self.entries.iter().filter(|entry| entry.key == key) {
            let locale = entry.locale.as_deref();
            let value = unescape(&entry.value);
            match out.iter_mut().find(|(seen, _)| *seen == locale) {
                Some(slot) => slot.1 = value,
                None => out.push((locale, value)),
            }
        }
        out
    }

    /// The unlocalized `;`-separated list.
    pub fn strings(&self, key: &str) -> Vec<String> {
        self.raw(key, None).map(split_list).unwrap_or_default()
    }

    /// The `;`-separated list for the best matching locale.
    pub fn locale_strings(&self, key: &str, locales: &Locales) -> Vec<String> {
        self.raw_localized(key, locales).map(split_list).unwrap_or_default()
    }

    /// `true`/`false` (also `1`/`0`, as GLib accepts them). Anything else is `None`.
    pub fn boolean(&self, key: &str) -> Option<bool> {
        match self.raw(key, None)? {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }

    /// The raw value of `key` for exactly this locale; the last one wins on duplicates.
    fn raw(&self, key: &str, locale: Option<&str>) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.key == key && entry.locale.as_deref() == locale)
            .map(|entry| entry.value.as_str())
    }

    fn raw_localized(&self, key: &str, locales: &Locales) -> Option<&str> {
        locales
            .iter()
            .find_map(|locale| self.raw(key, Some(locale)))
            .or_else(|| self.raw(key, None))
    }
}

/// Splits `Key[locale]` into the key and the locale. Keys are `[A-Za-z0-9-]+`.
fn parse_key(text: &str) -> Option<(&str, Option<&str>)> {
    let (key, locale) = match text.split_once('[') {
        Some((key, rest)) => (key, Some(rest.strip_suffix(']')?)),
        None => (text, None),
    };
    let valid = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let locale_valid =
        locale.is_none_or(|locale| !locale.is_empty() && !locale.contains(['[', ']']));
    (valid && locale_valid).then_some((key, locale))
}

fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            push_escape(&mut out, chars.next());
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits on unescaped `;`. Splitting and unescaping happen in one pass, since `\\;`
/// (a backslash, then a separator) and `\;` (a literal semicolon) differ only there.
fn split_list(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut item = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(';') => item.push(';'),
                next => push_escape(&mut item, next),
            },
            ';' => items.push(std::mem::take(&mut item)),
            _ => item.push(c),
        }
    }
    if !item.is_empty() {
        items.push(item);
    }
    items
}

fn push_escape(out: &mut String, next: Option<char>) {
    match next {
        Some('s') => out.push(' '),
        Some('n') => out.push('\n'),
        Some('t') => out.push('\t'),
        Some('r') => out.push('\r'),
        Some('\\') => out.push('\\'),
        Some(other) => {
            out.push('\\');
            out.push(other);
        }
        None => out.push('\\'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# a comment
[Desktop Entry]
Type=Application
Name=Files
Name[ru]=Файлы
Name[sr@latin]=Datoteke
Name[pt_BR]=Arquivos
Keywords=folder;manager;explore;
Keywords[ru]=папка;проводник;
Exec  =  nautilus --new-window %U
NoDisplay=1

[Desktop Action new-window]
Name=New Window
";

    fn locales(list: &[&str]) -> Locales {
        Locales::new(list.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn reads_values_from_groups() {
        let file = KeyFile::parse(SAMPLE);
        let entry = file.group("Desktop Entry").expect("group exists");
        assert_eq!(entry.string("Type").as_deref(), Some("Application"));
        assert_eq!(entry.string("Name").as_deref(), Some("Files"));
        assert_eq!(entry.string("Missing"), None);
        let action = file.group("Desktop Action new-window").expect("action group exists");
        assert_eq!(action.string("Name").as_deref(), Some("New Window"));
        assert!(file.group("Nope").is_none());
    }

    #[test]
    fn ignores_spaces_around_the_equals_sign() {
        let file = KeyFile::parse(SAMPLE);
        let entry = file.group("Desktop Entry").expect("group exists");
        assert_eq!(entry.string("Exec").as_deref(), Some("nautilus --new-window %U"));
    }

    #[test]
    fn picks_the_best_locale_and_falls_back() {
        let file = KeyFile::parse(SAMPLE);
        let entry = file.group("Desktop Entry").expect("group exists");
        assert_eq!(
            entry.locale_string("Name", &locales(&["ru_RU", "ru"])).as_deref(),
            Some("Файлы")
        );
        assert_eq!(
            entry.locale_string("Name", &locales(&["pt_BR", "pt"])).as_deref(),
            Some("Arquivos")
        );
        assert_eq!(
            entry
                .locale_string("Name", &locales(&["sr_RS@latin", "sr_RS", "sr@latin", "sr"]))
                .as_deref(),
            Some("Datoteke")
        );
        assert_eq!(
            entry.locale_string("Name", &locales(&["de_DE", "de"])).as_deref(),
            Some("Files")
        );
        assert_eq!(entry.locale_string("Name", &locales(&[])).as_deref(), Some("Files"));
    }

    #[test]
    fn lists_every_translation() {
        let file = KeyFile::parse(SAMPLE);
        let entry = file.group("Desktop Entry").expect("group exists");
        let names = entry.all_locale_strings("Name");
        assert_eq!(
            names,
            vec![
                (None, "Files".to_string()),
                (Some("ru"), "Файлы".to_string()),
                (Some("sr@latin"), "Datoteke".to_string()),
                (Some("pt_BR"), "Arquivos".to_string()),
            ]
        );
    }

    #[test]
    fn splits_lists_and_drops_the_trailing_separator() {
        let file = KeyFile::parse(SAMPLE);
        let entry = file.group("Desktop Entry").expect("group exists");
        assert_eq!(entry.strings("Keywords"), ["folder", "manager", "explore"]);
        assert_eq!(entry.locale_strings("Keywords", &locales(&["ru"])), ["папка", "проводник"]);
        assert!(entry.strings("Missing").is_empty());
    }

    #[test]
    fn resolves_escapes() {
        let file = KeyFile::parse("[G]\nA=\\sx\\ty\\nz\\r\\\\\nB=a\\;b;c\\\\;d\nC=keep\\q\n");
        let group = file.group("G").expect("group exists");
        assert_eq!(group.string("A").as_deref(), Some(" x\ty\nz\r\\"));
        // `\;` is a literal semicolon inside a list item; `\\;` is a backslash, then a separator.
        assert_eq!(group.strings("B"), ["a;b", "c\\", "d"]);
        // Unknown escapes are kept as written rather than lost.
        assert_eq!(group.string("C").as_deref(), Some("keep\\q"));
    }

    #[test]
    fn parses_booleans() {
        let file = KeyFile::parse("[G]\nA=true\nB=false\nC=1\nD=0\nE=yes\n");
        let group = file.group("G").expect("group exists");
        assert_eq!(group.boolean("A"), Some(true));
        assert_eq!(group.boolean("B"), Some(false));
        assert_eq!(group.boolean("C"), Some(true));
        assert_eq!(group.boolean("D"), Some(false));
        assert_eq!(group.boolean("E"), None);
        assert_eq!(group.boolean("Missing"), None);
    }

    #[test]
    fn skips_broken_lines_instead_of_failing() {
        let text = "Orphan=before any group\n[G]\nno equals sign\n=no key\nBad Key=x\nGood=yes\r\n  # indented comment\n";
        let file = KeyFile::parse(text);
        let group = file.group("G").expect("group exists");
        assert_eq!(group.string("Good").as_deref(), Some("yes"));
        assert_eq!(group.string("Orphan"), None);
        assert_eq!(group.string("Bad Key"), None);
    }

    #[test]
    fn later_duplicates_win_and_repeated_groups_merge() {
        let file = KeyFile::parse("[G]\nA=1\nB=x\n[H]\nC=2\n[G]\nA=3\n");
        let group = file.group("G").expect("group exists");
        assert_eq!(group.string("A").as_deref(), Some("3"));
        assert_eq!(group.string("B").as_deref(), Some("x"));
    }
}
