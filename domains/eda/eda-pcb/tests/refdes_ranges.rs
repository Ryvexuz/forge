use eda_pcb::refdes_ranges::{RefDes, RefDesError, compact_ranges, group_bom, natural_cmp};

fn r(s: &str) -> RefDes {
    RefDes::parse(s).unwrap_or_else(|e| panic!("failed to parse {s:?}: {e}"))
}

fn part(refdes: &str, value: &str, footprint: &str) -> (String, String, String) {
    (refdes.to_string(), value.to_string(), footprint.to_string())
}

#[test]
fn parse_simple_refs() {
    assert_eq!(
        RefDes::parse("R12"),
        Ok(RefDes {
            prefix: "R".to_string(),
            number: 12,
            suffix: String::new(),
        })
    );
    assert_eq!(
        RefDes::parse("C1"),
        Ok(RefDes {
            prefix: "C".to_string(),
            number: 1,
            suffix: String::new(),
        })
    );
    assert_eq!(
        RefDes::parse("TP105"),
        Ok(RefDes {
            prefix: "TP".to_string(),
            number: 105,
            suffix: String::new(),
        })
    );
    assert_eq!(r("R12").to_string(), "R12");
    assert_eq!("U7".parse::<RefDes>(), Ok(r("U7")));
}

#[test]
fn parse_with_suffix() {
    assert_eq!(
        RefDes::parse("U3A"),
        Ok(RefDes {
            prefix: "U".to_string(),
            number: 3,
            suffix: "A".to_string(),
        })
    );
    assert_eq!(
        RefDes::parse("J12BC"),
        Ok(RefDes {
            prefix: "J".to_string(),
            number: 12,
            suffix: "BC".to_string(),
        })
    );
    assert_eq!(r("U3A").to_string(), "U3A");
}

#[test]
fn parse_lowercase_normalization() {
    assert_eq!(
        RefDes::parse("r42"),
        Ok(RefDes {
            prefix: "R".to_string(),
            number: 42,
            suffix: String::new(),
        })
    );
    assert_eq!(
        RefDes::parse("u3a"),
        Ok(RefDes {
            prefix: "U".to_string(),
            number: 3,
            suffix: "A".to_string(),
        })
    );
    assert_eq!(r("tp07b").to_string(), "TP7B");
}

#[test]
fn parse_leading_zeros_canonicalized() {
    let r01 = RefDes::parse("R01").unwrap();
    let r1 = RefDes::parse("R1").unwrap();
    assert_eq!(r01, r1);
    assert_eq!(r01.number, 1);
    assert_eq!(r01.to_string(), "R1");
    assert_eq!(r("C00012a").to_string(), "C12A");
}

#[test]
fn parse_zero_and_u32_max() {
    assert_eq!(r("R0").number, 0);
    assert_eq!(r("R000").to_string(), "R0");
    let max = format!("R{}", u32::MAX);
    assert_eq!(r(&max).number, u32::MAX);
    assert_eq!(r(&max).to_string(), max);
}

#[test]
fn parse_trims_surrounding_whitespace() {
    assert_eq!(RefDes::parse("  \tR15\r\n "), Ok(r("R15")));
}

#[test]
fn parse_error_empty_and_whitespace() {
    assert_eq!(RefDes::parse(""), Err(RefDesError::Empty));
    assert_eq!(RefDes::parse("   "), Err(RefDesError::Empty));
    assert_eq!(RefDes::parse("\t\n\r"), Err(RefDesError::Empty));
}

#[test]
fn parse_error_no_prefix() {
    assert_eq!(RefDes::parse("12"), Err(RefDesError::NoPrefix("12".into())));
    assert_eq!(RefDes::parse("0"), Err(RefDesError::NoPrefix("0".into())));
    assert_eq!(
        RefDes::parse("12A"),
        Err(RefDesError::NoPrefix("12A".into()))
    );
}

#[test]
fn parse_error_no_number() {
    assert_eq!(RefDes::parse("R"), Err(RefDesError::NoNumber("R".into())));
    assert_eq!(RefDes::parse("IC"), Err(RefDesError::NoNumber("IC".into())));
    assert_eq!(
        RefDes::parse("abc"),
        Err(RefDesError::NoNumber("abc".into()))
    );
}

#[test]
fn parse_error_bad_char() {
    for bad in ["R-1", "R 1", "R1_A", "@1", "R1A2", "R1.2", "Ré1", "U3/A"] {
        assert_eq!(
            RefDes::parse(bad),
            Err(RefDesError::BadChar(bad.to_string())),
            "expected BadChar for {bad:?}"
        );
    }
}

