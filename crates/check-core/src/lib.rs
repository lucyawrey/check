pub use check_syntax::{ast, copy, diag, lexer, parser};

pub mod checker;
mod dynamic;
pub mod host;
pub mod interp;
pub mod ir;
mod json;
pub mod lower;
pub mod modules;
pub mod resolve;
pub mod tidy;
pub mod types;
pub mod value;

use std::collections::HashMap;
use std::io::{BufRead, Write};

use copy::Text;
use diag::{Code, Diagnostic, Severity, Sources, Span, calls_text};
use interp::ConstFailure;
use modules::{Loaded, MemFiles};

pub use modules::Files;

pub enum Outcome {
    Finished,
    Stopped,
    CheckFailed,
    Panicked(Code),
}

pub struct Report {
    pub outcome: Outcome,
    pub diagnostics: Vec<Diagnostic>,
    pub panic_text: Option<String>,
    pub sources: Sources,
}

impl Report {
    /// The code the program stopped with, as a test's `run` gives it.
    pub fn error_code(&self) -> Option<String> {
        match self.outcome {
            Outcome::Finished => None,
            Outcome::Stopped => Some(Code::try_stopped.to_string()),
            Outcome::CheckFailed => (self.diagnostics.iter())
                .find(|d| d.severity == Severity::Error)
                .map(|d| d.code.to_string()),
            Outcome::Panicked(code) => Some(code.to_string()),
        }
    }
}

/// The seed every test starts with, so a test gives the same result each run.
pub const TEST_SEED: u64 = 0;

pub struct TestResult {
    /// The test's file path and function name.
    pub name: String,
    /// What the test printed.
    pub output: String,
    /// Why the test failed: its panic or failed-`try` text. `None` when it passed.
    pub failure: Option<String>,
}

pub struct TestReport {
    pub tests: Vec<TestResult>,
    /// The program's diagnostics; with an error, no test ran.
    pub diagnostics: Vec<Diagnostic>,
    pub sources: Sources,
}

/// A test function in a checked program.
pub struct Test {
    pub key: String,
    /// The file it's in.
    pub path: String,
    /// Its file path and function name, as `check test` shows it.
    pub name: String,
}

pub fn tests_in(program: &[ast::Stmt], sources: &Sources) -> Vec<Test> {
    let test = |d: &ast::FuncDecl| {
        let path = sources.locate(d.span.start).0.to_string();
        let name = d.name.rsplit('.').next().unwrap_or(&d.name);
        let name = name.split('@').next().unwrap_or(name);
        Test {
            key: d.name.clone(),
            name: format!("{path} {name}"),
            path,
        }
    };
    (program.iter())
        .filter_map(|s| match s {
            ast::Stmt::Func(d) if d.is_test => Some(test(d)),
            _ => None,
        })
        .collect()
}

/// What a test's `run(path, ...)` gives: `run` runs the program `path` names, relative to the
/// test's file `from` unless it's absolute, and gives its report and what it printed.
pub fn run_from(
    from: &str,
    path: &str,
    files: &dyn Files,
    run: impl FnOnce(&str) -> (Report, String),
) -> (String, Option<String>) {
    let dir = if path.starts_with('/') {
        ""
    } else {
        modules::dir_of(from)
    };
    let path = modules::normalize(&format!("{dir}{path}"));
    match modules::program_at(&path, files) {
        Ok(entry) => {
            let (report, output) = run(&entry);
            let output = output.strip_suffix('\n').unwrap_or(&output).to_string();
            (output, report.error_code())
        }
        Err(code) => (String::new(), Some(code.to_string())),
    }
}

/// Runs the tests in `entry` and the user's own units it imports, each on its own.
pub fn run_tests(entry: &str, files: &dyn Files) -> TestReport {
    let Checked {
        program,
        library,
        info,
        diagnostics,
        sources,
    } = check_program(entry, files, true);
    let mut report = TestReport {
        tests: Vec::new(),
        diagnostics,
        sources,
    };
    if (report.diagnostics.iter()).any(|d| d.severity == Severity::Error) {
        return report;
    }
    for test in tests_in(&program, &report.sources) {
        let mut runner = |path: &str, input: &str| {
            run_from(&test.path, path, files, |entry| {
                let mut output = Vec::new();
                let seed = Some(TEST_SEED);
                let report =
                    run_program(entry, files, true, seed, &mut input.as_bytes(), &mut output);
                (report, String::from_utf8_lossy(&output).into_owned())
            })
        };
        let mut output = Vec::new();
        let ran = interp::run_test(
            &program,
            &library,
            &info,
            &test.key,
            &mut output,
            &mut runner,
        );
        let failure = match ran {
            Ok(None) => None,
            Ok(Some((span, err))) => Some(test_stop_text(span, err, &report.sources)),
            Err(p) => Some(panic_text(&p, &report.sources)),
        };
        report.tests.push(TestResult {
            name: test.name,
            output: String::from_utf8_lossy(&output).into_owned(),
            failure,
        });
    }
    report
}

