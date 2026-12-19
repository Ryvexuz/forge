use nle::{
    EdlDocument, EdlEditType, EdlError, EdlEvent, EdlTrack, EditError, MAX_EDL_BYTES,
    MAX_EDL_EVENTS, NleTimeline, Timecode, TimecodeError, TimecodeRate, TrackKind,
    TransitionKind, export_timeline_edl, format_edl, import_edl_into_timeline, parse_edl,
};

#[test]
fn rp12m_2997df_minute_and_10min_boundaries() {
    let rate = TimecodeRate::Fps2997Drop;
    assert_eq!(rate.nominal_fps(), 30);
    assert!(rate.is_drop_frame());
    assert_eq!(rate.drop_frames(), 2);
    assert_eq!(rate.max_24h_frames(), 2_589_408);
    assert_eq!(rate.separator(), ';');
    assert_eq!(TimecodeRate::from_integer_fps(30), Some(TimecodeRate::Fps30));
    assert_eq!(TimecodeRate::from_integer_fps(29), None);

    // Full 20-minute sweep: every frame index round-trips and enforces minute drops.
    let mut prev: Option<Timecode> = None;
    for frame in 0..=35_964_u64 {
        let tc = Timecode::from_frame_index(frame, rate).unwrap();
        assert_eq!(tc.to_frame_index(), Ok(frame));
        assert_eq!(Timecode::parse(&tc.to_string(), rate), Ok(tc));
        if let Some(p) = prev
            && p.minutes != tc.minutes
        {
            if tc.minutes.is_multiple_of(10) {
                assert_eq!((tc.seconds, tc.frames), (0, 0), "frame {frame}: {p} -> {tc}");
            } else {
                assert_eq!((tc.seconds, tc.frames), (0, 2), "frame {frame}: {p} -> {tc}");
            }
        }
        prev = Some(tc);
    }

    let expected = [
        (0, "00:00:00;00"),
        (1_799, "00:00:59;29"),
        (1_800, "00:01:00;02"),
        (17_981, "00:09:59;29"),
        (17_982, "00:10:00;00"),
        (35_963, "00:19:59;29"),
        (35_964, "00:20:00;00"),
        (2_589_407, "23:59:59;29"),
    ];
    for (frame, text) in expected {
        let tc = Timecode::from_frame_index(frame, rate).unwrap();
        assert_eq!(tc.to_string(), text);
        assert_eq!(tc.to_frame_index(), Ok(frame));
        assert_eq!(Timecode::parse(text, rate), Ok(tc));
    }

    assert_eq!(
        Timecode::from_frame_index(2_589_408, rate),
        Err(TimecodeError::OutOfRange)
    );
}

#[test]
fn rp12m_5994df_minute_and_10min_boundaries() {
    let rate = TimecodeRate::Fps5994Drop;
    assert_eq!(rate.nominal_fps(), 60);
    assert!(rate.is_drop_frame());
    assert_eq!(rate.drop_frames(), 4);
    assert_eq!(rate.max_24h_frames(), 5_178_816);
    assert_eq!(rate.separator(), ';');

    // Full 20-minute sweep: every frame index round-trips and drops 00..03 on non-tenth minutes.
    let mut prev: Option<Timecode> = None;
    for frame in 0..=71_928_u64 {
        let tc = Timecode::from_frame_index(frame, rate).unwrap();
        assert_eq!(tc.to_frame_index(), Ok(frame));
        if let Some(p) = prev
            && p.minutes != tc.minutes
        {
            if tc.minutes.is_multiple_of(10) {
                assert_eq!((tc.seconds, tc.frames), (0, 0), "frame {frame}: {p} -> {tc}");
            } else {
                assert_eq!((tc.seconds, tc.frames), (0, 4), "frame {frame}: {p} -> {tc}");
            }
        }
        prev = Some(tc);
    }

    let expected = [
        (0, "00:00:00;00"),
        (3_599, "00:00:59;59"),
        (3_600, "00:01:00;04"),
        (35_963, "00:09:59;59"),
        (35_964, "00:10:00;00"),
        (71_927, "00:19:59;59"),
        (71_928, "00:20:00;00"),
        (5_178_815, "23:59:59;59"),
    ];
    for (frame, text) in expected {
        let tc = Timecode::from_frame_index(frame, rate).unwrap();
        assert_eq!(tc.to_string(), text);
        assert_eq!(tc.to_frame_index(), Ok(frame));
        assert_eq!(Timecode::parse(text, rate), Ok(tc));
    }

    assert_eq!(
        Timecode::from_frame_index(5_178_816, rate),
        Err(TimecodeError::OutOfRange)
    );
}

