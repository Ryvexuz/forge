//! Languages that nobody speaks, for finding what does not fit or was forgotten, before there are
//! translations. They have the codes that the CLDR keeps for this.

use crate::message::{Message, Part};

/// Longer and with other letters: `[Šťářť ~~]`. A text without brackets is cut off or did not come
/// from a table.
pub const PSEUDO_LONG: &str = "en-XA";
/// From right to left with the same letters.
pub const PSEUDO_RIGHT_TO_LEFT: &str = "ar-XB";

const PLAIN: &str = "AaBCcDdEeGgHhIiJjKkLlNnOoRrSsTtUuWwYyZz";
const STRANGE: &str = "ÅåƁÇçĐđÉéĞğĤĥÎîĴĵĶķĻļÑñÖöŔŕŠšŤťÛûŴŵÝýŽž";

fn strange(text: &str) -> String {
    let other = |c: char| {
        let at = PLAIN.chars().position(|plain| plain == c);
        at.and_then(|at| STRANGE.chars().nth(at)).unwrap_or(c)
    };
    text.chars().map(other).collect()
}

/// Marks that turn letters around, one word at a time so that lines still break between words.
fn turned(text: &str) -> String {
    let mut out = String::new();
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        if !word.is_empty() {
            out += &format!("\u{202e}{word}\u{202c}");
        }
        out += &piece[word.len()..];
    }
    out
}

fn change(message: &Message, with: &dyn Fn(&str) -> String) -> Message {
    let parts = message.0.iter().map(|part| match part {
        Part::Words(words) => Part::Words(with(words)),
        Part::Plural(plural) => {
            let mut plural = plural.clone();
            for (_, message) in &mut plural.exact {
                *message = change(message, with);
            }
            for (_, message) in &mut plural.forms {
                *message = change(message, with);
            }
            Part::Plural(plural)
        }
        Part::Select(name, choices) => {
            let choices = choices.iter();
            let choices = choices.map(|(word, message)| (word.clone(), change(message, with)));
            Part::Select(name.clone(), choices.collect())
        }
        part => part.clone(),
    });
    Message(parts.collect())
}

/// What the message is in one of these languages. None for others.
pub fn pseudo(language: &str, message: &Message) -> Option<Message> {
    if language == PSEUDO_RIGHT_TO_LEFT {
        return Some(change(message, &turned));
    }
    if language != PSEUDO_LONG {
        return None;
    }
    // Short texts grow the most when they are translated.
    let mut letters = 0;
    message.walk(&mut |part| {
        if let Part::Words(words) = part {
            letters += words.chars().count();
        }
    });
    let more = match letters {
        0..=10 => letters,
        11..=20 => letters * 3 / 4,
        21..=50 => letters / 2,
        _ => letters * 7 / 20,
    };
    let mut out = change(message, &strange);
    out.0.insert(0, Part::Words("[".to_owned()));
    let mut end = String::new();
    for at in 0..more {
        // With places where a line can end.
        end.push(if at % 8 == 0 && at + 1 < more {
            ' '
        } else {
            '~'
        });
    }
    out.0.push(Part::Words(end + "]"));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_have_partners() {
        assert_eq!(PLAIN.chars().count(), STRANGE.chars().count());
        assert_eq!(strange("Start 1"), "Šťåŕť 1");
    }

    #[test]
    fn values_stay_as_they_are() {
        let read = |text| Message::read(text).unwrap();
        let long = pseudo(PSEUDO_LONG, &read("{n, plural, other {# at {who}}}")).unwrap();
        assert_eq!(long.values(), read("{n}{who}").values());
        assert_eq!(long, read("[{n, plural, other {# åť {who}}} ~~~]"));
        let turned = pseudo(PSEUDO_RIGHT_TO_LEFT, &read("Go on {who}")).unwrap();
        assert_eq!(turned, read("\u{202e}Go\u{202c} \u{202e}on\u{202c} {who}"));
        assert_eq!(pseudo("de", &read("x")), None);
    }
}
