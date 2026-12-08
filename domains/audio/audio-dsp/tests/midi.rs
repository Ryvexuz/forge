use audio_dsp::midi::{MidiNote, schedule_notes, tick_to_sample};
use audio_dsp::processor::DspError;

#[test]
fn midi_note_starts_on_exact_sample() {
    // Choose values where rational rounding must be exact without float imprecision:
    // ppqn=480, bpm=127, sample_rate=48_000
    // At tick = 37:
    // 37 * 60 * 48_000 = 106_560_000
    // 127 * 480 = 60_960
    // 106_560_000 / 60_960 = 1748.031496... -> exact rounded integer is 1748.
    assert_eq!(tick_to_sample(37, 480, 127, 48_000).expect("valid"), 1748);

    // Exact half-sample midpoint (0.5 rounds up):
    // ppqn=2, bpm=60, sample_rate=1 => 1 * 60 * 1 / (60 * 2) = 0.5 -> rounds to 1.
    assert_eq!(tick_to_sample(1, 2, 60, 1).expect("midpoint"), 1);

    // Large tick value beyond f64 exact integer precision (2^53 = 9_007_199_254_740_992):
    // tick = (1 << 53) + 1, ppqn = 60, bpm = 1, sr = 1 -> num/den = 60/60 = 1, exact identity.
    let big_tick = (1u64 << 53) + 1;
    assert_eq!(
        tick_to_sample(big_tick, 60, 1, 1).expect("large exact tick"),
        big_tick
    );

    let notes = [
        MidiNote {
            track: 1,
            tick: 480,
            length: 240,
            key: 60,
            velocity: 100,
        },
        MidiNote {
            track: 0,
            tick: 0,
            length: 480,
            key: 36,
            velocity: 110,
        },
    ];
    let events = schedule_notes(&notes, 480, 120, 48_000).expect("schedule notes");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].start_sample, 0);
    assert_eq!(events[0].end_sample, 24_000);
    assert_eq!(events[1].start_sample, 24_000);
    assert_eq!(events[1].end_sample, 36_000);

    assert!(matches!(
        tick_to_sample(10, 0, 120, 48_000),
        Err(DspError::InvalidConfig(_))
    ));
    assert!(matches!(
        tick_to_sample(10, 480, 0, 48_000),
        Err(DspError::InvalidConfig(_))
    ));
    assert!(matches!(
        tick_to_sample(10, 480, 120, 0),
        Err(DspError::InvalidConfig(_))
    ));
}
