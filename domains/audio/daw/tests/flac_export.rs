//! GAP9-02: stream a v2 project's master and every track and aux bus stem to
//! lossless FLAC-in-Matroska files, reopen them through the isolated
//! royalty-free registry, and check exact PCM16 parity with the WAV bounce,
//! on-disk SHA-256, stem conservation and a take re-import of the master.
//! Every rejection must leave the destination directories untouched.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use daw::decode_pcm16_wav;
use daw::project::{
    Bus, FlacExportError, FlacExportOptions, FlacExportReport, FlacTakeRequest, Point, Project,
    SampleRange, StemRender, Strip, TrackSend, export_stem_render_to_flac_matroska,
};
use daw::smf::{Smf, SmfFormat, SmfTrack, TempoChange};
use daw::{MidiClip, MidiNote};
use foundation::sha256::sha256_hex;
use mediaio::audio::{AudioBuffer, AudioSampleFormat};
use mediaio::codec::{
    AudioCodec, AudioStreamConfig, BackendStatus, CodecBackendId, CodecDirection, CodecId,
    CodecRegistry,
};
use mediaio::limits::DecodeLimits;
use mediaio::pipeline::{AudioStreamReader, MediaStreamWriter, StreamReaderOptions};
use timeline::time::Time;

const RATE: u32 = 48_000;
/// Project length in frames (1.5 s).
const N: usize = 72_000;
/// Frames in the on-disk FLAC source take.
const SOURCE_FRAMES: usize = 40_000;
const TAKE_RANGE: SampleRange = SampleRange::new(5_000, 29_000);
const TAKE_AT: i64 = 2_400;
const MASTER_GAIN: f64 = 0.9;
/// Master range re-imported as a take into a fresh project.
const REIMPORT: SampleRange = SampleRange::new(10_007, 30_011);

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "broadsword_daw_flac_export_{tag}_{}_{}_{nanos}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn sub(&self, name: &str) -> PathBuf {
        let dir = self.path.join(name);
        fs::create_dir_all(&dir).expect("create sub dir");
        dir
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn t(frames: i64) -> Time {
    Time::from_samples(frames, i64::from(RATE)).expect("valid sample time")
}