#[test]
fn rp12m_rejects_dropped_labels_wrong_separator_and_unaligned_ticks() {
    // Dropped labels at 29.97 DF.
    for dropped in [
        "00:01:00;00",
        "00:01:00;01",
        "00:09:00;00",
        "00:09:00;01",
        "00:11:00;00",
        "23:59:00;01",
    ] {
        assert_eq!(
            Timecode::parse(dropped, TimecodeRate::Fps2997Drop),
            Err(TimecodeError::DroppedFrameLabel),
            "29.97 DF should reject {dropped}"
        );
    }
    assert_eq!(
        Timecode::new(0, 1, 0, 0, TimecodeRate::Fps2997Drop),
        Err(TimecodeError::DroppedFrameLabel)
    );
    assert!(Timecode::parse("00:00:00;00", TimecodeRate::Fps2997Drop).is_ok());
    assert!(Timecode::parse("00:10:00;00", TimecodeRate::Fps2997Drop).is_ok());
    assert!(Timecode::parse("00:20:00;01", TimecodeRate::Fps2997Drop).is_ok());

    // Dropped labels at 59.94 DF.
    for dropped in [
        "00:01:00;00",
        "00:01:00;01",
        "00:01:00;02",
        "00:01:00;03",
        "00:19:00;03",
    ] {
        assert_eq!(
            Timecode::parse(dropped, TimecodeRate::Fps5994Drop),
            Err(TimecodeError::DroppedFrameLabel),
            "59.94 DF should reject {dropped}"
        );
    }
    assert!(Timecode::parse("00:01:00;04", TimecodeRate::Fps5994Drop).is_ok());
    assert!(Timecode::parse("00:10:00;00", TimecodeRate::Fps5994Drop).is_ok());
    assert!(Timecode::parse("00:10:00;03", TimecodeRate::Fps5994Drop).is_ok());

    // Wrong separator (: vs ;).
    for df in [TimecodeRate::Fps2997Drop, TimecodeRate::Fps5994Drop] {
        assert_eq!(
            Timecode::parse("00:00:00:00", df),
            Err(TimecodeError::WrongSeparator)
        );
    }
    for ndf in [
        TimecodeRate::Fps24,
        TimecodeRate::Fps25,
        TimecodeRate::Fps30,
        TimecodeRate::Fps50,
        TimecodeRate::Fps60,
        TimecodeRate::Fps2997NonDrop,
        TimecodeRate::Fps5994NonDrop,
    ] {
        assert_eq!(
            Timecode::parse("00:00:00;00", ndf),
            Err(TimecodeError::WrongSeparator)
        );
    }

    // Bad length, non-ASCII, bad separators, non-digits.
    for bad in [
        "",
        "00:00:00:0",
        "00:00:00:000",
        "00:00:00:0\u{00e9}",
        "00-00:00:00",
        "00:00.00:00",
        "00:00:00/00",
        "0a:00:00:00",
    ] {
        assert_eq!(
            Timecode::parse(bad, TimecodeRate::Fps30),
            Err(TimecodeError::InvalidFormat),
            "should reject malformed input {bad:?}"
        );
    }

    // Invalid clock fields.
    assert_eq!(
        Timecode::parse("24:00:00:00", TimecodeRate::Fps30),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::parse("00:60:00:00", TimecodeRate::Fps30),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::parse("00:00:60:00", TimecodeRate::Fps30),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::parse("00:00:00:30", TimecodeRate::Fps30),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::parse("00:00:00:24", TimecodeRate::Fps24),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::parse("00:00:00:60", TimecodeRate::Fps60),
        Err(TimecodeError::InvalidClock)
    );

    // Unaligned sub-frame ticks and invalid tick clocks.
    assert_eq!(
        Timecode::from_ticks(1, 60_000, 30, TimecodeRate::Fps30),
        Err(TimecodeError::UnalignedTicks)
    );
    assert_eq!(
        Timecode::from_ticks(2_001, 60_000, 30, TimecodeRate::Fps30),
        Err(TimecodeError::UnalignedTicks)
    );
    assert_eq!(
        Timecode::from_ticks(0, 0, 30, TimecodeRate::Fps30),
        Err(TimecodeError::UnalignedTicks)
    );
    assert_eq!(
        Timecode::from_ticks(0, 59_999, 30, TimecodeRate::Fps30),
        Err(TimecodeError::UnalignedTicks)
    );

    // Mismatched fps.
    assert_eq!(
        Timecode::from_ticks(0, 60_000, 24, TimecodeRate::Fps30),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::from_ticks(0, 60_000, 0, TimecodeRate::Fps30),
        Err(TimecodeError::InvalidClock)
    );
    assert_eq!(
        Timecode::from_ticks(0, 60_000, 60, TimecodeRate::Fps2997Drop),
        Err(TimecodeError::InvalidClock)
    );

    // Out-of-range ticks and to_ticks error paths.
    assert_eq!(
        Timecode::from_ticks(2_589_408 * 2_000, 60_000, 30, TimecodeRate::Fps2997Drop),
        Err(TimecodeError::OutOfRange)
    );
    let one_sec = Timecode::new(0, 0, 1, 0, TimecodeRate::Fps30).unwrap();
    assert_eq!(one_sec.to_ticks(59_999), Err(TimecodeError::UnalignedTicks));
    let near_end = Timecode::from_frame_index(2_589_407, TimecodeRate::Fps2997Drop).unwrap();
    assert_eq!(
        near_end.to_ticks(u64::MAX - (u64::MAX % 30)),
        Err(TimecodeError::Overflow)
    );

    // to_ticks / from_ticks round-trip across rates.
    let cases = [
        (TimecodeRate::Fps24, 24_000_u64, 24_u64, 1_234_u64),
        (TimecodeRate::Fps25, 25_000, 25, 2_500),
        (TimecodeRate::Fps30, 60_000, 30, 18_000),
        (TimecodeRate::Fps50, 50_000, 50, 5_000),
        (TimecodeRate::Fps60, 60_000, 60, 36_000),
        (TimecodeRate::Fps2997Drop, 60_000, 30, 17_982),
        (TimecodeRate::Fps5994Drop, 60_000, 60, 35_964),
    ];
    for (rate, tps, fps, frame) in cases {
        let tc = Timecode::from_frame_index(frame, rate).unwrap();
        let ticks = tc.to_ticks(tps).unwrap();
        assert_eq!(Timecode::from_ticks(ticks, tps, fps, rate), Ok(tc));
    }
}

