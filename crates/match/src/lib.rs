//! Query normalisation, keyboard-layout transliteration, fuzzy scoring and frecency.
//! Pure: no I/O, no clock, no Wayland.

pub mod frecency;
pub mod fuzzy;

use fuzzy::Text;

/// What a match in a field other than the name loses: an app named like the query beats
/// one that only lists the word, but a whole word in a generic name still beats letters
/// scattered over a name ("term": kitty, a "Terminal emulator", above Telegram).
const OTHER_FIELD_PENALTY: i32 = 20;
/// Extra points when the query is exactly the program name (`nautilus` → Files), so it
/// beats apps that merely contain the word.
const EXACT_PROGRAM_BONUS: i32 = 16;

/// The searchable text of one item, prepared once instead of on every keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Haystack {
    name: Text,
    /// The program name from `Exec`, lower-cased, and prepared for matching.
    program: Option<(String, Text)>,
    others: Vec<Text>,
}

impl Haystack {
    /// `others` (generic name, keywords, untranslated name, …) score a little below
    /// `name`; see `OTHER_FIELD_PENALTY`.
    pub fn new<'a>(name: &str, others: impl IntoIterator<Item = &'a str>) -> Haystack {
        Haystack {
            name: Text::new(name),
            program: None,
            others: others.into_iter().filter(|other| !other.is_empty()).map(Text::new).collect(),
        }
    }

    /// Makes the program name searchable, with a bonus for an exact hit.
    pub fn with_program(mut self, program: &str) -> Haystack {
        if !program.is_empty() {
            self.program = Some((program.to_lowercase(), Text::new(program)));
        }
        self
    }

    /// The best score of one query term over all fields.
    fn score(&self, term: &[char]) -> Option<i32> {
        let name = fuzzy::score(term, &self.name);
        let others = self.others.iter().filter_map(|other| fuzzy::score(term, other)).max();
        let program = self.program.as_ref().and_then(|(lower, text)| {
            let score = fuzzy::score(term, text)?;
            let exact = lower.chars().eq(term.iter().copied());
            Some(if exact { score + EXACT_PROGRAM_BONUS } else { score - OTHER_FIELD_PENALTY })
        });
        [name, others.map(|score| score - OTHER_FIELD_PENALTY), program].into_iter().flatten().max()
    }
}

/// How much launch history can add to a match: about the difference between a match at
/// a word start and one inside a word, so habits reorder similar matches but do not
/// lift a poor match over a good one.
const MAX_HISTORY_BONUS: i32 = 30;
const HISTORY_BONUS_SCALE: f64 = 10.0;

fn history_bonus(weight: f64) -> i32 {
    ((weight.max(0.0).ln_1p() * HISTORY_BONUS_SCALE) as i32).min(MAX_HISTORY_BONUS)
}

