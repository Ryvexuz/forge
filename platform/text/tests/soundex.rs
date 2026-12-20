use text::soundex::{SoundexCode, SoundexError, refined_soundex, soundex, sounds_alike};

#[test]
fn robert_and_rupert_encode_to_r163() {
    assert_eq!(soundex("Robert").unwrap().as_str(), "R163");
    assert_eq!(soundex("Rupert").unwrap().as_str(), "R163");
}

#[test]
fn rubin_encodes_to_r150() {
    assert_eq!(soundex("Rubin").unwrap().as_str(), "R150");
}

#[test]
fn ashcraft_and_ashcroft_hw_separator_rule() {
    assert_eq!(soundex("Ashcraft").unwrap().as_str(), "A261");
    assert_eq!(soundex("Ashcroft").unwrap().as_str(), "A261");
}

#[test]
fn tymczak_vowel_separator_rule() {
    assert_eq!(soundex("Tymczak").unwrap().as_str(), "T522");
}

#[test]
fn pfister_first_letter_duplicate_skipped() {
    assert_eq!(soundex("Pfister").unwrap().as_str(), "P236");
}

#[test]
fn honeyman_encodes_to_h555() {
    assert_eq!(soundex("Honeyman").unwrap().as_str(), "H555");
}

#[test]
fn lee_pads_with_zeros() {
    assert_eq!(soundex("Lee").unwrap().as_str(), "L000");
}

#[test]
fn single_letter_a_pads_with_zeros() {
    assert_eq!(soundex("A").unwrap().as_str(), "A000");
}

#[test]
fn washington_encodes_to_w252() {
    assert_eq!(soundex("Washington").unwrap().as_str(), "W252");
}

#[test]
fn gutierrez_encodes_to_g362() {
    assert_eq!(soundex("Gutierrez").unwrap().as_str(), "G362");
}

#[test]
fn jackson_encodes_to_j250() {
    assert_eq!(soundex("Jackson").unwrap().as_str(), "J250");
}

#[test]
fn lowercase_uppercase_and_mixed_case_identical() {
    let cases = [
        ("robert", "ROBERT", "rObErT", "R163"),
        ("ashcraft", "ASHCRAFT", "aShCrAfT", "A261"),
        ("tymczak", "TYMCZAK", "tYmCzAk", "T522"),
        ("pfister", "PFISTER", "pFiStEr", "P236"),
        ("washington", "WASHINGTON", "wAsHiNgToN", "W252"),
        ("a", "A", "a", "A000"),
    ];
    for (lower, upper, mixed, expected) in cases {
        assert_eq!(soundex(lower).unwrap().as_str(), expected);
        assert_eq!(soundex(upper).unwrap().as_str(), expected);
        assert_eq!(soundex(mixed).unwrap().as_str(), expected);
    }
}

#[test]
fn punctuation_and_apostrophes_ignored() {
    assert_eq!(soundex("O'Hara").unwrap().as_str(), "O600");
    assert_eq!(soundex("D'Angelo").unwrap().as_str(), "D524");
    assert_eq!(soundex("St. John!").unwrap().as_str(), "S325");
    assert_eq!(soundex("  (Robert), Jr. ").unwrap().as_str(), "R163");
}

#[test]
fn hyphenated_names_ignore_hyphens() {
    assert_eq!(soundex("Smith-Jones").unwrap().as_str(), "S532");
    assert_eq!(soundex("Jean-Luc").unwrap().as_str(), "J542");
    assert_eq!(soundex("Al-Mansoor").unwrap().as_str(), "A455");
    assert_eq!(soundex("Smith-Jones"), soundex("SmithJones"));
}

#[test]
fn long_names_truncated_to_four_bytes() {
    let code = soundex("Supercalifragilisticexpialidocious").unwrap();
    assert_eq!(code.as_str(), "S162");
    assert_eq!(code.as_str().len(), 4);

    let repeated = "B".to_string() + &"a".repeat(1_000) + "cdlmnr";
    assert_eq!(soundex(&repeated).unwrap().as_str(), "B234");
}