#[test]
fn cmx3600_parse_format_roundtrip_cuts_dissolves_wipes() {
    let raw_lf = concat!(
        "TITLE: FORGE TEST REEL\n",
        "FCM: NON-DROP FRAME\n",
        "\n",
        "001  REEL0001 V     C        00:00:00:00 00:00:02:00 00:00:00:00 00:00:02:00\n",
        "* FROM CLIP NAME: shot_a.mov\n",
        "* TO CLIP NAME: shot_b.mov\n",
        "002  REEL0002 A     D    012 00:00:01:00 00:00:03:00 00:00:02:00 00:00:04:00\n",
        "* FROM CLIP NAME: bed.wav\n",
        "003  REEL0003 A1    W001 008 00:00:00:00 00:00:01:15 00:00:04:00 00:00:05:15\n",
        "004  REEL0004 AA    W123 006 00:00:02:00 00:00:03:15 00:00:05:15 00:00:07:00\n",
        "005  REEL0005 AA/V  D    010 00:00:00:10 00:00:02:10 00:00:07:00 00:00:09:00\n",
        "* FROM CLIP NAME: closing.mov\n",
        "* TO CLIP NAME: black\n",
        "* FORGE_TRANSITION: DIP_TO_BLACK\n",
    );
    let raw_crlf = raw_lf.replace('\n', "\r\n");

    let doc_lf = parse_edl(raw_lf, TimecodeRate::Fps30).unwrap();
    let doc_crlf = parse_edl(&raw_crlf, TimecodeRate::Fps30).unwrap();
    assert_eq!(doc_lf, doc_crlf);
    assert_eq!(doc_lf.title, "FORGE TEST REEL");
    assert_eq!(doc_lf.rate, TimecodeRate::Fps30);
    assert_eq!(doc_lf.events.len(), 5);

    assert_eq!(doc_lf.events[0].track, EdlTrack::Video);
    assert_eq!(doc_lf.events[0].edit_type, EdlEditType::Cut);
    assert_eq!(doc_lf.events[0].from_clip_name.as_deref(), Some("shot_a.mov"));
    assert_eq!(doc_lf.events[0].to_clip_name.as_deref(), Some("shot_b.mov"));
    assert!(!doc_lf.events[0].dip_to_black);

    assert_eq!(doc_lf.events[1].track, EdlTrack::Audio);
    assert_eq!(doc_lf.events[1].edit_type, EdlEditType::Dissolve { frames: 12 });
    assert_eq!(doc_lf.events[1].from_clip_name.as_deref(), Some("bed.wav"));

    assert_eq!(doc_lf.events[2].track, EdlTrack::AudioCh(1));
    assert_eq!(
        doc_lf.events[2].edit_type,
        EdlEditType::Wipe { code: 1, frames: 8 }
    );

    assert_eq!(doc_lf.events[3].track, EdlTrack::AudioBoth);
    assert_eq!(
        doc_lf.events[3].edit_type,
        EdlEditType::Wipe { code: 123, frames: 6 }
    );

    assert_eq!(doc_lf.events[4].track, EdlTrack::AudioVideo);
    assert_eq!(doc_lf.events[4].edit_type, EdlEditType::Dissolve { frames: 10 });
    assert!(doc_lf.events[4].dip_to_black);

    let formatted = format_edl(&doc_lf).unwrap();
    let reparsed = parse_edl(&formatted, TimecodeRate::Fps30).unwrap();
    assert_eq!(reparsed, doc_lf);

    // Drop-frame round-trip.
    let df_raw = concat!(
        "TITLE: DF REEL\n",
        "FCM: DROP FRAME\n",
        "001  DFREEL01 V     C        00:00:59;20 00:01:00;12 00:00:59;20 00:01:00;12\n",
    );
    let df_doc = parse_edl(df_raw, TimecodeRate::Fps2997Drop).unwrap();
    let df_formatted = format_edl(&df_doc).unwrap();
    assert!(df_formatted.contains("FCM: DROP FRAME"));
    assert_eq!(parse_edl(&df_formatted, TimecodeRate::Fps2997Drop).unwrap(), df_doc);
}

