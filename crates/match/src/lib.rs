//! Query normalisation, keyboard-layout transliteration, fuzzy scoring and frecency.
//! Pure: no I/O, no clock, no Wayland.
//!
//! For now only a plain case-insensitive substring search with tiers, enough to make
//! the launcher usable; fuzzy matching and frecency replace it later.

/// The searchable text of one item, lowercased once instead of on every keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Haystack {
    name: String,
    others: Vec<String>,
}

impl Haystack {
    /// `name` ranks above `others` (generic name, keywords, untranslated name, …).
    pub fn new<'a>(name: &str, others: impl IntoIterator<Item = &'a str>) -> Haystack {
        Haystack {
            name: name.to_lowercase(),
            others: others
                .into_iter()
                .map(str::to_lowercase)
                .filter(|other| !other.is_empty())
                .collect(),
        }
    }

    fn tier(&self, query: &str) -> Option<u8> {
        if self.name.starts_with(query) {
            return Some(0);
        }
        if self.name.split(|c: char| !c.is_alphanumeric()).any(|word| word.starts_with(query)) {
            return Some(1);
        }
        if self.name.contains(query) {
            return Some(2);
        }
        self.others.iter().any(|other| other.contains(query)).then_some(3)
    }
}

/// Indexes of the items matching `query`, best first. Within a tier the input order is
/// kept, so callers pass the items already sorted the way ties should go.
pub fn filter(query: &str, items: &[Haystack]) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (0..items.len()).collect();
    }
    let mut ranked: Vec<(u8, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((item.tier(&query)?, index)))
        .collect();
    ranked.sort();
    ranked.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Haystack> {
        vec![
            Haystack::new("Firefox", ["Web Browser", "internet"]),
            Haystack::new("Files", ["File Manager", "folder"]),
            Haystack::new("Mozilla Thunderbird", ["Mail Client"]),
            Haystack::new("Wireshark", ["Network Analyzer"]),
            Haystack::new("Файлы", ["Files"]),
        ]
    }

    #[test]
    fn an_empty_query_lists_everything_in_order() {
        assert_eq!(filter("", &items()), [0, 1, 2, 3, 4]);
        assert_eq!(filter("   ", &items()), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn name_prefix_beats_word_prefix_beats_substring_beats_other_fields() {
        // "fi": Firefox and Files start with it, Файлы only has it in another field.
        assert_eq!(filter("fi", &items()), [0, 1, 4]);
        // "thun": a word inside the name.
        assert_eq!(filter("thun", &items()), [2]);
        // "ire": inside "Firefox" and "Wireshark", in input order.
        assert_eq!(filter("ire", &items()), [0, 3]);
        // "browser": only in another field.
        assert_eq!(filter("browser", &items()), [0]);
    }

    #[test]
    fn ignores_case_beyond_ascii() {
        assert_eq!(filter("ФАЙ", &items()), [4]);
        assert_eq!(filter("FIREFOX", &items()), [0]);
    }

    #[test]
    fn misses_return_nothing() {
        assert!(filter("zzz", &items()).is_empty());
    }
}
