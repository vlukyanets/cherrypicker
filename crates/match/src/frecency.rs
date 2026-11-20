//! Launch history: how often and how recently each app was started.
//!
//! Every app has a weight that halves every `HALF_LIFE_SECS` and grows by one at each
//! launch, so a burst of use long ago fades while steady use stays on top. Stored as
//! text, one app per line: `<desktop id> TAB <weight> TAB <unix seconds of the weight>`.

use std::collections::HashMap;
use std::fmt::Write as _;

/// A week: last week's habits still count half.
pub const HALF_LIFE_SECS: f64 = 7.0 * 24.0 * 3600.0;
/// Weights below this are forgotten when saving (about seven half-lives after a single
/// launch), which keeps the file small.
const MIN_WEIGHT: f64 = 0.01;
/// The file never holds more apps than this; the lightest go first.
const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    records: HashMap<String, Record>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Record {
    weight: f64,
    /// Unix seconds at which `weight` was exact.
    updated: u64,
}

impl Record {
    fn weight_at(self, now: u64) -> f64 {
        let elapsed = now.saturating_sub(self.updated) as f64;
        self.weight * 0.5f64.powf(elapsed / HALF_LIFE_SECS)
    }
}

impl History {
    /// Reads the text format; broken lines are skipped rather than losing the rest.
    pub fn parse(text: &str) -> History {
        let mut history = History::default();
        for line in text.lines() {
            let mut fields = line.split('\t');
            let (Some(id), Some(weight), Some(updated), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let (Ok(weight), Ok(updated)) = (weight.parse::<f64>(), updated.parse::<u64>()) else {
                continue;
            };
            if id.is_empty() || !weight.is_finite() || weight < 0.0 {
                continue;
            }
            history.records.insert(id.to_string(), Record { weight, updated });
        }
        history
    }

    /// The text format, sorted by id so that the file changes little between saves.
    /// Forgotten and excess entries are left out.
    pub fn to_text(&self, now: u64) -> String {
        let mut kept: Vec<(&String, &Record)> =
            self.records.iter().filter(|(_, record)| record.weight_at(now) >= MIN_WEIGHT).collect();
        kept.sort_by(|a, b| b.1.weight_at(now).total_cmp(&a.1.weight_at(now)));
        kept.truncate(MAX_ENTRIES);
        kept.sort_by(|a, b| a.0.cmp(b.0));
        let mut text = String::new();
        for (id, record) in kept {
            let _ = writeln!(text, "{id}\t{}\t{}", record.weight, record.updated);
        }
        text
    }

    pub fn record_launch(&mut self, id: &str, now: u64) {
        let weight = self.weight(id, now) + 1.0;
        self.records.insert(id.to_string(), Record { weight, updated: now });
    }

    /// The decayed weight of `id` at `now`; 0 for apps never launched.
    pub fn weight(&self, id: &str, now: u64) -> f64 {
        self.records.get(id).map_or(0.0, |record| record.weight_at(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 3600;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn launches_add_up_and_fade_by_half_every_week() {
        let mut history = History::default();
        assert_eq!(history.weight("firefox.desktop", 0), 0.0);
        history.record_launch("firefox.desktop", 0);
        history.record_launch("firefox.desktop", 0);
        assert!(close(history.weight("firefox.desktop", 0), 2.0));
        assert!(close(history.weight("firefox.desktop", 7 * DAY), 1.0));
        history.record_launch("firefox.desktop", 7 * DAY);
        assert!(close(history.weight("firefox.desktop", 14 * DAY), 1.0));
    }

    #[test]
    fn round_trips_through_text() {
        let mut history = History::default();
        history.record_launch("org.gnome.Nautilus.desktop", 100);
        history.record_launch("kitty.desktop", 50);
        let text = history.to_text(100);
        assert_eq!(text.lines().next(), Some("kitty.desktop\t1\t50"));
        assert_eq!(History::parse(&text), history);
    }

    #[test]
    fn skips_broken_lines() {
        let text = "good.desktop\t2\t10\nno tabs here\nbad.desktop\tx\t10\nneg.desktop\t-1\t10\n\n";
        let history = History::parse(text);
        assert!(close(history.weight("good.desktop", 10), 2.0));
        assert_eq!(history.weight("bad.desktop", 10), 0.0);
        assert_eq!(history.weight("neg.desktop", 10), 0.0);
    }

    #[test]
    fn forgets_faded_entries_and_keeps_the_file_bounded() {
        let mut history = History::default();
        history.record_launch("old.desktop", 0);
        history.record_launch("new.desktop", 100 * DAY);
        let text = history.to_text(100 * DAY);
        assert!(!text.contains("old.desktop"));
        assert!(text.contains("new.desktop"));

        let mut many = History::default();
        for index in 0..MAX_ENTRIES + 10 {
            for _ in 0..=index % 3 {
                many.record_launch(&format!("app{index}.desktop"), 0);
            }
        }
        let kept = History::parse(&many.to_text(0));
        assert_eq!(kept.records.len(), MAX_ENTRIES);
        // The heaviest survive: every app launched three times is kept.
        assert!(
            (0..MAX_ENTRIES + 10)
                .filter(|i| i % 3 == 2)
                .all(|i| kept.records.contains_key(&format!("app{i}.desktop")))
        );
    }
}