/// Sorted entry names of `dir` (including dot files).
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The isolated registry must select staged LGPL FFmpeg for FLAC both ways
/// and never probe an excluded (GPU or OS) backend.
fn royalty_free_registry() -> CodecRegistry {
    let registry = CodecRegistry::royalty_free_only();
    assert_eq!(
        registry.restricted_to(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    for cap in registry.capabilities() {
        for attempt in &cap.attempts {
            if attempt.backend != CodecBackendId::FfmpegRoyaltyFree {
                assert_eq!(attempt.status, BackendStatus::DisabledByPolicy, "{cap:?}");
                assert_eq!(attempt.version, None, "{cap:?}: excluded backend probed");
            }
        }
    }
    for direction in [CodecDirection::Encode, CodecDirection::Decode] {
        assert_eq!(
            registry.selected_backend(CodecId::Audio(AudioCodec::Flac), direction),
            Some(CodecBackendId::FfmpegRoyaltyFree),
            "FLAC {direction:?}: staged LGPL FFmpeg must be selected"
        );
    }
    registry
}

/// A 220 Hz / 330 Hz stereo tone with a slow tremolo.
fn source_frames() -> Vec<[i16; 2]> {
    (0..SOURCE_FRAMES)
        .map(|i| {
            let s = i as f64 / f64::from(RATE);
            let env = 0.6 + 0.4 * (std::f64::consts::TAU * 3.0 * s).sin();
            let l = 7_000.0 * env * (std::f64::consts::TAU * 220.0 * s).sin();
            let r = 5_000.0 * env * (std::f64::consts::TAU * 330.0 * s).sin();
            [l.round() as i16, r.round() as i16]
        })
        .collect()
}

fn i16_buffer(frames: &[[i16; 2]]) -> AudioBuffer {
    AudioBuffer {
        sample_rate: RATE,
        channels: 2,
        format: AudioSampleFormat::I16,
        data: frames
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
    }
}

/// Writes `frames` as an audio-only FLAC Matroska file with the real writer.
fn write_flac_source(registry: &CodecRegistry, path: &Path, frames: &[[i16; 2]]) {
    let config = AudioStreamConfig::encode(AudioCodec::Flac, RATE, 2, AudioSampleFormat::I16);
    let mut writer = MediaStreamWriter::create_with_registry(
        registry,
        path,
        Some("matroska"),
        None,
        Some(&config),
    )
    .expect("create FLAC source");
    assert_eq!(
        writer.audio_backend(),
        Some(CodecBackendId::FfmpegRoyaltyFree)
    );
    for chunk in frames.chunks(3_000) {
        writer.write_audio(&i16_buffer(chunk)).expect("write FLAC");
    }
    writer.finish().expect("finish FLAC source");
}

/// Decodes the whole FLAC stream of `path` through the isolated registry.
fn decode_flac(registry: &CodecRegistry, path: &Path) -> Vec<[i16; 2]> {
    let mut reader = AudioStreamReader::open_with_registry(
        registry,
        path,
        &DecodeLimits::standard_4k(),
        StreamReaderOptions::default(),
    )
    .unwrap_or_else(|e| panic!("reopen {}: {e}", path.display()));
    assert_eq!(reader.backend(), CodecBackendId::FfmpegRoyaltyFree);
    let config = reader.config().clone();
    assert_eq!(config.codec, AudioCodec::Flac, "{}", path.display());
    assert_eq!(config.sample_rate, RATE);
    assert_eq!(config.channels, 2);
    let mut buf = AudioBuffer {
        sample_rate: RATE,
        channels: 2,
        format: config.sample_format,
        data: Vec::new(),
    };
    let mut out = Vec::new();
    while reader.read_audio_into(&mut buf).expect("decode FLAC") {
        assert_eq!(buf.format, AudioSampleFormat::I16, "lossless PCM16 decode");
        assert_eq!(buf.channels, 2);
        let (frames, rest) = buf.data.as_chunks::<4>();
        assert!(rest.is_empty(), "partial PCM16 frame");
        out.extend(frames.iter().map(|b| {
            [
                i16::from_le_bytes([b[0], b[1]]),
                i16::from_le_bytes([b[2], b[3]]),
            ]
        }));
    }
    out
}

fn note(pitch: u8, velocity: u8, start_tick: u64, duration_ticks: u64) -> MidiNote {
    MidiNote {
        pitch,
        velocity,
        start_tick,
        duration_ticks,
    }
}

/// Chords at 120 BPM, then 150 BPM.
fn keys_mid() -> Vec<u8> {
    let mut clip = MidiClip::new(96);
    for n in [
        note(60, 40, 0, 48),
        note(64, 40, 0, 48),
        note(67, 36, 24, 72),
        note(69, 32, 96, 48),
        note(72, 32, 120, 48),
    ] {
        clip.add_note(n).unwrap();
    }
    Smf {
        format: SmfFormat::MultiTrack,
        ticks_per_quarter: 96,
        tempo: vec![
            TempoChange {
                tick: 0,
                micros_per_quarter: 500_000,
            },
            TempoChange {
                tick: 96,
                micros_per_quarter: 400_000,
            },
        ],
        tracks: vec![SmfTrack {
            name: Some("Rhodes".into()),
            channel: 0,
            clip,
        }],
    }
    .write()
    .unwrap()
}

/// A v2 project with an on-disk FLAC take, an imported `.mid` track and an
/// automated aux delay bus. Returns the project and the source frames.
fn build(registry: &CodecRegistry, dir: &Path) -> (Project, Vec<[i16; 2]>) {
    let source = source_frames();
    let path = dir.join("field_recording.mka");
    write_flac_source(registry, &path, &source);

    let mut p = Project::new_v2(t(N as i64)).unwrap();
    let report = p
        .import_flac_take(FlacTakeRequest {
            path: &path,
            stream_index: 0,
            source_range: TAKE_RANGE,
            destination: t(TAKE_AT),
            track_name: "Field Rec",
            limits: DecodeLimits::standard_4k(),
        })
        .expect("import FLAC take");
    assert_eq!(report.backend, CodecBackendId::FfmpegRoyaltyFree);
    assert_eq!(report.copied_frames, 24_000);
    let names = p.import_mid("Keys", &keys_mid()).unwrap();
    assert_eq!(names, ["Keys 1 Rhodes"]);
    p.set_strip(
        "Field Rec",
        Strip {
            pan: -0.25,
            gain: vec![
                Point {
                    tick: t(TAKE_AT).0,
                    value: 0.5,
                },
                Point {
                    tick: t(20_000).0,
                    value: 0.8,
                },
            ],
            ..Strip::default()
        },
    )
    .unwrap();
    p.set_master(MASTER_GAIN, false).unwrap();
    p.add_aux_bus(Bus {
        name: "Echo".into(),
        gain: 0.5,
        mute: false,
        delay_samples: 4_800,
        feedback: 0.4,
    })
    .unwrap();
    p.add_track_send(TrackSend::new("Field Rec", "Echo", 0.5))
        .unwrap();
    p.add_track_send(TrackSend {
        track: "Keys 1 Rhodes".into(),
        bus: "Echo".into(),
        level: 0.,
        automation: vec![
            Point { tick: 0, value: 0. },
            Point {
                tick: t(12_000).0,
                value: 1.,
            },
            Point {
                tick: t(50_000).0,
                value: 0.25,
            },
        ],
        pre_fader: true,
    })
    .unwrap();
    (p, source)
}

fn check_sha(path: &Path, expected: &str) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() > 64, "{} is too small", path.display());
    assert_eq!(&bytes[..4], b"\x1a\x45\xdf\xa3", "Matroska EBML magic");
    assert_eq!(sha256_hex(&bytes), expected, "{}", path.display());
    assert_eq!(expected.len(), 64);
}

