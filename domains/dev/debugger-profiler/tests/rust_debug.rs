use debugger_profiler::{DebugState, DebugStop, LldbDapError, RustDebugSession, read_dap_frame};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

const WAIT: Duration = Duration::from_secs(10);
const PROGRAM: &str = r#"#[inline(never)]
fn weighted(a: i32, b: i32) -> i32 {
    let left = a * 3;
    let right = b + 8;
    let answer = left - right;
    std::hint::black_box(answer)
}

fn main() {
    let answer = weighted(17, 4);
    println!("weighted={answer}");
    std::process::exit(if answer == 39 { 0 } else { 1 });
}
"#;

struct Fixture {
    exe: PathBuf,
    source: PathBuf,
}

impl Fixture {
    fn build(label: &str, input: &str) -> Self {
        let root = foundation::native::resolve_scratch_dir(Some(std::path::Path::new(env!(
            "CARGO_MANIFEST_DIR"
        ))));
        fs::create_dir_all(&root).unwrap();
        let n = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = root.join(format!("rust dap {label} {} {n}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("fixture.rs");
        let exe = dir.join(format!("weighted{}", std::env::consts::EXE_SUFFIX));
        fs::write(&source, input).unwrap();
        let result = Command::new("rustc")
            .args([
                "--edition=2024",
                "--crate-name",
                "bs_dve02_rust",
                "-C",
                "debuginfo=2",
                "-C",
                "opt-level=0",
            ])
            .arg(&source)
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
        Self { source, exe }
    }

    fn launch(&self, line: u64, timeout: Duration) -> Result<RustDebugSession, LldbDapError> {
        RustDebugSession::launch(&self.exe, &self.source, line, timeout)
    }
}

fn stopped(state: &DebugState) -> &DebugStop {
    let DebugState::Stopped(stop) = state else {
        panic!("unexpected state {state:?}")
    };
    stop
}

fn local(stop: &DebugStop, name: &str) -> i32 {
    stop.locals
        .iter()
        .find(|v| v.name == name)
        .expect("local variable")
        .value
        .parse()
        .expect("i32")
}

#[test]
fn rust_break_step_locals_stack_profile_and_exit() {
    let fixture = Fixture::build("normal", PROGRAM);
    let mut session = fixture.launch(5, WAIT).unwrap();
    let first = stopped(session.state());
    assert_eq!(first.reason, "breakpoint");
    assert_eq!(first.frames[0].line, 5);
    assert!(first.frames[0].name.ends_with("::weighted"));
    assert!(first.frames[1].name.ends_with("::main"));
    assert_eq!(
        first.frames[0].source.as_ref().unwrap().path.as_deref(),
        fixture.source.to_str()
    );
    let tid = first.thread_id;
    let left = local(first, "left");
    let right = local(first, "right");
    assert_eq!((left, right), (51, 12));
    let stack: Vec<_> = first.frames.iter().rev().map(|f| f.name.clone()).collect();
    assert_eq!(session.stop_profile().get(&stack), Some(&1));
    std::thread::spawn(move || {
        let step = stopped(session.step_over().unwrap());
        assert_eq!(step.reason, "step");
        assert_eq!(step.thread_id, tid);
        assert_eq!(step.frames[0].line, 6);
        let answer = local(step, "answer");
        assert_eq!(answer, 39);
        assert_eq!(session.stop_profile().len(), 1);
        assert_eq!(session.stop_profile().get(&stack), Some(&2));
        assert_eq!(session.resume().unwrap(), &DebugState::Exited(0));
        assert!(session.resume().is_err());
        assert_eq!(session.state(), &DebugState::Exited(0));
        println!("Rust LLDB lines=5,6 left={left} right={right} answer={answer} stops=2 exit=0");
        session.close().unwrap();
        assert_eq!(session.state(), &DebugState::Closed);
        session.close().unwrap();
    })
    .join()
    .unwrap();
}

#[test]
fn output_flood_clean_environment_and_nonzero_exit() {
    let code = PROGRAM
        .replace(
            "let answer = weighted",
            r#"if std::env::var_os("BS_DEBUG_TEST_PARENT_ONLY").is_some() { std::process::exit(91); }
    let answer = weighted"#,
        )
        .replace(
            r#"println!("weighted={answer}");"#,
            r#"println!("{}", "z".repeat(2*1024*1024));"#,
        )
        .replace("{ 0 }", "{ 37 }");
    let f = Fixture::build("output", &code);
    let mut session = f.launch(5, WAIT).unwrap();
    assert_eq!(session.resume().unwrap(), &DebugState::Exited(37));
    println!("Rust LLDB 2 MiB output drained, exit=37");
}

#[test]
fn rejects_invalid_relocated_and_changed_source() {
    let f = Fixture::build("stale", PROGRAM);
    assert!(matches!(f.launch(0, WAIT), Err(LldbDapError::Protocol(_))));
    assert!(matches!(
        f.launch(5, Duration::ZERO),
        Err(LldbDapError::Protocol(_))
    ));
    assert!(matches!(f.launch(8, WAIT), Err(LldbDapError::Protocol(s)) if s.contains("relocated")));
    let other_dir = f.source.parent().unwrap().join("other");
    fs::create_dir(&other_dir).unwrap();
    let other = other_dir.join("fixture.rs");
    fs::write(&other, PROGRAM).unwrap();
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(f.source.metadata().unwrap().modified().unwrap())
        .unwrap();
    assert!(matches!(RustDebugSession::launch(&f.exe, &other, 5, WAIT),
        Err(LldbDapError::Protocol(s)) if s.contains("relocated") || s.contains("outside selected source")));
    let mut session = f.launch(5, WAIT).unwrap();
    let file = fs::File::options().write(true).open(&f.source).unwrap();
    let original = file.metadata().unwrap().modified().unwrap();
    fs::write(&f.source, PROGRAM.replace("a * 3", "a * 9")).unwrap();
    file.set_modified(original).unwrap();
    assert!(
        matches!(session.step_over(), Err(LldbDapError::Protocol(s)) if s.contains("source changed"))
    );
    assert_eq!(session.state(), &DebugState::Closed);
    assert_eq!(session.stop_profile().values().sum::<u64>(), 1);
    file.set_modified(SystemTime::now() + Duration::from_secs(30))
        .unwrap();
    assert!(matches!(f.launch(5,WAIT),Err(LldbDapError::Protocol(s)) if s.contains("newer")));
}

#[test]
fn reports_early_exit_before_breakpoint() {
    let f = Fixture::build(
        "early",
        &PROGRAM.replace(
            "let answer = weighted",
            r#"if std::hint::black_box(true) { std::process::exit(29); }
    let answer = weighted"#,
        ),
    );
    match f.launch(5, WAIT) {
        Err(LldbDapError::Protocol(s)) => {
            assert!(s.contains("exited with code 29 before stopping"), "{s}")
        }
        Err(e) => panic!("wrong error {e}"),
        Ok(_) => panic!("missed early exit"),
    }
}

#[test]
fn timeout_closes_and_allows_fresh_launch() {
    let f = Fixture::build(
        "slow",
        &PROGRAM.replace(
            r#"println!("weighted={answer}");"#,
            r#"std::thread::sleep(std::time::Duration::from_secs(6));
    std::fs::write(std::env::current_exe().unwrap().with_extension("survived"), "still running").unwrap();"#,
        ),
    );
    let mut slow = f.launch(5, Duration::from_secs(4)).unwrap();
    let start = Instant::now();
    match slow.resume() {
        Err(LldbDapError::Timeout { operation, .. }) => {
            assert!(operation.starts_with("wait_for_event"), "{operation}")
        }
        Err(e) => panic!("wrong error {e}"),
        Ok(_) => panic!("unexpected stop"),
    }
    assert_eq!(slow.state(), &DebugState::Closed);
    assert!(start.elapsed() < Duration::from_secs(6));
    println!("Rust LLDB timeout cleanup {:?}", start.elapsed());
    let normal = Fixture::build("recovered", PROGRAM);
    let mut session = normal.launch(5, WAIT).unwrap();
    assert_eq!(session.resume().unwrap(), &DebugState::Exited(0));
    std::thread::sleep(Duration::from_millis(6500).saturating_sub(start.elapsed()));
    assert!(!f.exe.with_extension("survived").try_exists().unwrap());
}

#[test]
fn caps_unterminated_dap_headers_before_allocating_body() {
    let bytes = vec![b'h'; 100000];
    let mut reader = bytes.as_slice();
    assert!(read_dap_frame(&mut reader).unwrap_err().contains("8192"));
    assert_eq!(bytes.len() - reader.len(), 8193);
}
