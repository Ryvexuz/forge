use timeline::timecode::{FrameRate, Timecode, TimecodeError};

const ALL_RATES: [FrameRate; 10] = [
    FrameRate::Fps24,
    FrameRate::Fps25,
    FrameRate::Fps30,
    FrameRate::Fps2997Df,
    FrameRate::Fps2997Ndf,
    FrameRate::Fps50,
    FrameRate::Fps60,
    FrameRate::Fps5994Df,
    FrameRate::Fps5994Ndf,
    FrameRate::Fps23976,
];

#[test]
fn frame_rate_properties_exact() {
    let expected = [
        (FrameRate::Fps24, 24u8, false, (24u32, 1u32)),
        (FrameRate::Fps25, 25, false, (25, 1)),
        (FrameRate::Fps30, 30, false, (30, 1)),
        (FrameRate::Fps2997Df, 30, true, (30_000, 1_001)),
        (FrameRate::Fps2997Ndf, 30, false, (30_000, 1_001)),
        (FrameRate::Fps50, 50, false, (50, 1)),
        (FrameRate::Fps60, 60, false, (60, 1)),
        (FrameRate::Fps5994Df, 60, true, (60_000, 1_001)),
        (FrameRate::Fps5994Ndf, 60, false, (60_000, 1_001)),
        (FrameRate::Fps23976, 24, false, (24_000, 1_001)),
    ];
    for (rate, nominal, is_drop, rational) in expected {
        assert_eq!(rate.nominal(), nominal);
        assert_eq!(rate.is_drop(), is_drop);
        assert_eq!(rate.rational(), rational);
    }
}

#[test]
fn zero_timecode_maps_to_frame_zero_for_all_rates() {
    for rate in ALL_RATES {
        let tc = Timecode::new(0, 0, 0, 0, rate).unwrap();
        assert_eq!(tc.to_frames(), 0);
        assert_eq!(Timecode::from_frames(0, rate), Ok(tc));
    }
}

#[test]
fn fps25_one_hour_equals_90000_frames() {
    let tc = Timecode::new(1, 0, 0, 0, FrameRate::Fps25).unwrap();
    assert_eq!(tc.to_frames(), 90_000);
    assert_eq!(Timecode::from_frames(90_000, FrameRate::Fps25), Ok(tc));
}

#[test]
fn non_drop_one_hour_counts_match_nominal_3600() {
    for rate in ALL_RATES.into_iter().filter(|r| !r.is_drop()) {
        let expected = 3_600 * u64::from(rate.nominal());
        let tc = Timecode::new(1, 0, 0, 0, rate).unwrap();
        assert_eq!(tc.to_frames(), expected);
        assert_eq!(Timecode::from_frames(expected, rate), Ok(tc));
    }
}

#[test]
fn df_2997_first_minute_boundary_is_1800() {
    let prev = Timecode::new(0, 0, 59, 29, FrameRate::Fps2997Df).unwrap();
    let next = Timecode::new(0, 1, 0, 2, FrameRate::Fps2997Df).unwrap();
    assert_eq!(prev.to_frames(), 1_799);
    assert_eq!(next.to_frames(), 1_800);
    assert_eq!(Timecode::from_frames(1_799, FrameRate::Fps2997Df), Ok(prev));
    assert_eq!(Timecode::from_frames(1_800, FrameRate::Fps2997Df), Ok(next));
}

#[test]
fn df_2997_tenth_minute_boundary_is_17982() {
    let prev = Timecode::new(0, 9, 59, 29, FrameRate::Fps2997Df).unwrap();
    let tenth = Timecode::new(0, 10, 0, 0, FrameRate::Fps2997Df).unwrap();
    let after = Timecode::new(0, 10, 0, 1, FrameRate::Fps2997Df).unwrap();
    assert_eq!(prev.to_frames(), 17_981);
    assert_eq!(tenth.to_frames(), 17_982);
    assert_eq!(after.to_frames(), 17_983);
    assert_eq!(
        Timecode::from_frames(17_981, FrameRate::Fps2997Df),
        Ok(prev)
    );
    assert_eq!(
        Timecode::from_frames(17_982, FrameRate::Fps2997Df),
        Ok(tenth)
    );
    assert_eq!(
        Timecode::from_frames(17_983, FrameRate::Fps2997Df),
        Ok(after)
    );
}

