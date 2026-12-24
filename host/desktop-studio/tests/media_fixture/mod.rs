//! Small real FFV1 and stereo inputs shared by the Media host tests.
use crate::scratch;
use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{MEDIA_SPLIT_BTN, ModeUiFrame, UiRect},
    studio_shell::StudioId,
    win32_host::HostEvent as Event,
};
use mediaio::{
    codec::{CodecRegistry, ColorMetadata, Rational, VideoCodec, VideoStreamConfig},
    pipeline::MediaStreamWriter,
    video::VideoFrame,
    yuv::rgb_to_yuv_bt709_limited,
};
use std::{fs, path::PathBuf};
pub struct Files(pub PathBuf);

impl Files {
    pub fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "media-bind"))
    }

    pub fn picture(&self, tag: u8, fps: u32) -> PathBuf {
        let file = self.0.join(format!("source-{tag}.mkv"));
        let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, 128, 72, fps);
        config.time_base = Rational::new(1, fps as i32);
        config.color = Some(ColorMetadata {
            primaries: Some(1),
            transfer: Some(1),
            matrix: Some(1),
            full_range: Some(false),
        });
        let mut writer = MediaStreamWriter::create_with_registry(
            &CodecRegistry::royalty_free_only(),
            &file,
            Some("matroska"),
            Some(&config),
            None,
        )
        .unwrap();
        for n in 0..48 {
            let [r, g, b] = marker(tag, n);
            let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
            writer
                .write_video_frame(&VideoFrame {
                    width: 128,
                    height: 72,
                    y: vec![y; 128 * 72],
                    u: vec![u; 64 * 36],
                    v: vec![v; 64 * 36],
                    pts: i64::from(n),
                })
                .unwrap();
        }
        writer.finish().unwrap();
        file
    }

    pub fn wave(&self) -> (PathBuf, Vec<[i16; 2]>) {
        // Place the existing stereo fixture after a half-second of silence.
        let (rate, pcm) = daw::decode_pcm16_wav(include_bytes!(
            "../../../../domains/audio/daw/tests/fixtures/v2_project.master.wav"
        ))
        .unwrap();
        assert_eq!((rate, pcm.len()), (48_000, 4_800));
        let mut data = vec![0; 48_000];
        data.extend_from_slice(pcm.as_flattened());
        let file = self.0.join("stereo.wav");
        fs::write(&file, mediaio::encode_pcm16_stereo_wav_bytes(rate, &data)).unwrap();
        (file, pcm)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn marker(tag: u8, n: u8) -> [u8; 3] {
    [tag, 30 + n * 4, 220 - n * 4]
}

pub fn app() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let media = &mut app.workspace.interactive.media;
    media.clips.retain(|c| matches!(c.id, 1 | 3));
    for clip in &mut media.clips {
        clip.duration_sec = 2.;
        clip.gain_db = 0.;
    }
    media.scrub_to(0.);
    app
}

#[track_caller]
pub fn click(a: &mut App, button: UiRect) {
    let rect = ModeUiFrame::from_layout(a.framebuffer().layout()).rect(button);
    let press = Event::ViewportPointerDown {
        x: rect.x + rect.w / 2,
        y: rect.y + rect.h / 2,
        right_button: false,
        shift: false,
    };
    assert!(a.handle_event(press).unwrap());
    assert!(a.handle_event(Event::ViewportPointerUp).unwrap());
}

#[track_caller]
pub fn split(a: &mut App, at: f32) {
    a.workspace.interactive.media.scrub_to(at);
    let len = a.workspace.interactive.media.clips.len();
    click(a, MEDIA_SPLIT_BTN);
    assert_eq!(
        a.workspace.interactive.media.clips.len(),
        len + 1,
        "{}",
        a.mode_status
    );
}

#[track_caller]
pub fn frame(a: &mut App, tag: u8, n: u8, fps: u32) {
    a.workspace
        .interactive
        .media
        .scrub_to(f32::from(n) / fps as f32);
    let f = a.media_workspace_frame().unwrap();
    assert_eq!(f.index, u64::from(n));
    let px = f.rgba[((f.height / 2) * f.width + f.width / 2) as usize];
    for (actual, want) in px[..3].iter().zip(marker(tag, n)) {
        assert!(
            actual.abs_diff(want) <= 3,
            "frame {n}: {px:?} expected {:?}",
            marker(tag, n)
        );
    }
}
