//! Real lldb-dap session over a two-file Rust binary: multi-file breakpoints, step in/out,
//! DAP evaluate, and timed stack sampling rendered as a well-formed SVG flame graph.

use debugger_profiler::{DebugState, DebugStop, LldbDapError, RustDebugSession};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

const WAIT: Duration = Duration::from_secs(10);

const MAIN: &str = r#"mod helper;

#[inline(never)]
fn combine(left: i32, right: i32) -> i32 {
    let sum = left + right;
    std::hint::black_box(sum)
}

#[inline(never)]
fn hot_loop(seed: u64) -> u64 {
    let mut acc = seed;
    for i in 0..20_000_u64 {
        acc = acc.wrapping_mul(6364136223846793005).wrapping_add(i ^ (acc >> 7));
    }
    std::hint::black_box(acc)
}

fn main() {
    let base = combine(4, 5);
    let scaled = helper::scale(base);
    let checked = helper::checkpoint(scaled);
    let start = std::time::Instant::now();
    let mut acc = 0_u64;
    while start.elapsed() < std::time::Duration::from_millis(3000) {
        acc = hot_loop(acc);
    }
    std::hint::black_box(acc);
    std::process::exit(if checked == 22 { 0 } else { 1 });
}
"#;
const MAIN_CALL_LINE: u64 = 20;

const HELPER: &str = r#"pub fn scale(v: i32) -> i32 {
    let doubled = v * 2;
    let shifted = doubled + 3;
    shifted
}

pub fn checkpoint(value: i32) -> i32 {
    let next = value + 1;
    std::hint::black_box(next)
}
"#;
const SCALE_FIRST_LINE: u64 = 2;
const CHECKPOINT_LINE: u64 = 8;

struct Fixture {
    exe: PathBuf,
    main: PathBuf,
    helper: PathBuf,
}

