#[path = "../examples/textcheck/dispatch.rs"]
mod dispatch;

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_prebuilt_textcheck() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "textcheck.exe"
    } else {
        "textcheck"
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest.ancestors() {
        for profile in ["release", "debug"] {
            let cand = anc.join("build").join(profile).join("examples").join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[test]
fn textcheck_usage_errors_exit_2() {
    let cases: &[&[&str]] = &[
        &[],
        &["unknown_subcmd"],
        &["fonts"],
        &["fonts", "--dir", "tests/fonts"],
        &[
            "fonts",
            "--dir",
            "tests/fonts",
            "--facts",
            "tests/fixtures/font_facts.txt",
            "--bogus",
        ],
        &["shape"],
        &["shape", "--cases", "nonexistent_file.txt"],
        &["bidi"],
        &["mixed", "--file", "tests/fixtures/mixed_paragraph.txt"],
        &[
            "render",
            "--case",
            "bogus",
            "--golden",
            "tests/golden/ligature.ppm",
            "--max-diff",
            "0",
            "--max-bad-frac",
            "0",
            "--dump",
            "scratch/t",
        ],
        &[
            "render",
            "--case",
            "ligature",
            "--golden",
            "tests/golden/ligature.ppm",
            "--max-diff",
            "not_a_number",
            "--max-bad-frac",
            "0",
            "--dump",
            "scratch/t",
        ],
        &[
            "scroll",
            "--lines",
            "10",
            "--frames",
            "abc",
            "--window",
            "5",
            "--seed",
            "1",
            "--max-p99-ms",
            "16.7",
            "--max-frame-ms",
            "33.4",
            "--max-heap-mb",
            "1024",
        ],
        &["abi"],
    ];

    for args in cases {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            dispatch::dispatch(&owned),
            2,
            "expected dispatch exit 2 for args {args:?}"
        );
    }

    if let Some(bin) = find_prebuilt_textcheck() {
        for args in cases {
            let out = Command::new(&bin).args(*args).output().unwrap();
            assert_eq!(
                out.status.code(),
                Some(2),
                "expected binary exit 2 for args {args:?}, got {:?}",
                out.status.code()
            );
        }
    }
}