#[test]
fn df_one_hour_exact_counts_for_2997_and_5994() {
    let tc_2997 = Timecode::new(1, 0, 0, 0, FrameRate::Fps2997Df).unwrap();
    assert_eq!(tc_2997.to_frames(), 107_892);
    assert_eq!(
        Timecode::from_frames(107_892, FrameRate::Fps2997Df),
        Ok(tc_2997)
    );

    let tc_5994 = Timecode::new(1, 0, 0, 0, FrameRate::Fps5994Df).unwrap();
    assert_eq!(tc_5994.to_frames(), 215_784);
    assert_eq!(
        Timecode::from_frames(215_784, FrameRate::Fps5994Df),
        Ok(tc_5994)
    );
}

#[test]
fn df_2997_dropped_labels_are_rejected_and_non_dropped_accepted() {
    for minute in 0..60u8 {
        for frame in 0..2u8 {
            let res = Timecode::new(0, minute, 0, frame, FrameRate::Fps2997Df);
            if minute.is_multiple_of(10) {
                assert!(res.is_ok(), "minute {minute} frame {frame} should be valid");
            } else {
                assert_eq!(res, Err(TimecodeError::DroppedFrameNumber));
            }
        }
        // Frame 2 at second 0 is always valid; frames 0..=1 at second >= 1 are always valid.
        assert!(Timecode::new(0, minute, 0, 2, FrameRate::Fps2997Df).is_ok());
        assert!(Timecode::new(0, minute, 1, 0, FrameRate::Fps2997Df).is_ok());
        assert!(Timecode::new(0, minute, 1, 1, FrameRate::Fps2997Df).is_ok());
    }
}

#[test]
fn df_5994_drops_four_frames_on_non_tenth_minutes() {
    let prev = Timecode::new(0, 0, 59, 59, FrameRate::Fps5994Df).unwrap();
    let next = Timecode::new(0, 1, 0, 4, FrameRate::Fps5994Df).unwrap();
    assert_eq!(prev.to_frames(), 3_599);
    assert_eq!(next.to_frames(), 3_600);
    assert_eq!(Timecode::from_frames(3_599, FrameRate::Fps5994Df), Ok(prev));
    assert_eq!(Timecode::from_frames(3_600, FrameRate::Fps5994Df), Ok(next));

    for dropped in 0..4u8 {
        assert_eq!(
            Timecode::new(0, 1, 0, dropped, FrameRate::Fps5994Df),
            Err(TimecodeError::DroppedFrameNumber)
        );
        assert!(Timecode::new(0, 10, 0, dropped, FrameRate::Fps5994Df).is_ok());
        assert!(Timecode::new(0, 1, 1, dropped, FrameRate::Fps5994Df).is_ok());
    }

    let tenth = Timecode::new(0, 10, 0, 0, FrameRate::Fps5994Df).unwrap();
    assert_eq!(tenth.to_frames(), 35_964);
    assert_eq!(
        Timecode::from_frames(35_964, FrameRate::Fps5994Df),
        Ok(tenth)
    );
}

#[test]
fn df_2997_and_5994_max_24h_values() {
    let max_2997 = Timecode::new(23, 59, 59, 29, FrameRate::Fps2997Df).unwrap();
    assert_eq!(max_2997.to_frames(), 2_589_407);
    assert_eq!(
        Timecode::from_frames(2_589_407, FrameRate::Fps2997Df),
        Ok(max_2997)
    );

    let max_5994 = Timecode::new(23, 59, 59, 59, FrameRate::Fps5994Df).unwrap();
    assert_eq!(max_5994.to_frames(), 5_178_815);
    assert_eq!(
        Timecode::from_frames(5_178_815, FrameRate::Fps5994Df),
        Ok(max_5994)
    );
}

