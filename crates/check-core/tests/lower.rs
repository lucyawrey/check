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

#[test]
fn a_try_in_a_default_taken_through_an_interface_is_unsupported() {
    for (declared, own) in [("= try half(1)", ""), ("= 1", "= try half(1)")] {
        let src = format!(
            "func half(n: Int) -> Int? {{ Some(n div 2) }}
interface Shape {{ func scaled(by: Int {declared}) -> Int }}
class Square(n: Int)
implement Shape for Square {{ func scaled(by: Int {own}) -> Int {{ this.n * by }} }}
let s: Shape = Square(1)
print(s.scaled())"
        );
        let error = lowered(&src).0.err().expect("a try in a default");
        assert_eq!(error.code.to_string(), "wasm_unsupported");
    }
}