#[test]
fn cmx3600_rejects_fcm_mismatch_speed_change_and_hostile_input() {
    // FCM mismatch both ways.
    let df_header = "TITLE: T\nFCM: DROP FRAME\n";
    let ndf_header = "TITLE: T\nFCM: NON-DROP FRAME\n";
    assert_eq!(
        parse_edl(df_header, TimecodeRate::Fps30),
        Err(EdlError::FcmMismatch {
            expected_drop_frame: false,
            found_drop_frame: true,
        })
    );
    assert_eq!(
        parse_edl(ndf_header, TimecodeRate::Fps2997Drop),
        Err(EdlError::FcmMismatch {
            expected_drop_frame: true,
            found_drop_frame: false,
        })
    );

    // M2 speed change line.
    let m2 = concat!(
        "TITLE: SPEED\n",
        "FCM: NON-DROP FRAME\n",
        "001  AX       V     C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n",
        "M2   AX       015.0          00:00:00:00\n",
    );
    assert!(matches!(
        parse_edl(m2, TimecodeRate::Fps30),
        Err(EdlError::UnsupportedFeature(_))
    ));

    // > MAX_EDL_BYTES.
    let oversized = "A".repeat(MAX_EDL_BYTES + 1);
    assert_eq!(
        parse_edl(&oversized, TimecodeRate::Fps30),
        Err(EdlError::InputTooLarge {
            len: MAX_EDL_BYTES + 1,
            cap: MAX_EDL_BYTES,
        })
    );

    // > MAX_EDL_EVENTS.
    let mut many = String::from("TITLE: MANY\nFCM: NON-DROP FRAME\n");
    for n in 1..=MAX_EDL_EVENTS {
        many.push_str(&format!(
            "{n:03}  AX       V     C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n"
        ));
    }
    many.push_str(
        "001  AX       V     C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n",
    );
    assert_eq!(
        parse_edl(&many, TimecodeRate::Fps30),
        Err(EdlError::TooManyEvents {
            count: MAX_EDL_EVENTS + 1,
            cap: MAX_EDL_EVENTS,
        })
    );

    // Bare CR and control characters.
    let bare_cr = "TITLE: T\rFCM: NON-DROP FRAME\n";
    assert!(matches!(
        parse_edl(bare_cr, TimecodeRate::Fps30),
        Err(EdlError::InvalidControlChar { byte: b'\r', .. })
    ));
    for byte in *b"\0\x08\t\x0b\x0c\x1b\x7f" {
        let input = format!("TITLE: T{}\nFCM: NON-DROP FRAME\n", byte as char);
        assert!(
            matches!(
                parse_edl(&input, TimecodeRate::Fps30),
                Err(EdlError::InvalidControlChar { byte: b, .. }) if b == byte
            ),
            "should reject control char 0x{byte:02x}"
        );
    }

    // Invalid reel length and characters.
    let long_reel = concat!(
        "TITLE: T\n",
        "FCM: NON-DROP FRAME\n",
        "001  REEL12345 V    C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n",
    );
    assert!(matches!(
        parse_edl(long_reel, TimecodeRate::Fps30),
        Err(EdlError::InvalidReel(_))
    ));
    let non_ascii_reel = concat!(
        "TITLE: T\n",
        "FCM: NON-DROP FRAME\n",
        "001  R\u{00e9}EL     V    C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n",
    );
    assert!(matches!(
        parse_edl(non_ascii_reel, TimecodeRate::Fps30),
        Err(EdlError::InvalidReel(_))
    ));

    // src_out <= src_in, rec_out <= rec_in, and src_dur != rec_dur.
    let src_empty = concat!(
        "TITLE: T\n",
        "FCM: NON-DROP FRAME\n",
        "001  AX       V     C        00:00:01:00 00:00:01:00 00:00:00:00 00:00:01:00\n",
    );
    assert!(matches!(
        parse_edl(src_empty, TimecodeRate::Fps30),
        Err(EdlError::InvalidRange(_))
    ));
    let rec_backwards = concat!(
        "TITLE: T\n",
        "FCM: NON-DROP FRAME\n",
        "001  AX       V     C        00:00:00:00 00:00:01:00 00:00:02:00 00:00:01:00\n",
    );
    assert!(matches!(
        parse_edl(rec_backwards, TimecodeRate::Fps30),
        Err(EdlError::InvalidRange(_))
    ));
    let dur_mismatch = concat!(
        "TITLE: T\n",
        "FCM: NON-DROP FRAME\n",
        "001  AX       V     C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:02:00\n",
    );
    assert_eq!(
        parse_edl(dur_mismatch, TimecodeRate::Fps30),
        Err(EdlError::DurationMismatch {
            src_frames: 30,
            rec_frames: 60,
        })
    );

    // Invalid event number.
    let zero_event = concat!(
        "TITLE: T\n",
        "FCM: NON-DROP FRAME\n",
        "000  AX       V     C        00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00\n",
    );
    assert_eq!(
        parse_edl(zero_event, TimecodeRate::Fps30),
        Err(EdlError::InvalidEventNumber(0))
    );

    // Invalid title on format_edl.
    let long_title = "X".repeat(71);
    for bad_title in ["", long_title.as_str(), "BAD\nTITLE", "CAF\u{00c9}"] {
        let doc = EdlDocument {
            title: bad_title.to_string(),
            rate: TimecodeRate::Fps30,
            events: Vec::new(),
        };
        assert!(
            matches!(format_edl(&doc), Err(EdlError::InvalidTitle(_))),
            "format_edl should reject title {bad_title:?}"
        );
    }
}

