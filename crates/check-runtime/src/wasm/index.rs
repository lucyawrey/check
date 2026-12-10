use std::hash::{BuildHasherDefault, Hash, Hasher};

use indexmap::{Equivalent, IndexSet};

type KeyEq = extern "C" fn(u64, u64) -> bool;

#[derive(Clone, PartialEq, Eq)]
struct Key {
    bits: u64,
    hash: u64,
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

struct Probe {
    key: Key,
    eq: KeyEq,
}

impl Hash for Probe {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

impl Equivalent<Key> for Probe {
    fn equivalent(&self, key: &Key) -> bool {
        (self.eq)(self.key.bits, key.bits)
    }
}

#[derive(Default)]
struct Passed(u64);

impl Hasher for Passed {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("keys pass their hash whole")
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

type Index = IndexSet<Key, BuildHasherDefault<Passed>>;

fn index<'a>(list: *mut u8) -> &'a mut Index {
    unsafe {
        let slot = list.add(12) as *mut *mut Index;
        if (*slot).is_null() {
            *slot = Box::into_raw(Box::default());
        }
        &mut **slot
    }
}

fn probe(bits: u64, hash: u64, eq: KeyEq) -> Probe {
    Probe {
        key: Key { bits, hash },
        eq,
    }
}

fn found(at: Option<usize>) -> i32 {
    at.map_or(-1, |i| i as i32)
}

#[unsafe(no_mangle)]
pub extern "C" fn check_index_find(list: *mut u8, bits: u64, hash: u64, eq: KeyEq) -> i32 {
    found(index(list).get_index_of(&probe(bits, hash, eq)))
}

#[unsafe(no_mangle)]
pub extern "C" fn check_index_add(list: *mut u8, bits: u64, hash: u64, eq: KeyEq) -> i32 {
    let index = index(list);
    let probe = probe(bits, hash, eq);
    if let Some(i) = index.get_index_of(&probe) {
        _ = index.replace_index(i, probe.key);
        return i as i32;
    }
    index.insert(probe.key);
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn check_index_remove(list: *mut u8, bits: u64, hash: u64, eq: KeyEq) -> i32 {
    let index = index(list);
    let at = index.get_index_of(&probe(bits, hash, eq));
    if let Some(i) = at {
        index.shift_remove_index(i);
    }
    found(at)
}

#[unsafe(no_mangle)]
pub extern "C" fn check_index_copy(from: *mut u8, to: *mut u8) {
    if unsafe { !(*(from.add(12) as *const *mut Index)).is_null() } {
        *index(to) = index(from).clone();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn check_index_free(list: *mut u8) {
    unsafe {
        let slot = list.add(12) as *mut *mut Index;
        if !(*slot).is_null() {
            drop(Box::from_raw(*slot));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn check_str_hash(s: super::Str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in s.bytes() {
        hash = (hash ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    hash
}