#[test]
fn v2_project_exports_master_and_stems_losslessly_and_reimports_the_master() {
    let registry = royalty_free_registry();
    let tmp = TempDir::new("round_trip");
    let (project, source) = build(&registry, &tmp.sub("src"));
    let out = tmp.sub("out");
    let stems_dir = tmp.sub("out/stems");
    let master_path = out.join("Master.mka");

    let options = FlacExportOptions {
        chunk_frames: 777,
        ..FlacExportOptions::new(&master_path).with_stems_dir(&stems_dir)
    };
    assert!(!options.overwrite, "overwrite defaults to off");
    let report: FlacExportReport = project.export_flac_matroska(&options).expect("export");

    assert_eq!(report.backend, CodecBackendId::FfmpegRoyaltyFree);
    assert!(
        report
            .backend_version
            .as_deref()
            .is_some_and(|v| !v.is_empty()),
        "backend version {:?}",
        report.backend_version
    );
    assert_eq!(report.sample_rate, RATE);
    assert_eq!(report.channels, 2);
    assert_eq!(report.total_frames, N as u64);
    assert_eq!(report.master_path, master_path);
    let stem_names: Vec<&str> = report
        .stem_files
        .iter()
        .map(|(n, _, _)| n.as_str())
        .collect();
    assert_eq!(stem_names, ["Field Rec", "Keys 1 Rhodes", "Echo"]);
    let stem_paths: Vec<PathBuf> = report
        .stem_files
        .iter()
        .map(|(_, p, _)| p.clone())
        .collect();
    assert_eq!(
        stem_paths,
        [
            stems_dir.join("Field_Rec.mka"),
            stems_dir.join("Keys_1_Rhodes.mka"),
            stems_dir.join("Echo.mka"),
        ]
    );
    // Only the published files remain: no temporary siblings.
    assert_eq!(listing(&out), ["Master.mka", "stems"]);
    assert_eq!(
        listing(&stems_dir),
        ["Echo.mka", "Field_Rec.mka", "Keys_1_Rhodes.mka"]
    );

    // Exact SHA-256 of the bytes on disk.
    check_sha(&master_path, &report.master_sha256);
    for (_, path, sha) in &report.stem_files {
        check_sha(path, sha);
    }

    // Sample-for-sample parity with the PCM16 WAV bounce.
    let bounce = project.bounce(None).expect("bounce");
    let (rate, wav_master) = decode_pcm16_wav(&bounce.master).unwrap();
    assert_eq!(rate, RATE);
    assert_eq!(wav_master.len(), N);
    let master = decode_flac(&registry, &master_path);
    assert_eq!(master.len(), N);
    assert!(master == wav_master, "master differs from the WAV bounce");
    assert_eq!(bounce.stems.len(), report.stem_files.len());
    let mut stems = vec![];
    for ((name, wav), (export_name, path, _)) in bounce.stems.iter().zip(&report.stem_files) {
        assert_eq!(name, export_name);
        let (_, wav) = decode_pcm16_wav(wav).unwrap();
        let flac = decode_flac(&registry, path);
        assert_eq!(flac.len(), N, "{name}");
        assert!(flac == wav, "stem {name} differs from the WAV bounce");
        assert!(
            flac.iter().any(|f| *f != [0, 0]),
            "stem {name} must carry signal"
        );
        stems.push(flac);
    }
    // The FLAC take survives into its stem: silence before it, signal in it.
    assert!(stems[0][..TAKE_AT as usize].iter().all(|f| *f == [0, 0]));
    assert!(stems[2][..4_800].iter().all(|f| *f == [0, 0]), "echo delay");
    assert_eq!(source.len(), SOURCE_FRAMES);

    // Stem conservation into the master, below the limiter ceiling: each of
    // the three stems and the master carry at most half an LSB of rounding.
    let ceiling = 0.98 * 32_768.0;
    let tolerance = MASTER_GAIN * 3.0 * 0.5 + 0.5;
    let mut peak = 0_i32;
    let mut worst = 0.0_f64;
    for i in 0..N {
        for c in 0..2 {
            let sum: f64 = stems.iter().map(|s| f64::from(s[i][c])).sum();
            peak = peak.max(i32::from(master[i][c]).abs());
            worst = worst.max((f64::from(master[i][c]) - MASTER_GAIN * sum).abs());
        }
    }
    assert!(
        peak > 1_000 && f64::from(peak) < ceiling,
        "master peak {peak} must stay below the limiter ceiling"
    );
    assert!(
        worst <= tolerance,
        "stem conservation residual {worst} LSB exceeds {tolerance}"
    );

    // Re-import a sub-range of the exported master into a fresh project.
    let mut fresh = Project::new(t(25_000)).unwrap();
    let back = fresh
        .import_flac_take(FlacTakeRequest {
            path: &master_path,
            stream_index: 0,
            source_range: REIMPORT,
            destination: t(1_000),
            track_name: "Master Take",
            limits: DecodeLimits::standard_4k(),
        })
        .expect("re-import exported master");
    assert_eq!(back.backend, CodecBackendId::FfmpegRoyaltyFree);
    let len = (REIMPORT.end - REIMPORT.start) as usize;
    assert_eq!(back.copied_frames, len);
    let rebounce = fresh.bounce(None).unwrap();
    let (_, take) = decode_pcm16_wav(&rebounce.stems[0].1).unwrap();
    assert!(take[..1_000].iter().all(|f| *f == [0, 0]));
    assert!(
        take[1_000..1_000 + len] == master[REIMPORT.start as usize..REIMPORT.end as usize],
        "re-imported take must equal the exported master range bit for bit"
    );
    assert!(take[1_000 + len..].iter().all(|f| *f == [0, 0]));

    // A master-only export with a different chunk size decodes identically.
    let alone = out.join("alone.mkv");
    let single = project
        .export_flac_matroska(&FlacExportOptions::new(&alone))
        .expect("master-only export");
    assert!(single.stem_files.is_empty());
    check_sha(&alone, &single.master_sha256);
    assert!(decode_flac(&registry, &alone) == master);
}

