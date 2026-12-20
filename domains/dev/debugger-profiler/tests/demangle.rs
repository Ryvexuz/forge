//! Integration tests for `debugger_profiler::demangle`.

use debugger_profiler::demangle::{
    Demangled, MAX_OUTPUT_LEN, MAX_RECURSION_DEPTH, Scheme, demangle, demangle_or_raw,
};

#[test]
fn legacy_core_fmt_write_full_and_stripped() {
    let d = demangle("_ZN4core3fmt5write17h0123456789abcdefE").expect("valid legacy symbol");
    assert_eq!(d.scheme, Scheme::Legacy);
    assert_eq!(d.full, "core::fmt::write::h0123456789abcdef");
    assert_eq!(d.without_hash, "core::fmt::write");
    assert_eq!(format!("{d}"), "core::fmt::write::h0123456789abcdef");
    assert_eq!(format!("{d:#}"), "core::fmt::write");
}

#[test]
fn legacy_every_escape_sequence() {
    let cases = [
        ("$LT$", "<"),
        ("$GT$", ">"),
        ("$u20$", " "),
        ("$RF$", "&"),
        ("$BP$", "*"),
        ("$C$", ","),
        ("$LP$", "("),
        ("$RP$", ")"),
        ("$u7b$", "{"),
        ("$u7d$", "}"),
        ("$u5b$", "["),
        ("$u5d$", "]"),
        ("$u7e$", "~"),
        ("$SP$", "@"),
    ];

    for (esc, expected) in cases {
        let sym = format!("_ZN{}{}E", esc.len(), esc);
        let d = demangle(&sym).unwrap_or_else(|| panic!("failed to demangle escape {esc}"));
        assert_eq!(d.scheme, Scheme::Legacy);
        assert_eq!(d.full, expected, "escape {esc}");
        assert_eq!(d.without_hash, expected, "escape {esc}");
    }

    // Combined realistic legacy trait impl with leading `_$` prefix.
    let seg = "_$LT$Foo$u20$as$u20$Bar$GT$";
    let sym = format!("_ZN{}{}3baz17hfedcba9876543210E", seg.len(), seg);
    let d = demangle(&sym).expect("combined legacy escapes");
    assert_eq!(d.full, "<Foo as Bar>::baz::hfedcba9876543210");
    assert_eq!(d.without_hash, "<Foo as Bar>::baz");
}

#[test]
fn legacy_double_dot_to_colons() {
    let seg = "core..fmt..Debug";
    let sym = format!("_ZN{}{}E", seg.len(), seg);
    let d = demangle(&sym).expect("legacy double-dot");
    assert_eq!(d.scheme, Scheme::Legacy);
    assert_eq!(d.full, "core::fmt::Debug");
    assert_eq!(d.without_hash, "core::fmt::Debug");

    // Single dot stays a dot; triple dot becomes `::.`.
    let d2 = demangle("_ZN5a.b..E").expect("single and double dots");
    assert_eq!(d2.full, "a.b::");
}

#[test]
fn macos_double_underscore_prefix() {
    let leg = demangle("__ZN4core3fmt5write17h0123456789abcdefE").expect("macOS legacy");
    assert_eq!(leg.scheme, Scheme::Legacy);
    assert_eq!(leg.full, "core::fmt::write::h0123456789abcdef");
    assert_eq!(leg.without_hash, "core::fmt::write");

    let v0 = demangle("__RNvC4core3fmt").expect("macOS v0");
    assert_eq!(v0.scheme, Scheme::V0);
    assert_eq!(v0.full, "core::fmt");
    assert_eq!(v0.without_hash, "core::fmt");

    // Triple underscore is rejected.
    assert_eq!(demangle("___ZN4core3fmtE"), None);
    assert_eq!(demangle("___RNvC4core3fmt"), None);
}

