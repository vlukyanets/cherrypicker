//! Which translations of a localized key to prefer.

/// Locale suffixes (`ru_RU`, `ru`, …) in the order they are tried.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Locales(Vec<String>);

impl Locales {
    pub fn new(list: Vec<String>) -> Locales {
        Locales(list)
    }

    /// The candidates for one POSIX locale (`lang_COUNTRY.ENCODING@MODIFIER`), in the
    /// order the Desktop Entry spec gives: `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`,
    /// `lang@MODIFIER`, `lang`. `C` and `POSIX` have none.
    pub fn from_posix(locale: &str) -> Locales {
        let mut out = Locales::default();
        out.push_posix(locale);
        out
    }

    /// The candidates from the locale environment, the way gettext reads it: the locale
    /// is the first non-empty of `LC_ALL`, `LC_MESSAGES`, `LANG`; unless it is `C`,
    /// the colon-separated `LANGUAGE` list comes first.
    pub fn from_env(
        language: Option<&str>,
        lc_all: Option<&str>,
        lc_messages: Option<&str>,
        lang: Option<&str>,
    ) -> Locales {
        let locale = [lc_all, lc_messages, lang]
            .into_iter()
            .flatten()
            .find(|value| !value.is_empty())
            .unwrap_or("");
        let mut out = Locales::default();
        if is_c_locale(locale) {
            return out;
        }
        for item in language.unwrap_or("").split(':') {
            out.push_posix(item);
        }
        out.push_posix(locale);
        out
    }

    fn push_posix(&mut self, locale: &str) {
        if is_c_locale(locale) {
            return;
        }
        let (rest, modifier) = match locale.split_once('@') {
            Some((rest, modifier)) => (rest, Some(modifier)),
            None => (locale, None),
        };
        let rest = rest.split_once('.').map_or(rest, |(rest, _encoding)| rest);
        let (lang, country) = match rest.split_once('_') {
            Some((lang, country)) => (lang, Some(country)),
            None => (rest, None),
        };
        let mut candidates = Vec::with_capacity(4);
        if let Some(country) = country {
            if let Some(modifier) = modifier {
                candidates.push(format!("{lang}_{country}@{modifier}"));
            }
            candidates.push(format!("{lang}_{country}"));
        }
        if let Some(modifier) = modifier {
            candidates.push(format!("{lang}@{modifier}"));
        }
        candidates.push(lang.to_string());
        for candidate in candidates {
            if !self.0.contains(&candidate) {
                self.0.push(candidate);
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
}

fn is_c_locale(locale: &str) -> bool {
    let base = locale.split(['.', '@']).next().unwrap_or("");
    base.is_empty() || base == "C" || base == "POSIX"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(locales: &Locales) -> Vec<&str> {
        locales.iter().collect()
    }

    #[test]
    fn expands_a_full_posix_locale() {
        let locales = Locales::from_posix("sr_RS.UTF-8@latin");
        assert_eq!(list(&locales), ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]);
    }

    #[test]
    fn expands_partial_locales() {
        assert_eq!(list(&Locales::from_posix("uk_UA.UTF-8")), ["uk_UA", "uk"]);
        assert_eq!(list(&Locales::from_posix("ru")), ["ru"]);
        assert_eq!(list(&Locales::from_posix("ca@valencia")), ["ca@valencia", "ca"]);
    }

    #[test]
    fn c_and_posix_have_no_translations() {
        assert!(list(&Locales::from_posix("C")).is_empty());
        assert!(list(&Locales::from_posix("C.UTF-8")).is_empty());
        assert!(list(&Locales::from_posix("POSIX")).is_empty());
        assert!(list(&Locales::from_posix("")).is_empty());
    }

    #[test]
    fn lc_all_beats_lc_messages_beats_lang() {
        let locales =
            Locales::from_env(None, Some("de_DE.UTF-8"), Some("ru_RU.UTF-8"), Some("en_US.UTF-8"));
        assert_eq!(list(&locales), ["de_DE", "de"]);
        let locales = Locales::from_env(None, Some(""), Some("ru_RU.UTF-8"), Some("en_US.UTF-8"));
        assert_eq!(list(&locales), ["ru_RU", "ru"]);
        let locales = Locales::from_env(None, None, None, Some("en_US.UTF-8"));
        assert_eq!(list(&locales), ["en_US", "en"]);
    }

    #[test]
    fn language_list_comes_first_without_duplicates() {
        let locales = Locales::from_env(Some("uk:ru_RU"), None, None, Some("ru_RU.UTF-8"));
        assert_eq!(list(&locales), ["uk", "ru_RU", "ru"]);
    }

    #[test]
    fn language_is_ignored_for_the_c_locale() {
        let locales = Locales::from_env(Some("uk"), None, None, Some("C.UTF-8"));
        assert!(list(&locales).is_empty());
    }
}
