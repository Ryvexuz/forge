//! Integration tests for `studio_render::aov_layout`.

use std::collections::BTreeMap;

use studio_render::aov_layout::{
    AovError, AovLayout, AovSpec, ChannelType, MAX_CHANNELS_PER_AOV, f16_bits_to_f32,
    f32_to_f16_bits, f32_to_u32_saturating,
};

fn spec(name: &str, channels: &[&str], ty: ChannelType) -> AovSpec {
    AovSpec::new(name, channels, ty)
}

fn rgba(name: &str, ty: ChannelType) -> AovSpec {
    spec(name, &["R", "G", "B", "A"], ty)
}

fn names(layout: &AovLayout) -> Vec<&str> {
    layout.entries.iter().map(|e| e.name.as_str()).collect()
}

fn assert_invariants(layout: &AovLayout) {
    let mut total = 0usize;
    for (i, e) in layout.entries.iter().enumerate() {
        assert_eq!(
            e.byte_offset % e.ty.size_bytes(),
            0,
            "{} misaligned",
            e.name
        );
        assert_eq!(e.byte_len, e.channel_names.len() * e.ty.size_bytes());
        assert!(e.byte_offset + e.byte_len <= layout.pixel_stride_bytes);
        for other in &layout.entries[i + 1..] {
            let disjoint = e.byte_offset + e.byte_len <= other.byte_offset
                || other.byte_offset + other.byte_len <= e.byte_offset;
            assert!(disjoint, "{} overlaps {}", e.name, other.name);
        }
        total += e.byte_len;
    }
    assert!(layout.pixel_stride_bytes >= total);
    assert_eq!(layout.pixel_stride_bytes % 4, 0);
}

fn f16_layout() -> AovLayout {
    AovLayout::plan(&[spec("h", &["x"], ChannelType::F16)]).expect("plan")
}

fn pack_f16(v: f32) -> u16 {
    let layout = f16_layout();
    let mut values = BTreeMap::new();
    values.insert("h".to_owned(), vec![v]);
    let mut out = vec![0u8; layout.pixel_stride_bytes];
    layout.pack_pixel_f32(&values, &mut out).expect("pack");
    u16::from_le_bytes([out[0], out[1]])
}

#[test]
fn single_beauty_rgba_layout() {
    let layout = AovLayout::plan(&[rgba("beauty", ChannelType::F32)]).expect("plan");
    assert_eq!(layout.entries.len(), 1);
    let e = &layout.entries[0];
    assert_eq!(e.name, "beauty");
    assert_eq!(e.channel_names, ["R", "G", "B", "A"]);
    assert_eq!(e.ty, ChannelType::F32);
    assert_eq!(e.byte_offset, 0);
    assert_eq!(e.byte_len, 16);
    assert_eq!(layout.pixel_stride_bytes, 16);
    assert_invariants(&layout);
}

#[test]
fn beauty_is_first_even_if_declared_last() {
    let layout = AovLayout::plan(&[
        spec("albedo", &["R", "G", "B"], ChannelType::F16),
        spec("Z", &["Z"], ChannelType::F32),
        rgba("beauty", ChannelType::F32),
    ])
    .expect("plan");
    assert_eq!(names(&layout), ["beauty", "Z", "albedo"]);
    assert_eq!(layout.entries[0].byte_offset, 0);
    assert_invariants(&layout);
}

#[test]
fn non_beauty_aovs_sorted_by_name_and_channels_keep_order() {
    let layout = AovLayout::plan(&[
        spec("normal", &["Z", "Y", "X"], ChannelType::F32),
        spec("depth", &["Z"], ChannelType::F32),
        spec("albedo", &["B", "G", "R"], ChannelType::F32),
    ])
    .expect("plan");
    assert_eq!(names(&layout), ["albedo", "depth", "normal"]);
    assert_eq!(layout.entries[0].channel_names, ["B", "G", "R"]);
    assert_eq!(layout.entries[2].channel_names, ["Z", "Y", "X"]);
    let offsets: Vec<usize> = layout.entries.iter().map(|e| e.byte_offset).collect();
    assert_eq!(offsets, [0, 12, 16]);
    assert_eq!(layout.pixel_stride_bytes, 28);
    assert_invariants(&layout);
}