#[test]
fn llvm_suffix_tolerated_and_validated() {
    let leg = demangle("_ZN4core3fmt5write17h0123456789abcdefE.llvm.123").expect("legacy .llvm");
    assert_eq!(leg.scheme, Scheme::Legacy);
    assert_eq!(leg.without_hash, "core::fmt::write");
    assert_eq!(leg.full, "core::fmt::write::h0123456789abcdef");

    let v0 = demangle("__RNvC4core3fmt.llvm.9876543210").expect("v0 macOS .llvm");
    assert_eq!(v0.scheme, Scheme::V0);
    assert_eq!(v0.full, "core::fmt");

    // Malformed `.llvm.` suffixes are rejected.
    assert_eq!(demangle("_ZN4core3fmtE.llvm."), None);
    assert_eq!(demangle("_ZN4core3fmtE.llvm.abc"), None);
    assert_eq!(demangle("_RNvC4core3fmt.llvm.123.extra"), None);
}

#[test]
fn non_rust_c_and_cpp_symbols_return_none() {
    for sym in [
        "",
        "main",
        "printf",
        "malloc",
        "__cxa_atexit",
        "_Z3fooi",
        "_ZN",
        "_ZNE",
        "_R",
        "__R",
        "RC4core",
        "ZN4coreE",
    ] {
        assert_eq!(demangle(sym), None, "expected None for {sym:?}");
    }
}

#[test]
fn legacy_malformed_and_truncated_inputs() {
    for sym in [
        "_ZN10coreE",                           // truncated length
        "_ZN0E",                                // zero length
        "_ZN04coreE",                           // leading zero in length
        "_ZN4core3fmt",                         // missing trailing E
        "_ZN4coreEextra",                       // trailing garbage
        "_ZN9999999999999999999999999999999aE", // length overflow
        "_ZN5$BAD$E",                           // unknown escape
        "_ZN4$LTE",                             // unclosed escape
        "_ZN2$$E",                              // empty escape
        "_ZN5$uZZ$E",                           // invalid hex escape
        "_ZN5$u00$E",                           // control char escape
        "_ZN10$u110000$E",                      // out-of-range unicode scalar
    ] {
        assert_eq!(demangle(sym), None, "expected None for {sym:?}");
    }
}

#[test]
fn legacy_non_hash_final_segment_preserved() {
    // 15 hex digits (too short) and non-hex char are not treated as Rust hashes.
    let short_h = demangle("_ZN4core16h0123456789abcdeE").expect("short h segment");
    assert_eq!(short_h.full, "core::h0123456789abcde");
    assert_eq!(short_h.without_hash, "core::h0123456789abcde");

    let bad_h = demangle("_ZN4core17h0123456789abcdegE").expect("non-hex h segment");
    assert_eq!(bad_h.full, "core::h0123456789abcdeg");
    assert_eq!(bad_h.without_hash, "core::h0123456789abcdeg");
}

#[test]
fn v0_simple_crate_path_and_disambiguator() {
    let plain = demangle("_RC4core").expect("v0 plain crate");
    assert_eq!(
        plain,
        Demangled {
            scheme: Scheme::V0,
            full: "core".to_owned(),
            without_hash: "core".to_owned(),
        }
    );

    // `s_` => base62 0 => disambiguator 0 + 1 = 1 => `[1]`.
    let dis1 = demangle("_RCs_4core").expect("v0 disambiguator 1");
    assert_eq!(dis1.full, "core[1]");
    assert_eq!(dis1.without_hash, "core");

    // `s4a_` => base62(4*62 + 10) = 258 => +1 = 259 => dis +1 = 260 = 0x104.
    let dis260 = demangle("_RCs4a_4core").expect("v0 disambiguator 0x104");
    assert_eq!(dis260.full, "core[104]");
    assert_eq!(dis260.without_hash, "core");
}

#[test]
fn v0_nested_namespaces() {
    let d = demangle("_RNvNtC4core3fmt5write").expect("v0 nested namespaces");
    assert_eq!(d.scheme, Scheme::V0);
    assert_eq!(d.full, "core::fmt::write");
    assert_eq!(d.without_hash, "core::fmt::write");

    // Empty ident in lowercase namespace (e.g., extern block) is elided.
    let elided = demangle("_RNvNvC4core04main").expect("v0 empty lowercase ident");
    assert_eq!(elided.full, "core::main");

    // Identifiers starting with `_` or digit use the `_` separator.
    let sep = demangle("_RNvNvC4test4__foo4_0bar").expect("v0 separator idents");
    assert_eq!(sep.full, "test::_foo::0bar");
}