#[test]
fn digits_ignored_inside_and_around_names() {
    assert_eq!(soundex("R0b3r7").unwrap().as_str(), "R160");
    assert_eq!(soundex("R1o2b3e4r5t6").unwrap().as_str(), "R163");
    assert_eq!(soundex("123Robert456").unwrap().as_str(), "R163");
    assert_eq!(soundex("R2t").unwrap().as_str(), "R300");
}

#[test]
fn empty_and_whitespace_only_return_empty_error() {
    for input in ["", " ", "   \t\r\n  ", "\u{00A0}"] {
        assert_eq!(soundex(input), Err(SoundexError::Empty));
        assert_eq!(refined_soundex(input), Err(SoundexError::Empty));
    }
}

#[test]
fn no_ascii_letters_return_no_letters_error() {
    for input in ["123", "ñ", "éàü", "---", "!!!", "  123  ", "🦀", "βγδ"] {
        assert_eq!(soundex(input), Err(SoundexError::NoLetters));
        assert_eq!(refined_soundex(input), Err(SoundexError::NoLetters));
    }
}

#[test]
fn sounds_alike_positive_negative_and_error_propagation() {
    assert_eq!(sounds_alike("Robert", "Rupert"), Ok(true));
    assert_eq!(sounds_alike("Ashcraft", "Ashcroft"), Ok(true));
    assert_eq!(sounds_alike("robert", "R163-O-B-E-R-T"), Ok(true));
    assert_eq!(sounds_alike("Robert", "Rubin"), Ok(false));
    assert_eq!(sounds_alike("Lee", "Jackson"), Ok(false));

    assert_eq!(sounds_alike("", "Robert"), Err(SoundexError::Empty));
    assert_eq!(sounds_alike("Robert", "   "), Err(SoundexError::Empty));
    assert_eq!(sounds_alike("123", "Robert"), Err(SoundexError::NoLetters));
    assert_eq!(sounds_alike("Robert", "ñ"), Err(SoundexError::NoLetters));
}

#[test]
fn refined_soundex_known_apache_vectors() {
    assert_eq!(refined_soundex("Braz").unwrap(), "B1905");
    assert_eq!(refined_soundex("Broz").unwrap(), "B1905");
    assert_eq!(refined_soundex("Caren").unwrap(), "C30908");
    assert_eq!(refined_soundex("Carren").unwrap(), "C30908");
    assert_eq!(refined_soundex("testing").unwrap(), "T6036084");
    assert_eq!(refined_soundex("Browning").unwrap(), "B1908084");
    assert_eq!(refined_soundex("a").unwrap(), "A0");
    assert_eq!(refined_soundex("aa").unwrap(), "A0");
}

#[test]
fn refined_soundex_all_letters_mapping_table() {
    let expected = [
        ('A', "A0"),
        ('B', "B1"),
        ('C', "C3"),
        ('D', "D6"),
        ('E', "E0"),
        ('F', "F2"),
        ('G', "G4"),
        ('H', "H0"),
        ('I', "I0"),
        ('J', "J4"),
        ('K', "K3"),
        ('L', "L7"),
        ('M', "M8"),
        ('N', "N8"),
        ('O', "O0"),
        ('P', "P1"),
        ('Q', "Q5"),
        ('R', "R9"),
        ('S', "S3"),
        ('T', "T6"),
        ('U', "U0"),
        ('V', "V2"),
        ('W', "W0"),
        ('X', "X5"),
        ('Y', "Y0"),
        ('Z', "Z5"),
    ];
    for (ch, code) in expected {
        let mut s = String::new();
        s.push(ch);
        assert_eq!(refined_soundex(&s).unwrap(), code);
        assert_eq!(refined_soundex(&s.to_ascii_lowercase()).unwrap(), code);
    }
}

#[test]
fn refined_soundex_unbounded_and_ignores_non_letters() {
    let input = "B-r'a!z123CarenTesting";
    assert_eq!(refined_soundex(input).unwrap(), "B1905309086036084");
    assert!(refined_soundex(input).unwrap().len() > 4);
}