#[test]
fn plan_is_invariant_under_input_permutation() {
    let base = vec![
        rgba("beauty", ChannelType::F16),
        spec("depth", &["Z"], ChannelType::F32),
        spec("objectId", &["id"], ChannelType::U32),
        spec("motion", &["u", "v"], ChannelType::F16),
        spec("diffuse.direct", &["R", "G", "B"], ChannelType::F16),
    ];
    let reference = AovLayout::plan(&base).expect("plan");
    assert_invariants(&reference);
    // All rotations plus all reversals of rotations.
    for shift in 0..base.len() {
        let mut rotated = base.clone();
        rotated.rotate_left(shift);
        assert_eq!(AovLayout::plan(&rotated).expect("plan"), reference);
        rotated.reverse();
        assert_eq!(AovLayout::plan(&rotated).expect("plan"), reference);
    }
}

#[test]
fn f16_entry_followed_by_f32_is_aligned_with_padding() {
    let layout = AovLayout::plan(&[
        spec("a", &["R", "G", "B"], ChannelType::F16), // 6 bytes
        spec("b", &["Z"], ChannelType::F32),           // needs 4-byte alignment
    ])
    .expect("plan");
    assert_eq!(layout.entries[0].byte_offset, 0);
    assert_eq!(layout.entries[0].byte_len, 6);
    assert_eq!(layout.entries[1].byte_offset, 8);
    assert_eq!(layout.pixel_stride_bytes, 12);
    assert_invariants(&layout);
}

#[test]
fn f16_entries_pack_tightly_and_stride_is_padded_to_four() {
    let layout = AovLayout::plan(&[
        spec("a", &["x"], ChannelType::F16),
        spec("b", &["x", "y", "z"], ChannelType::F16),
    ])
    .expect("plan");
    assert_eq!(layout.entries[0].byte_offset, 0);
    assert_eq!(layout.entries[1].byte_offset, 2);
    assert_eq!(layout.pixel_stride_bytes, 8);
    let odd = AovLayout::plan(&[spec("a", &["x"], ChannelType::F16)]).expect("plan");
    assert_eq!(odd.pixel_stride_bytes, 4);
    assert_invariants(&layout);
    assert_invariants(&odd);
}

#[test]
fn u32_id_aov_is_aligned_and_round_trips() {
    let layout = AovLayout::plan(&[
        spec("beauty", &["R", "G", "B"], ChannelType::F16),
        spec("objectId", &["id"], ChannelType::U32),
    ])
    .expect("plan");
    let id = layout.entry("objectId").expect("entry");
    assert_eq!(id.ty, ChannelType::U32);
    assert_eq!(id.byte_offset, 8);
    assert_eq!(id.byte_len, 4);
    assert_eq!(layout.pixel_stride_bytes, 12);
    assert_invariants(&layout);

    let mut values = BTreeMap::new();
    values.insert("beauty".to_owned(), vec![1.0, 0.5, 0.25]);
    values.insert("objectId".to_owned(), vec![123_456.0]);
    let mut out = vec![0xAAu8; 12];
    layout.pack_pixel_f32(&values, &mut out).expect("pack");
    assert_eq!(&out[8..12], &123_456u32.to_le_bytes());
    assert_eq!(&out[6..8], &[0, 0], "padding must be zeroed");
    assert_eq!(layout.unpack_pixel_f32(&out).expect("unpack"), values);
}

#[test]
fn duplicate_aov_rejected_in_any_order() {
    let a = [
        spec("depth", &["Z"], ChannelType::F32),
        rgba("beauty", ChannelType::F32),
        spec("depth", &["Z"], ChannelType::F16),
    ];
    assert_eq!(
        AovLayout::plan(&a),
        Err(AovError::DuplicateAov("depth".to_owned()))
    );
    let mut b = a.clone();
    b.reverse();
    assert_eq!(
        AovLayout::plan(&b),
        Err(AovError::DuplicateAov("depth".to_owned()))
    );
}