impl Fixture {
    fn build(label: &str) -> Self {
        let root =
            foundation::native::resolve_scratch_dir(Some(Path::new(env!("CARGO_MANIFEST_DIR"))));
        fs::create_dir_all(&root).unwrap();
        let n = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = root.join(format!("rust dap multi {label} {} {n}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let main = dir.join("main.rs");
        let helper = dir.join("helper.rs");
        let exe = dir.join(format!("multifile{}", std::env::consts::EXE_SUFFIX));
        fs::write(&main, MAIN).unwrap();
        fs::write(&helper, HELPER).unwrap();
        let result = Command::new("rustc")
            .args([
                "--edition=2024",
                "--crate-name",
                "bs_gap11_multifile",
                "-C",
                "debuginfo=2",
                "-C",
                "opt-level=0",
            ])
            .arg(&main)
            .arg("-o")
            .arg(&exe)
            .current_dir(&dir)
            .env("RUSTUP_AUTO_INSTALL", "0")
            .output()
            .expect("rustc");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Self { exe, main, helper }
    }

    fn launch(&self) -> Result<RustDebugSession, LldbDapError> {
        RustDebugSession::launch_with_breakpoints(
            &self.exe,
            &[
                (self.main.as_path(), &[MAIN_CALL_LINE]),
                (self.helper.as_path(), &[CHECKPOINT_LINE]),
            ],
            WAIT,
        )
    }
}

fn stopped(state: &DebugState) -> &DebugStop {
    let DebugState::Stopped(stop) = state else {
        panic!("unexpected state {state:?}")
    };
    stop
}

fn top_source(stop: &DebugStop) -> PathBuf {
    let path = stop.frames[0]
        .source
        .as_ref()
        .and_then(|s| s.path.as_deref())
        .expect("top frame source");
    Path::new(path).canonicalize().unwrap()
}

fn local(stop: &DebugStop, name: &str) -> i32 {
    stop.locals
        .iter()
        .find(|v| v.name == name)
        .unwrap_or_else(|| panic!("local {name} in {:?}", stop.locals))
        .value
        .parse()
        .expect("i32")
}

fn evaluated(session: &mut RustDebugSession, expression: &str) -> i64 {
    let result = session.evaluate(expression).unwrap();
    result
        .result
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("{expression} gave {result:?}"))
}

/// Strict XML well-formedness check sufficient for the generated SVG: one `<svg>` root with
/// the SVG namespace, balanced elements, quoted unique attributes, no markup in text or
/// attribute values and only the five predefined entity references.
fn check_well_formed_svg(xml: &str) -> Result<usize, String> {
    fn is_name_start(c: char) -> bool {
        c.is_ascii_alphabetic() || c == '_' || c == ':'
    }
    fn is_name_char(c: char) -> bool {
        is_name_start(c) || c.is_ascii_digit() || c == '-' || c == '.'
    }
    fn check_text(text: &str, quote: Option<char>) -> Result<(), String> {
        let mut rest = text;
        while let Some(i) = rest.find(['&', '<', '>']) {
            let c = rest[i..].chars().next().unwrap();
            if c == '<' || (c == '>' && quote.is_some()) {
                return Err(format!("raw `{c}` in {text:?}"));
            }
            if c == '&' {
                let tail = &rest[i..];
                let entity = ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"]
                    .into_iter()
                    .find(|e| tail.starts_with(e))
                    .ok_or_else(|| format!("invalid entity reference in {text:?}"))?;
                rest = &tail[entity.len()..];
                continue;
            }
            rest = &rest[i + 1..];
        }
        if text
            .chars()
            .any(|c| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
        {
            return Err(format!("control character in {text:?}"));
        }
        if let Some(q) = quote
            && text.contains(q)
        {
            return Err(format!("unescaped quote in attribute {text:?}"));
        }
        Ok(())
    }
    fn name(s: &str) -> Result<(&str, &str), String> {
        let end = s
            .char_indices()
            .find(|&(_, c)| !is_name_char(c))
            .map_or(s.len(), |(i, _)| i);
        match s.chars().next() {
            Some(c) if is_name_start(c) => Ok((&s[..end], &s[end..])),
            _ => Err(format!("bad name at {:?}", &s[..s.len().min(24)])),
        }
    }

    let mut stack: Vec<&str> = Vec::new();
    let mut elements = 0;
    let mut root_closed = false;
    let mut rest = xml.trim_start();
    if !rest.starts_with("<svg") {
        return Err("document must start with the <svg> root".into());
    }
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if !root_closed || !rest.trim().is_empty() {
                return Err("text outside the root element".into());
            }
            break;
        };
        let text = &rest[..lt];
        if stack.is_empty() && !text.trim().is_empty() {
            return Err("text outside the root element".into());
        }
        check_text(text, None)?;
        rest = &rest[lt + 1..];
        if root_closed {
            return Err("content after the root element".into());
        }
        if let Some(after) = rest.strip_prefix('/') {
            let (tag, after) = name(after)?;
            let after = after.trim_start();
            let after = after
                .strip_prefix('>')
                .ok_or_else(|| format!("malformed end tag </{tag}"))?;
            match stack.pop() {
                Some(open) if open == tag => {}
                other => return Err(format!("</{tag}> closes {other:?}")),
            }
            root_closed = stack.is_empty();
            rest = after;
            continue;
        }
        let (tag, mut after) = name(rest)?;
        if stack.is_empty() && elements > 0 {
            return Err("multiple root elements".into());
        }
        elements += 1;
        let mut attrs = BTreeSet::new();
        let self_closing;
        loop {
            let trimmed = after.trim_start();
            let had_space = trimmed.len() != after.len();
            if let Some(a) = trimmed.strip_prefix("/>") {
                self_closing = true;
                after = a;
                break;
            }
            if let Some(a) = trimmed.strip_prefix('>') {
                self_closing = false;
                after = a;
                break;
            }
            if !had_space {
                return Err(format!("missing space before attribute in <{tag}>"));
            }
            let (attr, a) = name(trimmed)?;
            if !attrs.insert(attr) {
                return Err(format!("duplicate attribute {attr} in <{tag}>"));
            }
            let a = a
                .trim_start()
                .strip_prefix('=')
                .ok_or_else(|| format!("attribute {attr} without value"))?
                .trim_start();
            let quote = a
                .chars()
                .next()
                .filter(|&q| q == '"' || q == '\'')
                .ok_or_else(|| format!("unquoted attribute {attr}"))?;
            let a = &a[1..];
            let close = a
                .find(quote)
                .ok_or_else(|| format!("unterminated attribute {attr}"))?;
            let value = &a[..close];
            if value.contains('<') {
                return Err(format!("`<` in attribute {attr}"));
            }
            check_text(value, None)?;
            if stack.is_empty() && tag == "svg" && attr == "xmlns" {
                if value != "http://www.w3.org/2000/svg" {
                    return Err(format!("wrong svg namespace {value}"));
                }
                attrs.insert("#svg-ns");
            }
            after = &a[close + 1..];
        }
        if stack.is_empty() && (tag != "svg" || !attrs.contains("#svg-ns")) {
            return Err("root must be <svg> with the SVG xmlns".into());
        }
        if self_closing {
            root_closed = stack.is_empty();
        } else {
            stack.push(tag);
        }
        rest = after;
    }
    if !stack.is_empty() || !root_closed {
        return Err(format!("unclosed elements {stack:?}"));
    }
    Ok(elements)
}