/// A render of the reference project for the rejection cases.
fn reference_render() -> (TempDir, StemRender) {
    let registry = royalty_free_registry();
    let tmp = TempDir::new("reject");
    let (project, _) = build(&registry, &tmp.sub("src"));
    let render = project.render_bus_stems(vec![]).unwrap();
    (tmp, render)
}

fn export(
    render: &StemRender,
    master: &Path,
    stems: &Path,
) -> Result<FlacExportReport, FlacExportError> {
    export_stem_render_to_flac_matroska(
        render,
        &FlacExportOptions::new(master).with_stems_dir(stems),
    )
}

#[test]
fn bad_samples_lengths_and_names_are_rejected_before_any_file_exists() {
    let (tmp, render) = reference_render();
    let out = tmp.sub("out");
    let stems = tmp.sub("out/stems");
    let master = out.join("master.mka");
    let untouched = |what: &str| {
        assert_eq!(
            listing(&out),
            ["stems"],
            "{what}: wrote into the output dir"
        );
        assert!(listing(&stems).is_empty(), "{what}: wrote a stem");
    };

    // Just past the bounce's tolerance, in the last stem's last frames.
    let mut r = render.clone();
    r.tracks[1].1[N - 1][1] = 1.0 + 1e-9;
    match export(&r, &master, &stems) {
        Err(FlacExportError::Overload {
            stem,
            frame,
            channel,
            ..
        }) => assert_eq!((stem.as_str(), frame, channel), ("Keys 1 Rhodes", N - 1, 1)),
        other => panic!("expected overload, got {other:?}"),
    }
    untouched("overload");
    // The bounce rejects the same project-level condition.
    assert!(matches!(
        export(
            &StemRender {
                master: r.master.iter().map(|f| [f[0] - 1.5, f[1]]).collect(),
                ..render.clone()
            },
            &master,
            &stems
        ),
        Err(FlacExportError::Overload { .. })
    ));
    untouched("negative overload");

    for poison in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut r = render.clone();
        r.buses[0].1[123][0] = poison;
        assert_eq!(
            export(&r, &master, &stems),
            Err(FlacExportError::NonFinite {
                stem: "Echo".into(),
                frame: 123,
                channel: 0
            })
        );
        let mut r = render.clone();
        r.master[7][1] = poison;
        assert!(matches!(
            export(&r, &master, &stems),
            Err(FlacExportError::NonFinite {
                frame: 7,
                channel: 1,
                ..
            })
        ));
    }
    untouched("non-finite");

    let mut r = render.clone();
    r.buses[0].1.pop();
    assert_eq!(
        export(&r, &master, &stems),
        Err(FlacExportError::LengthMismatch {
            stem: "Echo".into(),
            expected: N,
            actual: N - 1
        })
    );
    untouched("length");

    // Sanitized names collide, also case-insensitively and with the master.
    let mut r = render.clone();
    r.buses[0].0 = "field/REC".into();
    assert_eq!(
        export(&r, &master, &stems),
        Err(FlacExportError::NameCollision {
            first: "Field Rec".into(),
            second: "field/REC".into(),
            file: "field_REC.mka".into()
        })
    );
    untouched("collision");
    assert!(matches!(
        export(&render, &stems.join("ECHO.mka"), &stems),
        Err(FlacExportError::NameCollision { ref second, .. }) if second == "Echo"
    ));
    untouched("master collision");

    let empty = StemRender {
        tracks: vec![],
        buses: vec![],
        master: vec![[0.0; 2]; 10],
    };
    assert_eq!(export(&empty, &master, &stems), Err(FlacExportError::Empty));
    let silent = StemRender {
        tracks: vec![("A".into(), vec![])],
        buses: vec![],
        master: vec![],
    };
    assert_eq!(
        export(&silent, &master, &stems),
        Err(FlacExportError::Empty)
    );

    for chunk_frames in [0, daw::project::MAX_FLAC_CHUNK_FRAMES + 1] {
        let options = FlacExportOptions {
            chunk_frames,
            ..FlacExportOptions::new(&master)
        };
        assert!(matches!(
            export_stem_render_to_flac_matroska(&render, &options),
            Err(FlacExportError::InvalidOptions(_))
        ));
    }
    assert!(matches!(
        export(&render, &out.join("master.wav"), &stems),
        Err(FlacExportError::InvalidOptions(_))
    ));
    assert!(matches!(
        export(&render, &out.join("missing/master.mka"), &stems),
        Err(FlacExportError::InvalidOptions(_))
    ));
    assert!(matches!(
        export(&render, &master, &out.join("missing")),
        Err(FlacExportError::InvalidOptions(_))
    ));
    assert!(matches!(
        export(&render, &stems.join("../master.mka"), &stems),
        Err(FlacExportError::UntrustedPath(_))
    ));
    untouched("options");

    // Exactly full scale is accepted like the bounce and decodes to the rails.
    let mut r = render.clone();
    r.master[0] = [1.0, -1.0];
    let report = export(&r, &master, &stems).expect("full scale export");
    let registry = royalty_free_registry();
    assert_eq!(decode_flac(&registry, &master)[0], [i16::MAX, i16::MIN]);
    assert_eq!(report.stem_files.len(), 3);
}