#[test]
fn hw_do_not_separate_and_all_vowels_separate() {
    // H and W do not break equal-code runs, including after the first letter.
    assert_eq!(soundex("Phfister").unwrap().as_str(), "P236");
    assert_eq!(soundex("Bhwf").unwrap().as_str(), "B000");
    assert_eq!(soundex("Achwks").unwrap().as_str(), "A200");

    // Each vowel (a, e, i, o, u, y) separates equal-code consonants.
    for vowel in ['a', 'e', 'i', 'o', 'u', 'y'] {
        let word = format!("B{vowel}f");
        assert_eq!(
            soundex(&word).unwrap().as_str(),
            "B100",
            "vowel {vowel} must separate B and f"
        );
    }
}

#[test]
fn non_ascii_mixed_with_ascii_ignores_non_ascii() {
    assert_eq!(soundex("René").unwrap().as_str(), "R500");
    assert_eq!(soundex("José").unwrap().as_str(), "J200");
    assert_eq!(soundex("ñRobert🦀").unwrap().as_str(), "R163");
    assert_eq!(refined_soundex("Brazé").unwrap(), "B1905");
}

#[test]
fn soundex_code_display_and_error_traits() {
    let code: SoundexCode = soundex("Robert").unwrap();
    assert_eq!(code.to_string(), code.as_str());
    assert_eq!(format!("{code}"), "R163");

    let empty_err: &dyn std::error::Error = &SoundexError::Empty;
    let no_letters_err: &dyn std::error::Error = &SoundexError::NoLetters;
    assert!(!empty_err.to_string().is_empty());
    assert!(!no_letters_err.to_string().is_empty());
}

#[test]
fn output_format_property_over_seeded_random_ascii_strings() {
    let mut state: u64 = 0x5EED_CAFE_BABE_1234;
    let mut next_u64 = || -> u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..500 {
        let len = (next_u64() % 40) as usize;
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            // Printable ASCII range 0x20..=0x7E
            let b = 0x20u8 + (next_u64() % 95) as u8;
            s.push(char::from(b));
        }

        let has_letter = s.bytes().any(|b| b.is_ascii_alphabetic());
        if s.trim().is_empty() {
            assert_eq!(soundex(&s), Err(SoundexError::Empty));
            assert_eq!(refined_soundex(&s), Err(SoundexError::Empty));
            continue;
        }
        if !has_letter {
            assert_eq!(soundex(&s), Err(SoundexError::NoLetters));
            assert_eq!(refined_soundex(&s), Err(SoundexError::NoLetters));
            continue;
        }

        let code = soundex(&s).unwrap();
        let bytes = code.as_str().as_bytes();
        assert_eq!(bytes.len(), 4, "input={s:?}, code={code}");
        assert!(bytes[0].is_ascii_uppercase(), "input={s:?}, code={code}");
        for &d in &bytes[1..] {
            assert!(
                (b'0'..=b'6').contains(&d),
                "input={s:?}, code={code}, byte={d}"
            );
        }
        assert_eq!(code.to_string(), code.as_str());
        assert_eq!(soundex(&s).unwrap(), code);
        assert_eq!(sounds_alike(&s, &s), Ok(true));

        let refined = refined_soundex(&s).unwrap();
        let rbytes = refined.as_bytes();
        assert!(rbytes.len() >= 2, "input={s:?}, refined={refined}");
        assert!(
            rbytes[0].is_ascii_uppercase(),
            "input={s:?}, refined={refined}"
        );
        for &d in &rbytes[1..] {
            assert!(d.is_ascii_digit(), "input={s:?}, refined={refined}");
        }
        for pair in rbytes[1..].windows(2) {
            assert_ne!(
                pair[0], pair[1],
                "adjacent duplicate digits in refined soundex for {s:?}: {refined}"
            );
        }
        assert_eq!(refined_soundex(&s).unwrap(), refined);
    }
}
