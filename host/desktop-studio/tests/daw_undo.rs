//! Integration tests for W17-H bounded DAW undo/redo covering:
//! - Bit-exact bounce restoration across takes, clips, MIDI tracks, channel strips, and master
//! - Zero-copy `Arc` audio sample buffer sharing across edit steps and history entries
//! - Hard memory budget enforcement, unique buffer deduplication, and eviction invariants
//! - Bounded step capacity, undo groups, save-point dirty tracking, and `.daw` load/save resets
//! - Seamless `document_undo.rs` routing & active-studio isolation (never touching AudioPattern/Terrain)

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use daw::project::{Note, Point, Strip};
use daw::{MidiClip, MidiNote, decode_pcm16_wav};
use desktop_studio::DesktopStudioApp;
use desktop_studio::daw_workspace::{
    AudioSampleBuffer, DAW_SAMPLE_RATE, DEFAULT_DAW_UNDO_CAPACITY,
    DEFAULT_DAW_UNDO_MEMORY_BUDGET_BYTES, DawAction, DawWorkspace, samples_to_time,
    seconds_to_time,
};
use desktop_studio::document_undo::{AudioPatternEdit, DocumentKind, SimEdit, UndoDispatchOutcome};
use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::studio_shell::StudioId;
use live_link::level::LevelEntityKind;
use mediaio::wav::encode_pcm16_stereo_wav_bytes;
use timeline::time::Time;

const RATE: usize = DAW_SAMPLE_RATE as usize;

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "forge-w17h-daw-undo-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sine_frames(hz: f64, frames: usize, amp: f64) -> Vec<[i16; 2]> {
    (0..frames)
        .map(|n| {
            let phase = std::f64::consts::TAU * hz * n as f64 / RATE as f64;
            let l = (phase.sin() * amp * 32_768.0)
                .round()
                .clamp(-32_768.0, 32_767.0) as i16;
            let r = ((phase * 1.5).sin() * amp * 0.75 * 32_768.0)
                .round()
                .clamp(-32_768.0, 32_767.0) as i16;
            [l, r]
        })
        .collect()
}