#[test]
fn parse_error_number_overflow() {
    let over = format!("R{}", u64::from(u32::MAX) + 1);
    assert_eq!(
        RefDes::parse(&over),
        Err(RefDesError::NumberOverflow(over.clone()))
    );
    let huge = "U99999999999999999999999999";
    assert_eq!(
        RefDes::parse(huge),
        Err(RefDesError::NumberOverflow(huge.to_string()))
    );
}

#[test]
fn natural_sort_r2_before_r10() {
    assert_eq!(natural_cmp(&r("R2"), &r("R10")), std::cmp::Ordering::Less);
    let mut refs = [r("R100"), r("R20"), r("R10"), r("R3"), r("R2"), r("R1")];
    refs.sort_by(natural_cmp);
    let out: Vec<String> = refs.iter().map(ToString::to_string).collect();
    assert_eq!(out, vec!["R1", "R2", "R3", "R10", "R20", "R100"]);
}

#[test]
fn natural_sort_mixed_prefixes_and_suffixes() {
    let mut refs = [
        r("U10"),
        r("R2"),
        r("R1B"),
        r("C2"),
        r("R1"),
        r("J1"),
        r("R1A"),
        r("C1"),
        r("U2"),
    ];
    refs.sort_by(natural_cmp);
    let out: Vec<String> = refs.iter().map(ToString::to_string).collect();
    assert_eq!(
        out,
        vec!["C1", "C2", "J1", "R1", "R1A", "R1B", "R2", "U2", "U10"]
    );
}

#[test]
fn compact_empty_and_single_ref() {
    assert_eq!(compact_ranges(&[]), "");
    assert_eq!(compact_ranges(&[r("R7")]), "R7");
    assert_eq!(compact_ranges(&[r("U3A")]), "U3A");
}

#[test]
fn compact_pair_has_no_dash() {
    assert_eq!(compact_ranges(&[r("R9"), r("R10")]), "R9, R10");
    let near_max = [
        r(&format!("R{}", u32::MAX - 1)),
        r(&format!("R{}", u32::MAX)),
    ];
    assert_eq!(
        compact_ranges(&near_max),
        format!("R{}, R{}", u32::MAX - 1, u32::MAX)
    );
}

#[test]
fn compact_run_of_three() {
    assert_eq!(compact_ranges(&[r("R1"), r("R2"), r("R3")]), "R1-R3");
    let at_max = [
        r(&format!("R{}", u32::MAX - 2)),
        r(&format!("R{}", u32::MAX - 1)),
        r(&format!("R{}", u32::MAX)),
    ];
    assert_eq!(
        compact_ranges(&at_max),
        format!("R{}-R{}", u32::MAX - 2, u32::MAX)
    );
}

#[test]
fn compact_multiple_runs_and_singles() {
    let refs = [
        r("R1"),
        r("R2"),
        r("R3"),
        r("R4"),
        r("R7"),
        r("R9"),
        r("R10"),
        r("R12"),
        r("R13"),
        r("R14"),
        r("R15"),
    ];
    assert_eq!(compact_ranges(&refs), "R1-R4, R7, R9, R10, R12-R15");
}

#[test]
fn compact_suffix_never_collapsed() {
    let all_suffixed = [r("U1A"), r("U2A"), r("U3A"), r("U4A")];
    assert_eq!(compact_ranges(&all_suffixed), "U1A, U2A, U3A, U4A");

    let mixed_suffix = [r("U1"), r("U1A"), r("U2"), r("U3"), r("U4")];
    assert_eq!(compact_ranges(&mixed_suffix), "U1, U1A, U2-U4");
}

#[test]
fn compact_mixed_prefixes_in_group() {
    let refs = [
        r("R4"),
        r("R5"),
        r("R6"),
        r("C3"),
        r("C1"),
        r("C2"),
        r("R1"),
        r("R2"),
    ];
    assert_eq!(compact_ranges(&refs), "C1-C3, R1, R2, R4-R6");
}

#[test]
fn compact_unsorted_and_duplicate_defensive() {
    let unsorted = [r("R10"), r("R3"), r("R1"), r("R2"), r("R9")];
    assert_eq!(compact_ranges(&unsorted), "R1-R3, R9, R10");

    let with_dup = [r("R1"), r("R2"), r("R2"), r("R3"), r("R4")];
    assert_eq!(compact_ranges(&with_dup), "R1, R2, R2-R4");
}

