use std::sync::Mutex;

use super::{
    BOX_SIZE, HEADER, LIST_HEADER, Str, check_alloc, check_list_new, scalar, stop, write_out,
};

#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    fn fd_read(fd: u32, iovs: *const [u32; 2], count: u32, read: *mut u32) -> u32;
}

impl Str {
    pub(super) fn text<'a>(self) -> &'a str {
        std::str::from_utf8(self.bytes()).expect("strings are UTF-8")
    }

    pub(super) fn new(text: &str) -> Str {
        Str::from_parts(&[text.as_bytes()])
    }
}

fn boxed_int(n: Option<i64>) -> *mut u8 {
    boxed(n, |p, n| unsafe { *(p.add(HEADER) as *mut i64) = n })
}

fn boxed_float(f: Option<f64>) -> *mut u8 {
    boxed(f, |p, f| unsafe { *(p.add(HEADER) as *mut f64) = f })
}

fn boxed<T>(value: Option<T>, write: impl FnOnce(*mut u8, T)) -> *mut u8 {
    match value {
        Some(v) => {
            let p = check_alloc(BOX_SIZE);
            write(p, v);
            p
        }
        None => std::ptr::null_mut(),
    }
}

fn boxed_char(c: Option<char>) -> *mut u8 {
    boxed(c, |p, c| unsafe { *(p.add(HEADER) as *mut u32) = c as u32 })
}

