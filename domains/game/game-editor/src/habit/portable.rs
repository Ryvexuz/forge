//! Offline Habit distribution. A fixed flat layout keeps manifest names out of
//! filesystem operations. Checksums detect changes, they do not sign the files.
use super::{HERO, HabitPie, HabitProject};
use asset_db::{AssetId, AssetKind, AssetRevision, sha256_hex};
use game_runtime::{
    GameAudioKind, GameAudioOut,
    play::{GAME_HEIGHT, GAME_WIDTH},
    win32_game::{InputState, Placement, Win32GameWindow},
};
use live_link::LiveDocument;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
};

const PLAYER: &str = if cfg!(windows) {
    "habit-player.exe"
} else {
    "habit-player"
};
const GUIDE: &str = "Habit • collect every crystal. WASD move, Shift sprint when unlocked, space jump, Q/E turn, R reset, M mute, Esc exit.\nReplay at 60 Hz. Rows are ticks and keys. + is Shift, J is space, - is idle.\n";
const MIB: usize = 1024 * 1024;
const ASSETS: [(&str, usize); 6] = [
    ("level.habit", MIB),
    ("hero.rgba", 16 * MIB),
    ("hero.pin", 64 * 1024),
    ("music.s16le", 44100 * 4 * 60),
    ("controls.txt", 64 * 1024),
    ("geometry.mesh", 32 * MIB),
];
const MANIFEST: &str = "manifest.sha256";
type Files = BTreeMap<&'static str, Vec<u8>>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn text(bytes: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(bytes).map_err(err)
}

fn read(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    if !path.symlink_metadata().map_err(err)?.is_file() {
        return Err("expected regular file".into());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(err)?
        .take((max + 1) as u64)
        .read_to_end(&mut data)
        .map_err(err)?;
    if data.is_empty() || data.len() > max {
        return Err(format!("expected 1 to {max} bytes"));
    }
    Ok(data)
}

fn fingerprint(files: &Files) -> Vec<u8> {
    let mut lines = String::from("HABIT-BUILD 1\n");
    for (name, bytes) in files {
        lines.push_str(&format!("{} {} {name}\n", sha256_hex(bytes), bytes.len()));
    }
    lines.into_bytes()
}

fn publish(path: &Path, files: &Files) -> Result<(), String> {
    fs::create_dir(path).map_err(|e| format!("choose a new directory: {e}"))?;
    let put = |name: &str, bytes: &[u8]| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(target_os = "linux")]
        if name == PLAYER {
            use std::os::unix::fs::OpenOptionsExt;
            // The copied runtime needs execute permission without group/world write, subject to umask.
            options.mode(0o755);
        }
        options
            .open(path.join(name))
            .and_then(|mut f| f.write_all(bytes))
            .map_err(|e| format!("{name}: {e}"))
    };
    for (name, bytes) in files {
        put(name, bytes)?;
    }
    put(MANIFEST, &fingerprint(files))
}

fn load(path: &Path, packaged: bool) -> Result<Files, String> {
    let mut files = Files::new();
    let mut required = ASSETS.to_vec();
    if packaged {
        required.push((PLAYER, 96 * MIB));
    }
    for (name, max) in required {
        let value = read(&path.join(name), max).map_err(|e| format!("{name}: {e}"))?;
        files.insert(name, value);
    }
    let manifest = read(&path.join(MANIFEST), 4096).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let expected = fingerprint(&files);
    if expected != manifest {
        let line = text(&manifest)?
            .lines()
            .zip(text(&expected)?.lines())
            .find(|(a, b)| a != b)
            .map(|(_, b)| b.split_whitespace().last().unwrap_or(MANIFEST))
            .unwrap_or(MANIFEST);
        return Err(format!("manifest mismatch at {line}"));
    }
    for entry in fs::read_dir(path).map_err(err)? {
        let name = entry.map_err(err)?.file_name();
        if name != MANIFEST && !files.contains_key(name.to_str().ok_or("invalid file name")?) {
            return Err(format!("undeclared package entry {name:?}"));
        }
    }
    Ok(files)
}