#[test]
fn overflow_at_and_beyond_24_hours_never_wraps() {
    for rate in ALL_RATES {
        let day_frames = rate.frames_per_day();
        let last = Timecode::from_frames(day_frames - 1, rate).unwrap();
        assert_eq!(last.hours, 23);
        assert_eq!(last.minutes, 59);
        assert_eq!(last.seconds, 59);
        assert_eq!(last.frames, rate.nominal() - 1);
        assert_eq!(last.to_frames(), day_frames - 1);

        assert_eq!(
            Timecode::from_frames(day_frames, rate),
            Err(TimecodeError::Overflow)
        );
        assert_eq!(
            Timecode::from_frames(day_frames + 1, rate),
            Err(TimecodeError::Overflow)
        );
        assert_eq!(
            Timecode::from_frames(u64::MAX, rate),
            Err(TimecodeError::Overflow)
        );
        assert_eq!(last.add_frames(1), Err(TimecodeError::Overflow));
    }
}

#[test]
fn exhaustive_round_trip_first_20_df_minutes_2997() {
    let rate = FrameRate::Fps2997Df;
    // 20 DF minutes = 2 * 17_982 = 35_964 frames (00:00:00;00 through 00:19:59;29).
    let total_frames = 2 * 17_982u64;
    let mut prev_label: Option<(u8, u8, u8, u8)> = None;
    for n in 0..total_frames {
        let tc = Timecode::from_frames(n, rate).unwrap();
        // Constructed timecode must pass validation and round-trip identically.
        let validated = Timecode::new(tc.hours, tc.minutes, tc.seconds, tc.frames, rate).unwrap();
        assert_eq!(validated, tc);
        assert_eq!(tc.to_frames(), n);

        let label = (tc.hours, tc.minutes, tc.seconds, tc.frames);
        if let Some(prev) = prev_label {
            assert!(
                label > prev,
                "label order must be strictly increasing at frame {n}: {prev:?} -> {label:?}"
            );
        }
        prev_label = Some(label);
    }
    let at_20m = Timecode::from_frames(total_frames, rate).unwrap();
    assert_eq!(at_20m, Timecode::new(0, 20, 0, 0, rate).unwrap());
}

#[test]
fn exhaustive_round_trip_first_20_df_minutes_5994() {
    let rate = FrameRate::Fps5994Df;
    // 20 DF minutes at 59.94 DF = 2 * 35_964 = 71_928 frames.
    let total_frames = 2 * 35_964u64;
    let mut prev_label: Option<(u8, u8, u8, u8)> = None;
    for n in 0..total_frames {
        let tc = Timecode::from_frames(n, rate).unwrap();
        let validated = Timecode::new(tc.hours, tc.minutes, tc.seconds, tc.frames, rate).unwrap();
        assert_eq!(validated, tc);
        assert_eq!(tc.to_frames(), n);

        let label = (tc.hours, tc.minutes, tc.seconds, tc.frames);
        if let Some(prev) = prev_label {
            assert!(label > prev);
        }
        prev_label = Some(label);
    }
    assert_eq!(
        Timecode::from_frames(total_frames, rate),
        Timecode::new(0, 20, 0, 0, rate)
    );
}

#[test]
fn strict_monotonicity_across_hour_boundaries_all_rates() {
    for rate in ALL_RATES {
        let one_hour = Timecode::new(1, 0, 0, 0, rate).unwrap().to_frames();
        let mut prev_frames = 0u64;
        for h in 0..24u8 {
            let tc = Timecode::new(h, 0, 0, 0, rate).unwrap();
            let frames = tc.to_frames();
            assert_eq!(frames, u64::from(h) * one_hour);
            assert_eq!(Timecode::from_frames(frames, rate), Ok(tc));
            if h > 0 {
                assert!(frames > prev_frames);
            }
            prev_frames = frames;
        }
    }
}

