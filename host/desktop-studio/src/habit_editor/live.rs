//! The interactive host supplies wall time. The editor records only the
//! resulting 60 Hz inputs, so replay never depends on presentation rate.
use super::{DesktopStudioApp, Editor, HostEvent, export};
use crate::studio_audio::StudioAudioOut;
use crate::win32_host::Win32Window;
use std::time::{Duration, Instant};

mod controls;
use controls::Controls;

#[derive(Default)]
pub(crate) struct Playback {
    pub(super) controls: Controls,
    last: Option<Instant>,
    phase: u128,
    music: Option<Vec<[i16; 2]>>,
    cursor: usize,
    pcm: Vec<i16>,
    retry: Option<Instant>,
    next_pad_probe: Option<Instant>,
    bad_master: bool,
}

impl Playback {
    pub(super) fn monitoring(&self) -> bool {
        self.music.is_some() || self.running()
    }

    pub(super) fn running(&self) -> bool {
        self.last.is_some()
    }

    pub(super) fn status(&self) -> &'static str {
        if self.last.is_none() {
            "Paused"
        } else if self.controls.muted {
            "Muted   /   M to listen"
        } else if self.retry.is_some() {
            "Audio unavailable   /   retrying"
        } else if self.bad_master {
            "Effects only   /   Cannot load master.wav"
        } else if self.music.as_ref().is_some_and(|m| !m.is_empty()) {
            "Music + effects   /   44.1 kHz"
        } else {
            "Effects only   /   Add master.wav for music"
        }
    }

    pub(crate) fn capture(&mut self, event: window_input::desktop::DesktopEvent) -> bool {
        if event == window_input::desktop::DesktopEvent::KillFocus {
            self.suspend();
        }
        // Holding P must not repeatedly stop and restart playback.
        if matches!(
            event,
            window_input::desktop::DesktopEvent::KeyDown {
                vk: 0x50,
                is_repeat: true,
                ..
            }
        ) {
            return true;
        }
        self.controls.capture(event)
    }

    pub(super) fn suspend(&mut self) {
        let muted = self.controls.muted;
        self.controls = Controls::default();
        self.controls.muted = muted;
        self.last = None;
        self.phase = 0;
        self.retry = None;
        self.pcm.clear();
    }

    fn due(&mut self, now: Instant) -> usize {
        self.pcm.clear();
        let Some(last) = self.last.replace(now) else {
            return 0;
        };
        let elapsed = now.saturating_duration_since(last);
        // A stalled host must not fast-forward through unseen gameplay.
        if elapsed > Duration::from_millis(250) {
            self.suspend();
            return 0;
        }
        self.phase += elapsed.as_nanos() * 60;
        let ticks = self.phase / 1_000_000_000;
        self.phase %= 1_000_000_000;
        ticks as usize
    }

    pub(super) fn mix(&mut self, pie: &game_editor::HabitPie) {
        let mut block = pie.game().audio.mix_pcm16_block(44_100, 735);
        if let Some(music) = &self.music
            && !music.is_empty()
        {
            for pair in block.as_chunks_mut::<2>().0 {
                let frame = music[self.cursor];
                pair[0] = pair[0].saturating_add(frame[0]);
                pair[1] = pair[1].saturating_add(frame[1]);
                self.cursor = (self.cursor + 1) % music.len();
            }
        }
        // Monitoring is local. A muted segment still advances both clocks.
        if self.controls.muted {
            block.fill(0);
        }
        self.pcm.extend(block);
    }

    // One bounded write per presentation. Discard failed audio instead of
    // replaying stale samples after the device becomes available again.
    pub(super) fn submit(&mut self, now: Instant, write: impl FnOnce(&[i16]) -> bool) {
        if !self.controls.muted
            && !self.pcm.is_empty()
            && self.retry.is_none_or(|deadline| now >= deadline)
        {
            self.retry = if write(&self.pcm) {
                None
            } else {
                Some(now + Duration::from_secs(1))
            };
        }
    }
}

impl Editor {
    pub(super) fn load_music(&mut self) {
        if self.live.music.is_some() {
            return;
        }
        let mut frames = Vec::new();
        if let Some(folder) = &self.folder
            && !matches!(folder.join("master.wav").try_exists(), Ok(false))
        {
            match export::soundtrack(folder) {
                Ok(data) => frames = data,
                Err(_) => self.live.bad_master = true,
            }
        }
        self.live.music = Some(frames);
    }

    pub(super) fn advance(
        &mut self,
        now: Instant,
        focused: bool,
        pad: Option<u16>,
    ) -> Result<Option<String>, String> {
        if !focused {
            self.live.suspend();
            return Ok(None);
        }
        self.live.controls.sample_pad(pad);
        let count = self.live.due(now);
        if count == 0
            || self
                .playing
                .as_ref()
                .is_none_or(|p| p.game().score() == p.game().crystals.len())
        {
            return Ok(None);
        }
        self.play_frame(None, count).map(Some)
    }
}

impl DesktopStudioApp {
    pub(crate) fn trail_events(&mut self, window: &mut Win32Window) -> Vec<HostEvent> {
        if self.confirming_close() {
            return window.pump_dialog();
        }
        // Route a whole pump consistently, including a Play click followed
        // by W. Never let this window also issue the ten-tick step command.
        if self.showing_habit()
            && let Some(editor) = self.habit.as_mut()
        {
            return window.pump_trail(&mut editor.live);
        }
        window.pump()
    }

    pub(crate) fn monitor_trail(
        &mut self,
        window: &Win32Window,
        stream: &mut Option<StudioAudioOut>,
    ) {
        let active = self.showing_habit() && !self.confirming_close();
        let Some(editor) = self.habit.as_mut() else {
            *stream = None;
            return;
        };
        if !active || editor.playing.is_none() {
            editor.live.suspend();
            *stream = None;
            return;
        }
        let probe = editor
            .live
            .next_pad_probe
            .is_none_or(|t| Instant::now() >= t);
        let (focused, pad) = controls::sample(window.has_focus(), probe);
        if focused && probe {
            // Looking for an absent controller can block the window thread.
            editor.live.next_pad_probe = pad
                .is_none()
                .then(|| Instant::now() + Duration::from_secs(1));
        }
        if focused {
            editor.load_music();
        }
        if !editor.live.running() {
            *stream = None;
        }
        let now = Instant::now();
        match editor.advance(now, focused, pad) {
            Ok(Some(status)) => self.mode_status = status,
            Ok(None) => {}
            Err(message) => self.mode_status = format!("Level error   /   {message}"),
        }
        let live = &mut editor.live;
        if !live.running() || live.controls.muted || editor.playing.is_none() {
            *stream = None;
            return;
        }
        live.submit(now, |pcm| {
            if stream.is_none() {
                *stream = StudioAudioOut::try_open(44_100, 2)
                    .ok()
                    .filter(StudioAudioOut::is_active);
            }
            if stream.as_mut().is_some_and(|s| s.write_pcm16(pcm)) {
                true
            } else {
                *stream = None;
                false
            }
        });
    }
}