fn runtime() -> Result<Vec<u8>, String> {
    let path = std::env::current_exe().map_err(err)?;
    if path.file_name() != Some(PLAYER.as_ref()) {
        return Err(format!("use {PLAYER} to package or play Habit"));
    }
    read(&path, 96 * MIB)
}

fn hero_pin(pin: &AssetRevision) -> Result<Vec<u8>, String> {
    let mut out = format!("{} {} {}\n", pin.id.0, pin.version, pin.manifest_sha256);
    for (key, value) in &pin.metadata {
        if key.contains(['=', '\r', '\n']) || value.contains(['\r', '\n']) {
            return Err("unsupported hero metadata".into());
        }
        out.push_str(&format!("{key}={value}\n"));
    }
    Ok(out.into_bytes())
}

fn restore_hero(files: &Files) -> Result<LiveDocument, String> {
    let bytes = &files["hero.pin"];
    let mut lines = text(bytes)?.lines();
    let mut head = lines.next().ok_or("empty hero.pin")?.split(' ');
    let id = AssetId(
        head.next()
            .ok_or("missing ID")?
            .parse::<u64>()
            .map_err(err)?,
    );
    let version = head
        .next()
        .ok_or("missing hero version")?
        .parse::<u64>()
        .map_err(err)?;
    let manifest_sha256 = head.next().ok_or("missing hero revision")?.to_owned();
    let mut metadata = BTreeMap::new();
    for line in lines {
        let (k, v) = line.split_once('=').ok_or("bad hero metadata")?;
        metadata.insert(k.to_owned(), v.to_owned());
    }
    let rgba = &files["hero.rgba"];
    let pin = AssetRevision {
        id,
        version,
        uri: HERO.into(),
        kind: AssetKind::Texture,
        manifest_sha256,
        payload_sha256: sha256_hex(rgba),
        metadata,
    };
    if hero_pin(&pin)? != *bytes {
        return Err("invalid hero.pin".into());
    }
    let mut doc = LiveDocument::new();
    doc.db
        .restore_source(&pin, rgba.clone())
        .map_err(|e| format!("hero revision: {e}"))?;
    Ok(doc)
}

// Full-detail terrain and placed props, before choosing a camera cut. Capture
// exactly the positions, normals, colors and local triangle indices used by PIE.
fn geometry(pie: &HabitPie) -> Result<Vec<u8>, String> {
    let dag = &pie.game().dag;
    let leaves = &dag
        .levels
        .first()
        .ok_or("missing level geometry")?
        .cluster_ids;
    let mut out = b"HABIT-MESH 1\n".to_vec();
    out.extend((leaves.len() as u32).to_le_bytes());
    for &id in leaves {
        let c = &dag.clusters[id];
        out.extend((c.verts_q.len() as u32).to_le_bytes());
        out.extend((c.tris.len() as u32).to_le_bytes());
        for i in 0..c.verts_q.len() {
            for v in [
                c.decode_vertex_pos(i),
                c.decode_vertex_normal(i),
                c.colors[i],
            ]
            .into_iter()
            .flatten()
            {
                out.extend(v.to_le_bytes());
            }
        }
        for tri in &c.tris {
            out.extend(tri);
        }
    }
    Ok(out)
}

fn controls(s: &str) -> Result<Vec<InputState>, String> {
    let mut out = Vec::new();
    for line in s.lines() {
        let (n, k) = line.split_once(' ').ok_or("expected ticks and keys")?;
        let n = n.parse::<usize>().map_err(err)?;
        if n == 0
            || n > 3600 - out.len()
            || k.is_empty()
            || (k != "-" && !k.chars().all(|c| "WASDQE+J".contains(c)))
        {
            return Err(format!("invalid or excessive replay input {line:?}"));
        }
        let input = InputState {
            forward: k.contains('W'),
            backward: k.contains('S'),
            left: k.contains('A'),
            right: k.contains('D'),
            sprint: k.contains('+'),
            jump: k.contains('J'),
            cam_left: k.contains('Q'),
            cam_right: k.contains('E'),
            ..InputState::default()
        };
        out.extend(std::iter::repeat_n(input, n));
    }
    if out.is_empty() {
        return Err("missing replay input".into());
    }
    Ok(out)
}

