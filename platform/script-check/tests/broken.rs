//! Texts that are wrong in every way: the checker has to live through all of them, and soon.

use std::time::{Duration, Instant};

use script_check::{Answer, Ask, Checker, Place, Service};

const SCRIPT: &str = include_str!("../../game-script/examples/key_and_door/scripts/guard.luau");

/// Asks everything about a place.
fn ask_all(checker: &mut Checker, at: Place) {
    checker.complete("a.luau", at);
    checker.hover("a.luau", at);
    checker.signature("a.luau", at);
    checker.definition("a.luau", at);
    checker.uses("a.luau", at);
    let _ = checker.rename("a.luau", at, "other");
}

fn place(text: &str, byte: usize) -> Place {
    let before = &text.as_bytes()[..byte];
    let line = before.iter().filter(|b| **b == b'\n').count();
    let start = before
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1);
    Place::new(line as u32, (byte - start) as u32)
}

#[test]
fn half_written_scripts_are_survived() {
    let mut checker = Checker::new().unwrap();
    // As it is typed, and with a piece missing from the middle.
    let ends: Vec<usize> = SCRIPT
        .char_indices()
        .map(|(at, _)| at)
        .step_by(29)
        .collect();
    for end in ends {
        checker.set("a.luau", Some(&SCRIPT[..end]));
        ask_all(&mut checker, place(SCRIPT, end));
        let gap = (end + 17).min(SCRIPT.len());
        if SCRIPT.is_char_boundary(gap) {
            let text = format!("{}{}", &SCRIPT[..end], &SCRIPT[gap..]);
            checker.set("a.luau", Some(&text));
            ask_all(&mut checker, place(&text, end));
        }
    }
}

#[test]
fn shuffled_words_are_survived() {
    let words: Vec<&str> = "local x = ( ) { } [ ] function end if then else return for in do while \
        repeat until and or not nil true 1 0x 1e 'a' \"b `c {d} ` --[[ ]] -- -> :: : ; , . .. ... # \
        + - * / % ^ // == ~= < > <= >= += type export typeof entity world . find : send \
        continue break @native \u{e9} \u{1f600} \\ $ ? | & T <T> =>"
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect();
    let mut checker = Checker::new().unwrap();
    let mut seed = 7_u64;
    let mut next = |below: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below
    };
    for _ in 0..300 {
        let mut text = String::new();
        for _ in 0..next(60) {
            text += words[next(words.len())];
            text.push(if next(6) == 0 { '\n' } else { ' ' });
        }
        checker.set("a.luau", Some(&text));
        let byte = next(text.len() + 1);
        ask_all(&mut checker, place(&text, byte));
    }
}

#[test]
fn places_that_are_not_there_are_survived() {
    let mut checker = Checker::new().unwrap();
    checker.set("a.luau", Some("local x = 1\nlocal \u{e4} = 2"));
    for at in [
        Place::new(0, 900),
        Place::new(90, 0),
        Place::new(1, 7),
        Place::new(u32::MAX, u32::MAX),
    ] {
        ask_all(&mut checker, at);
        checker.complete("gone.luau", at);
        checker.hover("gone.luau", at);
    }
    checker.set("a.luau", Some(""));
    ask_all(&mut checker, Place::default());
}

/// On the thread of the service, which has the room that deep texts need.
#[test]
fn deep_and_slow_scripts_end_in_time() {
    let deep = |open: &str, close: &str| {
        format!("local x = {}1{}", open.repeat(20_000), close.repeat(20_000))
    };
    let mut service = Service::new(|| {}, String::new);
    let long = "x".repeat(200_000);
    let union: Vec<String> = (0..3000).map(|i| format!("\"{i}\"")).collect();
    let mut nested = "local f = function(a) return a end\n".to_owned();
    for _ in 0..400 {
        nested += "f = f(f)(f)\n";
    }
    for text in [
        deep("(", ")"),
        deep("{", "}"),
        deep("f(", ")"),
        deep("not ", ""),
        deep("-", ""),
        "if x then ".repeat(20_000),
        "function f() ".repeat(20_000),
        "x.y".to_owned() + &".z".repeat(50_000),
        format!("local a = {}", vec!["a"; 20_000].join(" .. ")),
        format!("local {long} = '{long}'"),
        format!("type T = {}\nlocal t: T = '5'", union.join(" | ")),
        nested,
    ] {
        let start = Instant::now();
        service.set("a.luau", Some(text.clone()));
        service.ask("a.luau", Place::new(0, 9), Ask::Hover);
        service.ask("a.luau", Place::new(0, 9), Ask::Complete);
        let news = service.wait();
        assert_eq!(news.failed, None);
        assert_eq!(news.answers.len(), 2);
        let took = start.elapsed();
        assert!(
            took < Duration::from_secs(20),
            "{took:?} for {}",
            &text[..40]
        );
    }
    // It still works.
    service.set("a.luau", Some("print(entity.nmae)".to_owned()));
    let news = service.wait();
    assert_eq!(news.problems.len(), 1);
    assert_eq!(news.problems[0].1.len(), 1);
}

#[test]
fn the_service_answers_for_the_last_text() {
    let mut service = Service::new(|| {}, String::new);
    service.set_settings("", Some("{ nonsense".to_owned()));
    service.look_at("b.luau");
    for name in ["a.luau", "b.luau", "c.luau"] {
        service.set(name, Some("print(1)".to_owned()));
    }
    let news = service.wait();
    assert_eq!(news.settings.len(), 1);
    assert_eq!(news.problems.len(), 3);
    assert!(!service.is_busy());

    // As somebody types.
    let mut last = 0;
    let line = "print(entity.position)";
    for end in 1..=line.len() {
        service.set("b.luau", Some(line[..end].to_owned()));
        last = service.ask("b.luau", Place::new(0, end as u32), Ask::Hover);
    }
    let ticket = service.ask("b.luau", Place::new(0, 15), Ask::Hover);
    assert_ne!(ticket, last);
    let news = service.wait();
    let (path, problems) = news.problems.last().unwrap();
    assert_eq!((path.as_str(), problems.len()), ("b.luau", 0));
    let answer = news.answers.last().unwrap();
    assert_eq!(answer.ticket, ticket);
    let Answer::Hover(Some(hover)) = &answer.answer else {
        panic!("{answer:?}");
    };
    assert!(hover.text.contains("position: vector"), "{hover:?}");

    service.set("b.luau", None);
    let news = service.wait();
    assert!(news.problems.iter().all(|(path, _)| path != "b.luau"));
}

#[test]
fn the_service_ends_while_it_works() {
    let mut service = Service::new(|| {}, String::new);
    for n in 0..200 {
        service.set(&format!("{n}.luau"), Some(SCRIPT.to_owned()));
    }
    let start = Instant::now();
    drop(service);
    assert!(start.elapsed() < Duration::from_secs(5));
}
