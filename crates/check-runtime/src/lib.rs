use std::ops::RangeInclusive;
pub mod dynamic;
#[cfg(feature = "exports")]
mod wasm;

pub const STOP: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panic {
    IntegerOverflow,
    DivisionByZero,
    NegativeExponent,
    ShiftOutOfRange,
    IndexOutOfRange,
    OrPanicOnNone,
    PanicCalled,
    RoundOutOfRange,
    OrPanicOnErr,
    MissingKey,
    ConstCycle,
    ForRefElementGone,
    RefChangedElsewhere,
    EmptyRandomRange,
    DigitsOutOfRange,
    StepNotPositive,
    OpenRangeWithoutEnd,
    AssertFailed,
    ExpectFailed,
}

impl Panic {
    pub const ALL: [Panic; 19] = [
        Panic::IntegerOverflow,
        Panic::DivisionByZero,
        Panic::NegativeExponent,
        Panic::ShiftOutOfRange,
        Panic::IndexOutOfRange,
        Panic::OrPanicOnNone,
        Panic::PanicCalled,
        Panic::RoundOutOfRange,
        Panic::OrPanicOnErr,
        Panic::MissingKey,
        Panic::ConstCycle,
        Panic::ForRefElementGone,
        Panic::RefChangedElsewhere,
        Panic::EmptyRandomRange,
        Panic::DigitsOutOfRange,
        Panic::StepNotPositive,
        Panic::OpenRangeWithoutEnd,
        Panic::AssertFailed,
        Panic::ExpectFailed,
    ];
}

fn overflow(n: Option<i64>) -> Result<i64, Panic> {
    n.ok_or(Panic::IntegerOverflow)
}

pub fn add(a: i64, b: i64) -> Result<i64, Panic> {
    overflow(a.checked_add(b))
}

pub fn sub(a: i64, b: i64) -> Result<i64, Panic> {
    overflow(a.checked_sub(b))
}

pub fn mul(a: i64, b: i64) -> Result<i64, Panic> {
    overflow(a.checked_mul(b))
}

pub fn neg(a: i64) -> Result<i64, Panic> {
    overflow(a.checked_neg())
}

pub fn div(a: i64, b: i64) -> Result<f64, Panic> {
    if b == 0 {
        return Err(Panic::DivisionByZero);
    }
    Ok(a as f64 / b as f64)
}

fn floored(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    if a % b != 0 && ((a < 0) != (b < 0)) {
        Some(q - 1)
    } else {
        Some(q)
    }
}

pub fn floor_div(a: i64, b: i64) -> Result<i64, Panic> {
    if b == 0 {
        return Err(Panic::DivisionByZero);
    }
    overflow(floored(a, b))
}

pub fn modulo(a: i64, b: i64) -> Result<i64, Panic> {
    match b {
        0 => Err(Panic::DivisionByZero),
        -1 => Ok(0),
        _ => overflow(
            floored(a, b)
                .and_then(|q| q.checked_mul(b))
                .and_then(|m| a.checked_sub(m)),
        ),
    }
}

pub fn pow(a: i64, b: i64) -> Result<i64, Panic> {
    if b < 0 {
        return Err(Panic::NegativeExponent);
    }
    match a {
        0 | 1 => Ok(if b == 0 { 1 } else { a }),
        -1 => Ok(if b % 2 == 0 { 1 } else { -1 }),
        _ => overflow(u32::try_from(b).ok().and_then(|e| a.checked_pow(e))),
    }
}

fn shift(b: i64) -> Result<u32, Panic> {
    match b {
        0..64 => Ok(b as u32),
        _ => Err(Panic::ShiftOutOfRange),
    }
}

pub fn shl(a: i64, b: i64) -> Result<i64, Panic> {
    Ok(a.wrapping_shl(shift(b)?))
}

pub fn shr(a: i64, b: i64) -> Result<i64, Panic> {
    Ok(a >> shift(b)?)
}

pub fn round_to_int(f: f64) -> Result<i64, Panic> {
    if !f.is_finite() || f < i64::MIN as f64 || f >= i64::MAX as f64 {
        return Err(Panic::RoundOutOfRange);
    }
    Ok(f as i64)
}

pub fn float_text(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        return format!("{f:e}");
    }
    let text = f.to_string();
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