pub struct Checked {
    pub program: Vec<ast::Stmt>,
    pub library: Vec<ast::Stmt>,
    pub info: checker::Info,
    pub diagnostics: Vec<Diagnostic>,
    pub sources: Sources,
}

pub fn check_program(entry: &str, files: &dyn Files, allow_private: bool) -> Checked {
    check_within(interp::DATA_BUDGET, entry, files, allow_private)
}

pub fn check_in_editor(entry: &str, files: &dyn Files, allow_private: bool) -> Checked {
    check_within(interp::EDITOR_BUDGET, entry, files, allow_private)
}

fn check_within(budget: u64, entry: &str, files: &dyn Files, allow_private: bool) -> Checked {
    let mut checked = check_types(entry, files, allow_private);
    if checked
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return checked;
    }
    let failures =
        interp::const_failures(&checked.program, &checked.library, &checked.info, budget);
    let failures = failures
        .into_iter()
        .map(|f| const_diagnostic(f, &checked.sources));
    checked.diagnostics.extend(failures);
    checked
}

pub fn check_types(entry: &str, files: &dyn Files, allow_private: bool) -> Checked {
    check_loaded(modules::load(entry, files, allow_private))
}

fn const_diagnostic(failure: ConstFailure, sources: &Sources) -> Diagnostic {
    let ConstFailure { value, panic } = failure;
    let mut spans = vec![panic.span];
    spans.extend(panic.stack);
    let in_value = |s: &Span| value.start <= s.start && s.end <= value.end;
    let at = spans.iter().position(in_value);
    let span = at.map_or(value, |i| spans[i]);
    spans.truncate(at.unwrap_or(spans.len()));
    spans.retain(|s| *s != Span::default() && !modules::is_std_file(sources.locate(s.start).0));
    let mut d = Diagnostic::error(panic.code, span);
    d.detail = match panic.reason.as_deref().and_then(expect_values) {
        Some((expected, actual)) if panic.code == Code::expect_failed => Some(format!(
            "{} {}, {} {}",
            Text::label_expected.get(),
            unlist(expected),
            Text::label_actual.get(),
            unlist(actual)
        )),
        _ => panic.reason,
    };
    d.calls = spans;
    d
}

pub(crate) fn check_loaded(loaded: Loaded) -> Checked {
    let Loaded {
        program,
        library,
        sources,
        diagnostics,
    } = loaded;
    let mut checked = Checked {
        program,
        library,
        info: checker::Info::default(),
        diagnostics,
        sources,
    };
    if checked
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return checked;
    }
    let (info, check_diags) = checker::check(&checked.program, &checked.library, &checked.sources);
    checked.info = info;
    checked.diagnostics.extend(check_diags);
    checked
}

/// Reads the `.con`, `.conx`, `.cml`, `.cmlx` or `.json` file at `path`, with contents `text`,
/// as the const `name` of type `expected_type`, which is named as code importing the unit at
/// `schema` in `files` names it. Also returns the class the file's value is written as,
/// resolved (`place.Place` for `Place(...)`), or `None` when it's a plain record or other value.
pub fn check_data(
    files: &dyn Files,
    schema: &str,
    name: &str,
    path: &str,
    text: &str,
    expected_type: &str,
) -> Result<(value::Value, Option<String>), Report> {
    let read = check_data_and_components(files, schema, name, path, text, expected_type)?;
    Ok((read.value, read.class))
}

pub struct CheckedData {
    pub value: value::Value,
    pub class: Option<String>,
    pub components: Vec<(String, value::Value)>,
}

pub fn check_data_and_components(
    files: &dyn Files,
    schema: &str,
    name: &str,
    path: &str,
    text: &str,
    expected_type: &str,
) -> Result<CheckedData, Report> {
    let (loaded, id, is_call) = modules::load_data(files, schema, name, path, text, expected_type);
    let Checked {
        program,
        library,
        info,
        diagnostics,
        sources,
    } = check_loaded(loaded);
    if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(Report {
            outcome: Outcome::CheckFailed,
            diagnostics,
            panic_text: None,
            sources,
        });
    }
    // A plain record also resolves as a construct of the expected class.
    let class = match info.resolved.get(&id) {
        Some(checker::Resolved::Construct(class)) if is_call => Some(class.clone()),
        _ => None,
    };
    let read = interp::eval_data(&program, &library, &info, id).and_then(|value| {
        Ok(CheckedData {
            value,
            class,
            components: interp::component_bodies(&program, &library, &info)?,
        })
    });
    read.map_err(|p| Report {
        outcome: Outcome::Panicked(p.code),
        panic_text: Some(panic_text(&p, &sources)),
        diagnostics,
        sources,
    })
}

fn one_file(path: &str, src: &str) -> MemFiles {
    MemFiles(HashMap::from([(path.to_string(), src.to_string())]))
}

pub fn check_source(path: &str, src: &str) -> Checked {
    check_program(path, &one_file(path, src), false)
}