#[test]
fn duplicate_channel_rejected() {
    let r = AovLayout::plan(&[spec("beauty", &["R", "G", "R"], ChannelType::F32)]);
    assert_eq!(
        r,
        Err(AovError::DuplicateChannel(
            "beauty".to_owned(),
            "R".to_owned()
        ))
    );
}

#[test]
fn empty_names_rejected() {
    assert_eq!(
        AovLayout::plan(&[spec("", &["R"], ChannelType::F32)]),
        Err(AovError::EmptyName)
    );
    assert_eq!(
        AovLayout::plan(&[spec("beauty", &["R", ""], ChannelType::F32)]),
        Err(AovError::EmptyName)
    );
}

#[test]
fn invalid_name_characters_rejected() {
    for bad in [
        "1beauty", "_x", ".x", "a b", "a-b", "a/b", "é", "beauty!", "a\\b",
    ] {
        assert_eq!(
            AovLayout::plan(&[spec(bad, &["R"], ChannelType::F32)]),
            Err(AovError::InvalidName(bad.to_owned())),
            "aov name {bad:?}"
        );
        assert_eq!(
            AovLayout::plan(&[spec("ok", &[bad], ChannelType::F32)]),
            Err(AovError::InvalidName(bad.to_owned())),
            "channel name {bad:?}"
        );
    }
    for good in ["a", "Z", "diffuse.direct", "crypto_00", "aB9._"] {
        assert!(AovLayout::plan(&[spec(good, &[good], ChannelType::F32)]).is_ok());
    }
}

#[test]
fn no_channels_and_too_many_channels_rejected() {
    assert_eq!(
        AovLayout::plan(&[spec("depth", &[], ChannelType::F32)]),
        Err(AovError::NoChannels("depth".to_owned()))
    );
    let many: Vec<String> = (0..=MAX_CHANNELS_PER_AOV)
        .map(|i| format!("c{i}"))
        .collect();
    let too_many = AovSpec {
        name: "wide".to_owned(),
        channels: many.clone(),
        ty: ChannelType::F16,
    };
    assert_eq!(
        AovLayout::plan(&[too_many]),
        Err(AovError::TooManyChannels("wide".to_owned()))
    );
    let max = AovSpec {
        name: "wide".to_owned(),
        channels: many[..MAX_CHANNELS_PER_AOV].to_vec(),
        ty: ChannelType::F16,
    };
    assert!(AovLayout::plan(&[max]).is_ok());
}

#[test]
fn empty_spec_list_rejected() {
    assert_eq!(AovLayout::plan(&[]), Err(AovError::Empty));
}

#[test]
fn buffer_len_checked_and_overflow_detected() {
    let layout = AovLayout::plan(&[rgba("beauty", ChannelType::F32)]).expect("plan");
    assert_eq!(layout.buffer_len(1920, 1080), Ok(1920 * 1080 * 16));
    assert_eq!(layout.buffer_len(32_768, 32_768), Ok(32_768 * 32_768 * 16));
    assert_eq!(layout.buffer_len(usize::MAX, 2), Err(AovError::Overflow));
    assert_eq!(
        layout.buffer_len(usize::MAX / 16 + 1, 1),
        Err(AovError::Overflow)
    );
    assert_eq!(layout.buffer_len(0, 10), Err(AovError::BufferSizeMismatch));
    assert_eq!(layout.buffer_len(10, 0), Err(AovError::BufferSizeMismatch));
}

#[test]
fn channel_offset_lookup() {
    let layout = AovLayout::plan(&[
        spec("normal", &["X", "Y", "Z"], ChannelType::F16),
        rgba("beauty", ChannelType::F32),
        spec("depth", &["Z"], ChannelType::F32),
    ])
    .expect("plan");
    // beauty 0..16, depth 16..20, normal 20..26, stride 28.
    assert_eq!(layout.channel_offset("beauty", "R"), Ok(0));
    assert_eq!(layout.channel_offset("beauty", "A"), Ok(12));
    assert_eq!(layout.channel_offset("depth", "Z"), Ok(16));
    assert_eq!(layout.channel_offset("normal", "X"), Ok(20));
    assert_eq!(layout.channel_offset("normal", "Z"), Ok(24));
    assert_eq!(layout.pixel_stride_bytes, 28);
    assert_invariants(&layout);
}

