//! The rules for plurals against the examples that the CLDR gives for each of them.

use std::collections::BTreeSet;

use words::{Form, Language, forms, ordinal_forms};

/// The form that a message chooses for a number that is written like this.
fn chosen(language: &str, ordinal: bool, written: &str) -> Form {
    let kind = if ordinal { "selectordinal" } else { "plural" };
    let digits = written.split_once('.').map_or(0, |(_, after)| after.len());
    assert!(digits <= 6);
    let all = Form::ALL
        .map(|(word, _)| format!("{word} {{{word}}}"))
        .join(" ");
    let word = words::chosen_form(&Language::new(language).unwrap(), ordinal, written);
    // The same by way of a message, where the number has no zeros at its end.
    let short = digits <= 3 && !(written.contains('.') && written.ends_with('0'));
    if short {
        let table = {
            let mut table = words::Table::new(Language::new(language).unwrap());
            table
                .set("n", &format!("{{n, {kind}, {all}}}"), None)
                .unwrap();
            table
        };
        let reader = words::Reader::new(words::Book::new([table]).unwrap().into(), None);
        let values = [("n".to_owned(), written.parse::<f64>().unwrap().into())];
        assert_eq!(
            reader.get("n", &values.into()),
            word.word(),
            "{language} {written}"
        );
    }
    word
}

#[test]
fn every_example_of_the_cldr_has_its_form() {
    let mut languages = BTreeSet::new();
    let mut count = 0;
    for line in include_str!("plural_samples.txt").lines() {
        if line.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = line.split('\t').collect();
        let [kind, codes, form, numbers] = fields[..] else {
            panic!("{line}");
        };
        let ordinal = kind == "ordinal";
        let form = Form::named(form).unwrap();
        for code in codes.split(' ') {
            // `root` is not a language, and these two have been given other names.
            if code == "root" {
                continue;
            }
            languages.insert(code);
            let language = Language::new(code).unwrap();
            let all = if ordinal {
                ordinal_forms(&language)
            } else {
                forms(&language)
            };
            assert!(all.contains(&form), "{code}");
            for number in numbers.split(' ') {
                let (from, to) = number.split_once('~').unwrap_or((number, number));
                // `0.0~1.5` is every step of the last digit.
                let digits = from.split_once('.').map_or(0, |(_, after)| after.len());
                let scale = 10_f64.powi(digits as i32);
                let [first, last] =
                    [from, to].map(|n| (n.parse::<f64>().unwrap() * scale).round() as i64);
                for step in first..=last {
                    let written = format!("{:.digits$}", step as f64 / scale);
                    let is = chosen(code, ordinal, &written);
                    assert_eq!(is, form, "{kind} {code} {written}");
                    count += 1;
                }
            }
        }
    }
    assert!(languages.len() > 200, "{}", languages.len());
    assert!(count > 14_000, "{count}");
}

#[test]
fn languages_that_nobody_knows_have_one_form() {
    assert_eq!(chosen("tlh", false, "1"), Form::Other);
    assert_eq!(forms(&Language::new("tlh").unwrap()), [Form::Other]);
    // Regions count as their language does, unless they have rules of their own.
    assert_eq!(chosen("pt-BR", false, "0"), Form::One);
    assert_eq!(chosen("pt-PT", false, "0"), Form::Other);
    assert_eq!(chosen("de-AT", false, "1"), Form::One);
}
