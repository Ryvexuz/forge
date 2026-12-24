//! Levels in the asset catalogue: what they need, and following files that move.

use std::fs::File;
use std::io::Read;

use asset_db::catalog::{Details, Format, NewFile};

use super::{LevelDocument, MAX_DOCUMENT_BYTES};

/// `.bslevel` files, for [`asset_db::catalog::Catalog::open`].
pub struct LevelFormat;

fn parse(data: Vec<u8>) -> Result<LevelDocument, String> {
    let text = String::from_utf8(data).map_err(|_| "the level is not UTF-8 text")?;
    LevelDocument::from_text(&text).map_err(|e| e.to_string())
}

impl Format for LevelFormat {
    fn extensions(&self) -> &[&str] {
        &["bslevel"]
    }

    fn read(&self, _path: &str, file: &mut File) -> Result<Details, String> {
        let mut data = Vec::new();
        file.take(MAX_DOCUMENT_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() > MAX_DOCUMENT_BYTES {
            return Err(format!(
                "the level is larger than {MAX_DOCUMENT_BYTES} bytes"
            ));
        }
        let level = parse(data)?;
        let mut details = Details::default();
        details.text("title", level.name.as_str());
        details.number("entities", level.entities.len() as f64);
        details.number("prefabs", level.prefabs.len() as f64);
        details.uses = level.assets.into_values().map(|asset| asset.path).collect();
        Ok(details)
    }

    fn relink(
        &self,
        _from: &str,
        _to: &str,
        data: &[u8],
        files: &dyn Fn(&str) -> Option<NewFile>,
    ) -> Result<Option<Vec<u8>>, String> {
        let mut level = parse(data.to_vec())?;
        let mut changed = false;
        for asset in level.assets.values_mut() {
            let Some(new) = files(&asset.path) else {
                continue;
            };
            changed |= asset.path != new.path;
            asset.path = new.path;
            // A level that already expected other content keeps saying so.
            if let Some(content) = new.content.filter(|c| c.before == asset.sha256) {
                asset.sha256 = content.after;
                asset.bytes = content.bytes;
                changed = true;
            }
        }
        if !changed {
            return Ok(None);
        }
        let text = level.to_text().map_err(|e| e.to_string())?;
        Ok(Some(text.into_bytes()))
    }
}
