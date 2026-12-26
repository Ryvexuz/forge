//! Names of languages and how they lie to each other.

use crate::customs;

/// A language, perhaps of one region or in one script: `de`, `de-AT`, `zh-Hant`, `sr-Latn-RS`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Language(String);

/// Other names for the same.
const SAME: [(&str, &str); 7] = [
    ("iw", "he"),
    ("in", "id"),
    ("ji", "yi"),
    ("mo", "ro"),
    ("no", "nb"),
    ("sh", "sr-Latn"),
    ("tl", "fil"),
];

/// Regions that write differently from others with the same language.
const SCRIPTS: [(&str, &str); 4] = [
    ("zh-HK", "zh-Hant-HK"),
    ("zh-MO", "zh-Hant-MO"),
    ("zh-TW", "zh-Hant-TW"),
    ("sr-ME", "sr-Latn-ME"),
];

impl Language {
    /// Reads a tag such as `de-AT`. Capitals do not matter, and `_` is as good as `-`.
    pub fn new(tag: &str) -> Result<Self, String> {
        let wrong = || {
            let tag: String = tag.chars().take(40).collect();
            format!(
                "no language is called `{}`: use a code such as de, pt-BR or zh-Hant",
                tag.escape_debug()
            )
        };
        let parts: Vec<&str> = tag.split(['-', '_']).collect();
        let letters = |part: &str| part.bytes().all(|b| b.is_ascii_alphabetic());
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        let (first, rest) = parts.split_first().ok_or_else(wrong)?;
        if !(2..=3).contains(&first.len()) || !letters(first) {
            return Err(wrong());
        }
        let mut out = first.to_ascii_lowercase();
        // Script, region and variants come in this order.
        let mut stage = 0;
        for part in rest {
            let lower = part.to_ascii_lowercase();
            let (is, written) = match part.len() {
                4 if letters(part) => (1, lower[..1].to_ascii_uppercase() + &lower[1..]),
                2 if letters(part) => (2, part.to_ascii_uppercase()),
                3 if digits(part) => (2, lower),
                5..=8 if part.bytes().all(|b| b.is_ascii_alphanumeric()) => (3, lower),
                _ => return Err(wrong()),
            };
            if is <= stage && is != 3 {
                return Err(wrong());
            }
            stage = is;
            out = out + "-" + &written;
        }
        if let Some((_, script)) = SCRIPTS.iter().find(|(tag, _)| *tag == out) {
            out = (*script).to_owned();
        }
        if let Some((_, same)) = SAME.iter().find(|(old, _)| *old == out) {
            out = (*same).to_owned();
        }
        Ok(Self(out))
    }