#[test]
fn v0_closure_and_shim_names() {
    let c0 = demangle("_RNCNvC4test4main0").expect("closure #0");
    assert_eq!(c0.full, "test::main::{closure#0}");

    let c1 = demangle("_RNCNvC4test4mains_0").expect("closure #1");
    assert_eq!(c1.full, "test::main::{closure#1}");

    let c2 = demangle("_RNCNvC4test4mains0_0").expect("closure #2");
    assert_eq!(c2.full, "test::main::{closure#2}");

    let shim_named = demangle("_RNSNvC4test3foo6vtable").expect("named shim");
    assert_eq!(shim_named.full, "test::foo::{shim:vtable#0}");

    let shim_anon = demangle("_RNSC4tests_0").expect("anonymous shim");
    assert_eq!(shim_anon.full, "test::{shim#1}");

    // Unknown uppercase namespace returns None.
    assert_eq!(demangle("_RNZC4test0"), None);
}

#[test]
fn v0_generic_args_foo_u32_and_str() {
    // foo::<u32, &str>
    let d = demangle("_RINvC4test3foomReE").expect("v0 generic args");
    assert_eq!(d.scheme, Scheme::V0);
    assert_eq!(d.full, "test::foo::<u32, &str>");
    assert_eq!(d.without_hash, "test::foo::<u32, &str>");

    // Nested generic type inside generic args omits turbofish `::` in type position.
    let nested = demangle("_RINvC4test3fooINtC3std3VecmEE").expect("nested generic type");
    assert_eq!(nested.full, "test::foo::<std::Vec<u32>>");
}

#[test]
fn v0_impl_paths_inherent_trait_impl_and_trait_def() {
    // Inherent impl `M`: `<Foo>::bar`
    let inherent = demangle("_RNvMC4testC3Foo3bar").expect("inherent impl M");
    assert_eq!(inherent.full, "<Foo>::bar");

    // Trait impl `X`: `<Foo as Bar>::baz`
    let trait_impl = demangle("_RNvXC4testC3FooC3Bar3baz").expect("trait impl X");
    assert_eq!(trait_impl.full, "<Foo as Bar>::baz");

    // Trait impl `X` with disambiguator on impl-path and nested types.
    let trait_impl_nested =
        demangle("_RNvXs0_C4testNtC4test3FooNtC4test3Bar3baz").expect("nested trait impl X");
    assert_eq!(trait_impl_nested.full, "<test::Foo as test::Bar>::baz");

    // Trait definition / projection `Y`: `<Foo as Bar>::baz`
    let trait_def = demangle("_RNvYC3FooC3Bar3baz").expect("trait def Y");
    assert_eq!(trait_def.full, "<Foo as Bar>::baz");
}

#[test]
fn v0_backref_reuse_paths_types_and_consts() {
    // Body:
    // 0: I
    // 1: N v C 4 t e s t 3 f o o   (C4test at offset 3 -> base62 `2_`)
    // 13: N t B 2 _ 3 B a r        (starts at offset 13 -> base62 `c_`)
    // 22: B c _                    (reuses `test::Bar`)
    // 25: E
    let d = demangle("_RINvC4test3fooNtB2_3BarBc_E").expect("path & type backrefs");
    assert_eq!(d.full, "test::foo::<test::Bar, test::Bar>");

    // Backref referencing crate inside `<impl-path>` of `X`:
    // 0: N, 1: v, 2: X, 3: C 4 t e s t, 9: N t B 2 _ 3 F o o, 18: N t B 2 _ 3 B a r, 27: 3 b a z
    let impl_br = demangle("_RNvXC4testNtB2_3FooNtB2_3Bar3baz").expect("backref into impl-path");
    assert_eq!(impl_br.full, "<test::Foo as test::Bar>::baz");

    // Const backref:
    // 0: I, 1: N v C 1 a 1 f (len 7 -> 1..8), 8: K, 9: j 4 _ (const at offset 9 -> base62 `8_`),
    // 12: K B 8 _, 16: E
    let const_br = demangle("_RINvC1a1fKj4_KB8_E").expect("const backref");
    assert_eq!(const_br.full, "a::f::<4, 4>");
}