fn make_midi_clip(pitches: &[u8]) -> MidiClip {
    let mut clip = MidiClip::new(480);
    for (idx, &pitch) in pitches.iter().enumerate() {
        clip.add_note(MidiNote {
            pitch,
            velocity: 96,
            start_tick: idx as u64 * 240,
            duration_ticks: 200,
        })
        .unwrap();
    }
    clip
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct BounceSnapshot {
    master_wav: Vec<u8>,
    master_pcm: Vec<[i16; 2]>,
    stems: Vec<(String, Vec<u8>, Vec<[i16; 2]>)>,
    daw_bytes: Vec<u8>,
}

fn capture_bounce(ws: &mut DawWorkspace) -> BounceSnapshot {
    let daw_bytes = ws.save_daw_bytes().expect("save daw bytes");
    let bounce = ws.bounce().expect("bounce daw");
    let (sr, master_pcm) = decode_pcm16_wav(&bounce.master).expect("decode master wav");
    assert_eq!(sr, DAW_SAMPLE_RATE);
    let stems = bounce
        .stems
        .iter()
        .map(|(name, wav)| {
            let (ssr, pcm) = decode_pcm16_wav(wav).expect("decode stem wav");
            assert_eq!(ssr, DAW_SAMPLE_RATE);
            (name.clone(), wav.clone(), pcm)
        })
        .collect();
    BounceSnapshot {
        master_wav: bounce.master.clone(),
        master_pcm,
        stems,
        daw_bytes,
    }
}

// ---------------------------------------------------------------------------
// 1. Bit-exact bounce restoration across takes, clips, MIDI, strips & master
// ---------------------------------------------------------------------------

#[test]
fn undo_redo_restores_bit_exact_bounce_across_takes_clips_and_strips() {
    let mut ws = DawWorkspace::new(2.0).unwrap();
    assert!(!ws.can_undo());
    assert!(!ws.can_redo());
    assert!(!ws.dirty());

    // Step 1: Record audio take "Drums" (1.0 s).
    let drums = sine_frames(110.0, RATE, 0.30);
    ws.record_audio_take("Drums", Time(0), &drums).unwrap();
    let snap_1 = capture_bounce(&mut ws);

    // Step 2: Import WAV take "Lead" starting at 1.5 s for 1.0 s -> auto-extends song to 2.5 s.
    let lead = sine_frames(440.0, RATE, 0.25);
    let lead_wav = encode_pcm16_stereo_wav_bytes(DAW_SAMPLE_RATE, lead.as_flattened());
    let report = ws
        .import_wav_take("Lead", seconds_to_time(1.5).unwrap(), &lead_wav)
        .unwrap();
    assert!(report.extended_song);
    assert_eq!(ws.duration(), seconds_to_time(2.5).unwrap());
    let snap_2 = capture_bounce(&mut ws);
    assert_ne!(snap_2.master_pcm, snap_1.master_pcm);

    // Step 3: Place/trim "Drums" (shift start + trim source_in and length).
    ws.place_take(
        "Drums",
        samples_to_time(4_800).unwrap(),
        samples_to_time(2_400).unwrap(),
        samples_to_time(RATE as i64 - 4_800).unwrap(),
    )
    .unwrap();
    let snap_3 = capture_bounce(&mut ws);
    assert_ne!(snap_3.master_pcm, snap_2.master_pcm);

    // Step 4: Punch into "Drums" visible interval.
    let punch_audio = sine_frames(880.0, 4_800, 0.35);
    ws.punch_take("Drums", samples_to_time(9_600).unwrap(), &punch_audio)
        .unwrap();
    let snap_4 = capture_bounce(&mut ws);
    assert_ne!(snap_4.master_pcm, snap_3.master_pcm);

    // Step 5: Add MIDI clip "Keys".
    let clip_a = make_midi_clip(&[60, 64, 67, 72]);
    ws.add_midi_clip("Keys", &clip_a, 120.0).unwrap();
    let snap_5 = capture_bounce(&mut ws);
    assert_ne!(snap_5.master_pcm, snap_4.master_pcm);

    // Step 6: Edit MIDI notes on "Keys".
    let clip_b = make_midi_clip(&[62, 65, 69, 74]);
    ws.set_midi_clip("Keys", &clip_b, 120.0).unwrap();
    let snap_6 = capture_bounce(&mut ws);
    assert_ne!(snap_6.master_pcm, snap_5.master_pcm);

    // Step 7: Edit channel strip on "Drums" (pan + gain automation + delay send).
    let custom_strip = Strip {
        pan: -0.45,
        mute: false,
        gain: vec![
            Point {
                tick: 0,
                value: 0.6,
            },
            Point {
                tick: samples_to_time(RATE as i64).unwrap().0,
                value: 1.2,
            },
        ],
        send: vec![Point {
            tick: 0,
            value: 0.25,
        }],
        delay_samples: 2_400,
        feedback: 0.3,
    };
    ws.set_strip("Drums", custom_strip.clone()).unwrap();
    let snap_7 = capture_bounce(&mut ws);
    assert_ne!(snap_7.master_pcm, snap_6.master_pcm);

    // Step 8: Mute "Lead" channel strip.
    ws.set_strip_mute("Lead", true).unwrap();
    let snap_8 = capture_bounce(&mut ws);
    assert_ne!(snap_8.master_pcm, snap_7.master_pcm);

    // Step 9: Adjust master gain.
    ws.set_master(0.75, false).unwrap();
    let snap_9 = capture_bounce(&mut ws);
    assert_ne!(snap_9.master_pcm, snap_8.master_pcm);

    // Step 10: Remove audio take "Lead".
    ws.remove_take("Lead").unwrap();
    assert_eq!(ws.track_names(), vec!["Drums", "Keys"]);
    let snap_10 = capture_bounce(&mut ws);
    assert_ne!(snap_10.stems.len(), snap_9.stems.len());

    // Step 11: Remove MIDI track "Keys".
    ws.remove_midi_track("Keys").unwrap();
    assert_eq!(ws.track_names(), vec!["Drums"]);
    let snap_11 = capture_bounce(&mut ws);

    let snapshots = [
        snap_1, snap_2, snap_3, snap_4, snap_5, snap_6, snap_7, snap_8, snap_9, snap_10, snap_11,
    ];
    assert_eq!(ws.undo_len(), snapshots.len());

    // Undo step by step from snap_11 down to snap_1 and verify bit-exact bounces at every step!
    for idx in (0..snapshots.len() - 1).rev() {
        assert!(ws.undo().unwrap(), "undo to step {}", idx + 1);
        assert!(
            ws.last_bounce().is_none(),
            "undo must invalidate stale bounce cache"
        );
        let got = capture_bounce(&mut ws);
        assert_eq!(
            got,
            snapshots[idx],
            "bounce mismatch after undoing to step {}",
            idx + 1
        );
    }

    // One more undo removes the very first take -> back to blank 2.0 s song and clean!
    assert!(ws.undo().unwrap());
    assert!(ws.track_names().is_empty());
    assert_eq!(ws.duration(), seconds_to_time(2.0).unwrap());
    assert!(!ws.can_undo());
    assert!(!ws.dirty());
    assert!(!ws.undo().unwrap());

    // Redo all 11 steps and verify bit-exact bounces at EVERY step forward!
    for (idx, expected) in snapshots.iter().enumerate() {
        assert!(ws.redo().unwrap(), "redo to step {}", idx + 1);
        assert!(
            ws.last_bounce().is_none(),
            "redo must invalidate stale bounce cache"
        );
        let got = capture_bounce(&mut ws);
        assert_eq!(
            got,
            *expected,
            "bounce mismatch after redoing to step {}",
            idx + 1
        );
    }
    assert!(!ws.can_redo());
    assert!(!ws.redo().unwrap());
}

// ---------------------------------------------------------------------------
// 2. Shared `Arc` audio sample buffers — NOT deep-copied on every edit step
// ---------------------------------------------------------------------------

#[test]
fn audio_sample_buffers_are_shared_across_edits_and_not_copied() {
    let mut ws = DawWorkspace::new(4.0).unwrap();

    // 2 seconds of stereo 48 kHz PCM16 = 96,000 frames = 384,000 bytes.
    let take_frames = sine_frames(220.0, 2 * RATE, 0.35);
    let expected_audio_bytes = take_frames.len() * std::mem::size_of::<[i16; 2]>();
    let shared_buf = AudioSampleBuffer::from_frames(take_frames);
    let buf_id = shared_buf.id();
    let buf_ptr = shared_buf.as_ptr();

    ws.record_audio_take_shared("Pad", Time(0), shared_buf.clone())
        .unwrap();

    // Live take and undo entry both share the exact same Arc allocation (`shared_buf` + live + undo = 3).
    let live_handle = ws.take_buffer_handle("Pad").expect("live handle");
    assert!(live_handle.ptr_eq(&shared_buf));
    assert_eq!(live_handle.id(), buf_id);
    assert_eq!(live_handle.as_ptr(), buf_ptr);
    assert_eq!(shared_buf.strong_count(), 3);

    let stats_initial = ws.undo_memory_stats();
    assert_eq!(stats_initial.audio_bytes, expected_audio_bytes);
    assert_eq!(stats_initial.shared_buffer_count, 1);

    // Apply 40 consecutive edits across channel strips, placement, master, and MIDI clips.
    for i in 0..20 {
        let gain = 0.25 + (i as f64) * 0.05;
        ws.set_strip_gain("Pad", gain).unwrap();
    }
    for i in 0..10 {
        ws.place_take(
            "Pad",
            samples_to_time(i * 480).unwrap(),
            samples_to_time(i * 240).unwrap(),
            samples_to_time((2 * RATE) as i64 - i * 480).unwrap(),
        )
        .unwrap();
    }
    ws.set_strip_mute("Pad", true).unwrap();
    ws.set_strip_mute("Pad", false).unwrap();
    ws.set_master(0.85, false).unwrap();
    ws.add_midi_clip("Synth", &make_midi_clip(&[60, 67]), 120.0)
        .unwrap();
    for i in 0..6 {
        ws.set_midi_clip("Synth", &make_midi_clip(&[60 + i, 67 + i]), 120.0)
            .unwrap();
    }

    // Verify ZERO audio buffer copies occurred across all 40 edits!
    let live_after = ws
        .take_buffer_handle("Pad")
        .expect("live handle after edits");
    assert!(live_after.ptr_eq(&shared_buf));
    assert_eq!(live_after.as_ptr(), buf_ptr);
    assert_eq!(shared_buf.strong_count(), 3);

    let stats_after = ws.undo_memory_stats();
    assert_eq!(
        stats_after.audio_bytes, expected_audio_bytes,
        "40 strip/clip/MIDI edits must NOT duplicate audio buffer memory"
    );
    assert_eq!(stats_after.shared_buffer_count, 1);
    assert!(
        stats_after.metadata_bytes < 64 * 1024,
        "metadata overhead should stay tiny, got {}",
        stats_after.metadata_bytes
    );

    // Removing the take shares the EXACT same Arc in `RemoveTake` (deduplicated -> still 1 buffer!).
    ws.remove_take("Pad").unwrap();
    assert!(ws.take_buffer_handle("Pad").is_none());
    let stats_removed = ws.undo_memory_stats();
    assert_eq!(stats_removed.audio_bytes, expected_audio_bytes);
    assert_eq!(stats_removed.shared_buffer_count, 1);
    // `shared_buf` + AddTake + RemoveTake = 3 references (live take dropped).
    assert_eq!(shared_buf.strong_count(), 3);

    // Undo removal -> restored take STILL shares the exact same Arc allocation!
    assert!(ws.undo().unwrap());
    let restored_handle = ws.take_buffer_handle("Pad").expect("restored handle");
    assert!(restored_handle.ptr_eq(&shared_buf));
    assert_eq!(restored_handle.as_ptr(), buf_ptr);

    // Non-destructive punch stores ONLY the small punched slice (before + after),
    // never copying the 384 KiB base buffer!
    let punch_len = 2_400; // 9,600 bytes
    let punch_bytes = punch_len * std::mem::size_of::<[i16; 2]>();
    let punch_frames = sine_frames(990.0, punch_len, 0.20);
    let before_punch_bounce = capture_bounce(&mut ws);
    ws.punch_take("Pad", samples_to_time(9_600).unwrap(), &punch_frames)
        .unwrap();
    let after_punch_bounce = capture_bounce(&mut ws);
    assert_ne!(
        before_punch_bounce.master_pcm,
        after_punch_bounce.master_pcm
    );

    assert!(ws.take_buffer_handle("Pad").unwrap().ptr_eq(&shared_buf));
    let stats_punched = ws.undo_memory_stats();
    assert_eq!(
        stats_punched.audio_bytes,
        expected_audio_bytes + 2 * punch_bytes,
        "punch must only retain before/after slices, not copy the full base take"
    );
    assert_eq!(stats_punched.shared_buffer_count, 3);

    // Undo & redo punch restore exact audio.
    assert!(ws.undo().unwrap());
    assert_eq!(capture_bounce(&mut ws), before_punch_bounce);
    assert!(ws.redo().unwrap());
    assert_eq!(capture_bounce(&mut ws), after_punch_bounce);
}

// ---------------------------------------------------------------------------
// 3. Hard memory budget enforcement and eviction invariants
// ---------------------------------------------------------------------------

#[test]
fn history_enforces_explicit_memory_budget_and_evicts_oldest_entries() {
    let mut ws = DawWorkspace::new(4.0).unwrap();
    assert_eq!(
        ws.undo_memory_budget_bytes(),
        DEFAULT_DAW_UNDO_MEMORY_BUDGET_BYTES
    );
    assert!(ws.set_undo_memory_budget_bytes(0).is_err());

    // Set a tight 128 KiB budget and record 6 takes of 48,000 bytes (12,000 frames) each.
    let budget = 128 * 1024;
    ws.set_undo_memory_budget_bytes(budget).unwrap();
    assert_eq!(ws.undo_memory_budget_bytes(), budget);

    let take_samples = 12_000; // 48,000 bytes per take
    let mut handles = Vec::new();
    for i in 0..6 {
        let buf = AudioSampleBuffer::from_frames(sine_frames(
            180.0 + i as f64 * 40.0,
            take_samples,
            0.12,
        ));
        handles.push(buf.clone());
        ws.record_audio_take_shared(&format!("T{i}"), Time(0), buf)
            .unwrap();
        let stats = ws.undo_memory_stats();
        assert!(
            stats.total_bytes <= budget,
            "after take {i}, total_bytes {} exceeded budget {budget}",
            stats.total_bytes
        );
    }

    let stats = ws.undo_memory_stats();
    assert!(stats.total_bytes <= budget);
    assert!(stats.memory_evictions >= 4);
    assert!(stats.dropped_entries >= 4);
    // At most 2 takes of 48,000 B (+ metadata) fit within 128 KiB (2 * 48,000 = 96,000 B <= 131,072 B).
    assert_eq!(ws.undo_len(), 2);

    // Oldest evicted buffers are no longer retained by history (only `handles[0]` + live take = 2).
    assert_eq!(handles[0].strong_count(), 2);
    assert_eq!(handles[1].strong_count(), 2);
    // Retained recent buffers are held by `handles` + live take + history = 3.
    assert_eq!(handles[4].strong_count(), 3);
    assert_eq!(handles[5].strong_count(), 3);

    // Undoing all retained steps removes only T5 and T4; T0..T3 remain in the song,
    // and dirty stays true because the clean save point at pos 0 was evicted.
    assert!(ws.undo().unwrap());
    assert!(ws.undo().unwrap());
    assert!(!ws.undo().unwrap());
    assert_eq!(ws.track_names(), vec!["T0", "T1", "T2", "T3"]);
    assert!(ws.dirty());

    // Redo restores T4 and T5 cleanly.
    assert!(ws.redo().unwrap());
    assert!(ws.redo().unwrap());
    assert_eq!(ws.track_names(), vec!["T0", "T1", "T2", "T3", "T4", "T5"]);
}

#[test]
fn oversized_single_take_is_evicted_from_history_while_small_edits_remain_undoable() {
    let mut ws = DawWorkspace::new(4.0).unwrap();
    let budget = 32 * 1024; // 32 KiB
    ws.set_undo_memory_budget_bytes(budget).unwrap();

    // Record a 160 KiB take (40,000 frames) — exceeds the entire 32 KiB undo budget.
    let big = AudioSampleBuffer::from_frames(sine_frames(220.0, 40_000, 0.25));
    assert!(big.byte_len() > budget);
    ws.record_audio_take_shared("Big", Time(0), big.clone())
        .unwrap();

    // Song succeeds, history strictly obeys budget (evicts the oversized AddTake),
    // big buffer is NOT pinned in history (only `big` + live = 2), and dirty is true.
    assert_eq!(ws.track_names(), vec!["Big"]);
    let stats = ws.undo_memory_stats();
    assert!(stats.total_bytes <= budget);
    assert_eq!(stats.audio_bytes, 0);
    assert_eq!(stats.memory_evictions, 1);
    assert!(!ws.can_undo());
    assert!(ws.dirty());
    assert_eq!(big.strong_count(), 2);

    // Subsequent lightweight strip & placement edits on "Big" STILL fit easily in the 32 KiB budget!
    let base_bounce = capture_bounce(&mut ws);
    for i in 1..=10 {
        ws.set_strip_gain("Big", 0.2 * i as f64).unwrap();
    }
    ws.place_take(
        "Big",
        samples_to_time(1_000).unwrap(),
        Time(0),
        samples_to_time(30_000).unwrap(),
    )
    .unwrap();
    let edited_bounce = capture_bounce(&mut ws);

    let after_edits = ws.undo_memory_stats();
    assert_eq!(after_edits.audio_bytes, 0);
    assert!(after_edits.total_bytes <= budget);
    assert_eq!(ws.undo_len(), 11);

    for _ in 0..11 {
        assert!(ws.undo().unwrap());
    }
    assert!(!ws.can_undo());
    assert_eq!(capture_bounce(&mut ws), base_bounce);
    assert!(ws.dirty(), "evicted AddTake keeps song dirty");

    for _ in 0..11 {
        assert!(ws.redo().unwrap());
    }
    assert_eq!(capture_bounce(&mut ws), edited_bounce);
}

#[test]
fn shrinking_memory_budget_evicts_undo_and_furthest_redo_safely() {
    let mut ws = DawWorkspace::new(4.0).unwrap();
    for i in 0..4 {
        ws.record_audio_take(
            &format!("Take_{i}"),
            Time(0),
            &sine_frames(200.0 + i as f64 * 50.0, 10_000, 0.15),
        )
        .unwrap();
    }
    // Undo two steps so undo=[Take_0, Take_1], redo=[Take_3, Take_2] (top=Take_2).
    assert!(ws.undo().unwrap());
    assert!(ws.undo().unwrap());
    assert_eq!(ws.undo_len(), 2);
    assert_eq!(ws.redo_len(), 2);

    // Shrink budget to hold only ~1 take (~45 KiB).
    let tight = 45 * 1024;
    ws.set_undo_memory_budget_bytes(tight).unwrap();
    let stats = ws.undo_memory_stats();
    assert!(stats.total_bytes <= tight);
    assert_eq!(ws.undo_len(), 0, "undo entries evicted first");
    assert_eq!(ws.redo_len(), 1, "nearest redo step (Take_2) survives");

    // Redoing the surviving nearest redo step restores Take_2 cleanly!
    assert!(ws.redo().unwrap());
    assert_eq!(ws.track_names(), vec!["Take_0", "Take_1", "Take_2"]);
    assert!(!ws.can_redo());
}

// ---------------------------------------------------------------------------
// 4. Step capacity, undo groups, save points, and `.daw` load/save lifecycle
// ---------------------------------------------------------------------------

#[test]
fn bounded_step_capacity_undo_groups_and_save_points() {
    let mut ws = DawWorkspace::new(3.0).unwrap();
    assert_eq!(ws.undo_capacity(), DEFAULT_DAW_UNDO_CAPACITY);
    assert!(ws.set_undo_capacity(0).is_err());

    ws.record_audio_take("Lead", Time(0), &sine_frames(330.0, RATE, 0.25))
        .unwrap();
    ws.mark_saved();
    assert!(!ws.dirty());
    let saved_bounce = capture_bounce(&mut ws);

    // Group multiple edits (MIDI + strip + placement) into one atomic undo step.
    ws.begin_undo_group("arrange_lead").unwrap();
    assert!(!ws.dirty(), "empty group keeps save point clean");

    ws.add_midi_clip("Chords", &make_midi_clip(&[60, 64, 67]), 120.0)
        .unwrap();
    assert!(
        ws.dirty(),
        "first edit inside open group marks dirty immediately"
    );
    assert!(
        ws.set_undo_capacity(4).is_err(),
        "capacity change refused while group is open"
    );
    assert!(
        ws.set_undo_memory_budget_bytes(1024 * 1024).is_err(),
        "memory budget change refused while group is open"
    );
    assert!(ws.undo().is_err(), "undo refused while group is open");

    ws.set_strip_gain("Lead", 0.5).unwrap();
    ws.place_take(
        "Lead",
        samples_to_time(2_400).unwrap(),
        Time(0),
        samples_to_time(RATE as i64 - 2_400).unwrap(),
    )
    .unwrap();
    ws.commit_undo_group().unwrap();
    let grouped_bounce = capture_bounce(&mut ws);
    assert_ne!(grouped_bounce, saved_bounce);

    // Aborted group rolls back cleanly and preserves history.
    ws.begin_undo_group("aborted_mix").unwrap();
    ws.set_strip_mute("Lead", true).unwrap();
    ws.set_master(0.2, false).unwrap();
    ws.abort_undo_group().unwrap();
    assert_eq!(capture_bounce(&mut ws), grouped_bounce);

    // Single undo reverts the entire committed group and restores clean save point!
    assert!(ws.undo().unwrap());
    assert_eq!(capture_bounce(&mut ws), saved_bounce);
    assert!(!ws.dirty());

    // Single redo restores the entire committed group bit-exactly!
    assert!(ws.redo().unwrap());
    assert_eq!(capture_bounce(&mut ws), grouped_bounce);
    assert!(ws.dirty());

    // Undo past save point, then branch -> save point invalidated even at same depth.
    assert!(ws.undo().unwrap()); // back at save point (pos 1)
    assert!(!ws.dirty());
    assert!(ws.undo().unwrap()); // pos 0 (empty song)
    assert!(ws.dirty());
    ws.record_audio_take("Alt", Time(0), &sine_frames(520.0, RATE / 2, 0.2))
        .unwrap();
    assert!(!ws.can_redo());
    assert!(ws.dirty());
    assert!(ws.undo().unwrap());
    assert!(ws.dirty());

    // Tight step capacity cap of 3 evicts oldest entries cleanly.
    ws.clear_undo_history(true);
    ws.record_audio_take("Bass", Time(0), &sine_frames(80.0, RATE / 2, 0.25))
        .unwrap();
    ws.mark_saved();
    ws.set_undo_capacity(3).unwrap();
    for i in 1..=6 {
        ws.set_strip_gain("Bass", 0.15 * i as f64).unwrap();
    }
    assert_eq!(ws.undo_len(), 3);
    assert_eq!(ws.undo_dropped(), 4);
    for _ in 0..3 {
        assert!(ws.undo().unwrap());
    }
    assert!(!ws.can_undo());
    assert!((ws.strip_gain("Bass").unwrap().unwrap() - 0.45).abs() < 1e-9);
    assert!(ws.dirty(), "evicted save point must stay dirty");
}

#[test]
fn loaded_daw_file_clears_history_and_supports_undo_on_loaded_takes() {
    let dir = TempTestDir::new("load-save");
    let daw_path = dir.path().join("song.daw");

    let mut author = DawWorkspace::new(2.0).unwrap();
    author
        .record_audio_take("Vox", Time(0), &sine_frames(300.0, RATE, 0.3))
        .unwrap();
    author
        .add_midi_notes(
            "Arp",
            vec![Note {
                tick: 0,
                length: samples_to_time(12_000).unwrap().0,
                pitch: 64,
                velocity: 100,
            }],
        )
        .unwrap();
    author.set_master(0.8, false).unwrap();
    let expected_bounce = capture_bounce(&mut author);
    author.save_daw_file(&daw_path).unwrap();
    assert!(!author.dirty());

    // Load into a fresh workspace with prior edits -> prior history cleared, clean baseline.
    let mut ws = DawWorkspace::new(1.0).unwrap();
    ws.record_audio_take("Stale", Time(0), &sine_frames(150.0, 4_800, 0.2))
        .unwrap();
    assert!(ws.can_undo());

    ws.load_daw_file(&daw_path).unwrap();
    assert!(!ws.can_undo());
    assert!(!ws.can_redo());
    assert!(!ws.dirty());
    assert_eq!(ws.master_gain(), 0.8);
    assert_eq!(capture_bounce(&mut ws), expected_bounce);

    // Edit loaded take (place, punch, strip, master) and undo all the way back bit-exactly!
    let base_handle = ws.take_buffer_handle("Vox").unwrap().clone();
    ws.place_take(
        "Vox",
        samples_to_time(1_200).unwrap(),
        samples_to_time(600).unwrap(),
        samples_to_time(RATE as i64 - 1_200).unwrap(),
    )
    .unwrap();
    ws.punch_take(
        "Vox",
        samples_to_time(2_400).unwrap(),
        &sine_frames(700.0, 1_200, 0.2),
    )
    .unwrap();
    ws.set_strip_mute("Arp", true).unwrap();
    ws.set_master(0.5, false).unwrap();
    assert!(ws.take_buffer_handle("Vox").unwrap().ptr_eq(&base_handle));

    for _ in 0..4 {
        assert!(ws.undo().unwrap());
    }
    assert!(!ws.can_undo());
    assert!(!ws.dirty());
    assert_eq!(capture_bounce(&mut ws), expected_bounce);
}

// ---------------------------------------------------------------------------
// 5. Integration with `document_undo.rs` & strict active-studio isolation
// ---------------------------------------------------------------------------

#[test]
fn document_undo_routes_to_daw_without_touching_audio_pattern_sim_or_terrain() {
    let mut app = DesktopStudioApp::new_cpu_preview();

    // 1. Seed terrain edit in DCC.
    app.select_studio(StudioId::Dcc);
    assert!(app.apply_sculpt_brush(0.5, 0.5, true));
    let _crystal = app
        .place_entity_at_norm(0.5, 0.5, LevelEntityKind::Crystal)
        .expect("place crystal");
    let terrain_entities = app.placed_entities.clone();
    let terrain_stamps = app.sculpt_stamps.clone();
    let terrain_undo_len = app.sculpt_undo_len();

    // 2. Seed Sim edit.
    app.select_studio(StudioId::SimAnalysis);
    app.sim_apply_undoable_edit(SimEdit::SetLoad(64.0)).unwrap();

    // 3. Seed AudioPattern edit in Audio Studio.
    app.select_studio(StudioId::Audio);
    let pattern_bpm_before = app.workspace.interactive.audio.bpm;
    app.audio_pattern_apply_undoable_edit(AudioPatternEdit::SetBpm(146.0))
        .unwrap();
    assert_eq!(app.active_undo_document(), Some(DocumentKind::AudioPattern));

    // Configure DAW memory budget before opening DAW workspace -> inherited automatically!
    let custom_budget = 2 * 1024 * 1024;
    app.set_daw_undo_memory_budget(custom_budget).unwrap();
    app.set_document_undo_capacity(DocumentKind::Daw, 32)
        .unwrap();

    // 4. Open DAW v2 workspace -> `active_undo_document` switches to `DocumentKind::Daw`.
    {
        let ws = app.open_daw_workspace().unwrap();
        assert_eq!(ws.undo_memory_budget_bytes(), custom_budget);
        assert_eq!(ws.undo_capacity(), 32);
        ws.record_audio_take("Kick", Time(0), &sine_frames(70.0, RATE / 2, 0.35))
            .unwrap();
        ws.set_strip_gain("Kick", 0.5).unwrap();
    }
    app.sync_daw_ui_summary_for_test_via_query();
    assert_eq!(app.studio_owns_document_undo(), Some(DocumentKind::Daw));
    assert_eq!(app.active_undo_document(), Some(DocumentKind::Daw));
    assert!(app.document_is_dirty(DocumentKind::Daw));
    assert!(app.can_undo_active_document());
    let status = app.active_document_undo_status().unwrap();
    assert_eq!(status.document, DocumentKind::Daw);
    assert_eq!(status.undo_len, 2);
    assert_eq!(status.capacity, 32);
    assert!(status.dirty);

    // 5. `dispatch_document_undo` undoes ONLY DAW (gain, then take);
    // AudioPattern, Sim, and Terrain are 100% untouched!
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Daw
        }
    );
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Kick").unwrap(),
        Some(1.0)
    );
    assert_eq!(app.workspace.interactive.audio.bpm, 146.0);
    assert_eq!(app.workspace.interactive.sim.load_kn, 64.0);

    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Daw
        }
    );
    assert!(app.daw_workspace().unwrap().track_names().is_empty());
    assert!(!app.document_is_dirty(DocumentKind::Daw));

    // Further undo returns NothingToApply for Daw and NEVER falls through to AudioPattern or Terrain!
    let extra = app.dispatch_document_undo().unwrap();
    assert_eq!(
        extra,
        UndoDispatchOutcome::NothingToApply {
            document: DocumentKind::Daw
        }
    );
    assert!(extra.is_handled());
    assert_eq!(app.workspace.interactive.audio.bpm, 146.0);
    assert_eq!(app.workspace.interactive.sim.load_kn, 64.0);
    assert_eq!(app.placed_entities, terrain_entities);
    assert_eq!(app.sculpt_stamps, terrain_stamps);
    assert_eq!(app.sculpt_undo_len(), terrain_undo_len);

    // 6. Redo restores both DAW steps cleanly.
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Daw
        }
    );
    assert_eq!(
        app.dispatch_document_redo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::Daw
        }
    );
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Kick").unwrap(),
        Some(0.5)
    );

    // 7. Playtest guard blocks DAW undo while playtest is active.
    assert!(app.toggle_playtest());
    assert_eq!(app.active_undo_document(), None);
    let during_playtest = app.dispatch_document_undo().unwrap();
    assert!(during_playtest.is_handled());
    assert!(!during_playtest.did_change());
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Kick").unwrap(),
        Some(0.5)
    );
    assert!(!app.toggle_playtest());

    // 8. Script commands `daw_undo` / `daw_redo` and `DawAction::Undo` / `DawAction::Redo` work.
    app.run_script_text("daw_undo\n").unwrap();
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Kick").unwrap(),
        Some(1.0)
    );
    app.execute_mode_ui_action(ModeUiAction::AudioDaw(DawAction::Redo))
        .unwrap();
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("Kick").unwrap(),
        Some(0.5)
    );

    // 9. Closing DAW workspace returns routing cleanly to AudioPattern!
    app.close_daw_workspace().unwrap();
    assert_eq!(app.active_undo_document(), Some(DocumentKind::AudioPattern));
    assert_eq!(
        app.dispatch_document_undo().unwrap(),
        UndoDispatchOutcome::Applied {
            document: DocumentKind::AudioPattern
        }
    );
    assert_eq!(app.workspace.interactive.audio.bpm, pattern_bpm_before);

    // Terrain remained untouched through every single step.
    assert_eq!(app.placed_entities, terrain_entities);
    assert_eq!(app.sculpt_stamps, terrain_stamps);
    assert_eq!(app.sculpt_undo_len(), terrain_undo_len);
}

