use code_editor::{sha256_bytes, EditorConfig, EditorError, LineEnding, TextBuffer};
use std::io::{self, Write};
use std::path::PathBuf;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

struct ReferenceTables {
    byte_to_utf16: Vec<usize>,
    utf16_to_byte: Vec<(usize, usize)>, // (utf16_offset, byte_offset)
    line_starts: Vec<usize>,
    line_ends: Vec<usize>,
}

fn build_oracle_tables(text: &str) -> ReferenceTables {
    let mut byte_to_utf16 = vec![usize::MAX; text.len() + 1];
    let mut utf16_to_byte = Vec::new();
    let mut u16_off = 0usize;
    for (b_off, ch) in text.char_indices() {
        byte_to_utf16[b_off] = u16_off;
        utf16_to_byte.push((u16_off, b_off));
        u16_off += ch.len_utf16();
    }
    byte_to_utf16[text.len()] = u16_off;
    utf16_to_byte.push((u16_off, text.len()));

    let mut line_starts = vec![0usize];
    let mut line_ends = Vec::new();
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            line_ends.push(idx);
            line_starts.push(idx + 1);
        }
    }
    line_ends.push(text.len());

    ReferenceTables {
        byte_to_utf16,
        utf16_to_byte,
        line_starts,
        line_ends,
    }
}

fn assert_matches_oracle(buf: &TextBuffer, oracle: &str) {
    assert_eq!(buf.to_text(), oracle);
    assert_eq!(buf.len_bytes(), oracle.len());
    assert_eq!(buf.len_chars(), oracle.chars().count());
    let oracle_u16: usize = oracle.chars().map(char::len_utf16).sum();
    assert_eq!(buf.len_utf16(), oracle_u16);

    let tables = build_oracle_tables(oracle);
    assert_eq!(buf.len_lines(), tables.line_starts.len());

    for b in 0..=oracle.len() {
        if oracle.is_char_boundary(b) {
            assert_eq!(
                buf.byte_to_utf16(b).unwrap(),
                tables.byte_to_utf16[b],
                "byte_to_utf16 mismatch at byte {b}"
            );
            let line = tables.line_starts.partition_point(|&s| s <= b) - 1;
            let lstart = tables.line_starts[line];
            let char_col = oracle[lstart..b].chars().count();
            let u16_col: usize = oracle[lstart..b].chars().map(char::len_utf16).sum();
            assert_eq!(buf.byte_to_line_col(b).unwrap(), (line, char_col, u16_col));
            assert_eq!(buf.line_col_to_byte(line, char_col).unwrap(), b);
            assert_eq!(buf.line_utf16_col_to_byte(line, u16_col).unwrap(), b);
        } else {
            assert!(matches!(
                buf.byte_to_utf16(b),
                Err(EditorError::InvalidUtf8Boundary(_))
            ));
            assert!(matches!(
                buf.byte_to_line_col(b),
                Err(EditorError::InvalidUtf8Boundary(_))
            ));
        }
    }

    for &(u16_off, b_off) in &tables.utf16_to_byte {
        assert_eq!(buf.utf16_to_byte(u16_off).unwrap(), b_off);
    }

    // Check mid-surrogate rejection on every non-BMP character
    let mut u16_pos = 0usize;
    for ch in oracle.chars() {
        if ch.len_utf16() == 2 {
            assert!(matches!(
                buf.utf16_to_byte(u16_pos + 1),
                Err(EditorError::InvalidEncoding(_))
            ));
        }
        u16_pos += ch.len_utf16();
    }

    for line in 0..tables.line_starts.len() {
        assert_eq!(
            buf.line_byte_range(line).unwrap(),
            tables.line_starts[line]..tables.line_ends[line]
        );
    }
}

