//! Fuzzy scoring of one query against one text, in the spirit of fzf: every query
//! character must appear in order; matches at word starts and in consecutive runs score
//! higher, gaps cost a little.
//!
//! The best alignment is found by dynamic programming over (query char, text char)
//! with an affine gap penalty, in O(query × text) time.

/// Points for every matched character.
const SCORE_MATCH: i32 = 16;
/// A gap costs this much to open and `GAP_EXTENSION` for every further skipped char.
const GAP_START: i32 = -3;
const GAP_EXTENSION: i32 = -1;
/// A match at the start of the text or after a space.
const BONUS_WHITE: i32 = 10;
/// A match after punctuation (`-`, `_`, `.`, `/`, …).
const BONUS_DELIMITER: i32 = 9;
/// An upper-case letter after a lower-case one, or a digit after a letter.
const BONUS_CAMEL: i32 = 7;
/// A match right after the previous one; at least this much, more inside a run that
/// started at a word boundary.
const BONUS_CONSECUTIVE: i32 = -(GAP_START + GAP_EXTENSION);
/// The first query character counts its bonus this many times: where a match starts
/// matters most.
const FIRST_CHAR_MULTIPLIER: i32 = 2;

/// A text prepared for matching: lower-case characters and the bonus of each position,
/// computed once instead of on every keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    chars: Vec<char>,
    bonus: Vec<i32>,
}

impl Text {
    pub fn new(text: &str) -> Text {
        let mut chars = Vec::with_capacity(text.len());
        let mut bonus = Vec::with_capacity(text.len());
        let mut previous = Class::White;
        for c in text.chars() {
            let class = Class::of(c);
            // A character can lower-case to several; the bonus goes to the first.
            for (index, lower) in c.to_lowercase().enumerate() {
                chars.push(lower);
                bonus.push(if index == 0 { position_bonus(previous, class) } else { 0 });
            }
            previous = class;
        }
        Text { chars, bonus }
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }
}

/// Lower-cases a query the same way texts are, so they compare.
pub fn normalize(query: &str) -> Vec<char> {
    query.chars().flat_map(char::to_lowercase).collect()
}

/// The score of the best alignment of `query` (from [`normalize`]) in `text`, or `None`
/// when the query characters do not all appear in order. An empty query scores 0.
pub fn score(query: &[char], text: &Text) -> Option<i32> {
    const NONE: i32 = i32::MIN / 2;
    let (m, n) = (query.len(), text.chars.len());
    if m == 0 {
        return Some(0);
    }
    if m > n {
        return None;
    }
    // Row i: the best score with query[..=i] matched and query[i] at text[j], and the
    // bonus a consecutive run carries on from there.
    let mut previous = vec![NONE; n];
    let mut previous_carry = vec![0; n];
    let mut current = vec![NONE; n];
    let mut current_carry = vec![0; n];
    for (j, &c) in text.chars.iter().enumerate() {
        if c == query[0] {
            previous[j] = SCORE_MATCH + text.bonus[j] * FIRST_CHAR_MULTIPLIER;
            previous_carry[j] = text.bonus[j];
        }
    }
    for &q in &query[1..] {
        // The best score of a match at k <= j - 2 with the gap up to j paid for.
        let mut gapped = NONE;
        for j in 0..n {
            if j >= 2 {
                let extended = if gapped > NONE { gapped + GAP_EXTENSION } else { NONE };
                let opened =
                    if previous[j - 2] > NONE { previous[j - 2] + GAP_START } else { NONE };
                gapped = extended.max(opened);
            }
            current[j] = NONE;
            if text.chars[j] != q {
                continue;
            }
            let bonus = text.bonus[j];
            if gapped > NONE {
                current[j] = gapped + SCORE_MATCH + bonus;
                current_carry[j] = bonus;
            }
            if j >= 1 && previous[j - 1] > NONE {
                let carry = previous_carry[j - 1].max(bonus).max(BONUS_CONSECUTIVE);
                let consecutive = previous[j - 1] + SCORE_MATCH + carry;
                if consecutive >= current[j] {
                    current[j] = consecutive;
                    current_carry[j] = carry;
                }
            }
        }
        std::mem::swap(&mut previous, &mut current);
        std::mem::swap(&mut previous_carry, &mut current_carry);
    }
    previous.into_iter().max().filter(|&best| best > NONE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    White,
    Delimiter,
    Lower,
    Upper,
    Digit,
    /// Letters without case (CJK, …).
    Letter,
}

impl Class {
    fn of(c: char) -> Class {
        if c.is_whitespace() {
            Class::White
        } else if c.is_lowercase() {
            Class::Lower
        } else if c.is_uppercase() {
            Class::Upper
        } else if c.is_numeric() {
            Class::Digit
        } else if c.is_alphabetic() {
            Class::Letter
        } else {
            Class::Delimiter
        }
    }

    fn is_word(self) -> bool {
        !matches!(self, Class::White | Class::Delimiter)
    }
}

fn position_bonus(previous: Class, current: Class) -> i32 {
    if !current.is_word() {
        return 0;
    }
    match (previous, current) {
        (Class::White, _) => BONUS_WHITE,
        (Class::Delimiter, _) => BONUS_DELIMITER,
        (Class::Lower, Class::Upper) => BONUS_CAMEL,
        (Class::Lower | Class::Upper | Class::Letter, Class::Digit) => BONUS_CAMEL,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(query: &str, text: &str) -> Option<i32> {
        score(&normalize(query), &Text::new(text))
    }

    fn better(query: &str, winner: &str, loser: &str) {
        let (w, l) = (s(query, winner), s(query, loser));
        assert!(w > l, "{query:?}: {winner:?} ({w:?}) should beat {loser:?} ({l:?})");
    }

    #[test]
    fn needs_every_query_char_in_order() {
        assert!(s("fx", "Firefox").is_some());
        assert!(s("ffx", "Firefox").is_some());
        assert_eq!(s("xf", "Firefox"), None);
        assert_eq!(s("firefoxx", "Firefox"), None);
        assert_eq!(s("", "Firefox"), Some(0));
        assert_eq!(s("a", ""), None);
    }

    #[test]
    fn a_match_at_the_start_beats_one_inside_a_word() {
        better("fire", "Firefox", "Wildfire");
        better("code", "Visual Studio Code", "Xcodes");
    }

    #[test]
    fn word_starts_beat_scattered_letters() {
        better("vsc", "Visual Studio Code", "Avast Secure Browser");
        better("gc", "Gnome Calendar", "Magic");
    }

    #[test]
    fn consecutive_letters_beat_spread_ones() {
        better("term", "Terminal", "Text Editor RM");
    }

    #[test]
    fn camel_case_and_delimiters_are_word_starts() {
        better("cc", "CADCraft", "accent");
        better("se", "steam-engine", "isle");
    }

    #[test]
    fn ignores_case_beyond_ascii() {
        assert!(s("ФАЙ", "Файлы").is_some());
        assert!(s("фай", "ФАЙЛЫ").is_some());
        better("фай", "Файлы", "Нафайлы");
    }
}