    /// The language that a system says it is set to, such as `de_AT.UTF-8`. None for `C` and the
    /// like.
    pub fn of_system(name: &str) -> Option<Self> {
        let name = name.split(['.', '@']).next()?;
        Self::new(name).ok()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The code without region and script.
    pub fn base(&self) -> &str {
        self.0.split('-').next().unwrap_or_default()
    }

    /// The next more general language, such as `de` for `de-AT`. None at the end.
    pub fn parent(&self) -> Option<Self> {
        customs::parent(&self.0).map(|parent| Self(parent.to_owned()))
    }

    /// This language and those above it, the nearest first.
    pub fn line(&self) -> Vec<Self> {
        let up = std::iter::successors(Some(self.clone()), Self::parent);
        // The table of parents has no circles, but a chain is short anyway.
        up.take(8).collect()
    }

    /// Its name in the language itself, such as `Deutsch`, or else the code.
    pub fn own_name(&self) -> &str {
        customs::exactly(&self.0).map_or(&self.0, |customs| customs.name)
    }

    pub fn is_right_to_left(&self) -> bool {
        // A script says more than a language.
        let script = self.0.split('-').nth(1).filter(|part| part.len() == 4);
        match script {
            Some(script) => matches!(
                script,
                "Arab" | "Aran" | "Hebr" | "Syrc" | "Thaa" | "Nkoo" | "Adlm" | "Rohg"
            ),
            None => matches!(
                self.base(),
                "ar" | "arc"
                    | "ars"
                    | "ckb"
                    | "dv"
                    | "fa"
                    | "he"
                    | "ks"
                    | "nqo"
                    | "ps"
                    | "sd"
                    | "syr"
                    | "ug"
                    | "ur"
                    | "yi"
            ),
        }
    }
}

impl std::fmt::Display for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The best of the languages that there are for somebody who wants those of `wanted`, the first one
/// most.
pub fn choose<'a>(
    wanted: &[Language],
    there: impl IntoIterator<Item = &'a Language>,
) -> Option<&'a Language> {
    let there: Vec<&Language> = there.into_iter().collect();
    for want in wanted {
        let line = want.line();
        for near in &line {
            if let Some(found) = there.iter().find(|language| **language == near) {
                return Some(found);
            }
        }
        // The same language of another region is better than another language.
        let top = line.last()?;
        let cousin = there
            .iter()
            .find(|language| language.line().last() == Some(top));
        if let Some(found) = cousin {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(tag: &str) -> Language {
        Language::new(tag).unwrap()
    }

    #[test]
    fn codes_have_one_way_to_be_written() {
        for (tag, is) in [
            ("de", "de"),
            ("DE_at", "de-AT"),
            ("zh-hant", "zh-Hant"),
            ("zh-TW", "zh-Hant-TW"),
            ("ES-419", "es-419"),
            ("sr-latn-rs", "sr-Latn-RS"),
            ("no", "nb"),
            ("iw", "he"),
            ("ca-ES-valencia", "ca-ES-valencia"),
        ] {
            assert_eq!(language(tag).as_str(), is);
        }
        for tag in [
            "",
            "d",
            "german",
            "de-",
            "de-A",
            "de-AT-Latn",
            "../de",
            "de/AT",
            "dé",
        ] {
            assert!(Language::new(tag).is_err(), "{tag}");
        }
        assert_eq!(Language::of_system("pt_BR.UTF-8"), Some(language("pt-BR")));
        assert_eq!(Language::of_system("de_DE@euro"), Some(language("de-DE")));
        assert_eq!(Language::of_system("C.UTF-8"), None);
        assert_eq!(Language::of_system("POSIX"), None);
    }

    #[test]
    fn parents_are_those_of_the_cldr() {
        let line = |tag: &str| -> Vec<String> {
            let line = language(tag).line();
            line.iter().map(|l| l.as_str().to_owned()).collect()
        };
        assert_eq!(line("de-AT"), ["de-AT", "de"]);
        assert_eq!(line("es-MX"), ["es-MX", "es-419", "es"]);
        assert_eq!(line("en-AU"), ["en-AU", "en-001", "en"]);
        assert_eq!(line("pt-AO"), ["pt-AO", "pt-PT", "pt"]);
        // Somebody who reads one of these scripts may not read the other.
        assert_eq!(line("zh-HK"), ["zh-Hant-HK", "zh-Hant"]);
        assert_eq!(line("zh-Hant-MO"), ["zh-Hant-MO", "zh-Hant-HK", "zh-Hant"]);
        assert_eq!(line("sr-Latn-RS"), ["sr-Latn-RS", "sr-Latn"]);
    }

    #[test]
    fn the_nearest_language_is_chosen() {
        let there: Vec<_> = ["de", "en", "es-MX", "pt-PT", "zh"].map(language).into();
        let chosen = |wanted: &[&str]| {
            let wanted: Vec<_> = wanted.iter().map(|tag| language(tag)).collect();
            choose(&wanted, &there).map(Language::as_str)
        };
        assert_eq!(chosen(&["de-CH"]), Some("de"));
        assert_eq!(chosen(&["es-ES"]), Some("es-MX"));
        assert_eq!(chosen(&["pt-BR"]), Some("pt-PT"));
        assert_eq!(chosen(&["ja", "de"]), Some("de"));
        assert_eq!(chosen(&["zh-TW"]), None);
        assert_eq!(chosen(&["fr"]), None);
    }

    #[test]
    fn directions() {
        for tag in ["ar", "he", "fa-AF", "ur", "az-Arab"] {
            assert!(language(tag).is_right_to_left(), "{tag}");
        }
        for tag in ["de", "ja", "ku", "ks-Deva"] {
            assert!(!language(tag).is_right_to_left(), "{tag}");
        }
        assert_eq!(language("de-AT").own_name(), "Österreichisches Deutsch");
        assert_eq!(language("tlh").own_name(), "tlh");
    }
}
