use check_core::diag::{Diagnostic, Severity};
use check_core::ir::Program;
use check_core::{Checked, check_source, lower::lower};

fn lowered(src: &str) -> (Result<Program, Diagnostic>, Checked) {
    let checked = check_source("test.check", src);
    let errors = (checked.diagnostics.iter()).filter(|d| d.severity == Severity::Error);
    assert_eq!(errors.count(), 0, "{src} has errors");
    (
        lower(&checked.program, &checked.library, &checked.info),
        checked,
    )
}

#[test]
fn lowers_only_the_functions_the_program_reaches() {
    let src = "func unused() => [1, 2]\nfunc twice(n: Int) => n * 2\nfunc four() => twice(2)\nprint(four())";
    let program = lowered(src).0.expect("lowers");
    let names: Vec<&str> = program.funcs.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["main", "four", "twice"]);
}