struct Session {
    pie: HabitPie,
    doc: LiveDocument,
    music: Vec<i16>,
    cursor: usize,
    replay: Vec<InputState>,
    name: String,
}
impl Session {
    fn open(files: &Files) -> Result<Self, String> {
        let mut doc = restore_hero(files)?;
        let level = text(&files["level.habit"])?;
        let project = HabitProject::from_text(level)?;
        if project.to_text()? != level {
            return Err("noncanonical level.habit".into());
        }
        let pie = project.start_pie(&mut doc)?;
        if geometry(&pie)? != files["geometry.mesh"] {
            return Err("geometry.mesh does not match authored terrain and props".into());
        }
        let replay = controls(
            text(&files["controls.txt"])?
                .strip_prefix(GUIDE)
                .ok_or("wrong control layout")?,
        )?;
        let raw = &files["music.s16le"];
        if raw.is_empty() || !raw.len().is_multiple_of(4) {
            return Err("expected interleaved stereo PCM16".into());
        }
        let music = raw
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes)
            .collect();
        Ok(Self {
            pie,
            doc,
            music,
            cursor: 0,
            replay,
            name: project.name,
        })
    }

    fn tick(&mut self, input: &InputState) -> Vec<i16> {
        self.pie.step(input);
        if input.reset_pressed {
            self.cursor = 0;
        }
        let game = self.pie.game();
        let mut block = game.audio.mix_pcm16_block(44_100, 735);
        for sample in &mut block {
            *sample = if game.audio_muted {
                0
            } else {
                sample.saturating_add(self.music[self.cursor])
            };
            self.cursor = (self.cursor + 1) % self.music.len();
        }
        block
    }
    fn draw(&mut self, frame: &mut [u8]) -> Result<(), String> {
        self.pie
            .render(&mut self.doc, frame, GAME_WIDTH, GAME_HEIGHT)
    }
    fn replay(mut self, output: Option<&Path>) -> Result<(), String> {
        let mut frame = vec![0; GAME_WIDTH * GAME_HEIGHT * 4];
        self.draw(&mut frame)?;
        let first = frame.clone();
        let mut pcm = Vec::new();
        let total = self.pie.game().crystals.len();
        let mut pickups = Vec::new();
        for (index, input) in std::mem::take(&mut self.replay).iter().enumerate() {
            let block = self.tick(input);
            pcm.extend(block.into_iter().flat_map(i16::to_le_bytes));
            let game = self.pie.game();
            let score = game.score();
            let tick = index + 1;
            if score > pickups.len() {
                pickups.resize(score, tick);
            }
            if score == total {
                if game.dist_moved <= 0.
                    || !game
                        .audio
                        .recent_events()
                        .iter()
                        .any(|event| event.kind == GameAudioKind::MissionComplete)
                {
                    return Err("missing player movement or mission completion".into());
                }
                let pos = game.player_pos;
                self.draw(&mut frame)?;
                if let Some(dest) = output {
                    let captures = Files::from([
                        ("first.bgra", first),
                        ("final.bgra", frame),
                        ("mix.s16le", pcm),
                    ]);
                    publish(dest, &captures)?;
                }
                println!(
                    "level={:?} score={score}/{total} pickups={pickups:?} ticks={tick} position={pos:?} stereo_frames={}",
                    self.name,
                    tick * 735
                );
                return Ok(());
            }
        }
        Err(format!(
            "input replay ended before completion ({}/{total})",
            self.pie.game().score()
        ))
    }
    fn interactive(mut self) -> Result<(), String> {
        use std::time::{Duration, Instant};
        let mut window = Win32GameWindow::open(
            &format!("Habit — {}", self.name),
            GAME_WIDTH,
            GAME_HEIGHT,
            Placement::Normal,
        )?;
        let mut output = match GameAudioOut::try_open(44_100, 2) {
            Ok(stream) => Some(stream),
            Err(e) => {
                eprintln!("Continuing without an audio device: {e}");
                None
            }
        };
        let mut frame = vec![0; GAME_WIDTH * GAME_HEIGHT * 4];
        let dt = Duration::from_secs_f64(1. / 60.);
        let mut next = Instant::now();
        while window.is_open() {
            let mut input = window.pump();
            if input.close_requested {
                break;
            }
            let now = Instant::now();
            if now.saturating_duration_since(next) > 6 * dt {
                next = now;
            }
            while next <= now {
                let samples = self.tick(&input);
                if let Some(device) = &mut output
                    && !device.write_pcm16(&samples)
                {
                    eprintln!("Audio buffer unavailable, continuing silently");
                    output = None;
                }
                input.reset_pressed = false;
                input.mute_toggled = false;
                input.mouse_dx = 0.;
                input.mouse_dy = 0.;
                next += dt;
            }
            self.draw(&mut frame)?;
            window.present_bgra(&frame, GAME_WIDTH, GAME_HEIGHT)?;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        Ok(())
    }
}

