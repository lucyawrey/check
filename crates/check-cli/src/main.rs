use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, BufReader, Cursor, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use check_core::copy::Text;
use check_core::diag::{Code, Severity};
use check_core::modules::{entry_of, is_entry_source, program_at};
use check_core::{
    Files, Outcome, Report, TEST_SEED, TestReport, check_program, run_program, run_tests,
};

mod lsp;

const STACK_SIZE: usize = 1 << 30;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let worker = std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(move || dispatch(&args));
    worker
        .expect("spawn interpreter thread")
        .join()
        .unwrap_or(ExitCode::FAILURE)
}

#[derive(Clone, Copy)]
enum Backend {
    Interpreter,
    #[cfg(feature = "wasm")]
    Wasm,
}

impl Backend {
    fn unsupported_marker(self) -> Option<&'static str> {
        match self {
            Backend::Interpreter => None,
            #[cfg(feature = "wasm")]
            Backend::Wasm => Some("wasm_unsupported"),
        }
    }
}

fn dispatch(args: &[String]) -> ExitCode {
    match args {
        [cmd, flags @ ..] if cmd == "run" => run_command(flags),
        [cmd, path] if cmd == "test" => test(Path::new(path), Backend::Interpreter),
        #[cfg(feature = "wasm")]
        [cmd, flag, path] if cmd == "test" && flag == "--wasm" => {
            test(Path::new(path), Backend::Wasm)
        }
        [cmd, path, flags @ ..] if cmd == "tidy" => match tidy_options(flags) {
            Some((levels, dry_run)) => tidy(path, &levels, dry_run),
            None => usage(),
        },
        [cmd] if cmd == "lsp" => lsp::run(),
        [path] if Path::new(path).exists() => check(path),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    let wasm = if cfg!(feature = "wasm") {
        "[--wasm] "
    } else {
        ""
    };
    eprintln!(
        "usage: check <path> | check run {wasm}[--seed <n>] <path> | check test {wasm}<file or folder> | check tidy <path> [--only style,error] [--dry-run] | check lsp"
    );
    ExitCode::from(2)
}

struct Disk;

impl Files for Disk {
    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(path).ok()
    }

    fn list(&self, dir: &str) -> Option<Vec<String>> {
        let dir = if dir.is_empty() { "." } else { dir };
        let mut names: Vec<String> = fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok())
            .map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if e.path().is_dir() {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect();
        names.sort();
        Some(names)
    }
}

/// The file to run: `path` itself, or the entry file a folder's manifest names.
fn entry(path: &str) -> Option<String> {
    if !Path::new(path).is_dir() {
        return read(path).map(|_| path.to_string());
    }
    match entry_of(path, &Disk) {
        Ok(entry) => Some(entry),
        Err(code) => {
            eprintln!("error[{code}]: {}\n --> {path}", code.message());
            None
        }
    }
}

fn read(path: &str) -> Option<String> {
    match fs::read_to_string(path) {
        Ok(src) => Some(src),
        Err(e) => {
            eprintln!("{path}: {e}");
            None
        }
    }
}

fn color() -> bool {
    io::stderr().is_terminal() && env::var_os("NO_COLOR").is_none()
}

fn render(report: &Report, errors_only: bool, color: bool) -> String {
    let mut out = String::new();
    for d in &report.diagnostics {
        if !errors_only || d.severity == Severity::Error {
            out.push_str(&d.render(&report.sources, color));
        }
    }
    if let Some(text) = &report.panic_text {
        out.push_str(text);
    }
    out
}

fn run_command(flags: &[String]) -> ExitCode {
    let mut backend = Backend::Interpreter;
    let mut seed = None;
    let mut flags = flags.iter();
    let path = loop {
        match flags.next().map(String::as_str) {
            #[cfg(feature = "wasm")]
            Some("--wasm") => backend = Backend::Wasm,
            Some("--seed") => match flags.next().and_then(|n| n.parse().ok()) {
                Some(n) => seed = Some(n),
                None => return usage(),
            },
            Some(path) if flags.len() == 0 => break path,
            _ => return usage(),
        }
    };
    run(path, backend, seed)
}

fn run(path: &str, backend: Backend, seed: Option<u64>) -> ExitCode {
    let Some(path) = entry(path) else {
        return ExitCode::FAILURE;
    };
    let report = match backend {
        Backend::Interpreter => {
            let mut input = io::stdin().lock();
            run_program(&path, &Disk, false, seed, &mut input, &mut io::stdout())
        }
        #[cfg(feature = "wasm")]
        Backend::Wasm => {
            check_wasm::run_program(&path, &Disk, false, seed, io::stdin(), io::stdout())
        }
    };
    eprint!("{}", render(&report, false, color()));
    match report.outcome {
        Outcome::Finished => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

/// `--only` takes `style`, `error` or both, comma-separated; without it, both.
fn tidy_options(flags: &[String]) -> Option<(Vec<Severity>, bool)> {
    let mut levels = vec![Severity::Warning, Severity::Error];
    let mut dry_run = false;
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--dry-run" => dry_run = true,
            "--only" => {
                levels = flags
                    .next()?
                    .split(',')
                    .map(|level| match level {
                        "style" => Some(Severity::Warning),
                        "error" => Some(Severity::Error),
                        _ => None,
                    })
                    .collect::<Option<_>>()?;
            }
            _ => return None,
        }
    }
    Some((levels, dry_run))
}