#[test]
fn existing_destinations_block_the_export_unless_overwrite_is_set() {
    let (tmp, render) = reference_render();
    let out = tmp.sub("out");
    let stems = tmp.sub("out/stems");
    let master = out.join("master.mka");
    let echo = stems.join("Echo.mka");
    fs::write(&echo, b"keep me").unwrap();

    assert_eq!(
        export(&render, &master, &stems),
        Err(FlacExportError::DestinationExists(echo.clone()))
    );
    assert_eq!(listing(&out), ["stems"], "master must not be written");
    assert_eq!(listing(&stems), ["Echo.mka"]);
    assert_eq!(fs::read(&echo).unwrap(), b"keep me");

    // A directory in the way is never replaced.
    let dir_in_way = stems.join("Field_Rec.mka");
    fs::create_dir(&dir_in_way).unwrap();
    let overwrite = FlacExportOptions {
        overwrite: true,
        ..FlacExportOptions::new(&master).with_stems_dir(&stems)
    };
    assert!(matches!(
        export_stem_render_to_flac_matroska(&render, &overwrite),
        Err(FlacExportError::UntrustedPath(_))
    ));
    assert_eq!(fs::read(&echo).unwrap(), b"keep me");
    fs::remove_dir(&dir_in_way).unwrap();

    let report = export_stem_render_to_flac_matroska(&render, &overwrite).expect("overwrite");
    assert_eq!(listing(&out), ["master.mka", "stems"]);
    assert_eq!(
        listing(&stems),
        ["Echo.mka", "Field_Rec.mka", "Keys_1_Rhodes.mka"]
    );
    let (_, path, sha) = &report.stem_files[2];
    assert_eq!(path, &echo);
    check_sha(&echo, sha);
    let registry = royalty_free_registry();
    let expected: Vec<[i16; 2]> = render.buses[0]
        .1
        .iter()
        .map(|f| f.map(|v| (v * 32768.).round() as i16))
        .collect();
    assert!(decode_flac(&registry, &echo) == expected);

    // Without overwrite the now-existing master blocks a second export.
    assert_eq!(
        export(&render, &master, &stems),
        Err(FlacExportError::DestinationExists(master.clone()))
    );
}

