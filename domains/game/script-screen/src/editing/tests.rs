//! `|` stands for a caret, and `<` with `>` for the start and end of a selection.

use super::*;
use crate::document::written;

struct Pad {
    document: Document,
    colors: Colors,
    now: f64,
}

impl Pad {
    fn new(marked: &str) -> Self {
        let mut text = String::new();
        let mut carets = Vec::new();
        let mut open = None;
        for c in marked.chars() {
            match c {
                '|' => carets.push(Caret::at(text.len())),
                '‹' => open = Some(text.len()),
                '›' => carets.push(Caret::new(open.take().unwrap(), text.len())),
                c => text.push(c),
            }
        }
        let mut document = written(&text);
        document.set_carets(carets, 0);
        let mut pad = Self {
            document,
            colors: Colors::default(),
            now: 0.0,
        };
        pad.follow();
        pad
    }

    fn follow(&mut self) {
        for (touched, _) in self.document.take_touched() {
            self.colors.follow(self.document.text(), touched.as_ref());
        }
    }

    fn keys(&mut self, keys: &str) -> &mut Self {
        for c in keys.chars() {
            self.now += 0.1;
            match c {
                '\n' => new_line(&mut self.document, &self.colors, self.now),
                '\u{8}' => erase(&mut self.document, false, false, self.now),
                c => insert(&mut self.document, &self.colors, &c.to_string(), self.now),
            }
            self.follow();
        }
        self
    }

    fn shown(&self) -> String {
        let mut marks: Vec<(usize, char)> = Vec::new();
        for caret in self.document.carets() {
            let range = caret.range();
            if range.is_empty() {
                marks.push((range.start, '|'));
            } else {
                marks.push((range.start, '‹'));
                marks.push((range.end, '›'));
            }
        }
        let mut text = self.document.text().as_str().to_owned();
        for (at, mark) in marks.into_iter().rev() {
            text.insert(at, mark);
        }
        text
    }
}

#[track_caller]
fn does(before: &str, change: impl FnOnce(&mut Pad), after: &str) {
    let mut pad = Pad::new(before);
    let whole = pad.document.text().as_str().to_owned();
    change(&mut pad);
    pad.follow();
    assert_eq!(pad.shown(), after);
    // Every step can be undone.
    while pad.document.undo_label().is_some() {
        pad.document.undo();
    }
    assert_eq!(pad.document.text().as_str(), whole);
}

#[track_caller]
fn types(before: &str, keys: &str, after: &str) {
    does(before, |pad| _ = pad.keys(keys), after);
}

#[test]
fn blocks_get_their_end() {
    types("|", "if a then\nb", "if a then\n    b|\nend");
    types(
        "\tfor i = 1, 2 do|",
        "\n",
        "\tfor i = 1, 2 do\n\t\t|\n\tend",
    );
    types("|", "repeat\nx", "repeat\n    x|\nuntil");
    types(
        "local function f(a: number)|",
        "\n",
        "local function f(a: number)\n    |\nend",
    );
    types("on(function()|)", "\n", "on(function()\n    |\nend)");
    types("local t = {|}", "\n", "local t = {\n    |\n}");
    types("f(|a)", "\n", "f(\n    |a)");
}

#[test]
fn blocks_that_have_an_end_get_no_other() {
    types("if a then|\nend", "\n", "if a then\n    |\nend");
    types(
        "if a then|\n    b()\nend",
        "\n",
        "if a then\n    |\n    b()\nend",
    );
    types("if a then|\nelse\nend", "\n", "if a then\n    |\nelse\nend");
    types("if a then b() end|", "\n", "if a then b() end\n|");
    types(
        "local x = if a then b else c|",
        "\n",
        "local x = if a then b else c\n|",
    );
    types("-- do|", "\n", "-- do\n|");
    types("    x = 1|  y", "\n", "    x = 1\n    |y");
    types("--- Opens it.|\nf()", "\nA", "--- Opens it.\n--- A|\nf()");
}

#[test]
fn a_word_that_closes_a_block_moves_back() {
    types(
        "if a then\n    b()\n    |",
        "end",
        "if a then\n    b()\nend|",
    );
    types("if a then\n    |", "else", "if a then\nelse|");
    types(
        "if a then\n    b()\n    |\nend",
        "else",
        "if a then\n    b()\nelse|\nend",
    );
    types("if a then\n    b()\n|", "end", "if a then\n    b()\nend|");
    types(
        "if a then\n    if b then\n        c()\n    |",
        "end",
        "if a then\n    if b then\n        c()\n    end|",
    );
}

#[test]
fn brackets_and_quotes_close_themselves() {
    types("|", "f(\"a", "f(\"a|\")");
    types("|", "f(\"a\")", "f(\"a\")|");
    types("|", "f(\u{8}", "f|");
    types("|x", "(", "(|x");
    types("it|", "'", "it'|");
    types("-- |", "(", "-- (|");
    types("f(a|))", ")", "f(a)|)");
    types("f((a|)", ")", "f((a)|)");
    types("‹ab› ‹c›", "(", "(‹ab›) (‹c›)");
    types("‹ab›", "\"", "\"‹ab›\"");
}

