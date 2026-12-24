//! The CAD Study tab owns an independent .bs project. It never swaps out
//! the live Studio document or repurposes the legacy CAD preset.
use crate::{
    DesktopStudioApp,
    background_actions::Publication,
    engineering_project::{
        EngineeringLinkFile, EngineeringProject, ProfileProject, StudyEdit, StudySpec, Support,
    },
    modes_ui::{UiRect, draw_button, resolve_scratch_file},
    studio_shell::{StudioId, StudioMode},
    viewport::{StudioFramebuffer, VIEWPORT_RECT, rgb},
};
use game_runtime::win32_game::InputState;
use live_link::{
    MaterialSpec, PlayableLevel,
    level::{LevelEntity, LevelEntityKind},
};
use std::{path::PathBuf, sync::Arc};

const W: usize = 896;
const H: usize = 504;

/// Controls use the same commands as run_script_text. The minus/plus fields
/// edit millimetres (X, Y and Z) and kilonewtons respectively.
const BUTTONS: &[(UiRect, &str, &str)] = &[
    (UiRect::new(32, 144, 134, 23), "NEW RAIL", "study_new"),
    (UiRect::new(176, 144, 134, 23), "BACK TO CAD", "study_hide"),
    (UiRect::new(32, 173, 134, 23), "QUICK SAVE", "study_save"),
    (UiRect::new(176, 173, 134, 23), "QUICK OPEN", "study_open"),
    (UiRect::new(236, 206, 34, 22), "-", "study_length -100"),
    (UiRect::new(276, 206, 34, 22), "+", "study_length 100"),
    (UiRect::new(236, 233, 34, 22), "-", "study_depth -10"),
    (UiRect::new(276, 233, 34, 22), "+", "study_depth 10"),
    (UiRect::new(236, 260, 34, 22), "-", "study_height -10"),
    (UiRect::new(276, 260, 34, 22), "+", "study_height 10"),
    (UiRect::new(236, 287, 34, 22), "-", "study_load -0.25"),
    (UiRect::new(276, 287, 34, 22), "+", "study_load 0.25"),
    (UiRect::new(32, 318, 134, 23), "MATERIAL", "study_material"),
    (UiRect::new(176, 318, 134, 23), "SUPPORT", "study_support"),
    (UiRect::new(32, 486, 64, 24), "PLAY", "study_play"),
    (UiRect::new(102, 486, 64, 24), "STEP", "study_step 1"),
    (UiRect::new(172, 486, 66, 24), "WALK", "study_walk 15"),
    (UiRect::new(244, 486, 66, 24), "RESET", "study_reset"),
    (UiRect::new(32, 518, 80, 24), "CAM", "study_cam"),
    (
        UiRect::new(120, 518, 96, 24),
        "EXPORT SIM",
        "study_cam_export",
    ),
    (UiRect::new(224, 518, 86, 24), "LEVEL", "study_cam_hide"),
];

#[derive(Default)]
pub struct StudyPanel {
    cam: Option<crate::study_cam::Preview>,
    project: Option<EngineeringProject>,
    proposal: Option<(u64, Arc<StudyEdit>)>,
    visible: bool,
    playing: bool,
    dirty: bool,
    pixels: Vec<u8>,
    link: Option<LinkState>,
}

/// File-backed multi-profile live link opened with `study_link PATH`.
struct LinkState {
    path: PathBuf,
    project: ProfileProject,
    stamp: Option<(std::time::SystemTime, u64)>,
    /// Last rejected file edit; the previous generation keeps running.
    rejected: Option<String>,
}

fn link_stamp(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn read_link(path: &std::path::Path) -> Result<EngineeringLinkFile, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    EngineeringLinkFile::parse(&text)
}

