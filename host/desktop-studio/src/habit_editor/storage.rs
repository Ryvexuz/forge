use super::*;
use crate::session::{ProceduralTextureGraph, SESSION_HEADER};
use nodegraph::subgraph::ASSET_PREFIX;

const ART_BYTES: u64 = 131_072;
const TEXT_BYTES: u64 = 65_536;
const HASH_BYTES: u64 = 256;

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
    // A portable session containing just the verified runner artwork.
    art: String,
    // Exact hashes of the on-disk members, including any extra data in a
    // legacy artwork envelope. Projection must not hide an external edit.
    saved_hashes: Option<String>,
    pub(super) linked_pixels: bool,
    pub(super) hero: AssetId,
    pub(super) doc: LiveDocument,
}

impl Kit {
    pub(super) fn capture(app: &DesktopStudioApp) -> Result<Self, String> {
        let library = app.material_library_dir();
        let art = app.capture_material_settings()?;
        let kit = Self::new(art, &library)?;
        if kit.linked_pixels {
            app.check_active_groups(&library)?;
        }
        Ok(kit)
    }

    fn new(art: StudioSessionData, library: &Path) -> Result<Self, String> {
        if art.model.is_some() {
            return Err("Expected artwork only".into());
        }
        let mat = art
            .restored_material(library)?
            .ok_or("Paint or apply a graph first")?;
        let mut doc = LiveDocument::new();
        doc.db
            .restore_source(&mat.pin, mat.paint.pixels.as_flattened().to_vec())
            .map_err(|e| e.to_string())?;

        let mut portable = StudioSessionData::from_text_in(SESSION_HEADER, library)?;
        let linked_pixels = mat
            .graph
            .document
            .graph()
            .nodes()
            .any(|(_, node)| node.type_name.starts_with(ASSET_PREFIX));
        if linked_pixels {
            // Keep the original source ID, version, metadata and straight RGBA,
            // including RGB under zero alpha. The ordinary paint representation
            // carries the pixels without asking a moved trail for a library.
            portable.attach_material(
                &ProceduralTextureGraph::new(),
                &mat.paint,
                &doc.db,
                library,
            )?;
        } else {
            portable.nodegraph_blend = art.nodegraph_blend;
            portable.nodegraph_solid = art.nodegraph_solid;
            portable.material = art.material;
        }
        Ok(Self {
            hero: mat.pin.id,
            art: portable.to_text(),
            saved_hashes: None,
            linked_pixels,
            doc,
        })
    }

    fn same_material(&self, other: &Self) -> Result<bool, String> {
        Ok(self.art == other.art
            && self.hero == other.hero
            && self
                .doc
                .db
                .source_revision(self.hero)
                .map_err(|e| e.to_string())?
                == other
                    .doc
                    .db
                    .source_revision(other.hero)
                    .map_err(|e| e.to_string())?)
    }

    pub(super) fn same_saved_trail(&self, other: &Self) -> Result<bool, String> {
        Ok(self.saved_hashes.is_some()
            && self.saved_hashes == other.saved_hashes
            && self.same_material(other)?)
    }