pub(super) fn range_parts(range: *const u8) -> (i64, i64, bool) {
    unsafe {
        (
            *(range.add(HEADER) as *const i64),
            *(range.add(HEADER + 8) as *const i64),
            *(range.add(HEADER + 16) as *const u32) != 0,
        )
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn check_range_clamp_start(range: *const u8, len: u32) -> u32 {
    let (start, end, inclusive) = range_parts(range);
    crate::clamp(start, end, inclusive, len as usize).0 as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn check_range_clamp_end(range: *const u8, len: u32) -> u32 {
    let (start, end, inclusive) = range_parts(range);
    crate::clamp(start, end, inclusive, len as usize).1 as u32
}

fn ints(items: Vec<i64>) -> *mut u8 {
    let list = check_list_new(8, items.len() as u32);
    for (i, n) in items.into_iter().enumerate() {
        unsafe { *(list.add(LIST_HEADER + 8 * i) as *mut i64) = n };
    }
    list
}

#[unsafe(no_mangle)]
pub extern "C" fn check_range_step(range: *const u8, by: i64, at: u32) -> *mut u8 {
    let (start, end, inclusive) = range_parts(range);
    ints(crate::range_step(start, end, inclusive, by).unwrap_or_else(|p| stop(p, at)))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_range_reversed(range: *const u8, at: u32) -> *mut u8 {
    let (start, end, inclusive) = range_parts(range);
    ints(crate::range_reversed(start, end, inclusive).unwrap_or_else(|p| stop(p, at)))
}

fn unboxed_int(p: *const u8) -> Option<i64> {
    (!p.is_null()).then(|| unsafe { *(p.add(HEADER) as *const i64) })
}

fn strings<'a>(parts: impl ExactSizeIterator<Item = &'a str>) -> *mut u8 {
    let list = check_list_new(4, parts.len() as u32);
    for (i, part) in parts.enumerate() {
        unsafe { *(list.add(LIST_HEADER + 4 * i) as *mut Str) = Str::new(part) };
    }
    list
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_upper(s: Str, _: u32) -> Str {
    Str::new(&s.text().to_uppercase())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_lower(s: Str, _: u32) -> Str {
    Str::new(&s.text().to_lowercase())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_trim(s: Str, _: u32) -> Str {
    Str::new(s.text().trim())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_isempty(s: Str, _: u32) -> bool {
    s.len() == 0
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_isblank(s: Str, _: u32) -> bool {
    s.text().trim().is_empty()
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_contains(s: Str, part: Str, _: u32) -> bool {
    s.text().contains(part.text())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_replace(
    s: Str,
    old: Str,
    new: Str,
    count: *const u8,
    _: u32,
) -> Str {
    let (s, old, new) = (s.text(), old.text(), new.text());
    Str::new(&match unboxed_int(count) {
        Some(n) => s.replacen(old, new, usize::try_from(n).unwrap_or(0)),
        None => s.replace(old, new),
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_split(s: Str, separator: Str, _: u32) -> *mut u8 {
    let s = s.text();
    if separator.0.is_null() {
        let parts: Vec<&str> = s.split_whitespace().collect();
        return strings(parts.into_iter());
    }
    let parts: Vec<&str> = s.split(separator.text()).collect();
    strings(parts.into_iter())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_length(s: Str, _: u32) -> i64 {
    crate::char_count(s.text())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_chars(s: Str, _: u32) -> *mut u8 {
    let chars: Vec<char> = s.text().chars().collect();
    let list = check_list_new(4, chars.len() as u32);
    for (i, c) in chars.into_iter().enumerate() {
        unsafe { *(list.add(LIST_HEADER + 4 * i) as *mut u32) = c as u32 };
    }
    list
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_charat(s: Str, i: i64, _: u32) -> *mut u8 {
    boxed_char(crate::char_at(s.text(), i))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_slice(s: Str, range: *const u8, _: u32) -> Str {
    let (start, end, inclusive) = range_parts(range);
    Str::new(crate::slice(s.text(), start, end, inclusive))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_startswith(s: Str, part: Str, _: u32) -> bool {
    s.text().starts_with(part.text())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_endswith(s: Str, part: Str, _: u32) -> bool {
    s.text().ends_with(part.text())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_indexof(s: Str, part: Str, _: u32) -> *mut u8 {
    boxed_int(crate::index_of(s.text(), part.text()))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_lines(s: Str, _: u32) -> *mut u8 {
    let lines: Vec<&str> = s.text().lines().collect();
    strings(lines.into_iter())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_isdigit(c: u32, _: u32) -> bool {
    scalar(c).is_ascii_digit()
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_isletter(c: u32, _: u32) -> bool {
    scalar(c).is_alphabetic()
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_iswhitespace(c: u32, _: u32) -> bool {
    scalar(c).is_whitespace()
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_upper(c: u32, _: u32) -> u32 {
    crate::char_upper(scalar(c)) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_lower(c: u32, _: u32) -> u32 {
    crate::char_lower(scalar(c)) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_code(c: u32, _: u32) -> i64 {
    c as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_tostring(c: u32, _: u32) -> Str {
    super::check_char_text(c)
}

#[unsafe(no_mangle)]
pub extern "C" fn check_int_tostring(n: i64, _: u32) -> Str {
    super::check_int_text(n)
}

#[unsafe(no_mangle)]
pub extern "C" fn check_float_tostring(f: f64, _: u32) -> Str {
    super::check_float_text(f)
}

#[unsafe(no_mangle)]
pub extern "C" fn check_float_sqrt(f: f64, _: u32) -> f64 {
    f.sqrt()
}

#[unsafe(no_mangle)]
pub extern "C" fn check_float_fixed(f: f64, digits: i64, at: u32) -> Str {
    Str::new(&crate::fixed(f, digits).unwrap_or_else(|p| stop(p, at)))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_int_tofloat(n: i64, _: u32) -> f64 {
    n as f64
}

#[unsafe(no_mangle)]
pub extern "C" fn check_int_parse(s: Str, _: u32) -> *mut u8 {
    boxed_int(s.text().trim().parse().ok())
}

#[unsafe(no_mangle)]
pub extern "C" fn check_float_parse(s: Str, _: u32) -> *mut u8 {
    boxed_float(s.text().trim().parse().ok())
}

macro_rules! rounding {
    ($($name:ident => $op:path),* $(,)?) => {$(
        #[unsafe(no_mangle)]
        pub extern "C" fn $name(f: f64, at: u32) -> i64 {
            crate::round_to_int($op(f)).unwrap_or_else(|p| stop(p, at))
        }
    )*};
}

rounding! {
    check_float_round => f64::round,
    check_float_floor => f64::floor,
    check_float_ceil => f64::ceil,
    check_float_truncate => f64::trunc,
}

static RANDOM: Mutex<crate::Random> = Mutex::new(crate::Random::new(0));

#[unsafe(no_mangle)]
pub extern "C" fn check_seed_random(seed: i64) {
    *RANDOM.lock().expect("one thread") = crate::Random::new(seed as u64);
}

#[unsafe(no_mangle)]
pub extern "C" fn check_random(range: *const u8, at: u32) -> i64 {
    let (lo, hi, inclusive) = range_parts(range);
    let mut random = RANDOM.lock().expect("one thread");
    random
        .int(lo, hi, inclusive)
        .unwrap_or_else(|p| stop(p, at))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_randomfloat(_: u32) -> f64 {
    RANDOM.lock().expect("one thread").float()
}

struct Input {
    pending: Vec<u8>,
    ended: bool,
}

static INPUT: Mutex<Input> = Mutex::new(Input {
    pending: Vec::new(),
    ended: false,
});

fn read_line() -> Option<Vec<u8>> {
    let mut input = INPUT.lock().expect("one thread");
    loop {
        if let Some(end) = input.pending.iter().position(|&b| b == b'\n') {
            return Some(input.pending.drain(..=end).collect());
        }
        if input.ended {
            return (!input.pending.is_empty()).then(|| std::mem::take(&mut input.pending));
        }
        let mut chunk = [0u8; 4096];
        let iov = [chunk.as_mut_ptr() as u32, chunk.len() as u32];
        let mut read = 0;
        let failed = unsafe { fd_read(0, &iov, 1, &mut read) } != 0;
        input.ended = failed || read == 0;
        input.pending.extend_from_slice(&chunk[..read as usize]);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn check_input(prompt: Str, _: u32) -> Str {
    write_out(prompt.bytes());
    let Some(line) = read_line() else {
        return Str(std::ptr::null_mut());
    };
    let line = line.strip_suffix(b"\n").unwrap_or(&line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    Str::from_parts(&[line])
}

fn order(o: std::cmp::Ordering) -> i64 {
    o as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn check_int_compare(a: i64, b: i64, _: u32) -> i64 {
    order(a.cmp(&b))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_float_compare(a: f64, b: f64, _: u32) -> i64 {
    order(
        a.partial_cmp(&b)
            .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan())),
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn check_char_compare(a: u32, b: u32, _: u32) -> i64 {
    order(a.cmp(&b))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_string_compare(a: Str, b: Str, _: u32) -> i64 {
    order(a.bytes().cmp(b.bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_tag_is(tag: Str, enum_name: Str, variant: Str, _at: u32) -> bool {
    let short = |n: &str| n.rsplit('.').next().unwrap_or(n).to_string();
    let (qualifier, name) = match tag.text().rsplit_once('.') {
        Some((q, n)) => (Some(q), n),
        None => (None, tag.text()),
    };
    name == variant.text() && qualifier.is_none_or(|q| short(q) == enum_name.text())
}