fn sample_rail() -> Result<EngineeringProject, String> {
    let mut field = PlayableLevel::new("Rail workshop");
    field.player_spawn = [0., 0., 4.];
    for (id, kind, pos) in [
        (1, LevelEntityKind::PlayerSpawn, field.player_spawn),
        (2, LevelEntityKind::Crystal, [0., 0., -7.]),
    ] {
        field.entities.push(LevelEntity {
            id,
            name: format!("Marker{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    let spec = StudySpec {
        dims_mm: [1000., 80., 120.],
        material: MaterialSpec::aluminum_6061(),
        load_kn: 0.75,
        support: Support::Cantilever,
    };
    EngineeringProject::new("rail", spec, &field, [0.5, 1.8, 1.25], 12.96)
}

fn path(arg: &str, save: bool) -> Result<PathBuf, String> {
    if !arg.is_empty() {
        return Ok(PathBuf::from(arg));
    }
    let dir = resolve_scratch_file("");
    if save {
        std::fs::create_dir_all(&dir).map_err(|e| format!("Study folder: {e}"))?;
    }
    let mut slot = 0u32;
    for entry in std::fs::read_dir(&dir).map_err(|e| format!("Study folder: {e}"))? {
        let filename = entry.map_err(|e| e.to_string())?.file_name();
        if let Some(s) = filename
            .to_str()
            .and_then(|s| s.strip_prefix("study-"))
            .and_then(|s| s.strip_suffix(".bs"))
            && s.len() == 4
            && s.bytes().all(|c| c.is_ascii_digit())
        {
            slot = slot.max(number(s)?);
        }
    }
    if save {
        slot += 1;
    }
    if slot == 0 {
        return Err("No saved study in scratch".into());
    }
    if slot > 9999 {
        return Err("No free quick save slot".into());
    }
    Ok(dir.join(format!("study-{slot:04}.bs")))
}

fn number<T: std::str::FromStr>(value: &str) -> Result<T, String> {
    value.parse().map_err(|_| format!("Invalid number {value}"))
}
fn revised(original: &StudySpec, words: &[&str]) -> Result<StudySpec, String> {
    let mut next = original.clone();
    match words {
        ["study_edit", x, y, z, load, support, mat] => {
            next.dims_mm = [number(x)?, number(y)?, number(z)?];
            next.load_kn = number(load)?;
            next.support = match *support {
                "cantilever" => Support::Cantilever,
                "pin-roller" => Support::PinRoller,
                _ => return Err("Choose cantilever or pin-roller".into()),
            };
            next.material = match *mat {
                "aluminum" => MaterialSpec::aluminum_6061(),
                "steel" => MaterialSpec::structural_steel(),
                _ => return Err("Choose aluminum or steel".into()),
            };
        }
        ["study_length", v] => next.dims_mm[0] += number::<f64>(v)?,
        ["study_depth", v] => next.dims_mm[1] += number::<f64>(v)?,
        ["study_height", v] => next.dims_mm[2] += number::<f64>(v)?,
        ["study_load", v] => next.load_kn += number::<f32>(v)?,
        ["study_support"] => {
            next.support = if next.support == Support::Cantilever {
                Support::PinRoller
            } else {
                Support::Cantilever
            }
        }
        ["study_material"] => {
            next.material = if next.material == MaterialSpec::structural_steel() {
                MaterialSpec::aluminum_6061()
            } else {
                MaterialSpec::structural_steel()
            }
        }
        _ => return Err("Expected study_edit X_MM Y_MM Z_MM KN SUPPORT MATERIAL".into()),
    }
    Ok(next)
}

impl DesktopStudioApp {
    pub fn study_project(&self) -> Option<&EngineeringProject> {
        self.study.project.as_ref()
    }
    /// The multi-profile CAD -> FEM -> level live link, if one is open.
    pub fn study_link(&self) -> Option<&ProfileProject> {
        self.study.link.as_ref().map(|l| &l.project)
    }
    pub(crate) fn showing_study(&self) -> bool {
        self.active_studio == StudioId::Cad
            && self.workspace.active_mode == StudioMode::Cad
            && self.study.visible
            && self.playtest.is_none()
    }
    /// Only interactive revision edits opt into the FEM worker. Scripts,
    /// reads, playback and external files keep their sequential contract.
    pub(crate) fn study_ui_command(&mut self, line: &str) -> Result<(), String> {
        let words: Vec<_> = line.split_whitespace().collect();
        if !self.background_ui_actions()
            || !self.showing_study()
            || !matches!(
                words.first().copied(),
                Some(
                    "study_edit"
                        | "study_length"
                        | "study_depth"
                        | "study_height"
                        | "study_load"
                        | "study_support"
                        | "study_material"
                )
            )
        {
            return self.study_command(line).map(drop);
        }
        let Some(project) = self.study.project.as_ref() else {
            return self.study_command(line).map(drop);
        };
        let mut plan = match &self.study.proposal {
            Some((id, pending)) if self.fem_job_current(*id) => (**pending).clone(),
            _ => project.propose(),
        };
        plan.push(revised(plan.spec(), &words)?)?;
        let pending = Arc::new(plan);
        let request = pending.clone();
        let id = self.start_study_action(move |step| {
            let solved = (*request)
                .clone()
                .solve(&|done, total| step(done as f32 / total as f32, "rebuilding CAD and FEM"))?;
            Ok(Box::new(move |app| {
                let panel = &mut app.study;
                if panel
                    .proposal
                    .as_ref()
                    .is_none_or(|(_, current)| !Arc::ptr_eq(current, &request))
                {
                    return Ok(Publication::Discarded("Study edit superseded".into()));
                }
                let project = panel.project.as_mut().ok_or("Study was closed")?;
                project.accept(solved)?;
                panel.dirty = true;
                panel.cam = None;
                panel.pixels.clear();
                panel.playing = false;
                Ok(Publication::Published(format!(
                    "Study revision {}",
                    project.generation()
                )))
            }))
        })?;
        self.study.proposal = Some((id, pending));
        Ok(())
    }

    pub(crate) fn study_command(&mut self, line: &str) -> Result<String, String> {
        if self.active_studio != StudioId::Cad
            || self.workspace.active_mode != StudioMode::Cad
            || self.playtest.is_some()
        {
            return Err("Switch to CAD outside playtest for study commands".into());
        }
        let reply = self.study.apply(line)?;
        // Saving, inspecting and playing the accepted revision leave a pending
        // edit alone. A replacement or synchronous revision supersedes it.
        if matches!(
            line.split_whitespace().next(),
            Some(
                "study_new"
                    | "study_open"
                    | "study_reset"
                    | "study_link"
                    | "study_link_reload"
                    | "study_edit"
                    | "study_length"
                    | "study_depth"
                    | "study_height"
                    | "study_load"
                    | "study_support"
                    | "study_material"
            )
        ) {
            self.study.proposal = None;
        }
        self.mode_status = reply.clone();
        Ok(reply)
    }
}
impl StudyPanel {
    pub(crate) fn retire_edit(&mut self, job: u64) {
        if self.proposal.as_ref().is_some_and(|(id, _)| *id == job) {
            self.proposal = None;
        }
    }

    /// The open study has edits that are not in its file.
    pub(crate) fn dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn hit(x: i32, y: i32) -> Option<&'static str> {
        BUTTONS
            .iter()
            .find(|(r, _, _)| r.contains(x, y))
            .map(|b| b.2)
    }
    fn apply(&mut self, line: &str) -> Result<String, String> {
        let (name, arg) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(a, b)| (a, b.trim()));
        let words: Vec<_> = line.split_whitespace().collect();
        if line == "study_show" || line == "study_hide" {
            self.playing = false;
            self.visible = line == "study_show";
            return Ok(if self.visible {
                "Study / New Rail or Quick Open"
            } else {
                "CAD tools"
            }
            .into());
        }
        if let Some(reply) = self.link_command(name, arg, &words)? {
            return Ok(reply);
        }
        if name == "study_open" || line == "study_new" {
            if self.dirty {
                return Err("Save this study before replacing it".into());
            }
            let (project, message) = if name == "study_open" {
                let file = path(arg, false)?;
                let p = EngineeringProject::open(&file)?;
                (p, format!("Opened {}", file.display()))
            } else {
                (sample_rail()?, "New rail sample".into())
            };
            self.cam = None;
            self.link = None;
            self.project = Some(project);
            self.dirty = name == "study_new";
            self.playing = false;
            self.visible = true;
            self.pixels.clear();
            return Ok(message);
        }
        if !self.visible {
            return Err("Open the CAD Study tab first".into());
        }
        let project = self
            .project
            .as_mut()
            .ok_or("New Rail or Open a study first")?;
        if name == "study_cam" {
            // A rejected setup must not accidentally export a previous offset.
            self.cam = None;
            let offset = match words.as_slice() {
                [_] => [12., 12.],
                [_, x, y] => [number(x)?, number(y)?],
                _ => return Err("Expected study_cam [X_MM Y_MM]".into()),
            };
            self.playing = false;
            self.cam = Some(crate::study_cam::Preview::build(project, offset)?);
            return Ok(format!("CAM simulation r{}", project.generation()));
        }
        if line == "study_cam_hide" {
            self.cam = None;
            return Ok("Playable level".into());
        }
        if name == "study_cam_export" || name == "study_cam_verify" {
            let cam = self.cam.as_ref().ok_or("Run CAM for this study first")?;
            let verify = name == "study_cam_verify";
            let dir = if !arg.is_empty() {
                PathBuf::from(arg)
            } else if verify {
                return Err("Expected study_cam_verify DIR".into());
            } else {
                let dir = resolve_scratch_file("");
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos();
                dir.join(format!("study-simulation-{id}"))
            };
            return cam.files(project, &dir, verify);
        }
        if name == "study_save" {
            let file = path(arg, true)?;
            project.save_new(&file)?;
            self.dirty = false;
            return Ok(format!("Saved {}", file.display()));
        }
        match words.as_slice() {
            ["query", "study"] => {
                let level = project.level();
                let body = level.entity();
                return Ok(format!(
                    "part={} generation={} dirty={} tick={} score={} mass_kg={} y_m={} step_sha256={} fem_sha256={}",
                    level.source().part.part_id,
                    project.generation(),
                    self.dirty,
                    level.game().world.tick,
                    level.game().score(),
                    body.mass_kg,
                    body.pos[1],
                    asset_db::sha256_hex(project.step_bytes()),
                    asset_db::sha256_hex(project.fem_bytes())
                ));
            }
            ["study_play"] => {
                self.cam = None;
                self.playing = !self.playing;
                return Ok(if self.playing {
                    "Running at one tick per frame"
                } else {
                    "Paused"
                }
                .into());
            }
            ["study_step" | "study_walk", n] => {
                let count: usize = number(n)?;
                if !(1..=600).contains(&count) {
                    return Err("Expected 1 to 600 ticks".into());
                }
                let input = InputState {
                    forward: name == "study_walk",
                    ..InputState::default()
                };
                for _ in 0..count {
                    project.step(&input)?;
                }
            }
            ["study_reset"] => *project = EngineeringProject::decode(&project.encode()?)?,
            _ => {
                let next = revised(project.spec(), &words)?;
                project.revise(next)?;
                self.dirty = true;
            }
        }
        self.cam = None;
        self.pixels.clear();
        self.playing = false;
        Ok(format!("Study revision {}", project.generation()))
    }

    pub(crate) fn render(&mut self, advance: bool) -> Result<(), String> {
        if self.cam.is_some() {
            return Ok(());
        }
        if self.project.is_none() && self.link.is_some() {
            return self.render_link(advance);
        }
        if let Some(p) = self.project.as_mut() {
            if advance && self.playing {
                p.step(&InputState::default())?;
                self.pixels.clear();
            }
            if self.pixels.is_empty() {
                let mut pixels = vec![0; W * H * 4];
                p.render(&mut pixels, W, H)?;
                self.pixels = pixels;
            }
        }
        Ok(())
    }

    pub(crate) fn inspector(&self, fb: &mut StudioFramebuffer, status: &str, accent: u32) {
        let text = rgb(226, 233, 246);
        let muted = rgb(167, 185, 211);
        for &(rect, label, command) in BUTTONS {
            let running = command == "study_play" && self.playing;
            draw_button(
                fb,
                rect,
                if running { "PAUSE" } else { label },
                accent,
                running || command == "study_new",
            );
        }
        if let Some(p) = &self.project {
            let spec = p.spec();
            let [x, y, z] = spec.dims_mm;
            for (i, field) in [
                format!("X length   {x:.2} mm"),
                format!("Y depth    {y:.2} mm"),
                format!("Z height   {z:.2} mm"),
                format!("Load       {} kN", spec.load_kn),
            ]
            .iter()
            .enumerate()
            {
                fb.draw_text(36, 213 + i as i32 * 27, 1, field, text);
            }
            let state = if self.dirty { "UNSAVED" } else { "SAVED" };
            let level = p.level();
            let part = &level.source().part;
            let support = match spec.support {
                Support::Cantilever => "Cantilever",
                Support::PinRoller => "Pin-roller",
            };
            fb.draw_text(
                36,
                353,
                1,
                &format!("{} / {support}", spec.material.name),
                text,
            );
            fb.draw_text(
                36,
                372,
                1,
                &format!("Revision {}    {state}", p.generation()),
                accent,
            );
            fb.draw_text(
                36,
                391,
                1,
                &format!("Mass    {:.4} kg", level.entity().mass_kg),
                text,
            );
            if let Some(fem) = &part.fem {
                fb.draw_text(
                    36,
                    410,
                    1,
                    &format!(
                        "Peak displacement    {:.5} mm",
                        fem.max_displacement_m * 1000.
                    ),
                    text,
                );
            }
            fb.draw_text(
                36,
                429,
                1,
                "Stress and safety unverified",
                rgb(248, 187, 113),
            );
            fb.draw_text(
                36,
                448,
                1,
                &format!("STEP  {}", &asset_db::sha256_hex(p.step_bytes())[..24]),
                muted,
            );
            fb.draw_text(
                36,
                464,
                1,
                &format!("FEM   {}", &asset_db::sha256_hex(p.fem_bytes())[..24]),
                muted,
            );
        }

        fb.draw_text(36, 558, 1, "Quick slots in scratch / study-NNNN.bs", muted);
        let mut chars = status.chars();
        for i in 0..4 {
            let line: String = chars.by_ref().take(44).collect();
            fb.draw_text(36, 582 + i * 14, 1, &line, accent);
        }
    }

    pub(crate) fn present(&self, fb: &mut StudioFramebuffer) {
        if let Some(cam) = &self.cam {
            return cam.present(fb);
        }
        let (x, y, w, h) = VIEWPORT_RECT;
        let left = x + (w - W as i32) / 2;
        let top = y + (h - H as i32) / 2;
        let text = rgb(221, 230, 247);
        fb.fill_rect(x, y, w, h, rgb(15, 20, 29));
        fb.draw_text(
            left,
            y + 10,
            1,
            "RAIL STUDY   /   PLAYABLE LEVEL   /   CPU",
            text,
        );
        if self.project.is_none()
            && let Some(link) = &self.link
        {
            self.blit(fb, left, top);
            let s = link.project.current();
            fb.draw_text(
                left,
                top + H as i32 + 12,
                1,
                &format!(
                    "Live link {}  r{}  {}  load {} kN  safety {:.2}",
                    link.project.file().part,
                    link.project.generation(),
                    s.profile.kind_name(),
                    s.load_kn,
                    s.study.payload.safety_factor.unwrap_or(0.)
                ),
                text,
            );
            if let Some(e) = &link.rejected {
                let msg: String = format!("Rejected edit: {e}").chars().take(110).collect();
                fb.draw_text(left, top + H as i32 + 28, 1, &msg, rgb(248, 187, 113));
            }
            return;
        }
        let Some(p) = &self.project else {
            fb.draw_text(
                left + 42,
                top + 160,
                2,
                "Create a rail or open a saved study",
                text,
            );
            fb.draw_text(
                left + 42,
                top + 192,
                1,
                "The CAD preset is separate. This study supports one rectangular extrusion.",
                text,
            );
            return;
        };
        self.blit(fb, left, top);
        let level = p.level();
        let [x, y, z] = level.entity().pos;
        fb.draw_text(
            left,
            top + H as i32 + 12,
            1,
            &format!(
                "Tick {}    Score {}    Position (m)   X {x:.3}    Y {y:.3}    Z {z:.3}",
                level.game().world.tick,
                level.game().score()
            ),
            text,
        );
    }
}

impl StudyPanel {
    fn blit(&self, fb: &mut StudioFramebuffer, left: i32, top: i32) {
        let stride = fb.width();
        let dst = fb.pixels_mut();
        for (row, src) in self.pixels.as_chunks::<{ W * 4 }>().0.iter().enumerate() {
            let offset = (top as usize + row) * stride + left as usize;
            for (out, pixel) in dst[offset..offset + W]
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                *out = u32::from_le_bytes(*pixel);
            }
        }
    }

    /// `study_link PATH`, `study_link_reload`, `study_link_query` and
    /// `study_link_close`, plus stepping while a link is shown.
    fn link_command(
        &mut self,
        name: &str,
        arg: &str,
        words: &[&str],
    ) -> Result<Option<String>, String> {
        match name {
            "study_link" => {
                if self.dirty {
                    return Err("Save this study before replacing it".into());
                }
                if arg.is_empty() {
                    return Err("Expected study_link PATH".into());
                }
                let path = PathBuf::from(arg);
                let stamp = link_stamp(&path);
                let project = ProfileProject::build(read_link(&path)?)?;
                let reply = format!("Linked {}", project.report()?);
                self.cam = None;
                self.project = None;
                self.link = Some(LinkState {
                    path,
                    project,
                    stamp,
                    rejected: None,
                });
                self.playing = false;
                self.visible = true;
                self.pixels.clear();
                Ok(Some(reply))
            }
            "study_link_reload" => {
                let link = self.link.as_mut().ok_or("Open a study_link first")?;
                let stamp = link_stamp(&link.path);
                // A rejected revision keeps the previous CAD, FEM and level.
                let changed = read_link(&link.path)
                    .and_then(|f| link.project.reload(f))
                    .inspect_err(|e| link.rejected = Some(e.clone()))?;
                link.stamp = stamp;
                link.rejected = None;
                self.pixels.clear();
                Ok(Some(format!(
                    "{} {}",
                    if changed { "Reloaded" } else { "Unchanged" },
                    link.project.report()?
                )))
            }
            "study_link_query" => {
                let link = self.link.as_ref().ok_or("Open a study_link first")?;
                Ok(Some(link.project.report()?.to_string()))
            }
            "study_link_close" => {
                self.link = None;
                self.pixels.clear();
                Ok(Some("Live link closed".into()))
            }
            "study_play" if self.project.is_none() && self.link.is_some() => {
                self.playing = !self.playing;
                Ok(Some(
                    if self.playing {
                        "Running at one tick per frame"
                    } else {
                        "Paused"
                    }
                    .into(),
                ))
            }
            "study_step" if self.project.is_none() && self.link.is_some() => {
                let link = self.link.as_mut().expect("checked");
                let count: usize = match words {
                    [_, n] => number(n)?,
                    _ => return Err("Expected study_step N".into()),
                };
                if !(1..=600).contains(&count) {
                    return Err("Expected 1 to 600 ticks".into());
                }
                for _ in 0..count {
                    link.project.step(&InputState::default())?;
                }
                self.pixels.clear();
                Ok(Some(format!(
                    "Live link tick {}",
                    link.project.level().game().world.tick
                )))
            }
            _ => Ok(None),
        }
    }

    // Poll the linked file once per frame and reload edits in place.
    fn render_link(&mut self, advance: bool) -> Result<(), String> {
        let link = self.link.as_mut().expect("checked by caller");
        let stamp = link_stamp(&link.path);
        if stamp.is_some() && stamp != link.stamp {
            link.stamp = stamp;
            // Invalid edits are reported and the last good generation keeps running.
            match read_link(&link.path).and_then(|f| link.project.reload(f)) {
                Ok(_) => link.rejected = None,
                Err(e) => link.rejected = Some(e),
            }
            self.pixels.clear();
        }
        if advance && self.playing {
            link.project.step(&InputState::default())?;
            self.pixels.clear();
        }
        if self.pixels.is_empty() {
            let mut pixels = vec![0; W * H * 4];
            link.project.render(&mut pixels, W, H)?;
            self.pixels = pixels;
        }
        Ok(())
    }
}