#[cfg(unix)]
#[test]
fn symlinked_destinations_and_directories_are_rejected() {
    use std::os::unix::fs::symlink;

    let (tmp, render) = reference_render();
    let out = tmp.sub("out");
    let stems = tmp.sub("out/stems");
    let victim = tmp.path.join("victim.mka");
    fs::write(&victim, b"victim").unwrap();

    // A symlinked master destination, with and without overwrite.
    let link = out.join("master.mka");
    symlink(&victim, &link).unwrap();
    for overwrite in [false, true] {
        let options = FlacExportOptions {
            overwrite,
            ..FlacExportOptions::new(&link).with_stems_dir(&stems)
        };
        assert!(matches!(
            export_stem_render_to_flac_matroska(&render, &options),
            Err(FlacExportError::UntrustedPath(_))
        ));
    }
    // A dangling symlinked stem destination.
    fs::remove_file(&link).unwrap();
    symlink(tmp.path.join("nowhere.mka"), stems.join("Echo.mka")).unwrap();
    assert!(matches!(
        export(&render, &out.join("master.mka"), &stems),
        Err(FlacExportError::UntrustedPath(_))
    ));
    fs::remove_file(stems.join("Echo.mka")).unwrap();

    // A symlinked stems directory and a symlinked ancestor of the master.
    let real = tmp.sub("real");
    let linked = out.join("linked");
    symlink(&real, &linked).unwrap();
    assert!(matches!(
        export(&render, &out.join("master.mka"), &linked),
        Err(FlacExportError::UntrustedPath(_))
    ));
    assert!(matches!(
        export(&render, &linked.join("master.mka"), &stems),
        Err(FlacExportError::UntrustedPath(_))
    ));

    assert_eq!(fs::read(&victim).unwrap(), b"victim");
    assert!(listing(&real).is_empty());
    assert!(listing(&stems).is_empty());
    assert_eq!(listing(&out), ["linked", "stems"]);
}