#[test]
fn v0_out_of_range_and_invalid_backrefs_return_none() {
    // Past end of buffer.
    assert_eq!(demangle("_RINvC4test3fooB99_E"), None);
    // Pointing to itself (offset 13 = `c_`, where `B` itself is at offset 13).
    assert_eq!(demangle("_RINvC4test3fooBc_E"), None);
    // Pointing forward (offset 14 = `d_`).
    assert_eq!(demangle("_RINvC4test3fooBd_mE"), None);
    // Base-62 overflow.
    assert_eq!(demangle("_RINvC4test3fooBZZZZZZZZZZZZZZZ_E"), None);
    // Backref in path position pointing to a non-path type (`m` at offset 0? wait: use `I` with `m` at offset 8).
    // 0: I, 1: N v C 1 a 1 f, 8: m, 9: N v B 7 _ 1 g (7_ -> offset 8 which is `m`, invalid as path).
    assert_eq!(demangle("_RINvC1a1fmNvB7_1gE"), None);
}

#[test]
fn v0_all_basic_types_and_unused_letters() {
    let basic = [
        ('a', "i8"),
        ('b', "bool"),
        ('c', "char"),
        ('d', "f64"),
        ('e', "str"),
        ('f', "f32"),
        ('h', "u8"),
        ('i', "isize"),
        ('j', "usize"),
        ('l', "i32"),
        ('m', "u32"),
        ('n', "i128"),
        ('o', "u128"),
        ('p', "_"),
        ('s', "i16"),
        ('t', "u16"),
        ('u', "()"),
        ('v', "..."),
        ('x', "i64"),
        ('y', "u64"),
        ('z', "!"),
    ];
    for (tag, expected) in basic {
        let sym = format!("_RINvC1a1f{tag}E");
        let d = demangle(&sym).unwrap_or_else(|| panic!("basic type {tag}"));
        assert_eq!(d.full, format!("a::f::<{expected}>"));
    }

    for unused in ['g', 'k', 'q', 'r', 'w'] {
        let sym = format!("_RINvC1a1f{unused}E");
        assert_eq!(demangle(&sym), None, "unused tag {unused} should be None");
    }
}

#[test]
fn v0_references_raw_pointers_arrays_slices_and_tuples() {
    // References R (&T), Q (&mut T), and erased lifetime RL_ / QL_.
    assert_eq!(
        demangle("_RINvC1a1fReQmRL_hQL_lE").unwrap().full,
        "a::f::<&str, &mut u32, &u8, &mut i32>"
    );
    // Bound lifetime without binder is rejected.
    assert_eq!(demangle("_RINvC1a1fRL0_eE"), None);

    // Raw pointers P (*const T), O (*mut T).
    assert_eq!(
        demangle("_RINvC1a1fPhOmE").unwrap().full,
        "a::f::<*const u8, *mut u32>"
    );

    // Array A, Slice S, Tuples T (0-elem, 1-elem with trailing comma, multi-elem).
    let d = demangle("_RINvC1a1fAhj4_RShQSmTETmETmbReEE").expect("compound types");
    assert_eq!(
        d.full,
        "a::f::<[u8; 4], &[u8], &mut [u32], (), (u32,), (u32, bool, &str)>"
    );
}