#[test]
fn nle_timeline_edl_export_import_roundtrip() {
    let tps = 60_000_u64;
    let fps = 30_u64;
    let rate = TimecodeRate::Fps30;

    let mut tl = NleTimeline::new(tps, fps, 4, 16);
    let v1 = tl.add_track_kind("V1", TrackKind::Video).unwrap();
    let a1 = tl.add_track_kind("A1", TrackKind::Audio).unwrap();

    let _c1 = tl.add_clip(v1, 10, 0, 60_000, 0, 120_000).unwrap();
    let c2 = tl.add_clip(v1, 11, 60_000, 60_000, 10_000, 120_000).unwrap();
    let c3 = tl.add_clip(v1, 12, 120_000, 60_000, 20_000, 120_000).unwrap();
    let c4 = tl.add_clip(v1, 13, 180_000, 60_000, 30_000, 120_000).unwrap();
    let _aud = tl.add_clip(a1, 20, 0, 240_000, 0, 240_000).unwrap();

    tl.set_transition(c2, 6, TransitionKind::CrossDissolve).unwrap();
    tl.set_transition(c3, 8, TransitionKind::HorizontalWipe).unwrap();
    tl.set_transition(c4, 10, TransitionKind::DipToBlack).unwrap();

    let reel_for_asset = |id: u32| match id {
        10 => Some("REEL10".to_string()),
        11 => Some("REEL11".to_string()),
        12 => Some("REEL12".to_string()),
        13 => Some("REEL13".to_string()),
        20 => Some("AUDIO20".to_string()),
        _ => None,
    };
    let asset_for_reel = |reel: &str| match reel {
        "REEL10" => Some(10),
        "REEL11" => Some(11),
        "REEL12" => Some(12),
        "REEL13" => Some(13),
        "AUDIO20" => Some(20),
        _ => None,
    };

    let exported = export_timeline_edl(&tl, "TIMELINE ROUNDTRIP", rate, reel_for_asset).unwrap();
    assert_eq!(exported.events.len(), 5);
    assert_eq!(exported.events[0].edit_type, EdlEditType::Cut);
    assert_eq!(exported.events[1].track, EdlTrack::AudioCh(1));
    assert_eq!(exported.events[1].edit_type, EdlEditType::Cut);
    assert_eq!(exported.events[2].edit_type, EdlEditType::Dissolve { frames: 6 });
    assert!(!exported.events[2].dip_to_black);
    assert_eq!(
        exported.events[3].edit_type,
        EdlEditType::Wipe { code: 1, frames: 8 }
    );
    assert_eq!(exported.events[4].edit_type, EdlEditType::Dissolve { frames: 10 });
    assert!(exported.events[4].dip_to_black);

    let text = format_edl(&exported).unwrap();
    let parsed = parse_edl(&text, rate).unwrap();
    assert_eq!(parsed, exported);

    let imported = import_edl_into_timeline(&parsed, tps, 4, 16, asset_for_reel).unwrap();
    assert_eq!(imported.state().fps, fps);
    assert_eq!(imported.state().ticks_per_sec, tps);
    assert_eq!(imported.state().tracks.len(), 2);
    assert_eq!(imported.state().clips.len(), 5);
    assert_eq!(imported.total_duration_ticks(), tl.total_duration_ticks());

    let mut video_clips: Vec<_> = imported
        .state()
        .clips
        .values()
        .filter(|c| imported.state().track_kind(c.track_id) == Some(TrackKind::Video))
        .collect();
    video_clips.sort_by_key(|c| c.start_tick);
    assert_eq!(video_clips.len(), 4);
    assert_eq!(
        (
            video_clips[0].asset_id,
            video_clips[0].start_tick,
            video_clips[0].duration_ticks,
            video_clips[0].source_in_tick,
            imported.transition(video_clips[0].id),
        ),
        (10, 0, 60_000, 0, None)
    );
    assert_eq!(
        (
            video_clips[1].asset_id,
            video_clips[1].start_tick,
            video_clips[1].duration_ticks,
            video_clips[1].source_in_tick,
            imported.transition(video_clips[1].id),
        ),
        (
            11,
            60_000,
            60_000,
            10_000,
            Some((TransitionKind::CrossDissolve, 6))
        )
    );
    assert_eq!(
        (
            video_clips[2].asset_id,
            video_clips[2].start_tick,
            video_clips[2].duration_ticks,
            video_clips[2].source_in_tick,
            imported.transition(video_clips[2].id),
        ),
        (
            12,
            120_000,
            60_000,
            20_000,
            Some((TransitionKind::HorizontalWipe, 8))
        )
    );
    assert_eq!(
        (
            video_clips[3].asset_id,
            video_clips[3].start_tick,
            video_clips[3].duration_ticks,
            video_clips[3].source_in_tick,
            imported.transition(video_clips[3].id),
        ),
        (
            13,
            180_000,
            60_000,
            30_000,
            Some((TransitionKind::DipToBlack, 10))
        )
    );

    let audio_clips: Vec<_> = imported
        .state()
        .clips
        .values()
        .filter(|c| imported.state().track_kind(c.track_id) == Some(TrackKind::Audio))
        .collect();
    assert_eq!(audio_clips.len(), 1);
    assert_eq!(
        (
            audio_clips[0].asset_id,
            audio_clips[0].start_tick,
            audio_clips[0].duration_ticks,
            audio_clips[0].source_in_tick,
        ),
        (20, 0, 240_000, 0)
    );

    // Atomic failure: unmapped reel.
    assert_eq!(
        import_edl_into_timeline(&parsed, tps, 4, 16, |reel| {
            if reel == "REEL13" {
                None
            } else {
                asset_for_reel(reel)
            }
        }),
        Err(EdlError::UnmappedReel("REEL13".to_string()))
    );

    // Atomic failure: overlapping clips on the same track.
    let overlap_doc = EdlDocument {
        title: "OVERLAP".to_string(),
        rate,
        events: vec![
            EdlEvent {
                number: 1,
                reel: "REEL10".to_string(),
                track: EdlTrack::Video,
                edit_type: EdlEditType::Cut,
                src_in: Timecode::from_frame_index(0, rate).unwrap(),
                src_out: Timecode::from_frame_index(30, rate).unwrap(),
                rec_in: Timecode::from_frame_index(0, rate).unwrap(),
                rec_out: Timecode::from_frame_index(30, rate).unwrap(),
                from_clip_name: None,
                to_clip_name: None,
                dip_to_black: false,
            },
            EdlEvent {
                number: 2,
                reel: "REEL11".to_string(),
                track: EdlTrack::Video,
                edit_type: EdlEditType::Cut,
                src_in: Timecode::from_frame_index(0, rate).unwrap(),
                src_out: Timecode::from_frame_index(30, rate).unwrap(),
                rec_in: Timecode::from_frame_index(15, rate).unwrap(),
                rec_out: Timecode::from_frame_index(45, rate).unwrap(),
                from_clip_name: None,
                to_clip_name: None,
                dip_to_black: false,
            },
        ],
    };
    assert_eq!(
        import_edl_into_timeline(&overlap_doc, tps, 4, 16, asset_for_reel),
        Err(EdlError::Timeline(EditError::OverlapDetected))
    );

    // Atomic failure: clip limit exceeded.
    assert_eq!(
        import_edl_into_timeline(&parsed, tps, 4, 2, asset_for_reel),
        Err(EdlError::Timeline(EditError::ClipLimitExceeded))
    );

    // Atomic failure: unaligned clip on export.
    let mut unaligned = NleTimeline::new(tps, fps, 2, 4);
    let uv = unaligned.add_track_kind("V1", TrackKind::Video).unwrap();
    unaligned.add_clip(uv, 10, 0, 2_001, 0, 4_000).unwrap();
    assert_eq!(
        export_timeline_edl(&unaligned, "UNALIGNED", rate, reel_for_asset),
        Err(EdlError::Timecode(TimecodeError::UnalignedTicks))
    );

    // Atomic failure: mismatched fps on export.
    assert_eq!(
        export_timeline_edl(&tl, "BAD RATE", TimecodeRate::Fps24, reel_for_asset),
        Err(EdlError::RateMismatch)
    );
}
