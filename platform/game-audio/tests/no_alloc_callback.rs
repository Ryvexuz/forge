//! Counting-allocator verification proving ZERO heap allocations and ZERO heap deallocations
//! occur inside [`Mixer::render_block`] under a full 128-voice workload (plays, sample-accurate
//! starts, voice stealing, stops, bus changes, ducking, reverb, limiter, marker firing, and
//! resource retirement).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use game_audio::{
    AudioEvent, AudioLimits, BusEffectSpec, BusId, Command, ConcurrencyGroupConfig,
    ConcurrencyGroupId, ConcurrencyRule, ConvolutionReverbConfig, DistanceModel, DuckingConfig,
    LimiterConfig, Listener, ListenerOutputMode, LoopRegion, Mixer, MixerConfig, OcclusionResult,
    PlayParams, PreparedIr, ReverbParams, SoundData, Source3D, SpeakerLayout, SubmixGraphDesc,
    VirtualizeMode, VoiceId, VoicePriority, spsc_queue,
};

struct CountingAllocator;

thread_local! {
    static TRACK_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

static CALLBACK_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static CALLBACK_DEALLOCS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: Delegates directly to `System` while incrementing atomic counters when tracking is enabled.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK_THIS_THREAD.with(Cell::get) {
            CALLBACK_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if TRACK_THIS_THREAD.with(Cell::get) {
            CALLBACK_DEALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Forwarded unchanged to the system allocator.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[test]
fn audio_callback_never_allocates_or_deallocates() {
    let sr = 48_000u32;
    let frames = 256usize;

    // Build clips on the game thread before entering the real-time region.
    let mut clip_raw = SoundData::from_interleaved_f32(
        (0..2_048)
            .map(|i| 0.2 * (TAU * 440.0 * (i as f32) / (sr as f32)).sin())
            .collect(),
        sr,
        1,
        &AudioLimits::for_memory(),
    )
    .unwrap();
    clip_raw.add_marker(7, 100, "beat").unwrap();
    let clip = clip_raw.into_shared();

    let short_clip = SoundData::from_interleaved_f32(
        (0..300)
            .map(|i| 0.3 * (TAU * 880.0 * (i as f32) / (sr as f32)).sin())
            .collect(),
        sr,
        1,
        &AudioLimits::for_memory(),
    )
    .unwrap()
    .into_shared();

    let (mut cmd_tx, cmd_rx) = spsc_queue(2_048);
    let (retire_tx, mut retire_rx) = spsc_queue(2_048);
    let (event_tx, mut event_rx) = spsc_queue(2_048);

    let mut graph = SubmixGraphDesc::default_five_bus();
    let custom_bus = graph.add_bus("sfx_sub", BusId::Effects).unwrap();
    graph
        .add_effect(
            custom_bus,
            BusEffectSpec::Compressor {
                threshold_db: -12.0,
                ratio: 3.0,
                attack_ms: 5.0,
                release_ms: 40.0,
                makeup_db: 0.0,
            },
        )
        .unwrap();

    let config = MixerConfig {
        sample_rate: sr,
        layout: SpeakerLayout::Stereo,
        max_voices: 128,
        max_virtual_voices: 256,
        max_block_frames: 512,
        ducking: DuckingConfig::default(),
        reverb: ReverbParams::default(),
        limiter: LimiterConfig::default(),
        submix_graph: Some(graph),
        ..MixerConfig::default()
    };
    let mut mixer = Mixer::new(config, cmd_rx, retire_tx, event_tx);

    // Configure a concurrency group and also queue 24 out-of-range virtualized looping voices.
    cmd_tx
        .try_push(Command::SetConcurrencyGroup {
            group: ConcurrencyGroupId(1),
            config: ConcurrencyGroupConfig::new(8, ConcurrencyRule::StopOldest),
        })
        .ok()
        .unwrap();
    for i in 0..24u64 {
        let mut p = PlayParams::new(VoiceId(10_000 + i));
        p.bus = custom_bus;
        p.loop_region = LoopRegion::new(0, 1_024);
        p.virtualize = Some(VirtualizeMode::PlayWhenSilent);
        p.spatial = Some(Source3D {
            position: [0.0, 0.0, -50.0],
            distance_model: DistanceModel::Linear {
                ref_distance: 1.0,
                max_distance: 10.0,
            },
            ..Source3D::default()
        });
        cmd_tx
            .try_push(Command::PlayMemory {
                params: p,
                data: Arc::clone(&clip),
            })
            .ok()
            .unwrap();
    }

    // Queue 136 voices (128 fill all slots + 8 trigger voice stealing!), plus bus & listener edits.
    for i in 0..136u64 {
        let mut p = PlayParams::new(VoiceId(i + 1));
        p.bus = match i % 4 {
            0 => BusId::Effects,
            1 => BusId::Music,
            2 => BusId::Voice,
            _ => BusId::Interface,
        };
        p.priority = VoicePriority((i % 100) as u8);
        p.pitch = 0.8 + ((i % 7) as f32) * 0.1;
        p.start_frame = (i % 64) * 2;
        p.reverb_send = 0.25;
        p.spatial = Some(Source3D {
            position: [(i as f32) - 64.0, 0.0, -5.0],
            velocity: [10.0, 0.0, 0.0],
            distance_model: DistanceModel::default(),
            ..Source3D::default()
        });
        if i % 3 == 0 {
            p.loop_region = LoopRegion::new(0, 1_024);
            p.copy_markers_from(&clip);
            cmd_tx
                .try_push(Command::PlayMemory {
                    params: p,
                    data: Arc::clone(&clip),
                })
                .ok()
                .unwrap();
        } else {
            // Short non-looping voices that finish and must retire without deallocating on RT thread!
            cmd_tx
                .try_push(Command::PlayMemory {
                    params: p,
                    data: Arc::clone(&short_clip),
                })
                .ok()
                .unwrap();
        }
    }

    // Queue live parameter updates, headphone HRTF mode, bus changes, and stops.
    cmd_tx
        .try_push(Command::SetListener(Listener {
            position: [1.0, 0.0, 0.0],
            velocity: [2.0, 0.0, 0.0],
            output_mode: ListenerOutputMode::Headphones,
            ..Listener::default()
        }))
        .ok()
        .unwrap();
    cmd_tx
        .try_push(Command::SetBusLowPass {
            bus: BusId::Music,
            cutoff_hz: Some(1_200.0),
        })
        .ok()
        .unwrap();
    cmd_tx
        .try_push(Command::SetBusVolume {
            bus: BusId::Effects,
            volume: 0.7,
            fade_frames: Some(128),
        })
        .ok()
        .unwrap();
    cmd_tx
        .try_push(Command::SetVoiceOcclusion {
            voice_id: VoiceId(130),
            occlusion: OcclusionResult::from_factor(0.8, -10.0, 800.0),
        })
        .ok()
        .unwrap();
    cmd_tx
        .try_push(Command::StopVoice {
            voice_id: VoiceId(131),
            fade_frames: Some(128),
        })
        .ok()
        .unwrap();

    // Drop our local Arcs so that the mixer's copies are the ONLY remaining strong references!
    // If the mixer accidentally drops an Arc on the audio thread instead of pushing to `retire_tx`,
    // `CALLBACK_DEALLOCS` will immediately become non-zero!
    drop(clip);
    drop(short_clip);

    let mut out = vec![0.0_f32; frames * 2];

    // Enter strict zero-alloc / zero-dealloc audio callback region.
    CALLBACK_ALLOCS.store(0, Ordering::SeqCst);
    CALLBACK_DEALLOCS.store(0, Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|t| t.set(true));

    for _ in 0..16 {
        let n = mixer.render_block(&mut out);
        assert_eq!(n, frames);
    }

    TRACK_THIS_THREAD.with(|t| t.set(false));

    let allocs = CALLBACK_ALLOCS.load(Ordering::SeqCst);
    let deallocs = CALLBACK_DEALLOCS.load(Ordering::SeqCst);
    assert_eq!(
        allocs, 0,
        "audio callback performed {allocs} heap allocations (must be 0)"
    );
    assert_eq!(
        deallocs, 0,
        "audio callback performed {deallocs} heap deallocations (must be 0)"
    );

    // Verify work actually happened: events fired and finished/stolen voices were retired off-thread.
    let mut retired = 0usize;
    while let Some(res) = retire_rx.try_pop() {
        drop(res);
        retired += 1;
    }
    assert!(
        retired > 50,
        "expected finished & stolen sounds to be retired to game thread, got {retired}"
    );

    let mut saw_marker = false;
    let mut saw_steal = false;
    let mut saw_finish = false;
    while let Some(ev) = event_rx.try_pop() {
        match ev {
            AudioEvent::MarkerPassed { .. } => saw_marker = true,
            AudioEvent::VoiceStolen { .. } => saw_steal = true,
            AudioEvent::VoiceFinished { .. } => saw_finish = true,
            AudioEvent::VoiceRejected { .. }
            | AudioEvent::VoiceVirtualized { .. }
            | AudioEvent::VoiceRealized { .. } => {}
        }
    }
    assert!(saw_marker && saw_steal && saw_finish);
}

#[test]
fn audio_callback_never_deallocates_when_retire_queue_is_full() {
    let sr = 48_000u32;
    let frames = 256usize;

    // Deliberately tiny retire queue (capacity 16) that the control thread NEVER drains during the
    // callback loop, while pushing 192 rejected plays (> retire queue + any small holding buffer)
    // whose ONLY remaining `Arc<SoundData>` references are held by the command queue / mixer!
    let (mut cmd_tx, cmd_rx) = spsc_queue(512);
    let (retire_tx, mut retire_rx) = spsc_queue(16);
    let (event_tx, _event_rx) = spsc_queue(512);

    let config = MixerConfig {
        sample_rate: sr,
        layout: SpeakerLayout::Stereo,
        max_voices: 128,
        max_virtual_voices: 16,
        max_block_frames: 256,
        ..MixerConfig::default()
    };
    let mut mixer = Mixer::new(config, cmd_rx, retire_tx, event_tx);

    // 1. Concurrency RejectNew(1) path: first voice plays, next 96 unique clips get rejected.
    let g_rej = ConcurrencyGroupId(1);
    cmd_tx
        .try_push(Command::SetConcurrencyGroup {
            group: g_rej,
            config: ConcurrencyGroupConfig::new(1, ConcurrencyRule::RejectNew),
        })
        .ok()
        .unwrap();

    for i in 0..97u64 {
        let unique_clip =
            SoundData::from_interleaved_f32(vec![0.1_f32; 512], sr, 1, &AudioLimits::for_memory())
                .unwrap()
                .into_shared();
        let mut p = PlayParams::new(VoiceId(1 + i));
        p.concurrency_group = Some(g_rej);
        p.priority = VoicePriority(250);
        // Move `unique_clip` directly so the mixer/queue holds the sole strong Arc reference!
        cmd_tx
            .try_push(Command::PlayMemory {
                params: p,
                data: unique_clip,
            })
            .ok()
            .unwrap();
    }

    // 2. Priority-rejection path: fill remaining 127 real slots with priority 250, then send 96
    // unique priority-1 clips that cannot steal any slot.
    let blocker_clip =
        SoundData::from_interleaved_f32(vec![0.0_f32; 4_800], sr, 1, &AudioLimits::for_memory())
            .unwrap()
            .into_shared();
    for i in 0..127u64 {
        let mut p = PlayParams::new(VoiceId(1_000 + i));
        p.priority = VoicePriority(250);
        p.loop_region = LoopRegion::new(0, 4_800);
        cmd_tx
            .try_push(Command::PlayMemory {
                params: p,
                data: Arc::clone(&blocker_clip),
            })
            .ok()
            .unwrap();
    }
    drop(blocker_clip);

    for i in 0..96u64 {
        let unique_clip =
            SoundData::from_interleaved_f32(vec![0.1_f32; 512], sr, 1, &AudioLimits::for_memory())
                .unwrap()
                .into_shared();
        let mut p = PlayParams::new(VoiceId(2_000 + i));
        p.priority = VoicePriority(1);
        cmd_tx
            .try_push(Command::PlayMemory {
                params: p,
                data: unique_clip,
            })
            .ok()
            .unwrap();
    }

    let mut out = vec![0.0_f32; frames * 2];

    // Never drain `retire_rx`! Every callback must execute with 0 allocations AND 0 deallocations.
    CALLBACK_ALLOCS.store(0, Ordering::SeqCst);
    CALLBACK_DEALLOCS.store(0, Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|t| t.set(true));

    for _ in 0..32 {
        let n = mixer.render_block(&mut out);
        assert_eq!(n, frames);
    }

    TRACK_THIS_THREAD.with(|t| t.set(false));

    let allocs = CALLBACK_ALLOCS.load(Ordering::SeqCst);
    let deallocs = CALLBACK_DEALLOCS.load(Ordering::SeqCst);
    assert_eq!(
        allocs, 0,
        "callback allocated {allocs} times with full retire queue"
    );
    assert_eq!(
        deallocs, 0,
        "callback deallocated {deallocs} times when retire queue was full (must be 0)"
    );

    // Now simulate control thread draining retired resources and verify deferred commands finish
    // cleanly without losing track or deallocating on the audio thread.
    let mut total_reclaimed = 0usize;
    for _ in 0..32 {
        while let Some(r) = retire_rx.try_pop() {
            drop(r);
            total_reclaimed += 1;
        }
        TRACK_THIS_THREAD.with(|t| t.set(true));
        let _ = mixer.render_block(&mut out);
        TRACK_THIS_THREAD.with(|t| t.set(false));
    }
    while let Some(r) = retire_rx.try_pop() {
        drop(r);
        total_reclaimed += 1;
    }
    assert_eq!(CALLBACK_ALLOCS.load(Ordering::SeqCst), 0);
    assert_eq!(CALLBACK_DEALLOCS.load(Ordering::SeqCst), 0);
    assert!(
        total_reclaimed >= 192,
        "expected all 192 rejected clips to retire off-thread once drained, got {total_reclaimed}"
    );
}

#[test]
fn audio_callback_never_allocates_with_partitioned_convolution_reverb() {
    let sr = 48_000u32;
    let frames = 256usize;

    let clip = SoundData::from_interleaved_f32(
        (0..2_048)
            .map(|i| 0.2 * (TAU * 440.0 * (i as f32) / (sr as f32)).sin())
            .collect(),
        sr,
        1,
        &AudioLimits::for_memory(),
    )
    .unwrap()
    .into_shared();

    let ir1 = PreparedIr::from_true_stereo(
        &vec![0.01_f32; 16_384],
        &vec![0.005_f32; 16_384],
        &vec![-0.005_f32; 16_384],
        &vec![0.01_f32; 16_384],
        sr,
    )
    .unwrap();
    let ir2 = PreparedIr::from_mono(&vec![-0.01_f32; 16_384], sr).unwrap();

    let (mut cmd_tx, cmd_rx) = spsc_queue(64);
    let (retire_tx, mut retire_rx) = spsc_queue(64);
    let (event_tx, _event_rx) = spsc_queue(64);

    let config = MixerConfig {
        sample_rate: sr,
        layout: SpeakerLayout::Stereo,
        max_voices: 128,
        max_virtual_voices: 16,
        max_block_frames: 256,
        hdr: game_audio::HdrConfig {
            enabled: true,
            ..game_audio::HdrConfig::default()
        },
        convolution_reverb: Some(ConvolutionReverbConfig {
            max_ir_frames: 32_768,
            wet_level: 0.8,
            default_blend_frames: 512,
        }),
        ..MixerConfig::default()
    };
    let mut mixer = Mixer::new(config, cmd_rx, retire_tx, event_tx);

    let mut p = PlayParams::new(VoiceId(1));
    p.loop_region = LoopRegion::new(0, 2_048);
    p.reverb_send = 0.8;
    p.hdr_loudness_db = 12.0;
    p.modulation = game_audio::VoiceModConfig {
        lfo: Some(game_audio::VoiceLfo {
            waveform: game_audio::LfoWaveform::Sine,
            rate_hz: 6.0,
            depth: 0.3,
            target: game_audio::VoiceModTarget::Gain,
        }),
        envelope: Some(game_audio::VoiceEnvelope {
            attack_ms: 10.0,
            decay_ms: 20.0,
            sustain: 0.7,
            release_ms: 30.0,
            depth: 1.0,
            target: game_audio::VoiceModTarget::Gain,
        }),
    };
    cmd_tx
        .try_push(Command::PlayMemory {
            params: p,
            data: clip,
        })
        .ok()
        .unwrap();
    cmd_tx
        .try_push(Command::SetConvolutionIr {
            ir: Some(ir1),
            blend_frames: Some(512),
        })
        .ok()
        .unwrap();

    let mut out = vec![0.0_f32; frames * 2];

    CALLBACK_ALLOCS.store(0, Ordering::SeqCst);
    CALLBACK_DEALLOCS.store(0, Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|t| t.set(true));

    for _ in 0..24 {
        assert_eq!(mixer.render_block(&mut out), frames);
    }

    // Queue a zone IR swap (moving the sole remaining Arc<PreparedIr> for ir2 into cmd_tx).
    TRACK_THIS_THREAD.with(|t| t.set(false));
    cmd_tx
        .try_push(Command::SetConvolutionIr {
            ir: Some(ir2),
            blend_frames: Some(512),
        })
        .ok()
        .unwrap();
    cmd_tx
        .try_push(Command::SetConvolutionIr {
            ir: None,
            blend_frames: Some(512),
        })
        .ok()
        .unwrap();
    TRACK_THIS_THREAD.with(|t| t.set(true));

    for _ in 0..24 {
        assert_eq!(mixer.render_block(&mut out), frames);
    }

    TRACK_THIS_THREAD.with(|t| t.set(false));

    assert_eq!(CALLBACK_ALLOCS.load(Ordering::SeqCst), 0);
    assert_eq!(CALLBACK_DEALLOCS.load(Ordering::SeqCst), 0);

    let mut retired_irs = 0usize;
    while let Some(res) = retire_rx.try_pop() {
        if matches!(res, game_audio::RetiredResource::ConvolutionIr(_)) {
            retired_irs += 1;
        }
        drop(res);
    }
    assert!(
        retired_irs >= 1,
        "expected replaced PreparedIr to retire off-thread, got {retired_irs}"
    );
}