#[test]
fn v0_const_generics_integers_and_bool() {
    // Unsigned integers (hex encoded) + signed positive & negative + bool.
    let d = demangle("_RINvC1a1fKj0_Kja_Khff_Klna_Kan80_Kb0_Kb1_E").expect("const generics");
    assert_eq!(d.full, "a::f::<0, 10, 255, -10, -128, false, true>");

    // Large u128 and i128::MIN boundaries.
    let big = demangle("_RINvC1a1fKo10000000000000000_Knn80000000000000000000000000000000_E")
        .expect("128-bit const generics");
    assert_eq!(
        big.full,
        "a::f::<18446744073709551616, -170141183460469231731687303715884105728>"
    );

    // Invalid consts must return None.
    for bad in [
        "_RINvC1a1fKh100_E", // u8 overflow (256)
        "_RINvC1a1fKa80_E",  // i8 positive overflow (128)
        "_RINvC1a1fKan81_E", // i8 negative overflow (-129)
        "_RINvC1a1fKln0_E",  // negative zero
        "_RINvC1a1fKb2_E",   // invalid bool
        "_RINvC1a1fKj_E",    // empty hex
        "_RINvC1a1fKj00_E",  // non-canonical leading zero
        "_RINvC1a1fKjA_E",   // uppercase hex
        "_RINvC1a1fKc61_E",  // char const unsupported
        "_RINvC1a1fKpE",     // placeholder const unsupported
    ] {
        assert_eq!(demangle(bad), None, "expected None for bad const {bad}");
    }
}

#[test]
fn v0_punycode_and_unsupported_constructs_return_none() {
    for sym in [
        "_RCu4foo_",       // punycode crate root
        "_RNvC4coreu3a_b", // punycode nested ident
        "_R0C4core",       // future v0+ encoding version
        "_RIC4coreE",      // empty generic arg list
        "_RINvC1a1fFuEE",  // fn pointer F unsupported
        "_RINvC1a1fDE",    // dyn trait D unsupported
        "_RINvC1a1fG_uE",  // binder G unsupported
        "_RC4cöré",        // non-ASCII bytes
        "_RNvC4core3fmtX", // trailing garbage
    ] {
        assert_eq!(demangle(sym), None, "expected None for {sym:?}");
    }
}

#[test]
fn v0_instantiating_crate_accepted_and_hidden() {
    let d = demangle("_RINvC4core3foomEC3app").expect("v0 with instantiating crate");
    assert_eq!(d.scheme, Scheme::V0);
    assert_eq!(d.full, "core::foo::<u32>");
    assert_eq!(d.without_hash, "core::foo::<u32>");

    // Extra third path is trailing garbage -> None.
    assert_eq!(demangle("_RINvC4core3foomEC3appC5extra"), None);
}

#[test]
fn v0_depth_limit_bomb_returns_none_quickly() {
    // 1. Cyclic backref pointing to enclosing `I` at offset 0 (`B_`).
    assert_eq!(demangle("_RINvC1a1fB_E"), None);

    // 2. Deeply nested references exceeding MAX_RECURSION_DEPTH (64).
    let deep_refs = format!("_RINvC1a1f{}eE", "R".repeat(MAX_RECURSION_DEPTH + 1));
    assert_eq!(demangle(&deep_refs), None);

    // 3. Nested references comfortably within the depth limit succeed.
    let ok_refs = format!("_RINvC1a1f{}eE", "R".repeat(32));
    let d = demangle(&ok_refs).expect("32 nested refs should succeed");
    assert_eq!(d.full, format!("a::f::<{}str>", "&".repeat(32)));

    // 4. Exponential backref DAG bomb (depth < 64, 2^25 leaves) hits output cap immediately.
    // 0: I, 1: N v C 1 a 1 f (7 bytes, ends at 8)
    // 8: T m m E  (offset 8 -> `7_`)
    // Next tuple at offset 12: T B7_ B7_ E -> ...
    let mut bomb = String::from("_RINvC1a1f");
    let mut prev_offset: usize = 8; // body offset of first tuple
    bomb.push_str("TmmE");
    for _ in 0..24 {
        let cur_offset = bomb.len() - 2; // subtract "_R"
        let b62 = encode_base62(prev_offset as u64);
        bomb.push('T');
        bomb.push('B');
        bomb.push_str(&b62);
        bomb.push('B');
        bomb.push_str(&b62);
        bomb.push('E');
        prev_offset = cur_offset;
    }
    bomb.push('E');
    assert_eq!(demangle(&bomb), None);
}