#[test]
fn parse_accepts_colon_and_semicolon_appropriately() {
    // Non-drop rates accept ':'.
    let ndf = Timecode::parse("01:23:45:12", FrameRate::Fps2997Ndf).unwrap();
    assert_eq!(
        ndf,
        Timecode::new(1, 23, 45, 12, FrameRate::Fps2997Ndf).unwrap()
    );

    let film = Timecode::parse("00:05:10:23", FrameRate::Fps23976).unwrap();
    assert_eq!(
        film,
        Timecode::new(0, 5, 10, 23, FrameRate::Fps23976).unwrap()
    );

    // Drop-frame rates accept both ';' and ':'.
    let df_semi = Timecode::parse("00:01:00;02", FrameRate::Fps2997Df).unwrap();
    let df_colon = Timecode::parse("00:01:00:02", FrameRate::Fps2997Df).unwrap();
    assert_eq!(df_semi, df_colon);
    assert_eq!(df_semi.to_frames(), 1_800);

    let df5994 = Timecode::parse("12:34:56;58", FrameRate::Fps5994Df).unwrap();
    assert_eq!(
        df5994,
        Timecode::new(12, 34, 56, 58, FrameRate::Fps5994Df).unwrap()
    );
}

#[test]
fn parse_rejects_semicolon_for_all_ndf_rates() {
    for rate in ALL_RATES.into_iter().filter(|r| !r.is_drop()) {
        assert_eq!(
            Timecode::parse("00:00:00;00", rate),
            Err(TimecodeError::SeparatorMismatch)
        );
        assert_eq!(
            Timecode::parse("01:02:03;04", rate),
            Err(TimecodeError::SeparatorMismatch)
        );
    }
}

#[test]
fn parse_rejects_malformed_and_dropped_inputs() {
    for bad in [
        "",
        "00:00:00",
        "00:00:00:0",
        "00:00:00:000",
        "00:00:00:00 ",
        " 00:00:00:00",
        "00;00:00:00",
        "00:00;00:00",
        "00:00:00.00",
        "00-00-00-00",
        "ab:00:00:00",
        "+0:00:00:00",
        "-1:00:00:00",
        "00:00:00:0a",
        "00:00:00:00:00",
    ] {
        assert!(
            matches!(
                Timecode::parse(bad, FrameRate::Fps30),
                Err(TimecodeError::ParseError(_))
            ),
            "expected ParseError for {bad:?}"
        );
    }

    assert_eq!(
        Timecode::parse("00:01:00;00", FrameRate::Fps2997Df),
        Err(TimecodeError::DroppedFrameNumber)
    );
    assert_eq!(
        Timecode::parse("00:01:00;03", FrameRate::Fps5994Df),
        Err(TimecodeError::DroppedFrameNumber)
    );
    assert_eq!(
        Timecode::parse("24:00:00:00", FrameRate::Fps30),
        Err(TimecodeError::FieldOutOfRange)
    );
}

#[test]
fn field_range_errors_for_all_fields_and_rates() {
    for rate in ALL_RATES {
        assert_eq!(
            Timecode::new(24, 0, 0, 0, rate),
            Err(TimecodeError::FieldOutOfRange)
        );
        assert_eq!(
            Timecode::new(255, 0, 0, 0, rate),
            Err(TimecodeError::FieldOutOfRange)
        );
        assert_eq!(
            Timecode::new(0, 60, 0, 0, rate),
            Err(TimecodeError::FieldOutOfRange)
        );
        assert_eq!(
            Timecode::new(0, 0, 60, 0, rate),
            Err(TimecodeError::FieldOutOfRange)
        );
        assert_eq!(
            Timecode::new(0, 0, 0, rate.nominal(), rate),
            Err(TimecodeError::FieldOutOfRange)
        );
        assert_eq!(
            Timecode::new(0, 0, 0, u8::MAX, rate),
            Err(TimecodeError::FieldOutOfRange)
        );
        // Maximum valid frame in second 0 of minute 0 is nominal - 1.
        assert!(Timecode::new(0, 0, 0, rate.nominal() - 1, rate).is_ok());
    }
}

#[test]
fn add_frames_negative_below_zero_returns_negative_frames() {
    for rate in ALL_RATES {
        let zero = Timecode::new(0, 0, 0, 0, rate).unwrap();
        assert_eq!(zero.add_frames(0), Ok(zero));
        assert_eq!(zero.add_frames(-1), Err(TimecodeError::NegativeFrames));
        assert_eq!(
            zero.add_frames(i64::MIN),
            Err(TimecodeError::NegativeFrames)
        );

        let five = Timecode::new(0, 0, 0, 5, rate).unwrap();
        assert_eq!(five.add_frames(-5), Ok(zero));
        assert_eq!(five.add_frames(-6), Err(TimecodeError::NegativeFrames));
    }
}

