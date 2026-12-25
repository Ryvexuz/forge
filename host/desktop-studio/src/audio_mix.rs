//! Offline four-strip editor. The sequencer remains a separate document.
use foundation::path::Canonical as _;
use crate::{
    DesktopStudioApp,
    modes_ui::{ModeUiAction as A, UiRect, draw_button},
    studio_shell::{StudioId, StudioMode},
    viewport::{StudioFramebuffer, rgb},
};
use daw::project::{Point, Project, Strip};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const TRACKS: [&str; 4] = ["KCK", "SNR", "BAS", "LED"];
const NEXT: UiRect = UiRect::new(32, 238, 96, 24);
const MINUS: UiRect = UiRect::new(132, 238, 36, 24);
const PLUS: UiRect = UiRect::new(174, 238, 36, 24);
const SAVE: UiRect = UiRect::new(32, 395, 164, 30);
const CLOSE: UiRect = UiRect::new(202, 395, 106, 30);
fn mute(i: usize) -> UiRect {
    UiRect::new(32, 270 + 18 * i as i32, 76, 17)
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) fn local(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        use std::path::Prefix;
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return Err("Choose a local drive".into());
        }
    }
    if path.as_os_str().is_empty() {
        return Err("Missing path".into());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
struct Faders {
    gain: [u16; 4],
    muted: [bool; 4],
}

pub(super) struct AudioMix {
    path: PathBuf,
    project: Project,
    initial: [Strip; 4],
    selected: usize,
    saved: Faders,
    current: Faders,
}

impl AudioMix {
    fn load(path: &Path) -> Result<Self, String> {
        local(path)?;
        let path = path.canonical().map_err(err)?;
        local(&path)?;
        let limit = 34 * 1024 * 1024;
        let meta = fs::metadata(&path).map_err(err)?;
        if !meta.is_file() || meta.len() > limit {
            return Err("Choose a local DAW project up to 34 MiB".into());
        }
        let mut data = Vec::new();
        fs::File::open(&path)
            .map_err(err)?
            .take(limit + 1)
            .read_to_end(&mut data)
            .map_err(err)?;
        let project = Project::load(&data)?;
        if project.has_insert() {
            return Err("Offline mix does not load external inserts".into());
        }
        if project.strips().map(|(name, _)| name).ne(TRACKS) {
            return Err("Expected KCK, SNR, BAS, LED in that order".into());
        }
        let initial: [Strip; 4] = project
            .strips()
            .map(|(_, s)| s.clone())
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| "Expected four strips")?;
        let current = Faders {
            gain: [1000; 4],
            muted: std::array::from_fn(|i| initial[i].mute),
        };
        Ok(Self {
            path,
            project,
            initial,
            current,
            saved: current,
            selected: 0,
        })
    }
    pub(super) fn dirty(&self) -> bool {
        self.saved != self.current
    }
    // Adjust against the strip as loaded. A zero trim is reversible until reloading the print.
    fn apply(&mut self, i: usize, next: Faders) -> Result<(), String> {
        let mut strip = self.initial[i].clone();
        strip.mute = next.muted[i];
        if next.gain[i] != 1000 {
            let multiplier = f64::from(next.gain[i]) / 1000.;
            if strip.gain.is_empty() {
                strip.gain.push(Point {
                    tick: 0,
                    value: multiplier,
                })
            } else {
                for p in &mut strip.gain {
                    p.value *= multiplier;
                }
            }
        }
        self.project.set_strip(TRACKS[i], strip)?;
        self.current = next;
        Ok(())
    }
    fn print(&mut self, dir: &Path) -> Result<(), String> {
        local(dir)?;
        if dir.try_exists().map_err(err)? {
            return Err("Choose a new output directory".into());
        }
        let out = self.project.bounce(None)?;
        let saved = self.project.save()?;
        fs::create_dir(dir).map_err(err)?;
        let write = |name: &str, bytes: &[u8]| {
            fs::File::create_new(dir.join(name))
                .and_then(|mut f| {
                    f.write_all(bytes)?;
                    f.sync_all()
                })
                .map_err(|e| format!("Partial output in {} ({name}) {e}", dir.display()))
        };
        // Project is the final deliverable. A partial WAV write never marks edits saved.
        for (name, stem) in out.stems {
            write(&format!("{name}.wav"), &stem)?
        }
        write("master.wav", &out.master)?;
        write("mix.daw", &saved)?;
        self.saved = self.current;
        Ok(())
    }
    pub(super) fn hit(x: i32, y: i32) -> Option<A> {
        for (rect, action) in [
            (NEXT, A::AudioSelectNextTrack),
            (MINUS, A::AudioAdjustSelectedGain(-0.15)),
            (PLUS, A::AudioAdjustSelectedGain(0.15)),
            (SAVE, A::AudioRenderMix),
            (CLOSE, A::AudioCloseMix),
        ] {
            if rect.contains(x, y) {
                return Some(action);
            }
        }
        (0..4)
            .find(|&i| mute(i).contains(x, y))
            .map(A::AudioToggleMute)
    }
}

