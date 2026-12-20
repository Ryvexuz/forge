//! Rust symbol demangler supporting legacy (`_ZN...E`) and core v0 (`_R...`, RFC 2603) schemes.
//!
//! Pure string processing, deterministic across platforms, bounded in recursion depth
//! (`MAX_RECURSION_DEPTH = 64`) and output length (`MAX_OUTPUT_LEN = 4096`), with no `unsafe`.

use std::fmt;

/// Maximum recursion depth permitted during v0 demangling.
pub const MAX_RECURSION_DEPTH: usize = 64;

/// Maximum demangled output length in Unicode scalar values (`char`s).
pub const MAX_OUTPUT_LEN: usize = 4096;

/// Internal step budget for v0 parsing to prevent zero-output backref DAG blowups.
const MAX_V0_STEPS: usize = 32_768;

/// Mangling scheme detected for a demangled Rust symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
    /// Legacy Rust mangling (`_ZN...E`).
    Legacy,
    /// RFC 2603 v0 Rust mangling (`_R...`).
    V0,
}

/// Result of successfully demangling a Rust symbol.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Demangled {
    /// Detected mangling scheme.
    pub scheme: Scheme,
    /// Full demangled name, including legacy hash suffix or v0 crate disambiguators.
    pub full: String,
    /// Demangled name with the legacy `h<16 hex>` hash or v0 crate disambiguators stripped.
    pub without_hash: String,
}

impl fmt::Display for Demangled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            f.write_str(&self.without_hash)
        } else {
            f.write_str(&self.full)
        }
    }
}

/// Attempt to demangle a Rust symbol using the legacy (`_ZN...E`) or v0 (`_R...`) scheme.
///
/// Tolerates a single leading `_` or macOS double-underscore `__` prefix, and an optional
/// trailing `.llvm.<digits>` suffix. Returns `None` on malformed, unsupported, overly deep
/// (> 64), or overly long (> 4096 chars) inputs. Never panics.
pub fn demangle(sym: &str) -> Option<Demangled> {
    let trimmed = strip_llvm_suffix(sym);

    if let Some(rest) = trimmed
        .strip_prefix("__ZN")
        .or_else(|| trimmed.strip_prefix("_ZN"))
    {
        return demangle_legacy(rest);
    }

    if let Some(rest) = trimmed
        .strip_prefix("__R")
        .or_else(|| trimmed.strip_prefix("_R"))
    {
        return demangle_v0(rest);
    }

    None
}

/// Demangle a Rust symbol and return its hash-stripped form, or return the input unchanged
/// if it is not a valid supported Rust symbol.
pub fn demangle_or_raw(sym: &str) -> String {
    match demangle(sym) {
        Some(d) => d.without_hash,
        None => sym.to_owned(),
    }
}

/// Strip an optional trailing `.llvm.<digits>` suffix.
fn strip_llvm_suffix(sym: &str) -> &str {
    if let Some((prefix, digits)) = sym.rsplit_once(".llvm.")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return prefix;
    }
    sym
}

/// Output buffer enforcing the `MAX_OUTPUT_LEN` character cap before pushing.
struct BoundedBuf {
    buf: String,
    chars: usize,
    limit: usize,
}

impl BoundedBuf {
    fn new(limit: usize) -> Self {
        Self {
            buf: String::new(),
            chars: 0,
            limit,
        }
    }

    fn push_char(&mut self, c: char) -> Option<()> {
        if self.chars >= self.limit {
            return None;
        }
        self.buf.push(c);
        self.chars += 1;
        Some(())
    }

    fn push_str(&mut self, s: &str) -> Option<()> {
        let added = s.chars().count();
        if self.chars.checked_add(added)? > self.limit {
            return None;
        }
        self.buf.push_str(s);
        self.chars += added;
        Some(())
    }

    fn push_u64_dec(&mut self, n: u64) -> Option<()> {
        self.push_u128_dec(u128::from(n))
    }