    /// Validate the same bytes and references before publication and on open.
    fn checked(
        level: &str,
        art: &str,
        run: Option<&str>,
        library: &Path,
    ) -> Result<(Layout, AuthoringExt, Self), String> {
        if art.len() as u64 > ART_BYTES
            || level.len() as u64 > TEXT_BYTES
            || run.is_some_and(|s| s.len() as u64 > TEXT_BYTES)
        {
            return Err("Oversized Habit input".into());
        }
        let mut kit = Self::new(StudioSessionData::from_text_in(art, library)?, library)?;
        let (layout, ext) = parse_layout_and_ext(level, kit.hero)?;
        if let Some(script) = run {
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
        Ok((layout, ext, kit))
    }

    pub(super) fn open(
        root: &Path,
        library: Option<&Path>,
    ) -> Result<(Layout, AuthoringExt, Self, Option<String>, u16), String> {
        let n = latest(root)?;
        if n == 0 {
            return Err("No saved trail".into());
        }
        let dir = root.join(format!("trail-{n:03}"));
        if !fs::symlink_metadata(&dir).map_err(err)?.is_dir() {
            return Err("Invalid trail folder".into());
        }
        let level = read_member(&dir, "level.habit", TEXT_BYTES)?;
        let art = read_member(&dir, "art.bssession", ART_BYTES)?;
        let run = match dir.join("run.txt").symlink_metadata() {
            Ok(_) => Some(read_member(&dir, "run.txt", TEXT_BYTES)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(err(e)),
        };
        let hashes = read_member(&dir, "hashes.txt", HASH_BYTES)?;
        if hashes != pin(&level, &art, run.as_deref()) {
            return Err("Trail checksum mismatch".into());
        }
        // Older copies could contain a linked graph. Resolve it against
        // this Studio's library or its normal scratch default, regardless
        // of which other editor last selected a folder on this thread.
        let library = library
            .map(Path::to_path_buf)
            .unwrap_or_else(|| resolve_scratch_file("material_library"));
        let (layout, ext, mut kit) = Self::checked(&level, &art, run.as_deref(), &library)?;
        kit.saved_hashes = Some(hashes);
        Ok((layout, ext, kit, run, n))
    }

    pub(super) fn save(
        &mut self,
        layout: &Layout,
        ext: &AuthoringExt,
        root: &Path,
        run: Option<&str>,
    ) -> Result<u16, String> {
        let level = layout.build_with_ext(self.hero, ext)?.to_text()?;
        let (_, _, restored) = Self::checked(&level, &self.art, run, root)?;
        if !self.same_material(&restored)? {
            return Err("Saved trail does not reproduce its runner artwork".into());
        }
        fs::create_dir_all(root).map_err(err)?;
        let n = latest(root)? + 1;
        if n > 999 {
            return Err("No empty trail slots".into());
        }
        let hashes = pin(&level, &self.art, run);
        let mut entries = vec![
            ("level.habit", level.as_str()),
            ("art.bssession", self.art.as_str()),
            ("hashes.txt", hashes.as_str()),
        ];
        if let Some(script) = run {
            entries.push(("run.txt", script));
        }
        publish(root, n, &entries)?;
        self.saved_hashes = Some(hashes);
        Ok(n)
    }
}

fn publish(root: &Path, n: u16, entries: &[(&str, &str)]) -> Result<(), String> {
    let dir = root.join(format!("trail-{n:03}"));
    let staging = crate::background_actions::StagingPlan::beside(&dir, "trail", false)?.create()?;
    let tmp = staging.file("copy");
    fs::create_dir(&tmp).map_err(err)?;
    for &(name, body) in entries {
        let mut f = fs::File::create_new(tmp.join(name)).map_err(err)?;
        f.write_all(body.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(err)?;
    }
    staging.check_owner()?;
    if !tmp.symlink_metadata().map_err(err)?.is_dir()
        || fs::read_dir(&tmp).map_err(err)?.count() != entries.len()
    {
        return Err("Trail contents changed before save".into());
    }
    for &(name, body) in entries {
        if read_member(&tmp, name, body.len() as u64)? != body {
            return Err("Trail contents changed before save".into());
        }
    }
    if latest(root)? + 1 != n || crate::path_requests::target_exists(&dir) {
        return Err("Trail destination changed before save".into());
    }
    foundation::path::rename_folder(&tmp, &dir).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_members_never_publish_or_advance_the_saved_copy() {
        let dir = crate::scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "trail-members",
        );
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.execute_mode_ui_action(ModeUiAction::ImageApplyProcGraph)
            .unwrap();
        let mut kit = Kit::capture(&app).unwrap();
        let mut layout = Layout::default();
        layout.drop_at(Tool::Spawn, 0, 10).unwrap();
        layout.drop_at(Tool::Crystal, 0, 0).unwrap();
        let ext = AuthoringExt::default();
        let save = |kit: &mut Kit, run| kit.save(&layout, &ext, &dir, run);
        assert_eq!(save(&mut kit, None).unwrap(), 1);
        let receipt = kit.saved_hashes.clone();
        assert!(receipt.is_some());
        let mut too_large = StudioSessionData::from_text(&kit.art).unwrap();
        too_large
            .set_studio_doc("extra", "x".repeat(ART_BYTES as usize))
            .unwrap();
        let art = std::mem::replace(&mut kit.art, too_large.to_text());
        assert!(save(&mut kit, None).unwrap_err().contains("Oversized"));
        kit.art = art;
        let hero = kit.hero;
        kit.hero = AssetId(hero.0 + 1);
        assert!(save(&mut kit, None).is_err());
        kit.hero = hero;
        assert!(
            save(&mut kit, Some("1 W+\n"))
                .unwrap_err()
                .contains("Incomplete")
        );
        assert_eq!(kit.saved_hashes, receipt);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(save(&mut kit, Some("43 W+\n")).unwrap(), 2);
        let (_, _, opened, recording, slot) = Kit::open(&dir, None).unwrap();
        assert!(opened.same_saved_trail(&kit).unwrap());
        assert_eq!(recording.as_deref(), Some("43 W+\n"));
        assert_eq!(slot, 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
