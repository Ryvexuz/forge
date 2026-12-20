use gis_core::utm_zone::{
    UtmZone, UtmZoneError, band_for_latitude, central_meridian, parse_zone, zone_bounds, zone_for,
};

#[test]
fn london_is_30u() {
    let z = zone_for(51.5, -0.12).unwrap();
    assert_eq!(
        z,
        UtmZone {
            number: 30,
            band: 'U',
            north: true,
        }
    );
    assert_eq!(z.to_string(), "30U");
}

#[test]
fn berlin_is_33u() {
    let z = zone_for(52.52, 13.40).unwrap();
    assert_eq!(
        z,
        UtmZone {
            number: 33,
            band: 'U',
            north: true,
        }
    );
    assert_eq!(z.to_string(), "33U");
}

#[test]
fn sydney_is_56h() {
    let z = zone_for(-33.87, 151.21).unwrap();
    assert_eq!(
        z,
        UtmZone {
            number: 56,
            band: 'H',
            north: false,
        }
    );
    assert_eq!(z.to_string(), "56H");
}

#[test]
fn new_york_is_18t() {
    let z = zone_for(40.71, -74.0).unwrap();
    assert_eq!(
        z,
        UtmZone {
            number: 18,
            band: 'T',
            north: true,
        }
    );
    assert_eq!(z.to_string(), "18T");
}

#[test]
fn bergen_norway_exception_is_32v() {
    let z = zone_for(60.39, 5.32).unwrap();
    assert_eq!(
        z,
        UtmZone {
            number: 32,
            band: 'V',
            north: true,
        }
    );
    assert_eq!(z.to_string(), "32V");
}

#[test]
fn norway_exception_boundaries() {
    // Just south of Norway rule -> standard 31U.
    assert_eq!(zone_for(55.99, 5.0).unwrap().to_string(), "31U");
    // Inclusive lower bounds (56, 3) -> 32V.
    assert_eq!(zone_for(56.0, 3.0).unwrap().to_string(), "32V");
    // Just west of lon 3 -> standard 31V.
    assert_eq!(zone_for(60.0, 2.999).unwrap().to_string(), "31V");
    // Just below exclusive upper bounds (64, 12) -> 32V.
    assert_eq!(zone_for(63.999, 11.999).unwrap().to_string(), "32V");
    // At lat 64 (band W) -> standard 31W.
    assert_eq!(zone_for(64.0, 5.0).unwrap().to_string(), "31W");
    // At lon 12 -> standard 33V.
    assert_eq!(zone_for(60.0, 12.0).unwrap().to_string(), "33V");
}

#[test]
fn svalbard_longyearbyen_is_33x() {
    let z = zone_for(78.2, 15.6).unwrap();
    assert_eq!(
        z,
        UtmZone {
            number: 33,
            band: 'X',
            north: true,
        }
    );
    assert_eq!(z.to_string(), "33X");
}

#[test]
fn svalbard_boundaries_at_9_21_33_42() {
    // [0, 9) -> 31X
    assert_eq!(zone_for(72.0, 0.0).unwrap().to_string(), "31X");
    assert_eq!(zone_for(84.0, 8.999).unwrap().to_string(), "31X");
    // [9, 21) -> 33X
    assert_eq!(zone_for(75.0, 9.0).unwrap().to_string(), "33X");
    assert_eq!(zone_for(75.0, 20.999).unwrap().to_string(), "33X");
    // [21, 33) -> 35X
    assert_eq!(zone_for(75.0, 21.0).unwrap().to_string(), "35X");
    assert_eq!(zone_for(75.0, 32.999).unwrap().to_string(), "35X");
    // [33, 42) -> 37X
    assert_eq!(zone_for(75.0, 33.0).unwrap().to_string(), "37X");
    assert_eq!(zone_for(75.0, 41.999).unwrap().to_string(), "37X");
    // At lon 42 -> normal zone 38X
    assert_eq!(zone_for(75.0, 42.0).unwrap().to_string(), "38X");
    // Just west of lon 0 -> normal zone 30X
    assert_eq!(zone_for(75.0, -0.001).unwrap().to_string(), "30X");
    // Just south of lat 72 -> normal band W zones (no Svalbard override)
    assert_eq!(zone_for(71.999, 15.6).unwrap().to_string(), "33W");
    assert_eq!(zone_for(71.999, 25.0).unwrap().to_string(), "35W");
    assert_eq!(zone_for(71.999, 8.0).unwrap().to_string(), "32W");
}