    fn push_u128_dec(&mut self, mut n: u128) -> Option<()> {
        let mut tmp = [0u8; 40];
        let mut idx = tmp.len();
        if n == 0 {
            return self.push_char('0');
        }
        while n > 0 {
            idx -= 1;
            tmp[idx] = b'0' + (n % 10) as u8;
            n /= 10;
        }
        let s = std::str::from_utf8(&tmp[idx..]).ok()?;
        self.push_str(s)
    }

    fn push_u64_hex(&mut self, mut n: u64) -> Option<()> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        let mut idx = tmp.len();
        if n == 0 {
            return self.push_char('0');
        }
        while n > 0 {
            idx -= 1;
            tmp[idx] = HEX[(n & 0xf) as usize];
            n >>= 4;
        }
        let s = std::str::from_utf8(&tmp[idx..]).ok()?;
        self.push_str(s)
    }

    fn into_string(self) -> String {
        self.buf
    }
}

// ---------------------------------------------------------------------------
// Legacy mangling (`_ZN...E`)
// ---------------------------------------------------------------------------

fn demangle_legacy(rest: &str) -> Option<Demangled> {
    let body = rest.strip_suffix('E')?;
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }

    let bytes = body.as_bytes();
    let mut pos = 0usize;
    let mut segments: Vec<&str> = Vec::new();

    while pos < bytes.len() {
        let first = bytes[pos];
        if !matches!(first, b'1'..=b'9') {
            return None;
        }
        let mut len: usize = 0;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            let digit = usize::from(bytes[pos] - b'0');
            len = len.checked_mul(10)?.checked_add(digit)?;
            pos += 1;
        }
        let end = pos.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        let seg = &body[pos..end];
        segments.push(seg);
        pos = end;
    }

    if segments.is_empty() {
        return None;
    }

    let has_hash = segments.len() > 1 && segments.last().is_some_and(|s| is_legacy_hash(s));

    let mut full_buf = BoundedBuf::new(MAX_OUTPUT_LEN);
    let mut without_hash_len: Option<usize> = None;

    for (idx, raw_seg) in segments.iter().enumerate() {
        if idx > 0 {
            full_buf.push_str("::")?;
        }
        decode_legacy_segment(raw_seg, &mut full_buf)?;
        if has_hash && idx + 2 == segments.len() {
            without_hash_len = Some(full_buf.buf.len());
        }
    }

    let full = full_buf.into_string();
    let without_hash = match without_hash_len {
        Some(prefix_len) => full[..prefix_len].to_owned(),
        None => full.clone(),
    };

    Some(Demangled {
        scheme: Scheme::Legacy,
        full,
        without_hash,
    })
}

fn is_legacy_hash(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    bytes.len() == 17 && bytes[0] == b'h' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn decode_legacy_segment(raw: &str, out: &mut BoundedBuf) -> Option<()> {
    // Rust legacy mangling prefixes segments beginning with `$` with a single `_`.
    let seg = if raw.starts_with("_$") {
        &raw[1..]
    } else {
        raw
    };

    let bytes = seg.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'$' => {
                let start = i + 1;
                let rel_end = bytes[start..].iter().position(|&b| b == b'$')?;
                let end = start + rel_end;
                let esc = &seg[start..end];
                let ch = decode_legacy_escape(esc)?;
                out.push_char(ch)?;
                i = end + 1;
            }
            b'.' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'.' {
                    out.push_str("::")?;
                    i += 2;
                } else {
                    out.push_char('.')?;
                    i += 1;
                }
            }
            b => {
                out.push_char(char::from(b))?;
                i += 1;
            }
        }
    }
    Some(())
}

