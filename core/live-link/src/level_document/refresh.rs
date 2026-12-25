//! Levels written by hand: the size and hash of every file, without touching anything else.

use std::path::Path;

use super::text::{Line, Read, asset_line};
use super::{Asset, LevelDocument, LevelError};

/// A level whose table lists the files as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refreshed {
    /// The whole level. Remarks and the order of lines stay.
    pub text: String,
    /// Paths of files that were not listed like this before.
    pub changed: Vec<String>,
}

/// The asset whose lines are being read.
struct Listed {
    asset: Asset,
    sha256: Option<String>,
    bytes: Option<u64>,
}

impl LevelDocument {
    /// Writes the size and hash of every file into the text of a level. An `asset` line without
    /// them gets them. The result is a valid level.
    pub fn refresh(text: &str, root: &Path) -> Result<Refreshed, LevelError> {
        let mut out = String::with_capacity(text.len());
        let mut changed = Vec::new();
        let mut problems = Vec::new();
        let mut listed: Option<Listed> = None;
        for (index, raw) in text.lines().enumerate() {
            // Sculpted ground has long lines that are none of our business.
            let first = raw.split_whitespace().next();
            if let (Some(now), Some("sha256" | "bytes")) = (&mut listed, first) {
                let mut line = Line::new(index + 1, raw)?;
                match line.word("a keyword")? {
                    "sha256" => now.sha256 = line.word("a SHA-256").ok().map(str::to_owned),
                    _ => now.bytes = line.parse("a size").ok(),
                }
                continue;
            }
            if first.is_some_and(|first| !first.starts_with('#')) {
                close(&mut listed, &mut changed);
            }
            out.push_str(raw);
            out.push('\n');
            if first == Some("asset") {
                match entry(index + 1, raw, root)? {
                    Ok(asset) => {
                        let Asset { sha256, bytes, .. } = &asset;
                        out.push_str(&format!("  sha256 {sha256}\n  bytes {bytes}\n"));
                        listed = Some(Listed {
                            asset,
                            sha256: None,
                            bytes: None,
                        });
                    }
                    // One run shows everything that is wrong.
                    Err(problem) => problems.push(problem),
                }
            }
        }
        close(&mut listed, &mut changed);
        if !problems.is_empty() {
            return Err(LevelError::Asset(problems.join("\n")));
        }
        Self::from_text(&out)?;
        Ok(Refreshed { text: out, changed })
    }
}

/// The file of an `asset` line. The outer error is about the line, the inner one about the file.
fn entry(number: usize, raw: &str, root: &Path) -> Read<Result<Asset, String>> {
    let mut line = Line::new(number, raw)?;
    line.word("a keyword")?;
    let (_, asset) = asset_line(&mut line)?;
    let found = Asset::from_file(root, asset.kind, &asset.path);
    Ok(found.map_err(|e| format!("line {number}: {e}")))
}

fn close(listed: &mut Option<Listed>, changed: &mut Vec<String>) {
    let Some(old) = listed.take() else {
        return;
    };
    if old.sha256.as_deref() != Some(old.asset.sha256.as_str())
        || old.bytes != Some(old.asset.bytes)
    {
        changed.push(old.asset.path);
    }
}
