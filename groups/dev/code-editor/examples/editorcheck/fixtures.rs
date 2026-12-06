use code_editor::{EditorError, Sha256};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct GeneratedFixture {
    pub kind: &'static str,
    pub path: PathBuf,
    pub byte_len: usize,
    pub sha256_hex: String,
}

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

pub struct ScratchCleanup {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

impl ScratchCleanup {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            files: Vec::new(),
        }
    }

    pub fn track(&mut self, p: PathBuf) {
        self.files.push(p);
    }
}

impl Drop for ScratchCleanup {
    fn drop(&mut self) {
        for p in &self.files {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_dir(&self.dir);
    }
}

pub fn generate_ordinary_lines(
    dir: &Path,
    target_bytes: usize,
    seed: u64,
) -> Result<GeneratedFixture, EditorError> {
    let path = dir.join("ordinary_lines.rs");
    let templates = [
        "pub fn compute_step_001(val: u64, acc: &mut u64) -> bool { *acc += val; true }\n",
        "let msg: &'static str = \"node210 ordinary line fixture\"; // inline note\n",
        "if count > 42 && !flag { return Some(BufferItem::new(count, 0xFF)); }\n",
        "/* nested /* block */ comment */ let raw = r#\"sample \"text\"\"#;\n",
        "println!(\"step={} sum={}\", idx, total); // deterministic benchmark line\n",
    ];

    write_deterministic_fixture(&path, "ordinary-lines", target_bytes, seed, &templates, b' ')
}

pub fn generate_single_long_line(
    dir: &Path,
    target_bytes: usize,
    seed: u64,
) -> Result<GeneratedFixture, EditorError> {
    let path = dir.join("single_long_line.rs");
    let templates = [
        "let x: u64 = 42; if x > 0 { let s = \"long_line_tok\"; } ",
        "pub fn tick_fn(n: usize) -> usize { n + 1 } /* blk */ ",
        "let r = r#\"raw\"#; let ch = 'a'; println!(\"ok\"); ",
        "const FLAG_VAL: bool = true; let mut acc: i32 = 0x10; ",
    ];

    write_deterministic_fixture(&path, "single-long-line", target_bytes, seed ^ 0xA5A5_5A5A_1234_5678, &templates, b' ')
}

fn write_deterministic_fixture(
    path: &Path,
    kind: &'static str,
    target_bytes: usize,
    seed: u64,
    templates: &[&str],
    pad_byte: u8,
) -> Result<GeneratedFixture, EditorError> {
    let file = std::fs::File::create(path)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);
    let mut hasher = Sha256::new();
    let mut rng = XorShift64(seed);
    let mut written = 0usize;

    while written < target_bytes {
        let tmpl = templates[(rng.next_u64() as usize) % templates.len()].as_bytes();
        let remaining = target_bytes - written;
        if tmpl.len() <= remaining {
            writer.write_all(tmpl)?;
            hasher.update(tmpl);
            written += tmpl.len();
        } else {
            // Pad exact remaining bytes cleanly (ending with '\n' only for ordinary-lines if >=1)
            let mut tail = vec![pad_byte; remaining];
            if kind == "ordinary-lines" && remaining > 0 {
                tail[remaining - 1] = b'\n';
            }
            writer.write_all(&tail)?;
            hasher.update(&tail);
            written += remaining;
        }
    }

    writer.flush()?;
    drop(writer);

    let meta = std::fs::metadata(path)?;
    if meta.len() != target_bytes as u64 {
        return Err(EditorError::IoError(format!(
            "fixture {} size mismatch: expected {}, got {}",
            path.display(),
            target_bytes,
            meta.len()
        )));
    }

    Ok(GeneratedFixture {
        kind,
        path: path.to_path_buf(),
        byte_len: target_bytes,
        sha256_hex: hasher.finalize_hex(),
    })
}
