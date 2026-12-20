use super::*;

// Only load projects that can be represented without losing authored data.
// Rebuild the level and compare all fields including IDs, prefabs, rules, VFX and script ops.
fn parse_layout_and_ext(text: &str, hero: AssetId) -> Result<(Layout, AuthoringExt), String> {
    let level = HabitProject::from_text(text)?;
    let ext = AuthoringExt::extract_from_project(&level)?;
    let mut layout = Layout::default();
    for node in level.scene.nodes.values() {
        if node.prefab_id.is_some() {
            continue;
        }
        let kind = match node.props["kind"].as_str() {
            "spawn" => Tool::Spawn,
            "prop" => Tool::Prop,
            "crystal" => Tool::Crystal,
            _ => return Err("Unsupported object".into()),
        };
        layout.drop_at(kind, node.pos[0] as i32, node.pos[2] as i32)?;
    }
    for stamp in &level.scene.sculpt_stamps {
        layout.drop_at(Tool::Rise, stamp.center[0] as i32, stamp.center[2] as i32)?;
    }
    if layout.build_with_ext(hero, &ext)?.to_text()? != text {
        return Err("Level is outside the Studio grid format".into());
    }
    Ok((layout, ext))
}

fn latest(root: &Path) -> Result<u16, String> {
    let mut latest = 0;
    for entry in fs::read_dir(root).map_err(err)? {
        let name = entry.map_err(err)?.file_name();
        if let Some(id) = name.to_str().and_then(|s| s.strip_prefix("trail-"))
            && id.len() == 3
            && id.bytes().all(|v| v.is_ascii_digit())
        {
            latest = latest.max(id.parse::<u16>().map_err(|e| e.to_string())?);
        }
    }
    Ok(latest)
}
fn read_member(dir: &Path, file: &str, max: u64) -> Result<String, String> {
    let path = dir.join(file);
    if !fs::symlink_metadata(&path).map_err(err)?.is_file() {
        return Err("Expected a regular file".into());
    }
    let mut text = String::new();
    fs::File::open(path)
        .map_err(err)?
        .take(max + 1)
        .read_to_string(&mut text)
        .map_err(err)?;
    if text.len() as u64 > max {
        return Err("Oversized Habit input".into());
    }
    Ok(text)
}
fn pin(level: &str, art: &str, run: Option<&str>) -> String {
    let mut hashes = format!(
        "{}  level.habit\n{}  art.bssession\n",
        sha256_hex(level.as_bytes()),
        sha256_hex(art.as_bytes())
    );
    if let Some(script) = run {
        hashes.push_str(&format!("{}  run.txt\n", sha256_hex(script.as_bytes())));
    }
    hashes
}
fn err(e: std::io::Error) -> String {
    e.to_string()
}

pub(super) struct Kit {
    pub(super) art: StudioSessionData,
    pub(super) hero: AssetId,
    pub(super) doc: LiveDocument,
}
impl Kit {
    pub(super) fn new(art: StudioSessionData) -> Result<Self, String> {
        if art.model.is_some() {
            return Err("Expected artwork only".into());
        }
        let mat = art
            .restored_material(&crate::material_graph::active_library_dir())?
            .ok_or("Paint or apply a graph first")?;
        let mut doc = LiveDocument::new();
        doc.db
            .restore_source(&mat.pin, mat.paint.pixels.as_flattened().to_vec())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            hero: mat.pin.id,
            art,
            doc,
        })
    }
    pub(super) fn open(
        root: &Path,
    ) -> Result<(Layout, AuthoringExt, Self, Option<String>, u16), String> {
        let n = latest(root)?;
        if n == 0 {
            return Err("No saved trail".into());
        }
        let dir = root.join(format!("trail-{n:03}"));
        if !fs::symlink_metadata(&dir).map_err(err)?.is_dir() {
            return Err("Invalid trail folder".into());
        }
        let level = read_member(&dir, "level.habit", 65_536)?;
        let art = read_member(&dir, "art.bssession", 131_072)?;
        let run = match dir.join("run.txt").symlink_metadata() {
            Ok(_) => Some(read_member(&dir, "run.txt", 65_536)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(err(e)),
        };
        if read_member(&dir, "hashes.txt", 256)? != pin(&level, &art, run.as_deref()) {
            return Err("Trail checksum mismatch".into());
        }
        let mut kit = Self::new(StudioSessionData::from_text(&art)?)?;
        let (layout, ext) = parse_layout_and_ext(&level, kit.hero)?;
        if let Some(script) = &run {
            let mut pie = layout
                .build_with_ext(kit.hero, &ext)?
                .start_pie(&mut kit.doc)?;
            let total = pie.game().crystals.len();
            for input in HabitProject::replay_inputs(script)? {
                if pie.game().score() == total {
                    return Err("Unexpected inputs after the final pickup".into());
                }
                pie.step(&input);
            }
            if pie.game().score() != total {
                return Err("Incomplete trail recording".into());
            }
        }
        Ok((layout, ext, kit, run, n))
    }
    pub(super) fn save(
        &self,
        layout: &Layout,
        ext: &AuthoringExt,
        root: &Path,
        run: Option<&str>,
    ) -> Result<u16, String> {
        let level = layout.build_with_ext(self.hero, ext)?.to_text()?;
        let art = self.art.to_text();
        parse_layout_and_ext(&level, self.hero)?;
        StudioSessionData::from_text(&art)?;
        fs::create_dir_all(root).map_err(err)?;
        let n = latest(root)? + 1;
        if n > 999 {
            return Err("No empty trail slots".into());
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = root.join(format!("trail-{n:03}"));
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = root.join(format!(".trail-{n}-{}-{seq}", std::process::id()));
        fs::create_dir(&tmp).map_err(err)?;
        let hashes = pin(&level, &art, run);
        let mut entries = vec![
            ("level.habit", level.as_str()),
            ("art.bssession", &art),
            ("hashes.txt", &hashes),
        ];
        if let Some(script) = run {
            entries.push(("run.txt", script));
        }
        for (name, body) in entries {
            let mut f = fs::File::create_new(tmp.join(name)).map_err(err)?;
            f.write_all(body.as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(err)?;
        }
        fs::rename(tmp, dir).map_err(err)?;
        Ok(n)
    }
}