#[test]
fn output_length_cap_enforced_for_legacy_and_v0() {
    // Legacy: exactly MAX_OUTPUT_LEN (4096) succeeds; 4097 returns None.
    let exact_legacy = format!("_ZN{}{}E", MAX_OUTPUT_LEN, "a".repeat(MAX_OUTPUT_LEN));
    let ok_leg = demangle(&exact_legacy).expect("4096-char legacy should succeed");
    assert_eq!(ok_leg.full.chars().count(), MAX_OUTPUT_LEN);

    let over_legacy = format!(
        "_ZN{}{}E",
        MAX_OUTPUT_LEN + 1,
        "a".repeat(MAX_OUTPUT_LEN + 1)
    );
    assert_eq!(demangle(&over_legacy), None);

    // v0: exactly MAX_OUTPUT_LEN (4096) succeeds; 4097 returns None.
    let exact_v0 = format!("_RC{}{}", MAX_OUTPUT_LEN, "a".repeat(MAX_OUTPUT_LEN));
    let ok_v0 = demangle(&exact_v0).expect("4096-char v0 should succeed");
    assert_eq!(ok_v0.full.chars().count(), MAX_OUTPUT_LEN);

    let over_v0 = format!(
        "_RC{}{}",
        MAX_OUTPUT_LEN + 1,
        "a".repeat(MAX_OUTPUT_LEN + 1)
    );
    assert_eq!(demangle(&over_v0), None);
}

#[test]
fn v0_base62_number_boundaries() {
    // Disambiguator = base62_val + 1, printed in lowercase hex on crate roots.
    let cases = [
        ("s_", 1u64), // base62("_") = 0 -> dis = 1
        ("s0_", 2),   // base62("0_") = 1 -> dis = 2
        ("s9_", 11),  // base62("9_") = 10 -> dis = 11 (b)
        ("sa_", 12),  // base62("a_") = 11 -> dis = 12 (c)
        ("sz_", 37),  // base62("z_") = 36 -> dis = 37 (25)
        ("sA_", 38),  // base62("A_") = 37 -> dis = 38 (26)
        ("sZ_", 63),  // base62("Z_") = 62 -> dis = 63 (3f)
        ("s10_", 64), // base62("10_") = 63 -> dis = 64 (40)
    ];

    for (dis_enc, expected) in cases {
        let sym = format!("_RC{dis_enc}4core");
        let d = demangle(&sym).unwrap_or_else(|| panic!("base62 {dis_enc}"));
        assert_eq!(d.full, format!("core[{expected:x}]"), "dis {dis_enc}");
        assert_eq!(d.without_hash, "core", "dis {dis_enc}");
    }
}

#[test]
fn demangle_or_raw_passthrough_and_strip() {
    assert_eq!(
        demangle_or_raw("_ZN4core3fmt5write17h0123456789abcdefE"),
        "core::fmt::write"
    );
    assert_eq!(demangle_or_raw("_RCs4a_4core"), "core");
    assert_eq!(demangle_or_raw("printf"), "printf");
    assert_eq!(demangle_or_raw("_Z3fooi"), "_Z3fooi");
    assert_eq!(demangle_or_raw("_ZN10truncatedE"), "_ZN10truncatedE");
    assert_eq!(demangle_or_raw(""), "");
}

/// Helper to encode a non-negative integer as RFC 2603 `<base-62-number>`.
fn encode_base62(n: u64) -> String {
    if n == 0 {
        return "_".to_owned();
    }
    const ALPHABET: &[u8; 62] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut v = n - 1;
    let mut digits = Vec::new();
    if v == 0 {
        digits.push(b'0');
    } else {
        while v > 0 {
            digits.push(ALPHABET[(v % 62) as usize]);
            v /= 62;
        }
    }
    digits.reverse();
    let mut out = String::from_utf8(digits).expect("ascii");
    out.push('_');
    out
}