fn decode_legacy_escape(esc: &str) -> Option<char> {
    match esc {
        "LT" => Some('<'),
        "GT" => Some('>'),
        "RF" => Some('&'),
        "BP" => Some('*'),
        "C" => Some(','),
        "LP" => Some('('),
        "RP" => Some(')'),
        "SP" => Some('@'),
        _ => {
            let hex = esc.strip_prefix('u')?;
            if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let codepoint = u32::from_str_radix(hex, 16).ok()?;
            let ch = char::from_u32(codepoint)?;
            if ch.is_control() {
                return None;
            }
            Some(ch)
        }
    }
}

// ---------------------------------------------------------------------------
// v0 mangling (`_R...`, RFC 2603 core subset)
// ---------------------------------------------------------------------------

fn demangle_v0(body: &str) -> Option<Demangled> {
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }

    // RFC 2603: an optional decimal version after `_R` indicates a future encoding version (> 0).
    if body.as_bytes()[0].is_ascii_digit() {
        return None;
    }

    let (full, saw_disambiguator) = parse_v0_pass(body, true)?;
    let without_hash = if saw_disambiguator {
        let (stripped, _) = parse_v0_pass(body, false)?;
        stripped
    } else {
        full.clone()
    };

    Some(Demangled {
        scheme: Scheme::V0,
        full,
        without_hash,
    })
}

fn parse_v0_pass(body: &str, with_hash: bool) -> Option<(String, bool)> {
    let mut parser = V0Parser {
        bytes: body.as_bytes(),
        pos: 0,
        depth: 0,
        steps: 0,
        with_hash,
        saw_crate_disambiguator: false,
        out: BoundedBuf::new(MAX_OUTPUT_LEN),
    };

    parser.parse_path(true, true)?;

    // Optional `<instantiating-crate>` path (validated, not printed).
    if parser.pos < parser.bytes.len() {
        parser.parse_path(false, false)?;
    }

    if parser.pos != parser.bytes.len() {
        return None;
    }

    Some((parser.out.into_string(), parser.saw_crate_disambiguator))
}

struct V0Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
    steps: usize,
    with_hash: bool,
    saw_crate_disambiguator: bool,
    out: BoundedBuf,
}