#[test]
fn svg_checker_rejects_malformed_documents() {
    let ok = r#"<svg xmlns="http://www.w3.org/2000/svg"><g><title>a &amp; b</title><rect x="1"/></g></svg>"#;
    assert_eq!(check_well_formed_svg(ok), Ok(4));
    for bad in [
        r#"<svg xmlns="http://www.w3.org/2000/svg"><title>drop_in_place<T></title></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><title>a & b</title></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><title>&nbsp;</title></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><g></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"><rect x=1/></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" a="1" a="2"></svg>"#,
        r#"<svg><rect/></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"></svg><svg xmlns="http://www.w3.org/2000/svg"></svg>"#,
        r#"<g xmlns="http://www.w3.org/2000/svg"></g>"#,
    ] {
        assert!(check_well_formed_svg(bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn multifile_step_in_out_evaluate_sample_profile_and_exit() {
    let fixture = Fixture::build("flow");
    let main_path = fixture.main.canonicalize().unwrap();
    let helper_path = fixture.helper.canonicalize().unwrap();
    std::thread::spawn(move || {
        let mut session = fixture.launch().unwrap();
        // Compare canonical files on both sides. On Windows the debugger can
        // present a plain drive path while canonicalize returns a verbatim path.
        assert_eq!(
            session
                .sources()
                .into_iter()
                .map(|path| path.canonicalize().unwrap())
                .collect::<Vec<_>>(),
            [main_path.as_path(), helper_path.as_path()]
        );
        assert_eq!(
            session
                .breakpoints()
                .into_iter()
                .map(|(path, line)| (path.canonicalize().unwrap(), line))
                .collect::<Vec<_>>(),
            [
                (main_path.clone(), MAIN_CALL_LINE),
                (helper_path.clone(), CHECKPOINT_LINE)
            ]
        );

        // Breakpoint in main.rs on the `helper::scale` call.
        let first = stopped(session.state());
        assert_eq!(first.reason, "breakpoint");
        assert_eq!(first.frames[0].line, MAIN_CALL_LINE);
        assert!(first.frames[0].name.ends_with("::main"), "{:?}", first.frames[0]);
        assert_eq!(top_source(first), main_path);
        assert_eq!(local(first, "base"), 9);
        let tid = first.thread_id;
        let caller_depth = first.frames.len();

        // Step into helper::scale in helper.rs.
        let inside = stopped(session.step_in().unwrap());
        assert_eq!(inside.reason, "step");
        assert_eq!(inside.thread_id, tid);
        assert!(inside.frames[0].name.ends_with("::scale"), "{:?}", inside.frames[0]);
        assert!(inside.frames[1].name.ends_with("::main"));
        assert_eq!(top_source(inside), helper_path);
        assert_eq!(inside.frames[0].line, SCALE_FIRST_LINE);
        assert_eq!(inside.frames.len(), caller_depth + 1);
        assert_eq!(local(inside, "v"), 9);

        let next = stopped(session.step_over().unwrap());
        assert_eq!(next.frames[0].line, SCALE_FIRST_LINE + 1);
        assert!(next.frames[0].name.ends_with("::scale"));
        assert_eq!(local(next, "doubled"), 18);

        // DAP evaluate in the top frame: a variable and arithmetic expressions.
        assert_eq!(evaluated(&mut session, "doubled"), 18);
        assert_eq!(evaluated(&mut session, "v * 3"), 27);
        assert_eq!(evaluated(&mut session, "doubled + v"), 27);
        assert!(matches!(
            session.evaluate("a\nb"),
            Err(LldbDapError::Protocol(_))
        ));
        assert!(matches!(
            session.evaluate(&"v".repeat(1025)),
            Err(LldbDapError::Protocol(_))
        ));
        assert!(matches!(
            session.evaluate("no_such_variable_here"),
            Err(LldbDapError::AdapterError { .. })
        ));
        // A rejected expression leaves the session stopped where it was.
        assert_eq!(stopped(session.state()).frames[0].line, SCALE_FIRST_LINE + 1);

        // Step out back to the caller in main.rs.
        let back = stopped(session.step_out().unwrap());
        assert_eq!(back.reason, "step");
        assert!(back.frames[0].name.ends_with("::main"), "{:?}", back.frames[0]);
        assert_eq!(top_source(back), main_path);
        assert_eq!(back.frames[0].line, MAIN_CALL_LINE);
        assert_eq!(back.frames.len(), caller_depth);

        // Resume to the second breakpoint, in helper.rs.
        let second = stopped(session.resume().unwrap());
        assert_eq!(second.reason, "breakpoint");
        assert!(second.frames[0].name.ends_with("::checkpoint"));
        assert_eq!(second.frames[0].line, CHECKPOINT_LINE);
        assert_eq!(top_source(second), helper_path);
        assert_eq!(local(second, "value"), 21);
        assert_eq!(evaluated(&mut session, "value + 1"), 22);

        assert!(matches!(
            session.sample_profile(Duration::from_millis(5), Duration::ZERO),
            Err(LldbDapError::Protocol(_))
        ));
        assert!(matches!(
            session.sample_profile(Duration::from_secs(61), Duration::from_millis(5)),
            Err(LldbDapError::Protocol(_))
        ));
        assert!(stopped(session.state()).frames[0].name.ends_with("::checkpoint"));

        // Timed sampling while main spins in hot_loop.
        let started = Instant::now();
        let profile = session
            .sample_profile(Duration::from_millis(1000), Duration::from_millis(5))
            .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(1000), "{elapsed:?}");
        let paused = stopped(session.state());
        assert_eq!(paused.reason, "pause");
        let folded = profile.to_folded_text();
        let hot: u64 = folded
            .lines()
            .filter(|l| l.contains("::hot_loop"))
            .map(|l| l.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
            .sum();
        assert!(hot > 0, "{folded}");
        let totals = profile.function_totals();
        let (hot_name, hot_stats) = totals
            .iter()
            .find(|(name, _)| name.ends_with("::hot_loop"))
            .expect("hot_loop sampled");
        assert!(hot_stats.total_us > 0);
        assert!(totals.iter().any(|(name, _)| name.ends_with("::main")));
        assert!(profile.total_us >= hot_stats.total_us);
        let stacks = folded.lines().count();
        // Weights are wall-clock microseconds between samples, so they cover the window.
        assert!(
            profile.total_us >= 1_000_000 && profile.total_us <= elapsed.as_micros() as u64,
            "total {} over {elapsed:?}",
            profile.total_us
        );
        assert!(
            hot_stats.total_us * 2 > profile.total_us,
            "hot_loop {} of {}",
            hot_stats.total_us,
            profile.total_us
        );

        let svg = profile.render_flamegraph_svg("multifile <sample> & \"hot\" loop", 1200);
        let elements = check_well_formed_svg(&svg).unwrap_or_else(|e| panic!("{e}\n{svg}"));
        assert!(elements > stacks);
        assert!(svg.contains("<rect"));
        assert!(svg.contains(&format!("<title>{hot_name} (")));
        assert!(svg.contains("multifile &lt;sample&gt; &amp; &quot;hot&quot; loop"));
        println!(
            "Rust LLDB multifile: lines main:{MAIN_CALL_LINE} helper:{SCALE_FIRST_LINE}-{} helper:{CHECKPOINT_LINE}, \
             sampled {} us in {stacks} stacks, hot_loop {} us, svg {} bytes",
            SCALE_FIRST_LINE + 1,
            profile.total_us,
            hot_stats.total_us,
            svg.len()
        );

        assert_eq!(session.resume().unwrap(), &DebugState::Exited(0));
        assert!(session.evaluate("1").is_err());
        assert!(
            session
                .sample_profile(Duration::from_millis(5), Duration::from_millis(1))
                .is_err()
        );
        session.close().unwrap();
        assert_eq!(session.state(), &DebugState::Closed);
    })
    .join()
    .unwrap();
}

#[test]
fn multifile_launch_validation() {
    let f = Fixture::build("invalid");
    let main = f.main.as_path();
    let helper = f.helper.as_path();
    let launch = |points: &[(&Path, &[u64])]| {
        RustDebugSession::launch_with_breakpoints(&f.exe, points, WAIT).map(|_| ())
    };
    let protocol = |result: Result<(), LldbDapError>, needle: &str| match result {
        Err(LldbDapError::Protocol(s)) => assert!(s.contains(needle), "{s} lacks {needle}"),
        other => panic!("expected protocol error with {needle}, got {other:?}"),
    };
    protocol(launch(&[]), "1 to 16 sources");
    protocol(launch(&[(main, &[])]), "1 to 16 sources");
    protocol(launch(&[(main, &[0])]), "positive u32 line");
    protocol(
        launch(&[(main, &[MAIN_CALL_LINE]), (main, &[5])]),
        "duplicate source",
    );
    protocol(
        launch(&[(main, &[MAIN_CALL_LINE, MAIN_CALL_LINE])]),
        "duplicate breakpoint line",
    );
    // Line 6 of helper.rs is blank, so lldb relocates that breakpoint.
    protocol(
        launch(&[(main, &[MAIN_CALL_LINE]), (helper, &[6])]),
        "relocated",
    );
    let notes = f.helper.with_file_name("notes.txt");
    fs::write(&notes, "x").unwrap();
    protocol(launch(&[(notes.as_path(), &[1])]), "expected Rust source");

    // The first stop can be in either file: here only helper.rs has a breakpoint.
    let mut session = RustDebugSession::launch_with_breakpoints(
        &f.exe,
        &[(helper, &[SCALE_FIRST_LINE, CHECKPOINT_LINE])],
        WAIT,
    )
    .unwrap();
    let first = stopped(session.state());
    assert_eq!(first.frames[0].line, SCALE_FIRST_LINE);
    assert!(first.frames[0].name.ends_with("::scale"));
    // Stepping out into main.rs leaves the selected sources and closes the session.
    assert!(matches!(
        session.step_out(),
        Err(LldbDapError::Protocol(s)) if s.contains("outside selected source")
    ));
    assert_eq!(session.state(), &DebugState::Closed);

    // A newer source in any selected file blocks the launch.
    fs::File::options()
        .write(true)
        .open(&f.helper)
        .unwrap()
        .set_modified(SystemTime::now() + Duration::from_secs(30))
        .unwrap();
    protocol(
        launch(&[(main, &[MAIN_CALL_LINE]), (helper, &[CHECKPOINT_LINE])]),
        "newer",
    );
}