#[test]
fn group_bom_quantities_and_trimming() {
    let parts = [
        part("R1", " 10k ", " 0603 "),
        part("R2", "10k", "0603"),
        part("R3", "10k", "0603"),
        part("R10", "10K", "0603"),
        part("C1", "100nF", "0402"),
        part("C2", "100nF", "0402"),
    ];
    let lines = group_bom(&parts).unwrap();
    assert_eq!(lines.len(), 3);

    assert_eq!(lines[0].value, "100nF");
    assert_eq!(lines[0].footprint, "0402");
    assert_eq!(lines[0].quantity, 2);
    assert_eq!(lines[0].ref_string, "C1, C2");

    assert_eq!(lines[1].value, "10k");
    assert_eq!(lines[1].footprint, "0603");
    assert_eq!(lines[1].quantity, 3);
    assert_eq!(lines[1].ref_string, "R1-R3");

    assert_eq!(lines[2].value, "10K");
    assert_eq!(lines[2].footprint, "0603");
    assert_eq!(lines[2].quantity, 1);
    assert_eq!(lines[2].ref_string, "R10");
}

#[test]
fn group_bom_ordering_by_first_refdes() {
    let parts = [
        part("U10", "MCU", "QFN32"),
        part("R2", "1k", "0603"),
        part("R10", "4.7k", "0603"),
        part("C1", "1uF", "0603"),
        part("R1", "4.7k", "0603"),
        part("U2", "REG", "SOT23"),
    ];
    let lines = group_bom(&parts).unwrap();
    let first_refs: Vec<String> = lines.iter().map(|l| l.refs[0].to_string()).collect();
    assert_eq!(first_refs, vec!["C1", "R1", "R2", "U2", "U10"]);
    assert_eq!(lines[1].ref_string, "R1, R10");
    assert_eq!(lines[1].refs, vec![r("R1"), r("R10")]);
}

#[test]
fn group_bom_duplicate_error() {
    let parts = [
        part("R1", "10k", "0603"),
        part("C1", "100nF", "0402"),
        part("R1", "22k", "0805"),
    ];
    assert_eq!(
        group_bom(&parts),
        Err(RefDesError::Duplicate("R1".to_string()))
    );
}

#[test]
fn group_bom_leading_zero_and_case_duplicate() {
    let parts_zero = [part("R01", "10k", "0603"), part("R1", "10k", "0603")];
    assert_eq!(
        group_bom(&parts_zero),
        Err(RefDesError::Duplicate("R1".to_string()))
    );

    let parts_case = [part("r2a", "OPAMP", "SOIC8"), part("R2A", "OPAMP", "SOIC8")];
    assert_eq!(
        group_bom(&parts_case),
        Err(RefDesError::Duplicate("R2A".to_string()))
    );
}

#[test]
fn group_bom_empty_and_propagates_parse_errors() {
    assert_eq!(group_bom(&[]), Ok(Vec::new()));

    let with_empty = [part("   ", "10k", "0603")];
    assert_eq!(group_bom(&with_empty), Err(RefDesError::Empty));

    let with_bad = [part("R1", "10k", "0603"), part("BAD-2", "10k", "0603")];
    assert_eq!(
        group_bom(&with_bad),
        Err(RefDesError::BadChar("BAD-2".to_string()))
    );
}

#[test]
fn group_bom_deterministic_under_permutations() {
    let base = vec![
        part("R1", "10k", "0603"),
        part("R2", "10k", "0603"),
        part("R3", "10k", "0603"),
        part("R4", "10k", "0603"),
        part("R7", "10k", "0603"),
        part("R9", "4.7k", "0603"),
        part("R10", "4.7k", "0603"),
        part("C1", "100nF", "0402"),
        part("C2", "100nF", "0402"),
        part("C3", "100nF", "0402"),
        part("U1A", "NAND", "SOIC14"),
        part("U2A", "NAND", "SOIC14"),
        part("U3A", "NAND", "SOIC14"),
    ];
    let expected = group_bom(&base).unwrap();

    let mut reversed = base.clone();
    reversed.reverse();
    assert_eq!(group_bom(&reversed).unwrap(), expected);

    for shift in 1..base.len() {
        let mut rotated = base.clone();
        rotated.rotate_left(shift);
        assert_eq!(group_bom(&rotated).unwrap(), expected);
    }

    // Deterministic riffle/interleave permutation
    let mut interleaved = Vec::with_capacity(base.len());
    let mid = base.len() / 2;
    for i in 0..mid {
        interleaved.push(base[mid + i].clone());
        interleaved.push(base[i].clone());
    }
    if base.len() % 2 == 1 {
        interleaved.push(base[base.len() - 1].clone());
    }
    assert_eq!(group_bom(&interleaved).unwrap(), expected);
}