impl<'a> V0Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn emit_char(&mut self, print: bool, c: char) -> Option<()> {
        if print {
            self.out.push_char(c)
        } else {
            Some(())
        }
    }

    fn emit_str(&mut self, print: bool, s: &str) -> Option<()> {
        if print {
            self.out.push_str(s)
        } else {
            Some(())
        }
    }

    fn emit_u64_dec(&mut self, print: bool, n: u64) -> Option<()> {
        if print {
            self.out.push_u64_dec(n)
        } else {
            Some(())
        }
    }

    fn emit_u128_dec(&mut self, print: bool, n: u128) -> Option<()> {
        if print {
            self.out.push_u128_dec(n)
        } else {
            Some(())
        }
    }

    fn emit_u64_hex(&mut self, print: bool, n: u64) -> Option<()> {
        if print {
            self.out.push_u64_hex(n)
        } else {
            Some(())
        }
    }

    fn with_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= MAX_RECURSION_DEPTH {
            return None;
        }
        self.steps = self.steps.checked_add(1)?;
        if self.steps > MAX_V0_STEPS {
            return None;
        }
        self.depth += 1;
        let res = f(self);
        self.depth -= 1;
        res
    }

    /// Parse `<base-62-number>`: `_` => 0, `<digit-62>+_` => value + 1.
    fn parse_base62(&mut self) -> Option<u64> {
        if self.eat(b'_') {
            return Some(0);
        }
        let mut val: u64 = 0;
        let mut digits = 0usize;
        while !self.eat(b'_') {
            let b = self.next_byte()?;
            let digit = match b {
                b'0'..=b'9' => u64::from(b - b'0'),
                b'a'..=b'z' => u64::from(b - b'a') + 10,
                b'A'..=b'Z' => u64::from(b - b'A') + 36,
                _ => return None,
            };
            val = val.checked_mul(62)?.checked_add(digit)?;
            digits += 1;
        }
        if digits == 0 {
            return None;
        }
        val.checked_add(1)
    }

    /// Parse optional `<disambiguator>`: absent => 0, `s<base-62-number>` => value + 1.
    fn parse_disambiguator(&mut self) -> Option<u64> {
        if self.eat(b's') {
            self.parse_base62()?.checked_add(1)
        } else {
            Some(0)
        }
    }

    /// Parse `<decimal-number>`: `0` => 0, `[1-9][0-9]*` => value.
    fn parse_decimal(&mut self) -> Option<usize> {
        let first = self.next_byte()?;
        if first == b'0' {
            return Some(0);
        }
        if !matches!(first, b'1'..=b'9') {
            return None;
        }
        let mut val = usize::from(first - b'0');
        while let Some(b) = self.peek() {
            if !b.is_ascii_digit() {
                break;
            }
            self.pos += 1;
            val = val.checked_mul(10)?.checked_add(usize::from(b - b'0'))?;
        }
        Some(val)
    }

    /// Parse `<undisambiguated-identifier>` without punycode (`u` prefix => `None`).
    fn parse_undisambiguated_ident(&mut self) -> Option<&'a str> {
        if self.peek() == Some(b'u') {
            return None;
        }
        let len = self.parse_decimal()?;
        if len > 0 {
            let _ = self.eat(b'_');
        }
        let end = self.pos.checked_add(len)?;
        if end > self.bytes.len() {
            return None;
        }
        let raw = &self.bytes[self.pos..end];
        if !raw.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
            return None;
        }
        self.pos = end;
        std::str::from_utf8(raw).ok()
    }

    /// Parse `<identifier> = [<disambiguator>] <undisambiguated-identifier>`.
    fn parse_ident(&mut self) -> Option<(u64, &'a str)> {
        let dis = self.parse_disambiguator()?;
        let name = self.parse_undisambiguated_ident()?;
        Some((dis, name))
    }

    /// Parse and bounds-check a backref target offset (strictly before `backref_pos`).
    fn parse_backref_target(&mut self, backref_pos: usize) -> Option<usize> {
        let raw = self.parse_base62()?;
        let target = usize::try_from(raw).ok()?;
        if target >= backref_pos {
            return None;
        }
        Some(target)
    }

    /// Parse `<impl-path> = [<disambiguator>] <path>` (validated, never printed).
    fn parse_impl_path(&mut self) -> Option<()> {
        let _dis = self.parse_disambiguator()?;
        self.parse_path(false, false)
    }

    fn parse_path(&mut self, in_value: bool, print: bool) -> Option<()> {
        self.with_depth(|this| {
            let tag = this.next_byte()?;
            match tag {
                b'C' => {
                    let (dis, ident) = this.parse_ident()?;
                    if ident.is_empty() {
                        return None;
                    }
                    this.emit_str(print, ident)?;
                    if dis != 0 {
                        if print {
                            this.saw_crate_disambiguator = true;
                        }
                        if this.with_hash {
                            this.emit_char(print, '[')?;
                            this.emit_u64_hex(print, dis)?;
                            this.emit_char(print, ']')?;
                        }
                    }
                    Some(())
                }
                b'N' => {
                    let ns = this.next_byte()?;
                    match ns {
                        b'a'..=b'z' => {
                            this.parse_path(in_value, print)?;
                            let (_dis, ident) = this.parse_ident()?;
                            if !ident.is_empty() {
                                this.emit_str(print, "::")?;
                                this.emit_str(print, ident)?;
                            }
                            Some(())
                        }
                        b'C' | b'S' => {
                            this.parse_path(in_value, print)?;
                            let (dis, ident) = this.parse_ident()?;
                            this.emit_str(print, "::{")?;
                            let kind = if ns == b'C' { "closure" } else { "shim" };
                            this.emit_str(print, kind)?;
                            if !ident.is_empty() {
                                this.emit_char(print, ':')?;
                                this.emit_str(print, ident)?;
                            }
                            this.emit_char(print, '#')?;
                            this.emit_u64_dec(print, dis)?;
                            this.emit_char(print, '}')
                        }
                        _ => None,
                    }
                }
                b'M' => {
                    this.parse_impl_path()?;
                    this.emit_char(print, '<')?;
                    this.parse_type(print)?;
                    this.emit_char(print, '>')
                }
                b'X' => {
                    this.parse_impl_path()?;
                    this.emit_char(print, '<')?;
                    this.parse_type(print)?;
                    this.emit_str(print, " as ")?;
                    this.parse_path(false, print)?;
                    this.emit_char(print, '>')
                }
                b'Y' => {
                    this.emit_char(print, '<')?;
                    this.parse_type(print)?;
                    this.emit_str(print, " as ")?;
                    this.parse_path(false, print)?;
                    this.emit_char(print, '>')
                }
                b'I' => {
                    this.parse_path(in_value, print)?;
                    if in_value {
                        this.emit_str(print, "::")?;
                    }
                    this.emit_char(print, '<')?;
                    let mut count = 0usize;
                    while !this.eat(b'E') {
                        if count > 0 {
                            this.emit_str(print, ", ")?;
                        }
                        if this.eat(b'K') {
                            this.parse_const(print)?;
                        } else {
                            this.parse_type(print)?;
                        }
                        count += 1;
                    }
                    if count == 0 {
                        return None;
                    }
                    this.emit_char(print, '>')
                }
                b'B' => {
                    let backref_pos = this.pos - 1;
                    let target = this.parse_backref_target(backref_pos)?;
                    let saved = this.pos;
                    this.pos = target;
                    let res = this.parse_path(in_value, print);
                    this.pos = saved;
                    res
                }
                _ => None,
            }
        })
    }

    fn parse_type(&mut self, print: bool) -> Option<()> {
        let peeked = self.peek()?;
        if matches!(peeked, b'C' | b'N' | b'M' | b'X' | b'Y' | b'I') {
            return self.parse_path(false, print);
        }

        self.with_depth(|this| {
            let tag = this.next_byte()?;
            if let Some(basic) = basic_type_name(tag) {
                return this.emit_str(print, basic);
            }

            match tag {
                b'R' => {
                    this.skip_erased_lifetime()?;
                    this.emit_char(print, '&')?;
                    this.parse_type(print)
                }
                b'Q' => {
                    this.skip_erased_lifetime()?;
                    this.emit_str(print, "&mut ")?;
                    this.parse_type(print)
                }
                b'P' => {
                    this.emit_str(print, "*const ")?;
                    this.parse_type(print)
                }
                b'O' => {
                    this.emit_str(print, "*mut ")?;
                    this.parse_type(print)
                }
                b'A' => {
                    this.emit_char(print, '[')?;
                    this.parse_type(print)?;
                    this.emit_str(print, "; ")?;
                    this.parse_const(print)?;
                    this.emit_char(print, ']')
                }
                b'S' => {
                    this.emit_char(print, '[')?;
                    this.parse_type(print)?;
                    this.emit_char(print, ']')
                }
                b'T' => {
                    this.emit_char(print, '(')?;
                    let mut count = 0usize;
                    while !this.eat(b'E') {
                        if count > 0 {
                            this.emit_str(print, ", ")?;
                        }
                        this.parse_type(print)?;
                        count += 1;
                    }
                    if count == 1 {
                        this.emit_char(print, ',')?;
                    }
                    this.emit_char(print, ')')
                }
                b'B' => {
                    let backref_pos = this.pos - 1;
                    let target = this.parse_backref_target(backref_pos)?;
                    let saved = this.pos;
                    this.pos = target;
                    let res = this.parse_type(print);
                    this.pos = saved;
                    res
                }
                _ => None,
            }
        })
    }

    /// Tolerate an optional erased lifetime (`L_`) on references; reject bound lifetimes.
    fn skip_erased_lifetime(&mut self) -> Option<()> {
        if self.eat(b'L') {
            let idx = self.parse_base62()?;
            if idx != 0 {
                return None;
            }
        }
        Some(())
    }

    fn parse_const(&mut self, print: bool) -> Option<()> {
        self.with_depth(|this| {
            let tag = this.next_byte()?;
            match tag {
                b'B' => {
                    let backref_pos = this.pos - 1;
                    let target = this.parse_backref_target(backref_pos)?;
                    let saved = this.pos;
                    this.pos = target;
                    let res = this.parse_const(print);
                    this.pos = saved;
                    res
                }
                b'b' => {
                    let hex = this.parse_const_hex()?;
                    match hex {
                        "0" => this.emit_str(print, "false"),
                        "1" => this.emit_str(print, "true"),
                        _ => None,
                    }
                }
                b'h' | b't' | b'm' | b'y' | b'o' | b'j' => {
                    let hex = this.parse_const_hex()?;
                    let val = u128::from_str_radix(hex, 16).ok()?;
                    let max = match tag {
                        b'h' => u128::from(u8::MAX),
                        b't' => u128::from(u16::MAX),
                        b'm' => u128::from(u32::MAX),
                        b'y' | b'j' => u128::from(u64::MAX),
                        b'o' => u128::MAX,
                        _ => return None,
                    };
                    if val > max {
                        return None;
                    }
                    this.emit_u128_dec(print, val)
                }
                b'a' | b's' | b'l' | b'x' | b'n' | b'i' => {
                    let negative = this.eat(b'n');
                    let hex = this.parse_const_hex()?;
                    let val = u128::from_str_radix(hex, 16).ok()?;
                    let (max_pos, max_neg): (u128, u128) = match tag {
                        b'a' => (i8::MAX as u128, 1u128 << 7),
                        b's' => (i16::MAX as u128, 1u128 << 15),
                        b'l' => (i32::MAX as u128, 1u128 << 31),
                        b'x' | b'i' => (i64::MAX as u128, 1u128 << 63),
                        b'n' => (i128::MAX as u128, 1u128 << 127),
                        _ => return None,
                    };
                    if negative {
                        if val == 0 || val > max_neg {
                            return None;
                        }
                        this.emit_char(print, '-')?;
                        this.emit_u128_dec(print, val)
                    } else {
                        if val > max_pos {
                            return None;
                        }
                        this.emit_u128_dec(print, val)
                    }
                }
                _ => None,
            }
        })
    }

    fn parse_const_hex(&mut self) -> Option<&'a str> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'_' {
                let end = self.pos;
                self.pos += 1;
                let slice = &self.bytes[start..end];
                if slice.is_empty() {
                    return None;
                }
                if slice.len() > 1 && slice[0] == b'0' {
                    return None;
                }
                return std::str::from_utf8(slice).ok();
            }
            if matches!(b, b'0'..=b'9' | b'a'..=b'f') {
                self.pos += 1;
            } else {
                return None;
            }
        }
        None
    }
}

fn basic_type_name(tag: u8) -> Option<&'static str> {
    match tag {
        b'a' => Some("i8"),
        b'b' => Some("bool"),
        b'c' => Some("char"),
        b'd' => Some("f64"),
        b'e' => Some("str"),
        b'f' => Some("f32"),
        b'h' => Some("u8"),
        b'i' => Some("isize"),
        b'j' => Some("usize"),
        b'l' => Some("i32"),
        b'm' => Some("u32"),
        b'n' => Some("i128"),
        b'o' => Some("u128"),
        b'p' => Some("_"),
        b's' => Some("i16"),
        b't' => Some("u16"),
        b'u' => Some("()"),
        b'v' => Some("..."),
        b'x' => Some("i64"),
        b'y' => Some("u64"),
        b'z' => Some("!"),
        _ => None,
    }
}
