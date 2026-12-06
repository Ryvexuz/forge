use audio_dsp::format::Session;
use audio_dsp::processor::DspError;
use std::fs;
use std::path::Path;

#[test]
fn session_round_trip_byte_identical() {
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("session_v1.txt");
    let raw = fs::read_to_string(&fixture_path).expect("read tests/fixtures/session_v1.txt");
    assert!(
        !raw.contains('\r'),
        "session_v1.txt must use LF line endings only"
    );

    let session = Session::parse(&raw).expect("parse session_v1.txt");
    assert_eq!(session.tracks.len(), 3);
    assert_eq!(session.buses.len(), 1);
    assert_eq!(session.effects.len(), 3);
    assert_eq!(session.automation.len(), 5);
    assert_eq!(session.notes.len(), 4);

    let serialized = session.serialize().expect("serialize session");
    assert_eq!(
        serialized.as_bytes(),
        raw.as_bytes(),
        "round-tripped session must be byte-identical to fixture"
    );
}

#[test]
fn session_rejects_unknown_version() {
    let err = Session::parse("format=2\ntrack 1 a gain=1.000000 pan=0.000000\n")
        .expect_err("format=2 must be rejected");
    assert_eq!(err, DspError::UnsupportedFormatVersion(2));

    let crlf_err = Session::parse("format=1\r\nbus 1 main\r\n")
        .expect_err("CRLF must be rejected");
    assert!(matches!(crlf_err, DspError::FormatError { .. }));

    let neg_delay = Session::parse("format=1\neffect 1 delay samples=-5\n")
        .expect_err("negative delay must be rejected");
    assert!(matches!(neg_delay, DspError::FormatError { .. }));

    let bad_keyword = Session::parse("format=1\nunknown_rec 1 2 3\n")
        .expect_err("unknown record must be rejected");
    assert!(matches!(bad_keyword, DspError::FormatError { .. }));
}