#[test]
fn add_frames_across_df_minute_boundaries() {
    // 29.97 DF: minute 0 -> minute 1 skips ;00 and ;01.
    let end_min0 = Timecode::new(0, 0, 59, 29, FrameRate::Fps2997Df).unwrap();
    let start_min1 = Timecode::new(0, 1, 0, 2, FrameRate::Fps2997Df).unwrap();
    assert_eq!(end_min0.add_frames(1), Ok(start_min1));
    assert_eq!(start_min1.add_frames(-1), Ok(end_min0));

    // 29.97 DF: minute 9 -> minute 10 does NOT drop.
    let end_min9 = Timecode::new(0, 9, 59, 29, FrameRate::Fps2997Df).unwrap();
    let start_min10 = Timecode::new(0, 10, 0, 0, FrameRate::Fps2997Df).unwrap();
    assert_eq!(end_min9.add_frames(1), Ok(start_min10));
    assert_eq!(start_min10.add_frames(-1), Ok(end_min9));

    // 59.94 DF: minute 0 -> minute 1 skips ;00..=;03.
    let end_min0_5994 = Timecode::new(0, 0, 59, 59, FrameRate::Fps5994Df).unwrap();
    let start_min1_5994 = Timecode::new(0, 1, 0, 4, FrameRate::Fps5994Df).unwrap();
    assert_eq!(end_min0_5994.add_frames(1), Ok(start_min1_5994));
    assert_eq!(start_min1_5994.add_frames(-1), Ok(end_min0_5994));

    // Jumping a full DF hour forward and back.
    let start = Timecode::new(0, 0, 0, 0, FrameRate::Fps2997Df).unwrap();
    let one_hr = Timecode::new(1, 0, 0, 0, FrameRate::Fps2997Df).unwrap();
    assert_eq!(start.add_frames(107_892), Ok(one_hr));
    assert_eq!(one_hr.add_frames(-107_892), Ok(start));
}

#[test]
fn add_frames_extreme_positive_deltas_and_invalid_literal_fail_closed() {
    let zero = Timecode::new(0, 0, 0, 0, FrameRate::Fps2997Df).unwrap();
    let max_idx = i64::try_from(FrameRate::Fps2997Df.frames_per_day() - 1).unwrap();
    let max_tc = Timecode::new(23, 59, 59, 29, FrameRate::Fps2997Df).unwrap();
    assert_eq!(zero.add_frames(max_idx), Ok(max_tc));
    assert_eq!(zero.add_frames(max_idx + 1), Err(TimecodeError::Overflow));
    assert_eq!(zero.add_frames(i64::MAX), Err(TimecodeError::Overflow));

    // Direct struct literal with invalid dropped label fails closed in add_frames.
    let invalid_literal = Timecode {
        hours: 0,
        minutes: 1,
        seconds: 0,
        frames: 0,
        rate: FrameRate::Fps2997Df,
    };
    assert_eq!(
        invalid_literal.add_frames(1),
        Err(TimecodeError::DroppedFrameNumber)
    );
}

#[test]
fn display_formats_drop_and_non_drop_and_round_trips_parse() {
    assert_eq!(
        Timecode::new(0, 1, 2, 3, FrameRate::Fps24)
            .unwrap()
            .to_string(),
        "00:01:02:03"
    );
    assert_eq!(
        Timecode::new(1, 2, 3, 4, FrameRate::Fps2997Ndf)
            .unwrap()
            .to_string(),
        "01:02:03:04"
    );
    assert_eq!(
        Timecode::new(0, 1, 0, 2, FrameRate::Fps2997Df)
            .unwrap()
            .to_string(),
        "00:01:00;02"
    );
    assert_eq!(
        Timecode::new(23, 59, 59, 59, FrameRate::Fps5994Df)
            .unwrap()
            .to_string(),
        "23:59:59;59"
    );
    assert_eq!(
        Timecode::new(23, 59, 59, 59, FrameRate::Fps5994Ndf)
            .unwrap()
            .to_string(),
        "23:59:59:59"
    );

    for rate in ALL_RATES {
        let tc = Timecode::new(7, 15, 30, 5, rate).unwrap();
        let formatted = tc.to_string();
        assert_eq!(formatted.len(), 11);
        let expected_sep = if rate.is_drop() { ';' } else { ':' };
        assert_eq!(formatted.as_bytes()[8] as char, expected_sep);
        assert_eq!(Timecode::parse(&formatted, rate), Ok(tc));
    }
}