#[test]
fn band_for_latitude_extremes_and_all_bands() {
    assert_eq!(band_for_latitude(-80.0), Ok('C'));
    assert_eq!(band_for_latitude(84.0), Ok('X'));
    assert_eq!(band_for_latitude(72.0), Ok('X'));
    assert_eq!(band_for_latitude(80.0), Ok('X'));
    assert_eq!(band_for_latitude(71.999_999_999_999_99), Ok('W'));
    assert_eq!(band_for_latitude(-0.0), Ok('N'));
    assert_eq!(band_for_latitude(0.0), Ok('N'));
    assert_eq!(band_for_latitude(-0.001), Ok('M'));

    let expected = [
        'C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'P', 'Q', 'R', 'S', 'T', 'U', 'V',
        'W', 'X',
    ];
    for (idx, &band) in expected.iter().enumerate() {
        let lat = -80.0 + (idx as f64) * 8.0;
        assert_eq!(band_for_latitude(lat), Ok(band), "at lat={lat}");
    }
}

#[test]
fn latitude_out_of_range_rejected() {
    assert_eq!(
        band_for_latitude(84.01),
        Err(UtmZoneError::LatitudeOutOfRange(84.01))
    );
    assert_eq!(
        band_for_latitude(-80.01),
        Err(UtmZoneError::LatitudeOutOfRange(-80.01))
    );
    assert_eq!(
        zone_for(84.01, 0.0),
        Err(UtmZoneError::LatitudeOutOfRange(84.01))
    );
    assert_eq!(
        zone_for(-80.01, 0.0),
        Err(UtmZoneError::LatitudeOutOfRange(-80.01))
    );
}

#[test]
fn longitude_180_and_neg_180() {
    let west_edge = zone_for(0.0, -180.0).unwrap();
    assert_eq!(west_edge.number, 1);
    assert_eq!(west_edge.band, 'N');
    assert!(west_edge.north);

    let east_edge = zone_for(0.0, 180.0).unwrap();
    assert_eq!(east_edge.number, 60);
    assert_eq!(east_edge.band, 'N');
    assert!(east_edge.north);
}

#[test]
fn longitude_out_of_range_rejected() {
    assert_eq!(
        zone_for(0.0, 180.01),
        Err(UtmZoneError::LongitudeOutOfRange(180.01))
    );
    assert_eq!(
        zone_for(0.0, -180.01),
        Err(UtmZoneError::LongitudeOutOfRange(-180.01))
    );
}

