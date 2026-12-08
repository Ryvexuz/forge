/// Line-indexed UTF-8 document buffer supporting 1M+ lines without per-line heap allocations.
#[derive(Debug, Clone)]
pub struct Document {
    bytes: Vec<u8>,
    /// Start byte offset of each line (len == number of lines).
    line_starts: Vec<usize>,
    /// Exclusive end byte offset of each line (excluding `\n`).
    line_ends: Vec<usize>,
}

impl Document {
    /// Builds a line-start/end index over an owned UTF-8 byte buffer in one linear pass.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let mut line_starts = Vec::new();
        let mut line_ends = Vec::new();

        if bytes.is_empty() {
            return Self {
                bytes,
                line_starts,
                line_ends,
            };
        }

        let mut start = 0usize;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                let end = if i > start && bytes[i - 1] == b'\r' {
                    i - 1
                } else {
                    i
                };
                line_starts.push(start);
                line_ends.push(end);
                start = i + 1;
            }
        }
        if start < bytes.len() {
            line_starts.push(start);
            line_ends.push(bytes.len());
        }

        Self {
            bytes,
            line_starts,
            line_ends,
        }
    }

    pub fn from_text(text: &str) -> Self {
        Self::from_bytes(text.as_bytes().to_vec())
    }

    /// Generates a deterministic multi-line document of `num_lines` seeded lines (~60 bytes/line).
    pub fn generate_seeded(num_lines: usize, seed: u64) -> Self {
        // Reserve ~62 bytes per line + 2 usize vectors once to avoid reallocations.
        let mut bytes = Vec::with_capacity(num_lines.saturating_mul(64));
        let mut line_starts = Vec::with_capacity(num_lines);
        let mut line_ends = Vec::with_capacity(num_lines);

        for idx in 0..num_lines {
            let start = bytes.len();
            write_seeded_line_into(idx, seed, &mut bytes);
            let end = bytes.len();
            bytes.push(b'\n');
            line_starts.push(start);
            line_ends.push(end);
        }

        Self {
            bytes,
            line_starts,
            line_ends,
        }
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.bytes.len()
    }

    pub fn line_bytes(&self, index: usize) -> Option<&[u8]> {
        let start = *self.line_starts.get(index)?;
        let end = *self.line_ends.get(index)?;
        Some(&self.bytes[start..end])
    }

    pub fn line_str(&self, index: usize) -> Option<&str> {
        let b = self.line_bytes(index)?;
        std::str::from_utf8(b).ok()
    }
}

/// Deterministic generator for line `line_idx` given `seed`, matching `Document::generate_seeded`.
pub fn expected_seeded_line(line_idx: usize, seed: u64) -> String {
    let mut buf = Vec::with_capacity(128);
    write_seeded_line_into(line_idx, seed, &mut buf);
    // SAFETY: `write_seeded_line_into` only pushes valid UTF-8 literals and ASCII digits.
    String::from_utf8(buf).expect("valid UTF-8")
}

fn write_seeded_line_into(line_idx: usize, seed: u64, out: &mut Vec<u8>) {
    let mut s = splitmix64(seed ^ (line_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mode = s % 20;
    let target_len = (s % 121) as usize; // 0..=120 chars, ~60 average
    if target_len == 0 {
        return;
    }

    // Prefix with deterministic line marker so readback catches even subtle off-by-1 line errors.
    let prefix = format!("L{line_idx:07} ");
    out.extend_from_slice(prefix.as_bytes());

    let latin_words: &[&str] = &[
        "office ", "waffle ", "efficient ", "float ", "field ", "render ", "glyph ", "frame ",
        "buffer ", "vector ", "scroll ", "window ",
    ];
    let arabic_words: &[&str] = &["سلام ", "كتاب ", "لا ", "بيت "];
    let hebrew_words: &[&str] = &["שלום ", "ספר ", "אור "];

    let start_len = out.len();
    while out.len() - start_len < target_len {
        s = splitmix64(s);
        let word = if mode == 0 {
            arabic_words[(s as usize) % arabic_words.len()]
        } else if mode == 1 {
            hebrew_words[(s as usize) % hebrew_words.len()]
        } else {
            latin_words[(s as usize) % latin_words.len()]
        };
        out.extend_from_slice(word.as_bytes());
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}