#[test]
fn unknown_aov_and_channel_reported() {
    let layout = AovLayout::plan(&[rgba("beauty", ChannelType::F32)]).expect("plan");
    assert_eq!(
        layout.channel_offset("depth", "Z"),
        Err(AovError::UnknownAov("depth".to_owned()))
    );
    assert_eq!(
        layout.channel_offset("beauty", "Z"),
        Err(AovError::UnknownAov("beauty/Z".to_owned()))
    );
    let mut values = BTreeMap::new();
    values.insert("beauty".to_owned(), vec![0.0; 4]);
    values.insert("extra".to_owned(), vec![0.0]);
    let mut out = vec![0u8; 16];
    assert_eq!(
        layout.pack_pixel_f32(&values, &mut out),
        Err(AovError::UnknownAov("extra".to_owned()))
    );
}

#[test]
fn f32_round_trip_is_bit_exact() {
    let layout = AovLayout::plan(&[
        rgba("beauty", ChannelType::F32),
        spec("misc", &["a", "b", "c", "d"], ChannelType::F32),
    ])
    .expect("plan");
    let tricky = [
        f32::from_bits(0x7fc0_1234), // NaN with payload
        -0.0,
        f32::MIN_POSITIVE / 8.0, // subnormal
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::MAX,
        1.0e-30,
        -123.456,
    ];
    let mut values = BTreeMap::new();
    values.insert("beauty".to_owned(), tricky[..4].to_vec());
    values.insert("misc".to_owned(), tricky[4..].to_vec());
    let mut out = vec![0u8; layout.pixel_stride_bytes];
    layout.pack_pixel_f32(&values, &mut out).expect("pack");
    assert_eq!(&out[0..4], &0x7fc0_1234u32.to_le_bytes(), "little-endian");
    let back = layout.unpack_pixel_f32(&out).expect("unpack");
    for (name, vals) in &values {
        let got: Vec<u32> = back[name].iter().map(|v| v.to_bits()).collect();
        let want: Vec<u32> = vals.iter().map(|v| v.to_bits()).collect();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn f16_known_values() {
    assert_eq!(pack_f16(1.0), 0x3c00);
    assert_eq!(pack_f16(-2.0), 0xc000);
    assert_eq!(pack_f16(0.5), 0x3800);
    assert_eq!(pack_f16(65504.0), 0x7bff);
    assert_eq!(pack_f16(0.0), 0x0000);
    assert_eq!(pack_f16(-0.0), 0x8000);
    // Smallest subnormal 2^-24 and largest subnormal (1023 * 2^-24).
    assert_eq!(pack_f16(2.0f32.powi(-24)), 0x0001);
    assert_eq!(pack_f16(1023.0 * 2.0f32.powi(-24)), 0x03ff);
    // Smallest normal 2^-14.
    assert_eq!(pack_f16(2.0f32.powi(-14)), 0x0400);
    assert_eq!(pack_f16(f32::INFINITY), 0x7c00);
    assert_eq!(pack_f16(f32::NEG_INFINITY), 0xfc00);
    assert_eq!(pack_f16(1.0e6), 0x7c00, "overflow to inf");
    assert_eq!(pack_f16(1.0e-10), 0x0000, "underflow to zero");
    let nan = pack_f16(f32::NAN);
    assert_eq!(nan & 0x7c00, 0x7c00);
    assert_ne!(nan & 0x03ff, 0, "NaN must stay NaN");
    // Decoding.
    assert_eq!(f16_bits_to_f32(0x3c00), 1.0);
    assert_eq!(f16_bits_to_f32(0x7bff), 65504.0);
    assert_eq!(f16_bits_to_f32(0x0001), 2.0f32.powi(-24));
    assert_eq!(f16_bits_to_f32(0x7c00), f32::INFINITY);
    assert!(f16_bits_to_f32(0x7e00).is_nan());
    assert_eq!(f16_bits_to_f32(0x8000).to_bits(), (-0.0f32).to_bits());
}

#[test]
fn f16_round_to_nearest_even_ties() {
    let ulp = 2.0f32.powi(-10); // half ulp at 1.0
    // Tie between 0x3c00 (even) and 0x3c01 -> even.
    assert_eq!(f32_to_f16_bits(1.0 + ulp / 2.0), 0x3c00);
    // Tie between 0x3c01 and 0x3c02 (even) -> 0x3c02.
    assert_eq!(f32_to_f16_bits(1.0 + 3.0 * ulp / 2.0), 0x3c02);
    // Just above / below a tie rounds to nearest.
    assert_eq!(f32_to_f16_bits(1.0 + ulp / 2.0 + 2.0f32.powi(-20)), 0x3c01);
    assert_eq!(
        f32_to_f16_bits(1.0 + 3.0 * ulp / 2.0 - 2.0f32.powi(-20)),
        0x3c01
    );
    // Tie at the top of the range: 65520 is halfway between 65504 (odd) and inf.
    assert_eq!(f32_to_f16_bits(65520.0), 0x7c00);
    assert_eq!(f32_to_f16_bits(65519.0), 0x7bff);
    // Subnormal ties: 2^-25 is halfway between 0 (even) and 2^-24 -> 0.
    assert_eq!(f32_to_f16_bits(2.0f32.powi(-25)), 0x0000);
    // 3 * 2^-25 is halfway between 0x0001 and 0x0002 (even) -> 0x0002.
    assert_eq!(f32_to_f16_bits(3.0 * 2.0f32.powi(-25)), 0x0002);
    // Slightly above half of the smallest subnormal rounds up.
    assert_eq!(f32_to_f16_bits(1.5 * 2.0f32.powi(-25)), 0x0001);
    // Rounding the largest subnormal up carries into the smallest normal.
    assert_eq!(f32_to_f16_bits(1023.5 * 2.0f32.powi(-24)), 0x0400);
}

#[test]
fn f16_conversion_matches_exhaustive_round_trip() {
    // Every finite half value must decode and re-encode to the same bits.
    for bits in 0u16..=u16::MAX {
        let exp = (bits >> 10) & 0x1f;
        let v = f16_bits_to_f32(bits);
        if exp == 0x1f && bits & 0x03ff != 0 {
            assert!(v.is_nan());
            continue;
        }
        assert_eq!(f32_to_f16_bits(v), bits, "bits {bits:#06x}");
    }
}

#[test]
fn u32_saturating_cast() {
    assert_eq!(f32_to_u32_saturating(f32::NAN), 0);
    assert_eq!(f32_to_u32_saturating(-1.0), 0);
    assert_eq!(f32_to_u32_saturating(f32::NEG_INFINITY), 0);
    assert_eq!(f32_to_u32_saturating(1.0e20), u32::MAX);
    assert_eq!(f32_to_u32_saturating(f32::INFINITY), u32::MAX);
    assert_eq!(f32_to_u32_saturating(3.9), 3);
    assert_eq!(f32_to_u32_saturating(16_777_216.0), 16_777_216);

    let layout =
        AovLayout::plan(&[spec("id", &["a", "b", "c", "d"], ChannelType::U32)]).expect("plan");
    let mut values = BTreeMap::new();
    values.insert("id".to_owned(), vec![f32::NAN, -5.0, 1.0e12, 42.0]);
    let mut out = vec![0u8; 16];
    layout.pack_pixel_f32(&values, &mut out).expect("pack");
    let words: Vec<u32> = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert_eq!(words, [0, 0, u32::MAX, 42]);
}

#[test]
fn pack_buffer_size_mismatch() {
    let layout = AovLayout::plan(&[
        rgba("beauty", ChannelType::F32),
        spec("depth", &["Z"], ChannelType::F32),
    ])
    .expect("plan");
    let mut values = BTreeMap::new();
    values.insert("beauty".to_owned(), vec![1.0; 4]);
    values.insert("depth".to_owned(), vec![2.0]);
    let mut short = vec![0u8; 19];
    assert_eq!(
        layout.pack_pixel_f32(&values, &mut short),
        Err(AovError::BufferSizeMismatch)
    );
    let mut long = vec![0u8; 21];
    assert_eq!(
        layout.pack_pixel_f32(&values, &mut long),
        Err(AovError::BufferSizeMismatch)
    );
    assert_eq!(
        layout.unpack_pixel_f32(&short),
        Err(AovError::BufferSizeMismatch)
    );
}

#[test]
fn pack_rejects_wrong_channel_count_and_missing_aov_without_writing() {
    let layout = AovLayout::plan(&[
        rgba("beauty", ChannelType::F32),
        spec("depth", &["Z"], ChannelType::F32),
    ])
    .expect("plan");
    let mut out = vec![0x5Au8; 20];

    let mut wrong_count = BTreeMap::new();
    wrong_count.insert("beauty".to_owned(), vec![1.0; 3]);
    wrong_count.insert("depth".to_owned(), vec![2.0]);
    assert_eq!(
        layout.pack_pixel_f32(&wrong_count, &mut out),
        Err(AovError::BufferSizeMismatch)
    );

    let mut missing = BTreeMap::new();
    missing.insert("beauty".to_owned(), vec![1.0; 4]);
    assert_eq!(
        layout.pack_pixel_f32(&missing, &mut out),
        Err(AovError::BufferSizeMismatch)
    );
    assert!(out.iter().all(|&b| b == 0x5A), "failed pack must not write");
}

#[test]
fn hand_built_inconsistent_layout_fails_closed() {
    let mut layout = AovLayout::plan(&[rgba("beauty", ChannelType::F32)]).expect("plan");
    layout.entries[0].byte_offset = 8; // now runs past the 16-byte stride
    let mut values = BTreeMap::new();
    values.insert("beauty".to_owned(), vec![0.0; 4]);
    let mut out = vec![0u8; 16];
    assert_eq!(
        layout.pack_pixel_f32(&values, &mut out),
        Err(AovError::BufferSizeMismatch)
    );
    assert_eq!(
        layout.unpack_pixel_f32(&out),
        Err(AovError::BufferSizeMismatch)
    );
}

#[test]
fn mixed_layout_pack_unpack_round_trip() {
    let layout = AovLayout::plan(&[
        spec("motion", &["u", "v"], ChannelType::F16),
        rgba("beauty", ChannelType::F16),
        spec("depth", &["Z"], ChannelType::F32),
        spec("objectId", &["id"], ChannelType::U32),
    ])
    .expect("plan");
    // beauty 0..8, depth 8..12, motion 12..16, objectId 16..20.
    assert_eq!(names(&layout), ["beauty", "depth", "motion", "objectId"]);
    assert_eq!(layout.pixel_stride_bytes, 20);
    assert_invariants(&layout);
    let mut values = BTreeMap::new();
    values.insert("beauty".to_owned(), vec![0.25, 0.5, 1.0, 2.0]);
    values.insert("depth".to_owned(), vec![12.345_678]);
    values.insert("motion".to_owned(), vec![-1.5, 0.125]);
    values.insert("objectId".to_owned(), vec![7.0]);
    let mut out = vec![0u8; 20];
    layout.pack_pixel_f32(&values, &mut out).expect("pack");
    // All chosen values are exactly representable, so the round trip is exact.
    assert_eq!(layout.unpack_pixel_f32(&out).expect("unpack"), values);
    assert_eq!(layout.channel_offset("motion", "v").expect("offset"), 14);
    assert_eq!(&out[14..16], &f32_to_f16_bits(0.125).to_le_bytes());
}

#[test]
fn error_display_is_descriptive() {
    let e = AovError::DuplicateChannel("beauty".to_owned(), "R".to_owned());
    assert_eq!(e.to_string(), "duplicate channel `R` in AOV `beauty`");
    assert!(AovError::Overflow.to_string().contains("overflow"));
}