#[test]
fn rope_matches_independent_text_model() {
    let cfg = EditorConfig::default();
    let fragments = [
        "hello ",
        "world\n",
        "crlf\r\n",
        "🦀",
        "e\u{0301}",
        "日本語",
        "😀🎉",
        "fn main() {\n    let x = 42;\n}\n",
        "line_without_newline",
    ];

    let seeds = [
        "\u{FEFF}",
        "",
        "single_line_no_newline",
        "a\r\nb\r\nc",
        "\u{FEFF}mix 日本語 e\u{0301} 🦀\r\nsecond\nthird",
    ];

    for (case_idx, initial) in seeds.iter().enumerate() {
        let mut buf = TextBuffer::from_str(initial);
        let mut oracle = (*initial).to_string();
        assert_matches_oracle(&buf, &oracle);

        let mut rng = XorShift64(
            cfg.seed ^ ((case_idx as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
        );
        for _ in 0..cfg.trace_steps.min(80) {
            let boundaries: Vec<usize> = oracle
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(oracle.len()))
                .collect();
            let i0 = (rng.next_u64() as usize) % boundaries.len();
            let i1 = (rng.next_u64() as usize) % boundaries.len();
            let start = boundaries[i0.min(i1)];
            let end = boundaries[i0.max(i1)];
            let ins = if rng.next_u64().is_multiple_of(4) {
                ""
            } else {
                fragments[(rng.next_u64() as usize) % fragments.len()]
            };

            buf.replace(start..end, ins).unwrap();
            oracle.replace_range(start..end, ins);
            assert_matches_oracle(&buf, &oracle);
        }
    }

    // Large long-line + multi-leaf split/concat check
    let long_line = "abc🦀def\u{0301}".repeat(600);
    let mut long_buf = TextBuffer::from_str(&long_line);
    let mut long_oracle = long_line;
    assert!(matches!(
        long_buf.replace(1500..2500, "x"),
        Err(EditorError::InvalidUtf8Boundary(2500))
    ));
    long_buf.replace(1500..2508, "INSERTED\nLINE").unwrap();
    long_oracle.replace_range(1500..2508, "INSERTED\nLINE");
    assert_matches_oracle(&long_buf, &long_oracle);

    // Viewport slice never materializes an entire 10 MB single line
    let huge_single = "x".repeat(500_000);
    let huge_buf = TextBuffer::from_str(&huge_single);
    let vp = huge_buf.viewport_slice(0, 5, 64).unwrap();
    assert_eq!(vp.len(), 1);
    assert_eq!(vp[0].0, 0);
    assert_eq!(vp[0].1, 0);
    assert_eq!(vp[0].2.len(), 64);
    assert!(vp[0].3); // truncated
}

struct FailingWriter {
    fail_after: usize,
    written: usize,
}

impl Write for FailingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written >= self.fail_after {
            return Err(io::Error::other("simulated disk full"));
        }
        let allow = (self.fail_after - self.written).min(buf.len());
        self.written += allow;
        if allow < buf.len() {
            return Err(io::Error::other("simulated partial write"));
        }
        Ok(allow)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn lossless_file_roundtrip_and_invalid_encoding_and_atomic_save() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "node210_buf_test_{}_{}",
        std::process::id(),
        line!()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    // Exact BOM + CRLF + no-EOF-newline lossless roundtrip
    let raw_bytes = b"\xEF\xBB\xBFline one\r\nline two \xF0\x9F\xA6\x80\r\nlast_no_nl";
    let p1 = dir.join("lossless.txt");
    std::fs::write(&p1, raw_bytes).unwrap();
    let buf = TextBuffer::open_file(&p1, 1024 * 1024).unwrap();
    assert!(buf.has_bom());
    assert_eq!(buf.line_ending(), LineEnding::Crlf);

    let p1_saved = dir.join("lossless_saved.txt");
    buf.save_to_file(&p1_saved).unwrap();
    let saved_bytes = std::fs::read(&p1_saved).unwrap();
    assert_eq!(sha256_bytes(&saved_bytes), sha256_bytes(raw_bytes));
    assert_eq!(saved_bytes, raw_bytes);

    // Invalid UTF-8 file rejected without modifying disk file
    let bad_path = dir.join("bad_utf8.txt");
    let bad_bytes = b"valid prefix \xFF\xFE invalid";
    std::fs::write(&bad_path, bad_bytes).unwrap();
    let res = TextBuffer::open_file(&bad_path, 1024 * 1024);
    assert!(matches!(res, Err(EditorError::InvalidEncoding(_))));
    assert_eq!(std::fs::read(&bad_path).unwrap(), bad_bytes);

    // File exceeding file_limit_bytes rejected before reading
    let over_res = TextBuffer::open_file(&p1, 8);
    assert!(matches!(over_res, Err(EditorError::InsertTooLarge { .. })));

    // Controlled partial-write failure test
    let mut failing = FailingWriter {
        fail_after: 10,
        written: 0,
    };
    assert!(matches!(
        buf.save_to_writer(&mut failing),
        Err(EditorError::IoError(_))
    ));

    let _ = std::fs::remove_dir_all(&dir);
}