fn tidy(path: &str, levels: &[Severity], dry_run: bool) -> ExitCode {
    let Some(path) = entry(path) else {
        return ExitCode::FAILURE;
    };
    let tidied = check_core::tidy::tidy(&path, &Disk, levels);
    let color = io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none();
    let paint = |style: &str, s: &str| {
        if color {
            format!("\x1b[{style}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    for change in &tidied.changes {
        println!(
            "{}",
            paint(
                "1",
                &format!("{}:{} {}", change.path, change.line, change.rule)
            )
        );
        for line in change.before.lines() {
            println!("{}", paint("31", &format!("- {line}")));
        }
        for line in change.after.lines() {
            println!("{}", paint("32", &format!("+ {line}")));
        }
    }
    if !tidied.changes.is_empty() {
        let fixes: usize = (tidied.changes.iter())
            .map(|c| c.rule.split(", ").count())
            .sum();
        println!(
            "{}",
            Text::tidy_summary
                .get()
                .replace("{fixes}", &fixes.to_string())
                .replace("{files}", &tidied.files.len().to_string())
        );
    }
    if !dry_run && !tidied.capped {
        for (file, text) in &tidied.files {
            if let Err(e) = fs::write(file, text) {
                eprintln!("{file}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let color = self::color();
    for d in &tidied.checked.diagnostics {
        eprint!("{}", d.render(&tidied.checked.sources, color));
    }
    if tidied.style_blocked {
        eprintln!("{}", Text::tidy_errors_remain.get());
    }
    if tidied.capped {
        eprintln!("{}", Text::tidy_too_many_passes.get());
    }
    if dry_run && !tidied.changes.is_empty() {
        eprintln!("{}", Text::tidy_dry_run.get());
    }
    let errors = tidied
        .checked
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error);
    if errors || tidied.capped || (dry_run && !tidied.changes.is_empty()) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn check(path: &str) -> ExitCode {
    let Some(path) = entry(path) else {
        return ExitCode::FAILURE;
    };
    let checked = check_program(&path, &Disk, true);
    let color = color();
    for d in &checked.diagnostics {
        eprint!("{}", d.render(&checked.sources, color));
    }
    if checked
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn test_file(dir: &Path) -> Result<PathBuf, String> {
    let dir = format!("{}/", dir.display());
    program_at(&dir, &Disk)
        .map(PathBuf::from)
        .map_err(|code| code.message().to_string())
}

fn strip_final_break(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

enum Tested {
    Passed,
    Skipped(String),
}

fn run_test(dir: &Path, backend: Backend) -> Result<Tested, String> {
    let file = test_file(dir)?;
    let path = file.display().to_string();
    let input = fs::read(dir.join("input.txt")).unwrap_or_default();
    let (report, stdout) = match backend {
        Backend::Interpreter => {
            let mut reader = BufReader::new(Cursor::new(input));
            let mut output = Vec::new();
            let report = run_program(
                &path,
                &Disk,
                true,
                Some(TEST_SEED),
                &mut reader,
                &mut output,
            );
            (report, String::from_utf8_lossy(&output).to_string())
        }
        #[cfg(feature = "wasm")]
        Backend::Wasm => {
            let input = check_wasm::MemoryInputPipe::new(input);
            let output = check_wasm::MemoryOutputPipe::new(usize::MAX);
            let report =
                check_wasm::run_program(&path, &Disk, true, Some(TEST_SEED), input, output.clone());
            (
                report,
                String::from_utf8_lossy(&output.contents()).to_string(),
            )
        }
    };
    let first_error = report
        .diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error);
    let marked = (backend.unsupported_marker()).is_some_and(|m| dir.join(m).exists());
    let unsupported = first_error.filter(|d| d.code == Code::wasm_unsupported);
    match (unsupported, marked) {
        (Some(d), true) => return Ok(Tested::Skipped(d.render(&report.sources, false))),
        (Some(d), false) => {
            let note = "[a test without the wasm_unsupported marker reaches something unsupported]";
            return Err(format!("{note}\n{}", d.render(&report.sources, false)));
        }
        (None, true) => {
            let note = "[a test with the wasm_unsupported marker compiles, so the marker can go]";
            return Err(note.to_string());
        }
        (None, false) => {}
    }
    let error_code = report.error_code();
    if let Ok(expected) = fs::read_to_string(dir.join("expected_error.txt")) {
        let expected = expected.trim();
        return match error_code {
            Some(code) if code == expected => Ok(Tested::Passed),
            Some(code) => Err(format!(
                "expected error {expected}, got {code}\n{}",
                render(&report, true, false)
            )),
            None => Err(format!("expected error {expected}, but it ran without one")),
        };
    }
    let mut problems = String::new();
    if error_code.is_some() && !matches!(report.outcome, Outcome::Stopped) {
        problems.push_str(&render(&report, true, false));
    }
    let expected =
        fs::read_to_string(dir.join("expected.txt")).map_err(|e| format!("expected.txt: {e}"))?;
    if strip_final_break(&expected) != strip_final_break(&stdout) {
        problems.push_str(&diff(
            strip_final_break(&expected),
            strip_final_break(&stdout),
        ));
    }
    if problems.is_empty() {
        Ok(Tested::Passed)
    } else {
        Err(problems)
    }
}

fn diff(expected: &str, actual: &str) -> String {
    let exp: Vec<&str> = expected.split('\n').collect();
    let act: Vec<&str> = actual.split('\n').collect();
    let mut out = String::from("output differs (- expected, + actual):\n");
    for i in 0..exp.len().max(act.len()) {
        match (exp.get(i), act.get(i)) {
            (Some(e), Some(a)) if e == a => out.push_str(&format!("  {e}\n")),
            (e, a) => {
                if let Some(e) = e {
                    out.push_str(&format!("- {e}\n"));
                }
                if let Some(a) = a {
                    out.push_str(&format!("+ {a}\n"));
                }
            }
        }
    }
    out
}

#[derive(Default)]
struct Tally {
    passed: usize,
    failed: usize,
    skipped: usize,
    /// The test functions run so far, by file and name, so each runs once.
    seen: HashSet<String>,
}

impl Tally {
    fn summary(&self) -> ExitCode {
        println!(
            "{} passed, {} failed, {} skipped",
            self.passed, self.failed, self.skipped
        );
        if self.failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    fn pass(&mut self, name: &str) {
        self.passed += 1;
        println!("ok    {name}");
    }

    fn fail(&mut self, name: &str, problems: &str) {
        self.failed += 1;
        println!("FAIL  {name}\n{problems}");
    }

    fn skip(&mut self, name: &str, note: &str) {
        self.skipped += 1;
        println!("skip  {name}\n{note}");
    }

    /// Runs the test functions in `entry` and what it imports.
    fn functions(&mut self, entry: &str, files: Arc<dyn Files + Send + Sync>, backend: Backend) {
        let report: TestReport = match backend {
            Backend::Interpreter => run_tests(entry, &*files),
            #[cfg(feature = "wasm")]
            Backend::Wasm => check_wasm::run_tests(entry, files),
        };
        if (report.diagnostics.iter()).any(|d| d.severity == Severity::Error) {
            let errors = report
                .diagnostics
                .iter()
                .filter(|d| d.severity == Severity::Error);
            let rendered: String = errors.map(|d| d.render(&report.sources, false)).collect();
            return self.fail(entry, &rendered);
        }
        for test in report.tests {
            if !self.seen.insert(test.name.clone()) {
                continue;
            }
            match test.failure {
                None => self.pass(&test.name),
                Some(failure) => self.fail(&test.name, &format!("{}{failure}", test.output)),
            }
        }
    }
}

/// A made-up entry file beside a folder's files that imports the folder's unit, to run the
/// tests in files no entry file imports.
struct UnitEntry {
    path: String,
}

impl Files for UnitEntry {
    fn read(&self, path: &str) -> Option<String> {
        if path == self.path {
            Some("import private \"./\"\n".to_string())
        } else {
            Disk.read(path)
        }
    }

    fn list(&self, dir: &str) -> Option<Vec<String>> {
        Disk.list(dir)
    }
}

/// Runs the test functions in a `.check` file, or in every `.check` file in a folder and then
/// the folder's program tests: subfolders with an `expected.txt` or `expected_error.txt`.
fn test(root: &Path, backend: Backend) -> ExitCode {
    let mut tally = Tally::default();
    if let Err(e) = fs::metadata(root) {
        eprintln!("{}: {e}", root.display());
        return ExitCode::FAILURE;
    }
    if !root.is_dir() {
        tally.functions(&root.display().to_string(), Arc::new(Disk), backend);
        return tally.summary();
    }
    let mut paths: Vec<PathBuf> = match fs::read_dir(root) {
        Ok(entries) => entries.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(e) => {
            eprintln!("{}: {e}", root.display());
            return ExitCode::FAILURE;
        }
    };
    paths.sort();
    let checks = paths
        .iter()
        .filter(|p| p.extension().is_some_and(|x| x == "check"));
    let (entries, unit): (Vec<&PathBuf>, Vec<&PathBuf>) =
        checks.partition(|p| fs::read_to_string(p).is_ok_and(|text| is_entry_source(&text)));
    for entry in entries {
        tally.functions(&entry.display().to_string(), Arc::new(Disk), backend);
    }
    if !unit.is_empty() {
        let path = format!("{}/check-test.check", root.display());
        tally.functions(&path, Arc::new(UnitEntry { path: path.clone() }), backend);
    }
    for dir in paths.iter().filter(|p| p.is_dir()) {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        match run_test(dir, backend) {
            Ok(Tested::Passed) => tally.pass(&name),
            Ok(Tested::Skipped(note)) => tally.skip(&name, &note),
            Err(problems) => tally.fail(&name, &problems),
        }
    }
    tally.summary()
}
