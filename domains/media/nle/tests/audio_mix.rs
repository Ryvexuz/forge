//! Multi-track audio mixer: gain/fade sums, crossfade laws and multi-minute block mixing.

use nle::{
    AudioMixer, Fade, FadeCurve, MixClip, MixStats, MixTrack, NleTimeline, StereoF32, pcm16_to_f32,
};
use std::{collections::BTreeMap, sync::Arc};

const SR: u32 = 48_000;

fn constant(v: f32, frames: usize) -> Arc<[StereoF32]> {
    Arc::from(vec![[v, -v]; frames])
}

fn clip(track: usize, start: u64, frames: u64, source: &Arc<[StereoF32]>) -> MixClip {
    MixClip {
        track,
        start,
        source_in: 0,
        frames,
        gain_db: 0.0,
        fade_in: Fade::NONE,
        fade_out: Fade::NONE,
        source: source.clone(),
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-5
}

#[test]
fn gains_sum_exactly_across_tracks() {
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t0 = mixer.add_track(MixTrack::default()).unwrap();
    let t1 = mixer
        .add_track(MixTrack {
            gain_db: -6.0,
            mute: false,
        })
        .unwrap();
    let a = constant(0.25, 1000);
    let b = constant(0.5, 1000);
    mixer.add_clip(clip(t0, 0, 1000, &a)).unwrap();
    let mut c = clip(t1, 500, 500, &b);
    c.gain_db = -6.0;
    mixer.add_clip(c).unwrap();
    let mut out = vec![[0.0; 2]; 1000];
    let stats = mixer.mix_into(0, &mut out);
    let g = 10f32.powf(-12.0 / 20.0);
    assert!(close(out[10][0], 0.25) && close(out[10][1], -0.25));
    assert!(close(out[600][0], 0.25 + 0.5 * g));
    assert!(close(out[600][1], -0.25 - 0.5 * g));
    assert_eq!(stats.clipped, 0);
    assert_eq!(stats.non_finite, 0);
    assert!(close(stats.peak, 0.25 + 0.5 * g));

    // Muting a track removes it entirely.
    mixer
        .set_track(
            t1,
            MixTrack {
                gain_db: -6.0,
                mute: true,
            },
        )
        .unwrap();
    mixer.mix_into(0, &mut out);
    assert!(close(out[600][0], 0.25));
}

fn crossfade(curve: FadeCurve) -> Vec<StereoF32> {
    let n = 4800;
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t0 = mixer.add_track(MixTrack::default()).unwrap();
    let t1 = mixer.add_track(MixTrack::default()).unwrap();
    let a = constant(0.5, 20_000);
    let mut out_clip = clip(t0, 0, 10_000, &a);
    out_clip.fade_out = Fade::new(n, curve);
    let mut in_clip = clip(t1, 10_000 - n, 10_000, &a);
    in_clip.fade_in = Fade::new(n, curve);
    mixer.add_clip(out_clip).unwrap();
    mixer.add_clip(in_clip).unwrap();
    let mut out = vec![[0.0; 2]; mixer.duration_frames() as usize];
    let stats = mixer.mix_into(0, &mut out);
    assert_eq!(stats.non_finite, 0);
    assert_eq!(stats.clipped, 0);
    out
}

#[test]
fn linear_crossfade_of_correlated_material_is_unity_gain() {
    let out = crossfade(FadeCurve::Linear);
    // Correlated (identical) signals sum to exactly the source level throughout.
    for f in &out {
        assert!(close(f[0], 0.5), "{f:?}");
    }
}

#[test]
fn equal_power_crossfade_keeps_constant_power_and_never_clips() {
    let n = 4800u64;
    let out = crossfade(FadeCurve::EqualPower);
    let start = 10_000 - n;
    let mut max = 0f32;
    for k in 0..n {
        let x = k as f32 / n as f32;
        let gin = FadeCurve::EqualPower.gain(x);
        let gout = FadeCurve::EqualPower.gain(1.0 - x);
        // Power sum of the two gains is unity; amplitude sum peaks at sqrt(2) mid-fade.
        assert!(close(gin * gin + gout * gout, 1.0));
        let v = out[(start + k) as usize][0];
        assert!(close(v, 0.5 * (gin + gout)), "k={k} v={v}");
        max = max.max(v);
    }
    assert!(max <= 0.5 * 2f32.sqrt() + 1e-5 && max > 0.70, "{max}");
    assert!(close(out[0][0], 0.5));
    assert!(close(out[out.len() - 1][0], 0.5));
}

#[test]
fn fades_shape_single_clip_edges() {
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t = mixer.add_track(MixTrack::default()).unwrap();
    let s = constant(1.0, 100);
    let mut c = clip(t, 0, 100, &s);
    c.fade_in = Fade::new(10, FadeCurve::Linear);
    c.fade_out = Fade::new(20, FadeCurve::EqualPower);
    mixer.add_clip(c).unwrap();
    let mut out = vec![[0.0; 2]; 100];
    let stats = mixer.mix_into(0, &mut out);
    assert_eq!(out[0][0], 0.0);
    assert!(close(out[5][0], 0.5));
    assert!(close(out[50][0], 1.0));
    assert!(close(out[80][0], 1.0));
    assert!(close(
        out[90][0],
        (0.5f32 * std::f32::consts::FRAC_PI_2).sin()
    ));
    assert!(out[99][0] > 0.0 && out[99][0] < 0.1);
    assert_eq!(stats.clipped, 0);
    // 1.0 is full scale, not overload.
    assert!(close(stats.peak, 1.0));
}

#[test]
fn overload_is_reported_and_pcm_saturates() {
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t0 = mixer.add_track(MixTrack::default()).unwrap();
    let t1 = mixer.add_track(MixTrack::default()).unwrap();
    let s = constant(0.75, 10);
    mixer.add_clip(clip(t0, 0, 10, &s)).unwrap();
    mixer.add_clip(clip(t1, 0, 10, &s)).unwrap();
    let (pcm, stats) = mixer.mix_pcm16(0, 10);
    assert_eq!(stats.clipped, 20);
    assert!(close(stats.peak, 1.5));
    assert_eq!(pcm[0], [i16::MAX, -i16::MAX]);
    // Lowering the master by 6 dB brings the sum back under full scale.
    mixer.set_master_gain_db(-6.0).unwrap();
    let (_, stats) = mixer.mix_pcm16(0, 10);
    assert_eq!(stats.clipped, 0);
}

#[test]
fn invalid_clips_and_gains_are_rejected() {
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t = mixer.add_track(MixTrack::default()).unwrap();
    let s = constant(0.1, 100);
    let mut c = clip(t, 0, 101, &s);
    assert!(mixer.add_clip(c.clone()).is_err());
    c.frames = 50;
    c.fade_in = Fade::new(30, FadeCurve::Linear);
    c.fade_out = Fade::new(30, FadeCurve::Linear);
    assert!(mixer.add_clip(c.clone()).is_err());
    c.fade_out = Fade::NONE;
    c.gain_db = f32::NAN;
    assert!(mixer.add_clip(c.clone()).is_err());
    c.gain_db = 0.0;
    c.track = 7;
    assert!(mixer.add_clip(c.clone()).is_err());
    let bad: Arc<[StereoF32]> = Arc::from(vec![[f32::INFINITY, 0.0]; 10]);
    assert!(mixer.add_clip(clip(t, 0, 10, &bad)).is_err());
    assert!(mixer.set_master_gain_db(30.0).is_err());
    assert!(AudioMixer::new(1000).is_err());
}

#[test]
fn overflowing_fade_lengths_are_rejected_not_wrapped() {
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t = mixer.add_track(MixTrack::default()).unwrap();
    let s = constant(0.1, 100);
    // u64::MAX + 1 wraps to 0 and would slip past an unchecked sum.
    let mut c = clip(t, 0, 100, &s);
    c.fade_in = Fade::new(u64::MAX, FadeCurve::Linear);
    c.fade_out = Fade::new(1, FadeCurve::Linear);
    assert_eq!(
        mixer.add_clip(c.clone()).unwrap_err(),
        "fades longer than clip"
    );
    c.fade_in = Fade::new(1, FadeCurve::Linear);
    c.fade_out = Fade::new(u64::MAX, FadeCurve::Linear);
    assert_eq!(mixer.add_clip(c), Err("fades longer than clip".to_string()));
    assert_eq!(mixer.duration_frames(), 0);
}

#[test]
fn mixing_a_block_at_the_end_of_the_clock_does_not_overflow() {
    let mut mixer = AudioMixer::new(SR).unwrap();
    let t = mixer.add_track(MixTrack::default()).unwrap();
    let s = constant(0.5, 10);
    mixer.add_clip(clip(t, 0, 10, &s)).unwrap();
    let mut out = vec![[1.0; 2]; 16];
    let stats = mixer.mix_into(u64::MAX - 4, &mut out);
    assert!(out.iter().flatten().all(|v| *v == 0.0));
    assert_eq!(stats.frames, 16);
    assert_eq!(stats.non_finite, 0);
}

#[test]
fn five_minute_timeline_mix_in_blocks_has_no_nan_or_clipping() {
    // 48 kHz-aligned timeline clock: 48,000 ticks per second at 24 fps.
    let tps = 48_000u64;
    let mut edit = NleTimeline::new(tps, 24, 8, 64);
    let a1 = edit.add_track("A1").unwrap();
    let a2 = edit.add_track("A2").unwrap();
    let a3 = edit.add_track("A3").unwrap();
    let minutes = 5u64;
    let total = minutes * 60 * u64::from(SR);
    // Three tonal sources from PCM16, staggered so crossfades happen on alternate tracks.
    let tone = |hz: f32, amp: f32, secs: u64| -> Arc<[StereoF32]> {
        let pcm: Vec<[i16; 2]> = (0..secs * u64::from(SR))
            .map(|i| {
                let v = (2.0 * std::f32::consts::PI * hz * i as f32 / SR as f32).sin() * amp;
                let s = (v * 32_767.0).round() as i16;
                [s, s / 2]
            })
            .collect();
        Arc::from(pcm16_to_f32(&pcm))
    };
    let mut sources = BTreeMap::new();
    sources.insert(1, tone(220.0, 0.3, 70));
    sources.insert(2, tone(330.0, 0.3, 70));
    sources.insert(3, tone(55.0, 0.2, 310));
    let mut fades = BTreeMap::new();
    let mut gains = BTreeMap::new();
    let seg = 60 * tps;
    let over = 2 * tps;
    let mut at = 0;
    let mut i = 0;
    while at < total {
        let (track, asset) = if i % 2 == 0 { (a1, 1) } else { (a2, 2) };
        let len = seg.min(total - at + over);
        let id = edit.add_clip(track, asset, at, len, 0, 70 * tps).unwrap();
        fades.insert(
            id,
            (
                Fade::new(
                    if i == 0 { 0 } else { 2 * u64::from(SR) },
                    FadeCurve::EqualPower,
                ),
                Fade::new(2 * u64::from(SR), FadeCurve::EqualPower),
            ),
        );
        gains.insert(id, -1.0);
        at += seg - over;
        i += 1;
    }
    let bed = edit.add_clip(a3, 3, 0, total, 0, 310 * tps).unwrap();
    fades.insert(
        bed,
        (
            Fade::new(u64::from(SR), FadeCurve::Linear),
            Fade::new(u64::from(SR), FadeCurve::Linear),
        ),
    );
    let mixer = AudioMixer::from_timeline(&edit, SR, &sources, &fades, &gains).unwrap();
    assert_eq!(mixer.tracks().len(), 3);
    assert!(mixer.duration_frames() >= total);

    let mut stats = MixStats::default();
    let mut block = vec![[0.0f32; 2]; 4096];
    let mut start = 0;
    let mut energy_by_minute = [0f64; 5];
    while start < total {
        let s = mixer.mix_into(start, &mut block);
        stats.merge(s);
        for (k, f) in block.iter().enumerate() {
            let t = start + k as u64;
            if t < total {
                energy_by_minute[(t / (60 * u64::from(SR))) as usize] += f64::from(f[0] * f[0]);
            }
        }
        start += block.len() as u64;
    }
    assert_eq!(stats.non_finite, 0);
    assert_eq!(stats.clipped, 0);
    assert!(stats.peak > 0.3 && stats.peak <= 1.0, "{stats:?}");
    // Every minute carries signal; nothing drops out between crossfaded clips.
    assert!(
        energy_by_minute.iter().all(|&e| e > 1000.0),
        "{energy_by_minute:?}"
    );

    // Unaligned clips and unbound assets are rejected.
    let mut bad = NleTimeline::new(tps * 7, 24, 2, 4);
    let t = bad.add_track("A1").unwrap();
    bad.add_clip(t, 1, 1, 7 * 70 * tps - 1, 0, 7 * 70 * tps)
        .unwrap();
    assert!(AudioMixer::from_timeline(&bad, SR, &sources, &fades, &gains).is_err());
    let mut unbound = NleTimeline::new(tps, 24, 2, 4);
    let t = unbound.add_track("A1").unwrap();
    unbound.add_clip(t, 9, 0, tps, 0, tps).unwrap();
    assert!(AudioMixer::from_timeline(&unbound, SR, &sources, &fades, &gains).is_err());
}

#[test]
fn trimmed_source_keeps_absolute_time_without_loading_its_prefix() {
    let mut edit = NleTimeline::new(u64::from(SR), 24, 2, 4);
    let track = edit.add_track_kind("A1", nle::TrackKind::Audio).unwrap();
    let hour = u64::from(SR) * 3600;
    edit.add_clip(track, 7, 100, 4, hour + 2, hour + 6).unwrap();
    let windows = |first, len| {
        AudioMixer::from_timeline_windows(
            &edit,
            SR,
            &BTreeMap::from([(7, constant(0.25, len))]),
            &BTreeMap::from([(7, first)]),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
    };
    let mut mixer = windows(hour, 6).unwrap();
    assert_eq!(mixer.clips()[0].source_in, 2);
    assert_eq!(mixer.clips()[0].source.len(), 6);
    assert_eq!(
        mixer.timeline_spans().collect::<Vec<_>>(),
        [(100, hour + 2, 4)]
    );
    let tail = constant(0.5, 8);
    mixer.add_clip(clip(0, 104, 8, &tail)).unwrap();
    assert_eq!(
        mixer.clone().timeline_spans().collect::<Vec<_>>(),
        [(100, hour + 2, 4), (104, 0, 8)]
    );
    let samples = mixer.mix_pcm16(99, 14).0;
    assert_eq!(samples[0], [0, 0]);
    assert_eq!(samples[4], [8192, -8192]);
    assert_eq!(samples[5], [16384, -16384]);
    assert_eq!(samples[13], [0, 0]);
    assert!(windows(hour, 5).is_err());
    assert!(windows(hour + 3, 3).is_err());
    assert!(windows(u64::MAX, 6).is_err());
    assert!(
        AudioMixer::from_timeline(
            &edit,
            SR,
            &BTreeMap::from([(7, constant(0.25, 6))]),
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .is_err()
    );
}