#[test]
fn invalid_and_noop_daw_edits_fail_closed_and_preserve_redo() {
    let mut ws = DawWorkspace::new(2.0).unwrap();
    ws.record_audio_take("Bass", Time(0), &sine_frames(90.0, RATE / 2, 0.3))
        .unwrap();
    ws.set_strip_gain("Bass", 0.6).unwrap();
    assert!(ws.undo().unwrap());
    assert!(ws.can_redo());

    // No-op edits must NOT push history or clear redo.
    ws.set_strip_gain("Bass", 1.0).unwrap();
    ws.set_strip_mute("Bass", false).unwrap();
    ws.set_master(1.0, false).unwrap();
    ws.set_duration(seconds_to_time(2.0).unwrap()).unwrap();
    assert!(ws.can_redo(), "no-op edits must preserve redo stack");
    assert_eq!(ws.undo_len(), 1);

    // Invalid edits must fail closed without touching song state or redo stack.
    assert!(ws.set_strip_gain("Bass", 9.0).is_err());
    assert!(ws.set_strip_gain("Missing", 0.5).is_err());
    assert!(ws.remove_take("Missing").is_err());
    assert!(ws.remove_midi_track("Missing").is_err());
    assert!(
        ws.punch_take("Bass", seconds_to_time(1.9).unwrap(), &[[100, 100]])
            .is_err()
    );
    assert!(ws.can_redo(), "failed edits must preserve redo stack");
    assert_eq!(ws.undo_len(), 1);

    // Redo still applies cleanly.
    assert!(ws.redo().unwrap());
    assert_eq!(ws.strip_gain("Bass").unwrap(), Some(0.6));
}

trait TestQueryExt {
    fn sync_daw_ui_summary_for_test_via_query(&mut self);
}

impl TestQueryExt for DesktopStudioApp {
    fn sync_daw_ui_summary_for_test_via_query(&mut self) {
        let _ = self.run_script_text("query daw\n").unwrap();
    }
}