pub fn run_source(
    path: &str,
    src: &str,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Report {
    run_program(path, &one_file(path, src), false, None, input, output)
}

pub fn run_program(
    entry: &str,
    files: &dyn Files,
    allow_private: bool,
    seed: Option<u64>,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Report {
    let Checked {
        program,
        library,
        info,
        diagnostics,
        sources,
    } = check_program(entry, files, allow_private);
    let (outcome, panic_text) = if diagnostics.iter().any(|d| d.severity == Severity::Error) {
        (Outcome::CheckFailed, None)
    } else {
        match interp::run(
            &program,
            &library,
            &info,
            seed.unwrap_or_else(fresh_seed),
            input,
            output,
        ) {
            Ok(None) => (Outcome::Finished, None),
            Ok(Some((span, err))) => (Outcome::Stopped, Some(stop_text(span, err, &sources))),
            Err(p) => (Outcome::Panicked(p.code), Some(panic_text(&p, &sources))),
        }
    };
    Report {
        outcome,
        diagnostics,
        panic_text,
        sources,
    }
}

pub fn fresh_seed() -> u64 {
    std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), 0)
}

pub fn stop_text(span: Span, err: Option<String>, sources: &Sources) -> String {
    stopped(Code::try_stopped.message(), span, err, sources)
}

/// A test that ended on a failed `try`.
pub fn test_stop_text(span: Span, err: Option<String>, sources: &Sources) -> String {
    stopped(Text::test_stopped.get(), span, err, sources)
}

fn stopped(message: &str, span: Span, err: Option<String>, sources: &Sources) -> String {
    let (path, line, col, _) = sources.locate(span.start);
    let err = err.map(|e| format!(": {e}")).unwrap_or_default();
    format!("{message}{err} at {path}:{line}:{col}\n")
}

/// A panic's first line, with its reason. A failed `expect`'s reason holds the two values as
/// code, each in a one-item list (see `expect_values`); they're shown on two labelled lines, or
/// as a line diff when they're strings spanning several lines.
pub fn panic_line(code: Code, reason: Option<&str>) -> String {
    let message = code.message();
    let values = reason
        .filter(|_| code == Code::expect_failed)
        .and_then(expect_values);
    if let Some((expected, actual)) = values {
        let (expected, actual) = (unlist(expected), unlist(actual));
        let (label_expected, label_actual) = (Text::label_expected.get(), Text::label_actual.get());
        if let (Some(e), Some(a)) = (unquote(expected), unquote(actual))
            && (e.contains('\n') || a.contains('\n'))
        {
            return format!(
                "panic[{code}]: {message}\n    - {label_expected}\n    + {label_actual}\n{}",
                line_diff(&e, &a)
            );
        }
        return format!(
            "panic[{code}]: {message}\n    {label_expected} {expected}\n    {label_actual} {actual}\n"
        );
    }
    let reason = reason.map(|r| format!(": {r}")).unwrap_or_default();
    format!("panic[{code}]: {message}{reason}\n")
}

/// Splits a failed `expect`'s reason, `<length of expected>:<expected><actual>`, into its values.
fn expect_values(reason: &str) -> Option<(&str, &str)> {
    let (length, values) = reason.split_once(':')?;
    let at = (values.char_indices().nth(length.parse().ok()?)).map_or(values.len(), |(i, _)| i);
    Some(values.split_at(at))
}

fn unlist(value: &str) -> &str {
    &value[1..value.len() - 1]
}

/// The string a string literal printed as code holds, undoing `check_runtime::quote`.
fn unquote(code: &str) -> Option<String> {
    let mut chars = code.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '0' => '\0',
            'u' => {
                let hex: String = chars.by_ref().skip(1).take_while(|&c| c != '}').collect();
                char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
            }
            c => c,
        });
    }
    Some(out)
}

/// Each line of `expected` against the same line of `actual`: `  ` when they match, `-` for
/// the expected line and `+` for the actual one when they don't.
fn line_diff(expected: &str, actual: &str) -> String {
    let (expected, actual): (Vec<_>, Vec<_>) =
        (expected.split('\n').collect(), actual.split('\n').collect());
    let mut out = String::new();
    for i in 0..expected.len().max(actual.len()) {
        match (expected.get(i), actual.get(i)) {
            (Some(e), Some(a)) if e == a => out.push_str(&format!("      {e}\n")),
            (e, a) => {
                if let Some(e) = e {
                    out.push_str(&format!("    - {e}\n"));
                }
                if let Some(a) = a {
                    out.push_str(&format!("    + {a}\n"));
                }
            }
        }
    }
    out
}

pub fn panic_text(p: &interp::Panic, sources: &Sources) -> String {
    let mut spans = std::iter::once(&p.span)
        .chain(&p.stack)
        .filter(|s| !modules::is_std_file(sources.locate(s.start).0));
    let at = spans.next().unwrap_or(&p.span);
    let stack: Vec<_> = spans.copied().collect();
    let (path, line, col, _) = sources.locate(at.start);
    let mut text = panic_line(p.code, p.reason.as_deref());
    text.push_str(&format!(" --> {path}:{line}:{col}\n"));
    text.push_str(&calls_text(&stack, sources));
    text
}