impl HabitProject {
    /// Validate and expand the bounded control script used by portable playback.
    pub fn replay_inputs(script: &str) -> Result<Vec<InputState>, String> {
        if script.len() > 64 * 1024 {
            return Err("replay input exceeds 64 KiB".into());
        }
        controls(script)
    }

    /// Stage this scene and the pinned LiveDocument hero into a new directory.
    /// Supply stereo PCM16 frames at 44.1 kHz and at most 3600 ticks of input.
    /// Each line holds a count and keys, e.g. "60 W\n240 W+\n" (Shift = +).
    pub fn write_portable_source(
        &self,
        doc: &LiveDocument,
        music: &[[i16; 2]],
        replay: &str,
        dest: &Path,
    ) -> Result<(), String> {
        let (_, hero) = self.level()?;
        super::check_hero(doc, hero)?;
        let pin = doc.db.source_revision(hero).map_err(err)?;
        let record = doc.db.get(hero).ok_or("missing hero texture")?;
        if record.payload.len() > 16 * MIB
            || music.len() > 44100 * 60
            || music.is_empty()
            || replay.len() + GUIDE.len() > 64 * 1024
        {
            return Err("unsupported texture, audio or control size".into());
        }
        controls(replay)?;
        let mut files = Files::from([
            ("level.habit", self.to_text()?.into_bytes()),
            ("hero.rgba", record.payload.as_ref().clone()),
            ("hero.pin", hero_pin(&pin)?),
            (
                "music.s16le",
                music
                    .iter()
                    .flatten()
                    .flat_map(|sample| sample.to_le_bytes())
                    .collect(),
            ),
            ("controls.txt", format!("{GUIDE}{replay}").into_bytes()),
        ]);
        let pie = self.start_pie(&mut restore_hero(&files)?)?;
        files.insert("geometry.mesh", geometry(&pie)?);
        for (name, max) in ASSETS {
            if files[name].len() > max {
                return Err(format!("{name} exceeds package limit"));
            }
        }
        publish(dest, &files)
    }

    /// Only the standalone player packages its own runtime. Verify that the
    /// recorded inputs actually finish the level before creating the package.
    pub fn pack_portable(source: &Path, dest: &Path) -> Result<(), String> {
        let mut files = load(source, false)?;
        Session::open(&files)?.replay(None)?;
        files.insert(PLAYER, runtime()?);
        publish(dest, &files)
    }
    fn checked_session(dir: &Path) -> Result<Session, String> {
        let mut files = load(dir, true)?;
        if files.remove(PLAYER) != Some(runtime()?) {
            return Err("different player executable".into());
        }
        Session::open(&files)
    }
    /// Run from a trusted player to verify the extracted build before launch.
    pub fn verify_portable(dir: &Path) -> Result<(), String> {
        Self::checked_session(dir)?.replay(None)
    }
    /// The player resolves assets next to itself. No current-directory search.
    pub fn play_portable(captures: Option<&Path>) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(err)?;
        let session = Self::checked_session(exe.parent().ok_or("missing player directory")?)?;
        if captures.is_some() {
            session.replay(captures)
        } else {
            session.interactive()
        }
    }
}
