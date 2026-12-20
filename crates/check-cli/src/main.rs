use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use check_core::copy::Text;
use check_core::diag::Severity;
use check_core::modules::{entry_of, is_entry_source};
use check_core::{Files, Outcome, Report, TestReport, check_program, run_program, run_tests};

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
    fn name(self) -> &'static str {
        match self {
            Backend::Interpreter => "interpreter",
            #[cfg(feature = "wasm")]
            Backend::Wasm => "wasm",
        }
    }
}

fn dispatch(args: &[String]) -> ExitCode {
    match args {
        [cmd, flags @ ..] if cmd == "run" => run_command(flags),
        [cmd, path] if cmd == "test" => test(Path::new(path), &[Backend::Interpreter]),
        #[cfg(feature = "wasm")]
        [cmd, flag, path] if cmd == "test" && flag == "--wasm" => {
            test(Path::new(path), &[Backend::Wasm])
        }
        #[cfg(feature = "wasm")]
        [cmd, flag, path] if cmd == "test" && flag == "--all" => {
            test(Path::new(path), &[Backend::Interpreter, Backend::Wasm])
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
    let (wasm, backends) = if cfg!(feature = "wasm") {
        ("[--wasm] ", "[--wasm | --all] ")
    } else {
        ("", "")
    };
    eprintln!(
        "usage: check <path> | check run {wasm}[--seed <n>] <path> | check test {backends}<file or folder> | check tidy <path> [--only style,error] [--dry-run] | check lsp"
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

#[derive(Default)]
struct Tally {
    passed: usize,
    failed: usize,
    /// How many backends the tests run on.
    backends: usize,
    /// The test functions run so far on this backend, by file and name, so each runs once.
    seen: HashSet<String>,
    /// Each test's results so far, in the order the tests first ran.
    results: Vec<TestResult>,
}

struct TestResult {
    name: String,
    /// The backends the test failed on, each with what went wrong.
    failures: Vec<(&'static str, String)>,
    shown: bool,
}

impl Tally {
    fn summary(&mut self) -> ExitCode {
        for i in 0..self.results.len() {
            self.show(i);
        }
        println!("{} passed, {} failed", self.passed, self.failed);
        if self.failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }

    /// Records a test's result on `backend`, and shows it once it has run on the last one.
    fn record(&mut self, name: &str, backend: Backend, failure: Option<String>, last: bool) {
        let i = match self.results.iter().position(|r| r.name == name) {
            Some(i) => i,
            None => {
                self.results.push(TestResult {
                    name: name.to_string(),
                    failures: Vec::new(),
                    shown: false,
                });
                self.results.len() - 1
            }
        };
        if let Some(failure) = failure {
            self.results[i].failures.push((backend.name(), failure));
        }
        if last {
            self.show(i);
        }
    }

    fn show(&mut self, i: usize) {
        let result = &mut self.results[i];
        if result.shown {
            return;
        }
        result.shown = true;
        let name = &result.name;
        let failures = &result.failures;
        if failures.is_empty() {
            self.passed += 1;
            println!("ok    {name}");
            return;
        }
        self.failed += 1;
        if failures.len() == self.backends {
            println!("FAIL  {name}");
        } else {
            let on: Vec<&str> = failures.iter().map(|(backend, _)| *backend).collect();
            println!("FAIL  {name} ({})", on.join(", "));
        }
        if failures
            .iter()
            .all(|(_, problems)| *problems == failures[0].1)
        {
            println!("{}", failures[0].1);
        } else {
            for (backend, problems) in failures {
                println!("{backend}:\n{problems}");
            }
        }
    }

    /// Runs the test functions in `entry` and what it imports.
    fn functions(
        &mut self,
        entry: &str,
        files: Arc<dyn Files + Send + Sync>,
        backend: Backend,
        last: bool,
    ) {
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
            return self.record(entry, backend, Some(rendered), last);
        }
        for test in report.tests {
            if !self.seen.insert(test.name.clone()) {
                continue;
            }
            let failure = (test.failure).map(|failure| format!("{}{failure}", test.output));
            self.record(&test.name, backend, failure, last);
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

/// Runs the test functions in a `.check` file, or in every `.check` file in a folder, on each
/// backend.
fn test(root: &Path, backends: &[Backend]) -> ExitCode {
    let runs = match test_runs(root) {
        Ok(runs) => runs,
        Err(e) => {
            eprintln!("{}: {e}", root.display());
            return ExitCode::FAILURE;
        }
    };
    let mut tally = Tally {
        backends: backends.len(),
        ..Tally::default()
    };
    for (i, &backend) in backends.iter().enumerate() {
        tally.seen.clear();
        for (entry, files) in &runs {
            tally.functions(entry, files.clone(), backend, i == backends.len() - 1);
        }
    }
    tally.summary()
}

type TestRun = (String, Arc<dyn Files + Send + Sync>);

/// The entry files to run tests from, each with the files it reads.
fn test_runs(root: &Path) -> std::io::Result<Vec<TestRun>> {
    fs::metadata(root)?;
    let root: PathBuf = root.components().collect();
    if !root.is_dir() {
        return Ok(vec![(root.display().to_string(), Arc::new(Disk))]);
    }
    let mut paths: Vec<PathBuf> = (fs::read_dir(&root)?)
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    paths.sort();
    let checks = paths
        .iter()
        .filter(|p| p.extension().is_some_and(|x| x == "check"));
    let (entries, unit): (Vec<&PathBuf>, Vec<&PathBuf>) =
        checks.partition(|p| fs::read_to_string(p).is_ok_and(|text| is_entry_source(&text)));
    let mut runs: Vec<TestRun> = entries
        .into_iter()
        .map(|entry| (entry.display().to_string(), Arc::new(Disk) as _))
        .collect();
    if !unit.is_empty() {
        let path = format!("{}/check-test.check", root.display());
        runs.push((path.clone(), Arc::new(UnitEntry { path })));
    }
    Ok(runs)
}