/// Indexes of the items matching `query`, best first. Whitespace separates terms that
/// must all match, in any order. `weights` are the launch history weights by item (see
/// [`frecency::History::weight`]; missing ones count as 0). With an empty query every
/// item is listed, the most used first. Ties go to the shorter name, then to the input
/// order.
pub fn rank(query: &str, items: &[Haystack], weights: &[f64]) -> Vec<usize> {
    let terms: Vec<Vec<char>> = query.split_whitespace().map(fuzzy::normalize).collect();
    let weight = |index: usize| weights.get(index).copied().unwrap_or(0.0);
    if terms.is_empty() {
        let mut all: Vec<usize> = (0..items.len()).collect();
        all.sort_by(|&a, &b| weight(b).total_cmp(&weight(a)).then(a.cmp(&b)));
        return all;
    }
    let mut ranked: Vec<(i32, usize, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let total = terms.iter().map(|term| item.score(term)).sum::<Option<i32>>()?;
            Some((total + history_bonus(weight(index)), item.name.len(), index))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    ranked.into_iter().map(|(_, _, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type Item<'a> = (&'a str, &'a [&'a str], &'a str);

    fn names(query: &str, items: &[Item<'_>]) -> Vec<String> {
        weighted(query, items, &[])
    }

    fn weighted(query: &str, items: &[Item<'_>], weights: &[f64]) -> Vec<String> {
        let haystacks: Vec<Haystack> = items
            .iter()
            .map(|(name, others, program)| {
                Haystack::new(name, others.iter().copied()).with_program(program)
            })
            .collect();
        rank(query, &haystacks, weights)
            .into_iter()
            .map(|index| items[index].0.to_string())
            .collect()
    }

    #[test]
    fn an_empty_query_lists_everything_in_input_order() {
        let items: &[Item<'_>] = &[("Zed", &[], "zed"), ("Alpha", &[], "alpha")];
        assert_eq!(names("", items), ["Zed", "Alpha"]);
        assert_eq!(names("   ", items), ["Zed", "Alpha"]);
    }

    /// anyrun#249: "fire" did not put Firefox in the top five, because other apps
    /// listed the word in their keywords.
    #[test]
    fn a_name_match_beats_keywords() {
        let items: &[Item<'_>] = &[
            ("Brasero", &["fire", "burn", "disc"], "brasero"),
            ("Firewall Configuration", &[], "firewall-config"),
            ("Firefox", &["web", "browser"], "firefox"),
        ];
        assert_eq!(names("fire", items), ["Firefox", "Firewall Configuration", "Brasero"]);
    }

    /// rofi#2256: generic names pushed apps that merely describe themselves with the
    /// word above the app with that name.
    #[test]
    fn a_name_match_beats_a_generic_name() {
        let items: &[Item<'_>] = &[
            ("kitty", &["Terminal emulator"], "kitty"),
            ("Terminator", &["Terminal emulator"], "terminator"),
        ];
        assert_eq!(names("term", items), ["Terminator", "kitty"]);
    }

    /// Seen on a real system: Telegram's scattered t-e…r…m beat kitty's "Terminal".
    #[test]
    fn a_whole_word_elsewhere_beats_scattered_name_letters() {
        let items: &[Item<'_>] = &[
            ("Telegram", &["Messenger"], "telegram-desktop"),
            ("kitty", &["Terminal emulator"], "kitty"),
            ("Volume Control", &["Sound settings"], "pavucontrol"),
            ("btop++", &["System Monitor"], "btop"),
        ];
        assert_eq!(names("term", items)[0], "kitty");
        assert_eq!(names("mon", items)[0], "btop++");
    }

    /// fuzzel#782: typing the program name should find its app first.
    #[test]
    fn the_exact_program_name_wins() {
        let items: &[Item<'_>] = &[
            ("Codeblocks", &[], "codeblocks"),
            ("Visual Studio Code", &[], "code"),
            ("Nautilus Scripts Manager", &[], "nsm"),
            ("Files", &["folder"], "nautilus"),
        ];
        assert_eq!(names("code", items)[0], "Visual Studio Code");
        assert_eq!(names("nautilus", items)[0], "Files");
    }

    #[test]
    fn matches_fuzzily_and_by_initials() {
        let items: &[Item<'_>] = &[
            ("Firefox", &[], "firefox"),
            ("Visual Studio Code", &[], "code"),
            ("Files", &[], "nautilus"),
        ];
        assert_eq!(names("ffx", items), ["Firefox"]);
        assert_eq!(names("vsc", items), ["Visual Studio Code"]);
        assert!(names("zzz", items).is_empty());
    }

    #[test]
    fn every_term_must_match_in_any_order() {
        let items: &[Item<'_>] =
            &[("Visual Studio Code", &[], "code"), ("Android Studio", &[], "android-studio")];
        assert_eq!(names("studio code", items), ["Visual Studio Code"]);
        assert_eq!(names("code studio", items), ["Visual Studio Code"]);
        assert_eq!(names("studio", items).len(), 2);
    }

    #[test]
    fn ties_go_to_the_shorter_name() {
        let items: &[Item<'_>] =
            &[("Firefox Developer Edition", &[], "firefox-dev"), ("Firefox", &[], "firefox")];
        assert_eq!(names("firefox", items), ["Firefox", "Firefox Developer Edition"]);
    }

    #[test]
    fn launch_history_reorders_similar_matches() {
        let items: &[Item<'_>] = &[("Files", &[], "nautilus"), ("Firefox", &[], "firefox")];
        assert_eq!(names("f", items), ["Files", "Firefox"]);
        assert_eq!(weighted("f", items, &[0.0, 3.0]), ["Firefox", "Files"]);
    }

    #[test]
    fn launch_history_orders_the_full_list() {
        let items: &[Item<'_>] =
            &[("Alpha", &[], "a"), ("Beta", &[], "b"), ("Gamma", &[], "g"), ("Delta", &[], "d")];
        assert_eq!(weighted("", items, &[0.0, 2.0, 0.5]), ["Beta", "Gamma", "Alpha", "Delta"]);
    }

    #[test]
    fn launch_history_does_not_lift_a_poor_match_over_a_good_one() {
        let items: &[Item<'_>] = &[("Wildfire", &[], "wildfire"), ("Firefox", &[], "firefox")];
        assert_eq!(weighted("fire", items, &[1000.0, 0.0]), ["Firefox", "Wildfire"]);
    }

    #[test]
    fn ignores_case_beyond_ascii() {
        let items: &[Item<'_>] = &[("Файлы", &["Files"], "nautilus")];
        assert_eq!(names("ФАЙ", items), ["Файлы"]);
        assert_eq!(names("files", items), ["Файлы"]);
    }
}