#[test]
fn central_meridian_values() {
    assert_eq!(central_meridian(1), Ok(-177.0));
    assert_eq!(central_meridian(30), Ok(-3.0));
    assert_eq!(central_meridian(31), Ok(3.0));
    assert_eq!(central_meridian(60), Ok(177.0));
    assert_eq!(central_meridian(0), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(
        central_meridian(61),
        Err(UtmZoneError::InvalidZoneNumber(61))
    );
}

#[test]
fn zone_bounds_values() {
    assert_eq!(zone_bounds(1), Ok((-180.0, -174.0)));
    assert_eq!(zone_bounds(31), Ok((0.0, 6.0)));
    assert_eq!(zone_bounds(60), Ok((174.0, 180.0)));
    assert_eq!(zone_bounds(0), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(zone_bounds(61), Err(UtmZoneError::InvalidZoneNumber(61)));
}

#[test]
fn parse_zone_valid_case_insensitive() {
    let upper = parse_zone("33U").unwrap();
    let lower = parse_zone("33u").unwrap();
    assert_eq!(upper, lower);
    assert_eq!(
        upper,
        UtmZone {
            number: 33,
            band: 'U',
            north: true,
        }
    );

    let single_digit = parse_zone("1c").unwrap();
    assert_eq!(
        single_digit,
        UtmZone {
            number: 1,
            band: 'C',
            north: false,
        }
    );

    assert_eq!(parse_zone("60X").unwrap().number, 60);
    assert_eq!(parse_zone("01U").unwrap().number, 1);
}

#[test]
fn parse_zone_invalid_bands_rejected() {
    for bad in ['I', 'i', 'O', 'o', 'A', 'B', 'Y', 'Z', 'z', '1', ' ', '-'] {
        let s = format!("33{bad}");
        assert_eq!(
            parse_zone(&s),
            Err(UtmZoneError::InvalidBand(bad)),
            "expected InvalidBand for {s:?}"
        );
    }
}

#[test]
fn parse_zone_invalid_numbers_and_formats_rejected() {
    assert_eq!(parse_zone("0U"), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone("61U"), Err(UtmZoneError::InvalidZoneNumber(61)));
    assert_eq!(parse_zone("99U"), Err(UtmZoneError::InvalidZoneNumber(99)));
    assert_eq!(parse_zone("100U"), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone("001U"), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone(""), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone("U"), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone("-5U"), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone(" 33U"), Err(UtmZoneError::InvalidZoneNumber(0)));
    assert_eq!(parse_zone("33U "), Err(UtmZoneError::InvalidBand(' ')));
    assert_eq!(parse_zone("33"), Err(UtmZoneError::InvalidBand('3')));
    assert_eq!(parse_zone("33UU"), Err(UtmZoneError::InvalidZoneNumber(0)));
    // Multi-byte UTF-8 inputs must fail cleanly without panicking.
    assert!(parse_zone("33é").is_err());
    assert!(parse_zone("éU").is_err());
}

#[test]
fn north_south_flag_matches_band() {
    for &b in &['C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M'] {
        let z = parse_zone(&format!("10{b}")).unwrap();
        assert!(!z.north, "expected south for band {b}");
    }
    for &b in &['N', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X'] {
        let z = parse_zone(&format!("10{b}")).unwrap();
        assert!(z.north, "expected north for band {b}");
    }
}

#[test]
fn nan_and_inf_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(band_for_latitude(bad), Err(UtmZoneError::NonFinite));
        assert_eq!(zone_for(bad, 0.0), Err(UtmZoneError::NonFinite));
        assert_eq!(zone_for(0.0, bad), Err(UtmZoneError::NonFinite));
        assert_eq!(zone_for(bad, bad), Err(UtmZoneError::NonFinite));
    }
}

#[test]
fn display_parse_round_trip_all_zones_and_bands() {
    let bands = [
        'C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'P', 'Q', 'R', 'S', 'T', 'U', 'V',
        'W', 'X',
    ];
    for number in 1u8..=60 {
        for &band in &bands {
            let zone = UtmZone {
                number,
                band,
                north: band >= 'N',
            };
            let formatted = zone.to_string();
            assert_eq!(parse_zone(&formatted), Ok(zone));
            assert_eq!(parse_zone(&formatted.to_ascii_lowercase()), Ok(zone));
        }
    }
}

#[test]
fn error_display_and_std_error_trait() {
    let errors = [
        UtmZoneError::NonFinite,
        UtmZoneError::LatitudeOutOfRange(90.0),
        UtmZoneError::LongitudeOutOfRange(181.0),
        UtmZoneError::InvalidZoneNumber(61),
        UtmZoneError::InvalidBand('I'),
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}

#[test]
fn zone_bounds_center_and_width_invariant() {
    for n in 1u8..=60 {
        let (west, east) = zone_bounds(n).unwrap();
        let cm = central_meridian(n).unwrap();
        assert_eq!(east - west, 6.0);
        assert_eq!((west + east) * 0.5, cm);
        // A point at the central meridian (equator) maps back to zone n.
        assert_eq!(zone_for(0.0, cm).unwrap().number, n);
        // Western edge maps to zone n; just inside eastern edge maps to zone n.
        assert_eq!(zone_for(0.0, west).unwrap().number, n);
        assert_eq!(zone_for(0.0, east - 0.001).unwrap().number, n);
    }
}
