use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::Arc;

use check_core::modules::MemFiles;
use check_core::{Files, Report, TestReport};
use check_wasm::{MemoryInputPipe, MemoryOutputPipe};

const NOT_APPLYING: [(&str, &str); 2] = [
    (
        "building_an_object_counts_toward_the_call_limit",
        "WASM has no call limit, only wasmtime's stack",
    ),
    (
        "deep_programs_reach_the_call_limit_without_overflowing",
        "WASM has no call limit, only wasmtime's stack",
    ),
];

fn applies() -> bool {
    let thread = std::thread::current();
    let test = thread.name().unwrap_or_default();
    !NOT_APPLYING
        .iter()
        .any(|(name, _)| test.rsplit("::").next() == Some(name))
}

pub fn run_source(
    path: &str,
    src: &str,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Report {
    let files = MemFiles(HashMap::from([(path.to_string(), src.to_string())]));
    run_program(path, &files, false, None, input, output)
}

pub fn run_program(
    entry: &str,
    files: &dyn Files,
    allow_private: bool,
    seed: Option<u64>,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Report {
    if !applies() {
        return check_core::run_program(entry, files, allow_private, seed, input, output);
    }
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes).expect("test input");
    let stdout = MemoryOutputPipe::new(usize::MAX);
    let stdin = MemoryInputPipe::new(bytes);
    let report = check_wasm::run_program(entry, files, allow_private, seed, stdin, stdout.clone());
    output.write_all(&stdout.contents()).expect("test output");
    report
}

pub fn run_tests(entry: &str, files: MemFiles) -> TestReport {
    check_wasm::run_tests(entry, Arc::new(files))
}
