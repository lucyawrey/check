use indexmap::IndexMap;

use super::index::{check_index_add, check_str_hash};
use super::{LIST_HEADER, Str, check_alloc, check_list_new, check_str_eq};
use crate::dynamic::{Dyn, Parsed, parse_data, parse_json};

#[derive(Clone, Copy)]
struct Ids {
    result: u32,
    dyn_: u32,
    error: u32,
}

fn block(type_id: u32, tag: u32, fields: usize) -> *mut u8 {
    let p = check_alloc(8 + 8 * (1 + fields) as u32);
    unsafe {
        *(p.add(4) as *mut u32) = type_id;
        *(p.add(8) as *mut u32) = tag;
    }
    p
}

fn field<T>(p: *mut u8, i: usize, value: T) {
    unsafe { *(p.add(8 + 8 * i) as *mut T) = value };
}

extern "C" fn key_eq(a: u64, b: u64) -> bool {
    check_str_eq(Str(a as *mut u8), Str(b as *mut u8))
}

fn maybe(d: Option<Dyn>, ids: Ids) -> *mut u8 {
    d.map_or(std::ptr::null_mut(), |d| build(d, ids))
}

fn build(d: Dyn, ids: Ids) -> *mut u8 {
    let tag = match &d {
        Dyn::Bool(_) => 0,
        Dyn::Int(_) => 1,
        Dyn::Float(_) => 2,
        Dyn::String(_) => 3,
        Dyn::List(_) => 4,
        Dyn::Object(_) => 5,
    };
    let p = block(ids.dyn_, tag, 1);
    match d {
        Dyn::Bool(b) => field(p, 1, b as u32),
        Dyn::Int(n) => field(p, 1, n),
        Dyn::Float(x) => field(p, 1, x),
        Dyn::String(s) => field(p, 1, Str::new(&s)),
        Dyn::List(items) => {
            let list = check_list_new(4, items.len() as u32);
            for (i, item) in items.into_iter().enumerate() {
                unsafe {
                    *(list.add(LIST_HEADER as usize + 4 * i) as *mut *mut u8) = maybe(item, ids)
                };
            }
            field(p, 1, list);
        }
        Dyn::Object(fields) => {
            let fields: IndexMap<String, Option<Dyn>> = fields.into_iter().collect();
            let list = check_list_new(4, fields.len() as u32);
            for (i, (key, value)) in fields.into_iter().enumerate() {
                let entry = check_alloc(24);
                let key = Str::new(&key);
                unsafe { *(entry.add(4) as *mut u32) = 0 };
                field(entry, 0, key);
                field(entry, 1, maybe(value, ids));
                unsafe { *(list.add(LIST_HEADER as usize + 4 * i) as *mut *mut u8) = entry };
                check_index_add(list, key.0 as u64, check_str_hash(key), key_eq);
            }
            field(p, 1, list);
        }
    }
    p
}

fn result(parsed: Parsed, ids: Ids) -> *mut u8 {
    match parsed {
        Ok(d) => {
            let ok = block(ids.result, 0, 1);
            field(ok, 1, build(d, ids));
            ok
        }
        Err((line, column)) => {
            let error = check_alloc(24);
            unsafe { *(error.add(4) as *mut u32) = ids.error };
            field(error, 0, line as i64);
            field(error, 1, column as i64);
            let err = block(ids.result, 1, 1);
            field(err, 1, error);
            err
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn check_json_parse(
    text: Str,
    result_id: u32,
    dyn_id: u32,
    error_id: u32,
    _at: u32,
) -> *mut u8 {
    let ids = Ids {
        result: result_id,
        dyn_: dyn_id,
        error: error_id,
    };
    result(parse_json(text.text()), ids)
}

#[unsafe(no_mangle)]
pub extern "C" fn check_data_parse(
    text: Str,
    result_id: u32,
    dyn_id: u32,
    error_id: u32,
    _at: u32,
) -> *mut u8 {
    let ids = Ids {
        result: result_id,
        dyn_: dyn_id,
        error: error_id,
    };
    result(parse_data(text.text()), ids)
}