#[test]
fn several_carets_type_together() {
    types("a|\nb|\n", "x(1", "ax(1|)\nbx(1|)\n");
    types("‹ab›c‹ab›", "z", "z|cz|");
    does(
        "a|bc\nab|c",
        |pad| erase(&mut pad.document, false, false, 0.0),
        "|bc\na|c",
    );
    does(
        "ab|| c",
        |pad| erase(&mut pad.document, false, true, 0.0),
        "| c",
    );
    does(
        "|one\ntwo",
        |pad| {
            add_caret(&mut pad.document, true);
            paste(&mut pad.document, &pad.colors, "1\n2\n", false, 0.0);
        },
        "1|one\n2|two",
    );
}

#[test]
fn the_next_same_place_joins_in() {
    does(
        "fo|o bar foo foo_ x",
        |pad| {
            for _ in 0..3 {
                select_next(&mut pad.document);
            }
        },
        "‹foo› bar ‹foo› ‹foo›_ x",
    );
    does(
        "a ‹b› a b",
        |pad| {
            select_next(&mut pad.document);
            // There is no other.
            select_next(&mut pad.document);
        },
        "a ‹b› a ‹b›",
    );
}

#[test]
fn backspace_goes_back_a_step_of_indentation() {
    types("  x\n      |", "\u{8}", "  x\n    |");
    types("    x\n      |y", "\u{8}\u{8}", "    x\n|y");
    types("a  |", "\u{8}", "a |");
    types("ä|", "\u{8}", "|");
    types("|a", "\u{8}", "|a");
}

#[test]
fn tab_and_comments_change_all_selected_lines() {
    does("a|b", |pad| indent(&mut pad.document, 0.0), "a   |b");
    does(
        "‹a\n\nb›\nc",
        |pad| indent(&mut pad.document, 0.0),
        "‹    a\n\n    b›\nc",
    );
    does(
        "\ta\n‹\tb\nc\n›d",
        |pad| indent(&mut pad.document, 0.0),
        "\ta\n‹\t\tb\n\tc\n›d",
    );
    does("    a|\n", |pad| outdent(&mut pad.document, 0.0), "a|\n");
    does(
        "  ‹a\n    b›",
        |pad| comment(&mut pad.document, 0.0),
        "  ‹-- a\n  --   b›",
    );
    does(
        "‹-- a\n--b›",
        |pad| comment(&mut pad.document, 0.0),
        "‹a\nb›",
    );
    does("|", |pad| comment(&mut pad.document, 0.0), "-- |");
}

#[test]
fn lines_move_and_double() {
    does(
        "a\nb|b\nc",
        |pad| move_lines(&mut pad.document, false, 0.0),
        "b|b\na\nc",
    );
    does(
        "a\n‹b\nb›\nc",
        |pad| move_lines(&mut pad.document, true, 0.0),
        "a\nc\n‹b\nb›",
    );
    does(
        "a|\nb",
        |pad| move_lines(&mut pad.document, false, 0.0),
        "a|\nb",
    );
    does(
        "a|b\nc",
        |pad| double_lines(&mut pad.document, true, 0.0),
        "ab\na|b\nc",
    );
    does(
        "ab|\nc",
        |pad| double_lines(&mut pad.document, false, 0.0),
        "ab|\nab\nc",
    );
    does(
        "a\nb|\nc",
        |pad| delete_lines(&mut pad.document, 0.0),
        "a\n|c",
    );
    does("a\nb|", |pad| delete_lines(&mut pad.document, 0.0), "a|");
}

#[test]
fn whole_lines_are_copied_without_a_selection() {
    let mut pad = Pad::new("a\n  b|\nc");
    assert_eq!(copied(&pad.document), ("  b\n".to_owned(), true));
    paste(&mut pad.document, &pad.colors, "  b\n", true, 0.0);
    assert_eq!(pad.shown(), "a\n  b\n  b|\nc");
    let pad = Pad::new("‹a›b‹c›");
    assert_eq!(copied(&pad.document), ("a\nc".to_owned(), false));
}

#[test]
fn carets_go_where_keys_send_them() {
    let steps = |marked: &str, all: &[Move], select: bool| {
        let mut pad = Pad::new(marked);
        for step in all {
            go(&mut pad.document, *step, select);
        }
        pad.shown()
    };
    assert_eq!(
        steps("long li|ne\nx\nlong line", &[Move::Down, Move::Down], false),
        "long line\nx\nlong li|ne"
    );
    assert_eq!(steps("  a|b", &[Move::LineStart], false), "  |ab");
    assert_eq!(
        steps("  a|b", &[Move::LineStart, Move::LineStart], false),
        "|  ab"
    );
    assert_eq!(steps("a|b\nc", &[Move::Up], false), "|ab\nc");
    assert_eq!(steps("‹ab›c", &[Move::Left], false), "|abc");
    assert_eq!(steps("a|bc", &[Move::LineEnd], true), "a‹bc›");
    assert_eq!(steps("a|b\nc|d", &[Move::TextEnd], false), "ab\ncd|");
}

#[test]
fn a_list_opens_where_a_name_begins() {
    let asks = |marked: &str, typed: char| {
        let mut pad = Pad::new(marked);
        pad.keys(&typed.to_string());
        asks_for_list(&pad.document, &pad.colors, typed)
    };
    assert!(asks("wor|", 'l'));
    assert!(asks("world|", '.'));
    assert!(asks("require(|)", '"'));
    assert!(!asks("-- wor|", 'l'));
    assert!(!asks("local wor|", 'l'));
    assert!(asks("function |", 'o'));
    assert!(!asks("local function |", 'o'));
    assert!(!asks("x = 1|", 'e'));
    assert!(!asks("a |", '+'));
}