#[test]
fn exact_seconds_rational_for_23976() {
    let rate = FrameRate::Fps23976;

    // 0 frames -> 0/1 s
    assert_eq!(
        Timecode::new(0, 0, 0, 0, rate)
            .unwrap()
            .to_seconds_rational(),
        (0, 1)
    );
    // 1 frame at 24000/1001 fps -> 1001/24000 s
    assert_eq!(
        Timecode::new(0, 0, 0, 1, rate)
            .unwrap()
            .to_seconds_rational(),
        (1_001, 24_000)
    );
    // 24 frames (00:00:01:00) -> 24 * 1001 / 24000 = 1001/1000 s
    assert_eq!(
        Timecode::new(0, 0, 1, 0, rate)
            .unwrap()
            .to_seconds_rational(),
        (1_001, 1_000)
    );
    // 24_000 frames (00:16:40:00) -> exactly 1001/1 s
    assert_eq!(
        Timecode::from_frames(24_000, rate)
            .unwrap()
            .to_seconds_rational(),
        (1_001, 1)
    );
    // 1 nominal hour = 86_400 frames -> 86_400 * 1001 / 24_000 = 18_018 / 5 s (3603.6 s)
    assert_eq!(
        Timecode::new(1, 0, 0, 0, rate)
            .unwrap()
            .to_seconds_rational(),
        (18_018, 5)
    );
}

#[test]
fn exact_seconds_rational_for_integer_and_drop_frame_rates() {
    // Integer rates: 1 hour = 3600/1 s.
    for rate in [
        FrameRate::Fps24,
        FrameRate::Fps25,
        FrameRate::Fps30,
        FrameRate::Fps50,
        FrameRate::Fps60,
    ] {
        assert_eq!(
            Timecode::new(1, 0, 0, 0, rate)
                .unwrap()
                .to_seconds_rational(),
            (3_600, 1)
        );
    }

    // 29.97 DF 1 hour = 107_892 * 1001 / 30_000 = 8_999_991 / 2_500 = 3599.9964 s.
    assert_eq!(
        Timecode::new(1, 0, 0, 0, FrameRate::Fps2997Df)
            .unwrap()
            .to_seconds_rational(),
        (8_999_991, 2_500)
    );
    // 59.94 DF 1 hour = 215_784 * 1001 / 60_000 = 8_999_991 / 2_500 = 3599.9964 s.
    assert_eq!(
        Timecode::new(1, 0, 0, 0, FrameRate::Fps5994Df)
            .unwrap()
            .to_seconds_rational(),
        (8_999_991, 2_500)
    );
    // 29.97 NDF 1 hour = 108_000 * 1001 / 30_000 = 18_018 / 5 = 3603.6 s.
    assert_eq!(
        Timecode::new(1, 0, 0, 0, FrameRate::Fps2997Ndf)
            .unwrap()
            .to_seconds_rational(),
        (18_018, 5)
    );
}

#[test]
fn timecode_error_display_and_std_error() {
    let errors = [
        TimecodeError::FieldOutOfRange,
        TimecodeError::DroppedFrameNumber,
        TimecodeError::ParseError("bad".to_string()),
        TimecodeError::SeparatorMismatch,
        TimecodeError::Overflow,
        TimecodeError::NegativeFrames,
    ];
    for err in errors {
        let dyn_err: &dyn std::error::Error = &err;
        assert!(!dyn_err.to_string().is_empty());
    }
}