impl DesktopStudioApp {
    fn require_audio(&self) -> Result<(), String> {
        if self.active_studio != StudioId::Audio
            || self.workspace.active_mode != StudioMode::Audio
            || self.playtest.is_some()
        {
            return Err("Switch to Audio Studio first".into());
        }
        Ok(())
    }
    pub(super) fn showing_mix(&self) -> bool {
        self.mix.is_some() && self.require_audio().is_ok()
    }

    /// Open a local four-channel recording without starting playback or loading an insert.
    pub fn open_mix(&mut self, path: &Path) -> Result<(), String> {
        self.require_audio()?;
        if self.mix.as_ref().is_some_and(AudioMix::dirty) {
            return Err("Render unsaved mix changes first".into());
        }
        if self.workspace.interactive.audio.playing {
            return Err("Stop the pattern before opening an offline mix".into());
        }
        let next = AudioMix::load(path)?;
        self.last_mix = Some(next.path.clone());
        self.mix = Some(next);
        self.mode_status = "Loaded offline mix".into();
        Ok(())
    }

    /// Write a new project, master and four stems without replacing any existing files.
    pub fn render_mix(&mut self, dir: &Path) -> Result<(), String> {
        self.require_audio()?;
        local(dir)?;
        let dir = std::path::absolute(dir).map_err(err)?;
        self.mix.as_mut().ok_or("No mix open")?.print(&dir)?;
        self.last_mix = Some(dir.join("mix.daw"));
        self.mode_status = format!("Saved {}", dir.display());
        Ok(())
    }
    pub(super) fn mix_action(&mut self, action: A) -> Result<(), String> {
        self.require_audio()?;
        if action == A::AudioOpenMix {
            let path = self
                .last_mix
                .clone()
                .ok_or("Start Studio with --mix PATH to select a local project")?;
            return self.open_mix(&path);
        }
        let mix = self.mix.as_mut().ok_or("No mix open")?;
        match action {
            A::AudioCloseMix => {
                if mix.dirty() {
                    return Err("Render unsaved mix changes before closing".into());
                }
                self.mix = None;
                self.mode_status = "Returned to pattern".into();
                return Ok(());
            }
            A::AudioRenderMix => {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(err)?
                    .as_nanos();
                let dir = mix.path.with_file_name(format!("mix-{stamp}"));
                return self.render_mix(&dir);
            }
            A::AudioSelectNextTrack => mix.selected = (mix.selected + 1) % 4,
            A::AudioToggleMute(i) if i < 4 => {
                let mut next = mix.current;
                next.muted[i] = !next.muted[i];
                mix.apply(i, next)?;
            }
            A::AudioAdjustSelectedGain(delta) if delta.is_finite() => {
                let i = mix.selected;
                let mut next = mix.current;
                let value = (f64::from(next.gain[i]) + f64::from(delta) * 1000.).round();
                if !(0.0..=1500.).contains(&value) {
                    return Err("Direct trim range is 0 to 150 percent".into());
                }
                next.gain[i] = value as u16;
                mix.apply(i, next)?;
            }
            _ => return Err("Choose an offline mix control".into()),
        }
        self.mode_status = "Offline edit".into();
        Ok(())
    }
}
impl AudioMix {
    pub(super) fn present(&self, fb: &mut StudioFramebuffer, status: &str) {
        use crate::viewport::ClipRect;
        let ink = rgb(235, 240, 247);
        let muted = rgb(161, 182, 205);
        let mint = rgb(106, 226, 183);
        let gold = rgb(249, 190, 97);
        let panel = rgb(27, 36, 52);
        fb.fill_rect(0, 52, 1280, 668, rgb(16, 22, 33));
        fb.fill_rounded_rect(16, 70, 308, 590, 10, panel);
        fb.draw_text(32, 92, 2, "OFFLINE MIX", ink);
        fb.draw_text(
            32,
            128,
            1,
            &self
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .chars()
                .take(42)
                .collect::<String>(),
            mint,
        );
        let duration = self.project.duration().0;
        fb.draw_text(
            32,
            149,
            1,
            &format!(
                "48 kHz  /  16-bit stereo  /  {:.2} s",
                duration as f64 / timeline::time::TICKS_PER_SECOND as f64
            ),
            muted,
        );
        fb.draw_text(32, 190, 1, "SELECTED TRACK     DIRECT TRIM", muted);
        fb.draw_text(
            32,
            207,
            2,
            &format!(
                "{}     {:.1}%",
                TRACKS[self.selected],
                f64::from(self.current.gain[self.selected]) / 10.
            ),
            mint,
        );
        for (rect, label) in [
            (NEXT, "NEXT TRACK"),
            (MINUS, "-"),
            (PLUS, "+"),
            (SAVE, "SAVE + RENDER"),
            (CLOSE, "PATTERN"),
        ] {
            draw_button(fb, rect, label, mint, rect == SAVE);
        }
        fb.draw_text(
            32,
            362,
            1,
            if self.dirty() {
                "Unsaved mix changes"
            } else {
                "Mix saved"
            },
            if self.dirty() { gold } else { mint },
        );
        for (i, s) in [
            "Save creates a new mix folder beside",
            "the opened project with mix.daw,",
            "master.wav and four stereo stems.",
            "",
            "Pattern returns to the sequencer.",
            "Reopen Mix loads the latest save.",
            "",
            "Save before closing Studio or",
            "pressing Esc. Unsaved edits are lost.",
        ]
        .iter()
        .enumerate()
        {
            fb.draw_text(32, 456 + i as i32 * 17, 1, s, muted);
        }
        fb.draw_text(354, 82, 2, "STRIP AUTOMATION", ink);
        fb.draw_text(655, 90, 1, "DIRECT GAIN", mint);
        fb.draw_text(783, 90, 1, "PRE-FADER ECHO SEND", gold);
        fb.draw_text(1008, 90, 1, "SOURCE VALUES  /  0 - 4", muted);
        for (i, (name, strip)) in self.project.strips().enumerate() {
            let y = 120 + i as i32 * 116;
            let lane = if i == self.selected {
                rgb(36, 53, 70)
            } else {
                panel
            };
            fb.fill_rounded_rect(350, y, 912, 106, 8, lane);
            draw_button(
                fb,
                mute(i),
                if strip.mute { "UNMUTE" } else { "MUTE" },
                gold,
                strip.mute,
            );
            fb.draw_text(
                120,
                mute(i).y + 5,
                1,
                &format!(
                    "{}    {:>5.1}%   {}",
                    name,
                    f64::from(self.current.gain[i]) / 10.,
                    if strip.mute { "MUTED" } else { "LIVE" }
                ),
                if strip.mute { gold } else { ink },
            );
            fb.draw_text(370, y + 16, 2, name, if strip.mute { muted } else { ink });
            fb.draw_text(
                450,
                y + 20,
                1,
                if strip.mute { "MUTED" } else { "ON" },
                if strip.mute { gold } else { mint },
            );
            fb.draw_text(
                370,
                y + 48,
                1,
                &format!(
                    "Pan {:+.2}   Delay {:.0} ms",
                    strip.pan,
                    strip.delay_samples as f64 / 48.
                ),
                muted,
            );
            fb.draw_text(
                370,
                y + 68,
                1,
                &format!(
                    "Gain keys {}   Send keys {}",
                    strip.gain.len(),
                    strip.send.len()
                ),
                muted,
            );
            let clip = ClipRect {
                x0: 590,
                y0: y + 12,
                x1: 1242,
                y1: y + 94,
            };
            fb.fill_rect(590, y + 12, 652, 82, rgb(13, 21, 32));
            for j in 1..8 {
                fb.fill_rect(590 + 81 * j, y + 12, 1, 82, panel);
            }
            for (lane, base, color) in [(&strip.gain, 1., mint), (&strip.send, 0., gold)] {
                if lane.is_empty() && base == 0. {
                    continue;
                }
                let mut px = 590;
                let mut py = y + 92 - (lane.first().map_or(base, |p| p.value) * 19.).round() as i32;
                for p in lane {
                    let x = 590 + (p.tick as f64 / duration as f64 * 650.).round() as i32;
                    let v = y + 92 - (p.value * 19.).round() as i32;
                    fb.draw_line_clipped(px, py, x, v, color, clip);
                    fb.fill_rect(x - 2, v - 2, 5, 5, color);
                    (px, py) = (x, v);
                }
                fb.draw_line_clipped(px, py, 1240, py, color, clip);
            }
        }
        for (row, line) in status
            .chars()
            .collect::<Vec<_>>()
            .chunks(144)
            .take(3)
            .enumerate()
        {
            fb.draw_text(
                354,
                603 + row as i32 * 15,
                1,
                &line.iter().collect::<String>(),
                if status.starts_with("Mix error") {
                    gold
                } else {
                    ink
                },
            );
        }
        fb.draw_text(32,684,1,"[Ctrl+S] Save + Render     Direct trim preserves the send. Mute silences both paths.     Offline only, no live monitoring.",muted);
    }
}