#[test]
fn empty_projects_are_rejected_without_writing() {
    let tmp = TempDir::new("empty");
    let out = tmp.sub("out");
    let project = Project::new_v2(t(N as i64)).unwrap();
    let options = FlacExportOptions::new(out.join("master.mka")).with_stems_dir(&out);
    assert!(matches!(
        project.export_flac_matroska(&options),
        Err(FlacExportError::Project(_))
    ));
    assert!(listing(&out).is_empty());
}

/// A project with a CLAP insert cannot render without its instance, so the
/// export fails cleanly before writing.
#[cfg(target_os = "linux")]
#[test]
fn projects_with_a_clap_insert_are_rejected_without_writing() {
    use audio_dsp::plugin::{ClapPluginInstance, resolve_clap_include_dir};
    use std::process::Command;

    let tmp = TempDir::new("clap");
    let plugin = tmp.path.join("daw_gain.so");
    let include =
        resolve_clap_include_dir().expect("staged CLAP SDK headers (stage_linux_native.py)");
    let cc = std::env::var("CC")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("cc".into());
    let res = Command::new(cc)
        .args([
            "-fPIC", "-shared", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-I",
        ])
        .arg(&include)
        .arg("-o")
        .arg(&plugin)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daw_inserts.c"))
        .output()
        .expect("run the C compiler");
    assert!(
        res.status.success(),
        "cc failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let registry = royalty_free_registry();
    let (mut project, _) = build(&registry, &tmp.sub("src"));
    project
        .push_insert(
            "Field Rec",
            ClapPluginInstance::load(&plugin).expect("load CLAP gain"),
            vec![],
        )
        .expect("push insert");
    assert!(project.has_insert());
    let out = tmp.sub("out");
    let options = FlacExportOptions::new(out.join("master.mka")).with_stems_dir(&out);
    match project.export_flac_matroska(&options) {
        Err(FlacExportError::Project(msg)) => {
            assert!(msg.contains("one instance per saved insert"), "{msg}")
        }
        other => panic!("expected a clean project error, got {other:?}"),
    }
    assert!(listing(&out).is_empty());
}