pub fn fixed(f: f64, digits: i64) -> Result<String, Panic> {
    let digits = u16::try_from(digits).map_err(|_| Panic::DigitsOutOfRange)? as usize;
    if !f.is_finite() {
        return Ok(float_text(f));
    }
    Ok(format!("{f:.digits$}"))
}

pub fn char_upper(c: char) -> char {
    one_char(c.to_uppercase()).unwrap_or(c)
}

pub fn char_lower(c: char) -> char {
    one_char(c.to_lowercase()).unwrap_or(c)
}

fn one_char(mut chars: impl Iterator<Item = char>) -> Option<char> {
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

pub fn char_count(s: &str) -> i64 {
    s.chars().count() as i64
}

pub fn char_at(s: &str, i: i64) -> Option<char> {
    s.chars().nth(usize::try_from(i).ok()?)
}

pub fn index_of(s: &str, part: &str) -> Option<i64> {
    s.find(part).map(|byte| char_count(&s[..byte]))
}

/// The positions `start..end` (or `..=end`) clamped to `0..=len`, with the end never before the start.
pub fn clamp(start: i64, end: i64, inclusive: bool, len: usize) -> (usize, usize) {
    let end = if inclusive {
        end.saturating_add(1)
    } else {
        end
    };
    let at = |n: i64| usize::try_from(n.max(0)).unwrap_or(usize::MAX).min(len);
    let start = at(start);
    (start, at(end).max(start))
}

pub fn slice(s: &str, start: i64, end: i64, inclusive: bool) -> &str {
    let end = if inclusive {
        end.saturating_add(1)
    } else {
        end
    };
    let byte_at = |n: i64| {
        let n = usize::try_from(n.max(0)).unwrap_or(usize::MAX);
        s.char_indices().nth(n).map_or(s.len(), |(byte, _)| byte)
    };
    let (start, end) = (byte_at(start), byte_at(end));
    if start >= end { "" } else { &s[start..end] }
}

pub fn range_step(start: i64, end: i64, inclusive: bool, by: i64) -> Result<Vec<i64>, Panic> {
    let items = range_items(start, end, inclusive)?;
    let by = usize::try_from(by)
        .ok()
        .filter(|&by| by > 0)
        .ok_or(Panic::StepNotPositive)?;
    Ok(items.step_by(by).collect())
}

pub fn range_reversed(start: i64, end: i64, inclusive: bool) -> Result<Vec<i64>, Panic> {
    Ok(range_items(start, end, inclusive)?.rev().collect())
}

fn range_items(start: i64, end: i64, inclusive: bool) -> Result<RangeInclusive<i64>, Panic> {
    // The parser writes an open range `a..` as `a..=Int.max`.
    if inclusive && end == i64::MAX {
        return Err(Panic::OpenRangeWithoutEnd);
    }
    Ok(match (inclusive, end.checked_sub(1)) {
        (true, _) => start..=end,
        (false, Some(last)) => start..=last,
        (false, None) => RangeInclusive::new(1, 0),
    })
}

pub struct Random(u64);

impl Random {
    pub const fn new(seed: u64) -> Random {
        Random(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    pub fn int(&mut self, lo: i64, hi: i64, inclusive: bool) -> Result<i64, Panic> {
        let span = (hi as i128) - (lo as i128) + inclusive as i128;
        if span <= 0 {
            return Err(Panic::EmptyRandomRange);
        }
        let offset = (self.next() as u128 % span as u128) as i128;
        Ok((lo as i128 + offset) as i64)
    }

    pub fn float(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '{' => out.push_str("\\{"),
            c => push_escaped(&mut out, c),
        }
    }
    out.push('"');
    out
}

pub fn quote_char(c: char) -> String {
    let mut out = String::from("'");
    match c {
        '\'' => out.push_str("\\'"),
        c => push_escaped(&mut out, c),
    }
    out.push('\'');
    out
}

fn push_escaped(out: &mut String, c: char) {
    match c {
        '\n' => out.push_str("\\n"),
        '\t' => out.push_str("\\t"),
        '\r' => out.push_str("\\r"),
        '\0' => out.push_str("\\0"),
        '\\' => out.push_str("\\\\"),
        c if c.is_control() => out.push_str(&format!("\\u{{{:X}}}", c as u32)),
        c => out.push(c),
    }
}
