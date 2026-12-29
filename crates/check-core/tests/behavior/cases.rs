use std::collections::HashMap;
use std::io::Cursor;

use check_core::ast::Stmt;
use check_core::copy::Text;
use check_core::diag::{Code, Severity};
use check_core::modules::{MemFiles, entry_of};
use check_core::{Outcome, Report};

use crate::backend::{run_program, run_source, run_tests};

fn output(src: &str) -> String {
    let mut out = Vec::new();
    let report = run_source("test.check", src, &mut Cursor::new(Vec::new()), &mut out);
    finished(report, out, src)
}

fn finished(report: Report, out: Vec<u8>, src: &str) -> String {
    let errors: Vec<String> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.code.to_string())
        .collect();
    assert!(errors.is_empty(), "unexpected errors {errors:?} in {src}");
    assert!(
        matches!(report.outcome, Outcome::Finished),
        "{src} didn't finish"
    );
    String::from_utf8(out)
        .expect("utf-8")
        .trim_end()
        .to_string()
}

fn prints(src: &str, expected: &str) {
    assert_eq!(output(&format!("print({src})")), expected, "print({src})");
}

fn panics_with(src: &str, code: &str) {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    match report.outcome {
        Outcome::Panicked(c) => assert_eq!(c.to_string(), code, "{src}"),
        _ => panic!("{src} didn't panic"),
    }
}

#[test]
fn power_binds_tighter_than_unary_minus() {
    prints("-2 ** 2", "-4");
    prints("2 ** 3 ** 2", "512");
    prints("2.0 ** -1", "0.5");
}

#[test]
fn bitwise_binds_tighter_than_comparison_and_not_looser() {
    prints("6 & 3 == 2", "true");
    prints("not 1 == 2", "true");
    prints("true or false and false", "true");
}

#[test]
fn coalesce_binds_tighter_than_comparison() {
    prints("Int.parse(\"x\") ?? 7 == 7", "true");
}

#[test]
fn a_line_continues_after_an_operator_or_before_a_dot() {
    assert_eq!(output("let a = 1 +\n    2\nprint(a)"), "3");
    assert_eq!(output("let s = \"hi\"\n    .upper()\nprint(s)"), "HI");
}

#[test]
fn a_line_break_ends_a_statement() {
    assert_eq!(output("var a = 5\na\n-1\nprint(a)"), "5");
}

#[test]
fn else_on_the_line_after_its_brace_is_a_style_warning_and_still_runs() {
    let src = "let n = 1\nif n == 2 {\n  print(\"a\")\n}\nelse {\n  print(\"b\")\n}";
    assert_eq!(output(src), "b");
    assert_eq!(warnings(src), ["else_on_new_line"]);
}

#[test]
fn interpolation_holds_any_expression_including_strings() {
    assert_eq!(
        output("let xs = [\"a\", \"b\"]\nprint(\"{xs.join(\", \")}!\")"),
        "a, b!"
    );
    prints("\"\\{x} {1 + 1}\"", "{x} 2");
}

#[test]
fn whole_number_division_rounds_down() {
    prints("-7 div 2", "-4");
    prints("7 div -2", "-4");
    prints("-7 mod 3", "2");
    prints("7 mod -3", "-2");
}

#[test]
fn integer_overflow_and_division_by_zero_panic() {
    panics_with("print(9223372036854775807 * 2)", "integer_overflow");
    panics_with("print(-9223372036854775807 - 2)", "integer_overflow");
    panics_with("print(1 mod 0)", "division_by_zero");
    panics_with("print(1 / 0)", "division_by_zero");
    prints("1.0 / 0.0", "Infinity");
}

#[test]
fn floats_print_like_check_literals() {
    prints("1.0", "1.0");
    prints("0.1 + 0.2", "0.30000000000000004");
    prints("1e21", "1e21");
    prints("1e20", "100000000000000000000.0");
    prints("0.000001", "0.000001");
    prints("1.5e-7", "1.5e-7");
    prints("-0.0", "-0.0");
    prints("0.0 / 0.0", "NaN");
}

#[test]
fn values_print_like_code_except_a_plain_string() {
    prints("\"a\\nb\"", "a\nb");
    prints("[\"a\\nb\", \"\\{\"]", "[\"a\\nb\", \"\\{\"]");
    prints("Some(Some(\"x\"))", "Some(Some(\"x\"))");
}

#[test]
fn a_copied_list_never_changes_the_original() {
    assert_eq!(
        output("let xs = [1]\nvar ys = xs\nys.push(2)\nprint(xs)"),
        "[1]"
    );
}

#[test]
fn a_lambda_keeps_the_values_it_captured() {
    assert_eq!(
        output("var n = 1\nlet f = func() => n\nn = 2\nprint(f())"),
        "1"
    );
}

#[test]
fn try_makes_an_inferred_return_type_a_maybe() {
    assert_eq!(
        output("func first() {\n    let a = try Int.parse(\"x\")\n    a\n}\nprint(first())"),
        "None"
    );
}

#[test]
fn a_top_level_try_on_none_stops_without_a_panic() {
    let mut out = Vec::new();
    let src = "print(\"before\")\nlet line = try input()\nprint(\"after\")";
    let report = run_source("test.check", src, &mut Cursor::new(Vec::new()), &mut out);
    assert!(matches!(report.outcome, Outcome::Stopped));
    assert_eq!(String::from_utf8(out).expect("utf-8"), "before\n");
}

const PARSE: &str = "func parse(s: String) -> Result<Int, String> {\n    match Int.parse(s) { Some(n) => Ok(n), None => Err(\"bad {s}\") }\n}\n";

fn with_parse(src: &str) -> String {
    output(&format!("{PARSE}{src}"))
}

#[test]
fn try_on_a_result_gives_the_ok_value_or_passes_the_err_up() {
    let sum = "func sum(a: String, b: String) -> Result<Int, String> {\n    Ok(try parse(a) + try parse(b))\n}\n";
    assert_eq!(
        with_parse(&format!(
            "{sum}print(sum(\"1\", \"2\"))\nprint(sum(\"1\", \"x\"))"
        )),
        "Ok(3)\nErr(\"bad x\")"
    );
}

#[test]
fn try_on_a_result_makes_an_inferred_return_type_a_result() {
    let f = "func f(s: String) {\n    if s == \"\" { return 0 }\n    if s == \"-\" { return Err(\"dash\") }\n    try parse(s) + 1\n}\n";
    assert_eq!(
        with_parse(&format!(
            "{f}print(f(\"1\"))\nprint(f(\"\"))\nprint(f(\"-\"))\nprint(f(\"x\"))"
        )),
        "Ok(2)\nOk(0)\nErr(\"dash\")\nErr(\"bad x\")"
    );
    let ends_in_result = "func g(s: String) {\n    try parse(s)\n    parse(s)\n}\nprint(g(\"2\"))";
    assert_eq!(with_parse(ends_in_result), "Ok(2)");
    assert_eq!(
        with_parse(
            "let h = func(s: String) { try parse(s) * 2 }\nprint(h(\"4\"))\nprint(h(\"x\"))"
        ),
        "Ok(8)\nErr(\"bad x\")"
    );
}

#[test]
fn a_variant_inside_ok_or_err_takes_its_enum_from_the_return_type() {
    let src = "enum E { A, B }\nfunc f() -> Result<Int, E> { Err(A) }\nprint(f())";
    assert_eq!(output(src), "Err(A)");
}

#[test]
fn a_recursive_function_with_a_return_type_can_use_try() {
    let f = "func f(n: Int) -> Result<Int, String> {\n    if n == 0 { return Ok(0) }\n    Ok(try f(n - 1) + try parse(\"2\"))\n}\nprint(f(3))";
    assert_eq!(with_parse(f), "Ok(6)");
}

fn error_and_fix(src: &str) -> (String, Option<String>) {
    let src = format!("{PARSE}{src}");
    let report = run_source(
        "test.check",
        &src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    let d = report
        .diagnostics
        .into_iter()
        .find(|d| d.severity == Severity::Error)
        .expect("an error");
    (d.code.to_string(), d.detail)
}

#[test]
fn try_mixing_maybe_and_result_suggests_a_conversion() {
    assert_eq!(
        error_and_fix("func f() -> Int? { try parse(\"1\") }"),
        (
            "try_result_in_maybe".into(),
            Some("try parse(\"1\").ok()".into())
        )
    );
    assert_eq!(
        error_and_fix("func f() -> Result<Int, String> { Ok(try Int.parse(\"1\")) }"),
        (
            "try_maybe_in_result".into(),
            Some("try Int.parse(\"1\").orErr(...)".into())
        )
    );
    assert_eq!(
        error_and_fix("func f() {\n    let a = try Int.parse(\"1\")\n    try parse(\"2\")\n}"),
        (
            "try_result_in_maybe".into(),
            Some("try parse(\"2\").ok()".into())
        )
    );
    let operator = "func f() -> Result<Int, String> {\n    let b = Some(Int.parse(\"1\"))\n    Ok(try (b ?? None))\n}";
    assert_eq!(
        error_and_fix(operator).1.as_deref(),
        Some("try (b ?? None).orErr(...)")
    );
}

#[test]
fn try_needs_a_function_that_can_pass_its_failure_up() {
    let mismatch = "func f() -> Result<Int, Int> { Ok(try parse(\"1\")) }";
    assert_eq!(error_and_fix(mismatch).0, "try_error_mismatch");
    let ends_in_other = "func f() {\n    try parse(\"1\")\n    Int.parse(\"1\").orErr(0)\n}";
    assert_eq!(error_and_fix(ends_in_other).0, "try_error_mismatch");
    assert_eq!(
        error_and_fix("func f() -> Int { try parse(\"1\") }").0,
        "try_outside_failable"
    );
    let class = "class C(n: Int)\nfunc f() -> C { C(try Int.parse(\"1\")) }";
    assert_eq!(error_and_fix(class).0, "try_outside_failable");
}

#[test]
fn a_top_level_try_on_an_err_stops_and_shows_the_error() {
    let mut out = Vec::new();
    let src = format!("{PARSE}let n = try parse(\"x\")\nprint(n)");
    let report = run_source("test.check", &src, &mut Cursor::new(Vec::new()), &mut out);
    assert!(matches!(report.outcome, Outcome::Stopped));
    assert!(out.is_empty());
    let text = report.panic_text.unwrap_or_default();
    assert!(text.contains(": bad x at test.check:4:9"), "{text}");
}

#[test]
fn coalesce_and_or_panic_work_on_a_result() {
    assert_eq!(
        with_parse("print(parse(\"3\") ?? panic(\"run\"))\nprint(parse(\"x\") ?? 0)"),
        "3\n0"
    );
    panics_with(&format!("{PARSE}parse(\"x\").orPanic()"), "or_panic_on_err");
}

fn failure_text(src: &str) -> String {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    report.panic_text.unwrap_or_default()
}

#[test]
fn a_stop_or_or_panic_on_an_err_shows_the_error_through_to_string() {
    let boom = "class Boom: Printable {\n    func toString() -> String { \"boom\" }\n}\nfunc f() -> Result<Int, Boom> { Err(Boom()) }\n";
    let text = failure_text(&format!("{boom}f().orPanic(\"needed\")"));
    assert!(text.contains(": needed: boom"), "{text}");
    let text = failure_text(&format!("{boom}let n = try f()"));
    assert!(text.contains(": boom at"), "{text}");
}

#[test]
fn an_unknown_method_still_reports_errors_in_its_arguments() {
    for recv in ["Int.parse(\"1\")", "[1]", "Ok(1)", "1", "true"] {
        let src = format!("{recv}.foo(nowhere)");
        let report = run_source(
            "test.check",
            &src,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
        );
        let codes: Vec<String> = report
            .diagnostics
            .iter()
            .map(|d| d.code.to_string())
            .collect();
        assert!(
            codes.contains(&"unknown_method".to_string()),
            "{src}: {codes:?}"
        );
        assert!(
            codes.contains(&"unknown_name".to_string()),
            "{src}: {codes:?}"
        );
    }
}

#[test]
fn or_err_and_ok_convert_between_maybe_and_result() {
    assert_eq!(
        output("print(Int.parse(\"1\").orErr(\"no\"))\nprint(Int.parse(\"x\").orErr(\"no\"))"),
        "Ok(1)\nErr(\"no\")"
    );
    assert_eq!(
        with_parse("print(parse(\"1\").ok())\nprint(parse(\"x\").ok())"),
        "Some(1)\nNone"
    );
}

fn diagnostics(src: &str, severity: Severity) -> Vec<String> {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    report
        .diagnostics
        .iter()
        .filter(|d| d.severity == severity)
        .map(|d| d.code.to_string())
        .collect()
}

fn first_error(src: &str) -> String {
    diagnostics(src, Severity::Error)
        .into_iter()
        .next()
        .unwrap_or_default()
}

fn first_error_detail(src: &str) -> Option<String> {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    (report.diagnostics.into_iter())
        .find(|d| d.severity == Severity::Error)
        .expect("an error")
        .detail
}

#[test]
fn a_call_missing_arguments_names_them() {
    assert_eq!(
        first_error_detail("class Size(width: Int, height: Int, depth = 1)\nprint(Size().depth)")
            .as_deref(),
        Some("width, height")
    );
    assert_eq!(
        first_error_detail("func f(a: Int, b: Int) -> Int { a + b }\nprint(f(1))").as_deref(),
        Some("b")
    );
    assert_eq!(
        first_error_detail("func f(a: Int) -> Int { a }\nprint(f(1, 2))"),
        None
    );
}

#[test]
fn a_wrong_argument_name_is_named_where_it_is() {
    for (call, code, name, at) in [
        ("greet(nam = \"a\")", "unknown_argument", "nam", "\"a\""),
        (
            "greet(\"a\", name = \"b\")",
            "wrong_arguments",
            "name",
            "\"b\"",
        ),
        ("greet(\"a\", rest = 1)", "wrong_arguments", "rest", "1"),
        (
            "greet(...(name = \"a\", x = 1))",
            "unknown_argument",
            "x",
            "...(name = \"a\", x = 1)",
        ),
        (
            "Pet(name = \"a\", nam = \"b\")",
            "unknown_argument",
            "nam",
            "\"b\"",
        ),
        ("Shape.Circle(1, r = 2)", "wrong_arguments", "r", "2"),
        ("Shape.Circle(1, x = 2)", "unknown_argument", "x", "2"),
    ] {
        let src = format!(
            "func greet(name: String, ...rest: List<Int>) {{ print(name) }}\n\
             class Pet(name: String)\nenum Shape {{ Circle(r: Int) }}\nlet x = {call}"
        );
        let report = run_source(
            "test.check",
            &src,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
        );
        let d = report.diagnostics.first().expect("an error");
        assert_eq!(d.code.to_string(), code, "{call}");
        assert_eq!(d.detail.as_deref(), Some(name), "{call}");
        assert_eq!(report.sources.text(d.span), at, "{call}");
    }
}

#[test]
fn naming_a_private_field_in_a_constructor_is_a_private_member_error() {
    assert_eq!(
        diagnostics(
            "class Pet(name: String, private age: Int = 0)\nprint(Pet(\"a\", age = nope).name)",
            Severity::Error
        ),
        ["private_member", "unknown_name"]
    );
}

#[test]
fn a_misspelled_argument_is_reported_apart_from_the_missing_one() {
    assert_eq!(
        diagnostics(
            "class Pet(name: String)\nprint(Pet(nam = \"a\"))",
            Severity::Error
        ),
        ["unknown_argument", "wrong_arguments"]
    );
}

/// The first error's fix, as the texts it inserts.
fn first_error_fix(src: &str) -> Vec<String> {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    let d = report
        .diagnostics
        .into_iter()
        .find(|d| d.severity == Severity::Error)
        .expect("an error");
    d.fix.into_iter().map(|e| e.text).collect()
}

#[test]
fn a_lambda_body_must_match_its_written_return_type() {
    assert_eq!(
        first_error("let f = func(x: Int) -> String { x * 2 }"),
        "return_type_mismatch"
    );
}

#[test]
fn comparisons_with_nan_are_false() {
    prints("0.0 / 0.0 <= 1.0", "false");
    prints("0.0 / 0.0 >= 1.0", "false");
    prints("0.0 / 0.0 == 0.0 / 0.0", "false");
}

#[test]
fn edge_values_that_have_an_answer_dont_overflow() {
    assert_eq!(
        output("let m = -9223372036854775807 - 1\nprint(m mod -1)"),
        "0"
    );
    assert_eq!(
        output(
            "var n = 0\nfor i in 9223372036854775806..=9223372036854775807 { n += 1 }\nprint(n)"
        ),
        "2"
    );
    prints("0..=3", "0..=3");
}

fn panic_text(src: &str) -> String {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    report.panic_text.unwrap_or_default()
}

#[test]
fn a_panic_lists_the_calls_it_came_through() {
    let text = panic_text("func a() { panic(\"boom\") }\nfunc b() { a() }\nb()");
    assert!(text.contains("test.check:1:12"), "{text}");
    assert!(text.contains("at test.check:2:12"), "{text}");
    assert!(text.contains("at test.check:3:1"), "{text}");
}

const SHAPES: &str = "enum Shape { Square, Circle(r: Float), Rect(Float, Float) }\n";

fn missing_case(src: &str) -> Option<String> {
    let report = run_source(
        "test.check",
        src,
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    report
        .diagnostics
        .into_iter()
        .find(|d| d.code.to_string() == "non_exhaustive_match")
        .and_then(|d| d.detail)
}

#[test]
fn a_match_missing_a_case_names_it() {
    let src =
        format!("{SHAPES}let s: Shape = Square\nprint(match s {{ Square => 1, Circle(_) => 2 }})");
    assert_eq!(missing_case(&src).as_deref(), Some("Rect(_, _)"));
    let nested = "let m = Int.parse(\"1\")\nprint(match m { Some(1) => 1, None => 0 })";
    assert_eq!(missing_case(nested).as_deref(), Some("Some(_)"));
}

#[test]
fn guards_dont_count_toward_exhaustiveness() {
    let src = "let m = Int.parse(\"1\")\nprint(match m { Some(n) if n > 0 => 1, None => 0 })";
    assert_eq!(missing_case(src).as_deref(), Some("Some(_)"));
}

#[test]
fn every_or_pattern_alternative_binds_the_same_names() {
    let src = format!(
        "{SHAPES}let s: Shape = Square\nprint(match s {{ Circle(r) | Rect(r, _) => r, Rect(w, h) | Square => 0.0 }})"
    );
    assert_eq!(first_error(&src), "or_pattern_bindings");
}

#[test]
fn a_let_else_must_leave_in_its_else() {
    assert_eq!(
        first_error("let Some(x) = Int.parse(\"1\") else { print(\"no\") }"),
        "let_else_can_finish"
    );
    assert_eq!(
        output("let Some(x) = Int.parse(\"5\") else { panic() }\nprint(x)"),
        "5"
    );
}

#[test]
fn a_copied_value_class_never_changes_the_original() {
    let src = "class Point(var x: Int, var y: Int)\nclass Line(var a: Point, var b: Point)\n\
        var p = Point(1, 2)\nvar q = p\nq.x = 9\nprint(p.x)\n\
        var points = [p]\nvar copies = points\ncopies[0].y = 9\nprint(points[0])\n\
        var line = Line(p, p)\nvar other = line\nother.a.x = 5\nprint(line.a.x)";
    assert_eq!(output(src), "1\nSome(Point(x = 1, y = 2))\n1");
}

#[test]
fn a_shared_class_is_shared_even_inside_a_copied_value() {
    let src = "shared class Counter { var n: Int = 0 }\nclass Holder(c: Counter)\n\
        let h = Holder(Counter())\nlet copy = h\ncopy.c.n = 3\nprint(h.c.n)\n\
        let c = h.c\nc.n += 1\nprint(h.c.n)\nprint(same(c, copy.c))";
    assert_eq!(output(src), "3\n4\ntrue");
}

#[test]
fn ref_class_is_no_longer_a_class() {
    assert_eq!(first_error("ref class P(x: Int)"), "unexpected_token");
    assert_eq!(output("let shared = 1\nprint(shared)"), "1");
}

#[test]
fn fields_change_only_through_var() {
    assert_eq!(
        first_error("class Point(var x: Int)\nlet p = Point(1)\np.x = 2"),
        "assign_to_let"
    );
    assert_eq!(
        first_error("class Point(x: Int)\nvar p = Point(1)\np.x = 2"),
        "assign_to_let"
    );
    assert_eq!(
        output("shared class Box(var x: Int)\nlet b = Box(1)\nb.x = 2\nprint(b.x)"),
        "2"
    );
}

#[test]
fn is_bindings_reach_and_and_the_body_only() {
    let m = "let m = Int.parse(\"3\")\n";
    assert_eq!(
        output(&format!("{m}if m is Some(n) and n > 2 {{ print(n) }}")),
        "3"
    );
    for bad in [
        "if m is Some(n) or true { print(n) }",
        "if not (m is Some(n)) { print(n) }",
        "if m is Some(n) { } else { print(n) }",
        "let ok = m is Some(n)\nprint(n)",
    ] {
        assert_eq!(first_error(&format!("{m}{bad}")), "unknown_name", "{bad}");
    }
    let src = "var lines = [\"a\", \"b\"]\nwhile lines.pop() is Some(line) { print(line) }";
    assert_eq!(output(src), "b\na");
}

#[test]
fn an_is_binding_never_overwrites_an_outer_variable() {
    let src = "let n = 1\nif Int.parse(\"5\") is Some(n) { print(n) }\nprint(n)";
    assert_eq!(output(src), "5\n1");
}

#[test]
fn init_runs_after_the_fields_are_set() {
    let src = "class Temp {\n  var c: Float\n  var f: Float = 0.0\n  init { this.f = this.c * 9.0 / 5.0 + 32.0 }\n}\n\
        print(Temp(100.0).f)";
    assert_eq!(output(src), "212.0");
}

#[test]
fn a_const_can_read_others_but_never_itself() {
    assert_eq!(
        output("class Game {\n  const max = 10\n  const half = max div 2\n}\nprint(Game.half)"),
        "5"
    );
    assert_eq!(
        first_error("enum E {\n  A\n  const a = b\n  const b = a\n}"),
        "const_cycle"
    );
    assert_eq!(
        first_error("func f() -> Int { a }\nconst b = f()\nconst a = b + 1"),
        "const_cycle"
    );
}

#[test]
fn a_const_can_go_anywhere_at_the_top_level_and_call_functions() {
    let src = "print(area)
func square(n: Int) -> Int { n * n }
const area = square(side)
const side: Int = 12
const total = {
  var t = 0
  for i in 1..=10 { t += i }
  t
}
class Game {
  const names = [\"a\", \"b\"].map(func(s) => s.upper())
  const best = max(square(3), 4)
}
const add = func(n: Int) => n + area
const big = [3, 1, 2].sorted().filter(func(n) => n > 1)
func half() -> Int { total div 2 }
print(total)
print(Game.names)
print(Game.best + half())
print(add(1))
print(big)";
    assert_eq!(output(src), "144\n55\n[\"A\", \"B\"]\n36\n145\n[2, 3]");
    assert_eq!(
        first_error("func f() {\n  const x = 3\n}"),
        "unexpected_token"
    );
}

#[test]
fn a_units_consts_are_seen_where_its_functions_are() {
    let unit = (
        "game/rules.check",
        "const lives = start() + 1\nprivate const hidden = 2\nfunc start() -> Int { hidden }",
    );
    let main = |code: &str| ("main.check", format!("import \"game/\"\n{code}"));
    let reads = main("const all = lives * 2\nprint(all)\nprint(lives)");
    assert_eq!(files_output(&[(reads.0, &reads.1), unit]), "6\n3");
    let private = main("print(hidden)");
    assert_eq!(
        files_error(&[(private.0, &private.1), unit]),
        "private_name"
    );
}

#[test]
fn a_const_cant_do_io_even_through_a_function() {
    for (value, name) in [
        ("input()", "input"),
        ("random(1..=6)", "random"),
        ("randomFloat()", "randomFloat"),
        ("say(3)", "print"),
        ("[1, 2].map(say)", "print"),
    ] {
        let src = format!("func say(n: Int) -> Int {{\n  print(n)\n  n\n}}\nconst x = {value}");
        assert_eq!(first_error(&src), "const_not_constant", "{value}");
        assert_eq!(first_error_detail(&src).as_deref(), Some(name), "{value}");
    }
    let later = "const say = func(n: Int) { print(n) }\nsay(3)";
    assert_eq!(output(later), "3");
}

#[test]
fn a_const_cant_use_a_top_level_variable_even_through_a_function() {
    let globals = "let rate = 3\nvar n = 0\nlet (a, b) = (1, 2)
func getRate() -> Int { rate }
func twice() -> Int { getRate() * 2 }
func bump() -> Int {\n  n += 1\n  n\n}\nprint(twice())\n";
    for value in [
        "rate",
        "getRate()",
        "twice()",
        "bump()",
        "a + 1",
        "{ n = 2\n  3 }",
    ] {
        for src in [
            format!("{globals}const x = {value}"),
            format!("const x = {value}\n{globals}"),
            format!("print(x)\n{globals}const x = {value}"),
        ] {
            let errors = diagnostics(&src, Severity::Error);
            assert_eq!(errors, ["const_uses_top_level"], "{src}");
            assert!(!warnings(&src).contains(&"unused_var".to_string()), "{src}");
        }
    }
    let methods = "let rate = 3\nclass V(n: Int)
implement Comparable for V {\n  func compare(other: V) -> Ordering { rate.compare(other.n) }\n}
implement Printable for V {\n  func toString() -> String { \"{rate}\" }\n}\n";
    for value in ["V(1) < V(2)", "\"{V(1)}\""] {
        let src = format!("{methods}const x = {value}");
        assert_eq!(first_error(&src), "const_uses_top_level", "{value}");
    }
}

#[test]
fn a_units_functions_see_its_const_and_not_the_entrys_variable() {
    let unit = (
        "game/rules.check",
        "shared class Score(var n: Int)\nprivate const lives = 3\nconst score = Score(0)
func start() -> Int { lives }
func add() -> Int {\n  score.n += lives\n  let f = func() => score.n\n  f()\n}",
    );
    let main = "import \"game/\"\nlet lives = \"x\"\nvar score = \"y\"\nprint(start())\nprint(add())\nscore += lives\nprint(score)";
    assert_eq!(files_output(&[("main.check", main), unit]), "3\n3\nyx");
}

#[test]
fn part_of_a_shared_class_const_or_result_can_be_changed_in_place() {
    let src = "shared class Bag(var n: Int, var items: List<Int> = [1, 2])
enum Game {\n  A\n  const store = Bag(0)\n}
const bag = Bag(4)\nvar log = \"\"
func note(s: String) -> Int {\n  log += s\n  1\n}
func get() -> Bag {\n  log += \"get \"\n  bag\n}
func twice(ref x: Int) { x *= 2 }
func mix(a: Int, ref x: Int, b: Int) { x += a * 10 + b }
const n = {\n  Game.store.n += 1\n  Game.store.n\n}
Game.store.n += n\nGame.store.items.push(9)\nprint(Game.store)
twice(bag.n)\ntwice(bag.items[0])\ntwice(get().n)\nprint(bag)
mix(note(\"a \"), get().n, note(\"b \"))\nmix(b = note(\"c \"), x = get().n, a = note(\"d \"))
twice(get().items[note(\"e \")])\nget().items[note(\"f \")] = 7\nprint(bag)\nprint(log)";
    assert_eq!(
        output(src),
        "Bag(n = 2, items = [1, 2, 9])\nBag(n = 16, items = [2, 2])\nBag(n = 38, items = [2, 7])\nget a get b c get d get e get f"
    );
}

#[test]
fn an_empty_const_works_unused() {
    assert_eq!(output("const e = []\nconst n = None\nprint(1)"), "1");
}

#[test]
fn a_const_means_the_same_wherever_its_first_read() {
    let consts = "const n = try Int.parse(\"5\")\nconst total = {\n  var t = 0\n  for i in 1..=n { t += i }\n  t\n}\n";
    for reader in [
        "print(n + total)",
        "func f() -> Int { n + total }\nprint(f())",
        "func f() -> Int {\n  let g = func() => n + total\n  g()\n}\nprint(f())",
        "func f(x: Int = n + total) -> Int { x }\nprint(f())",
        "for _ in 0..1 { print(n + total) }",
    ] {
        assert_eq!(output(&format!("{consts}{reader}")), "20", "{reader}");
        assert_eq!(output(&format!("{reader}\n{consts}")), "20", "{reader}");
    }
    for reader in ["", "print(bad)", "func f() -> Int { bad }"] {
        let returns = format!("const bad = {{ return 3 }}\n{reader}");
        assert_eq!(first_error(&returns), "return_outside_function", "{reader}");
        let bound = format!("class Foo(a: Int)\nconst bad = max(Foo(1), Foo(2)).a\n{reader}");
        assert_eq!(first_error(&bound), "unmet_constraint", "{reader}");
        let breaks = format!("const bad = {{ break }}\nfor _ in 0..1 {{ print(1) }}\n{reader}");
        assert_eq!(first_error(&breaks), "break_outside_loop", "{reader}");
    }
}

#[test]
fn a_const_needs_a_name_and_a_value_of_its_own() {
    for src in [
        "const lives = 3\nlet lives = 5",
        "let lives = 5\nconst lives = 3",
        "const lives = 3\nconst lives = 4",
        "const lives = 3\nfunc lives() -> Int { 1 }",
        "class Lives(n: Int)\nconst Lives = 3",
    ] {
        assert_eq!(first_error(src), "duplicate_name", "{src}");
    }
    assert_eq!(first_error("const None = 1"), "redefined_builtin");
    assert_eq!(first_error("const x = assert(true)"), "no_value_to_bind");
    assert_eq!(first_error("const x = 1\nx = 2"), "assign_to_let");
    assert_eq!(
        warnings("const x = 1\nfunc f() -> Int {\n  let x = 2\n  x\n}\nprint(f())"),
        ["shadowed_name"]
    );
}

#[test]
fn consts_can_change_each_other_through_a_shared_class() {
    let src = "shared class Counter {\n  var n: Int = 0\n  func next() -> Int {\n    this.n += 1\n    this.n\n  }\n}
const counter = Counter()\nconst a = counter.next()\nconst b = 1 div (counter.next() - 1)
print([a, b, counter.next()])";
    assert_eq!(output(src), "[1, 1, 3]");
}

fn const_errors(files: &[(&str, &str)]) -> Vec<(String, String, Vec<String>)> {
    let (report, _) = run_files(files, false);
    assert!(matches!(report.outcome, Outcome::CheckFailed));
    let text = |s| report.sources.text(s).to_string();
    (report.diagnostics.iter())
        .filter(|d| d.severity == Severity::Error)
        .map(|d| {
            let calls = d.calls.iter().map(|&s| text(s)).collect();
            (d.code.to_string(), text(d.span), calls)
        })
        .collect()
}

#[test]
fn a_failing_consts_error_points_into_its_value() {
    let share = "func share(c: Int, p: Int) -> Int { c div p }\n";
    for (src, code, marked, calls) in [
        ("const x = 1 div 0", "division_by_zero", "1 div 0", vec![]),
        (
            "const xs = [share(1, 1), share(1, 0)]",
            "division_by_zero",
            "share(1, 0)",
            vec!["c div p"],
        ),
        (
            "class Config {\n  let n: Int = share(1, 0)\n  func get() -> Int { this.n }\n}\nconst c = Config()",
            "division_by_zero",
            "Config()",
            vec!["c div p", "share(1, 0)"],
        ),
        (
            "func one(n: Int = 1 div 0) -> Int { n }\nconst c = one() + 1",
            "division_by_zero",
            "one() + 1",
            vec!["1 div 0"],
        ),
        (
            "func small(n: Int) -> Int {\n  assert(n < 3, \"too big\")\n  n\n}\nconst n = small(4)",
            "assert_failed",
            "small(4)",
            vec!["assert(n < 3, \"too big\")"],
        ),
        (
            "const n = try Int.parse(\"x\")",
            "data_try_failed",
            "try Int.parse(\"x\")",
            vec![],
        ),
        ("const n = { loop { } }", "out_of_steps", "loop { }", vec![]),
        (
            "enum E {\n  A\n  const big = 9223372036854775807 + 1\n}",
            "integer_overflow",
            "9223372036854775807 + 1",
            vec![],
        ),
    ] {
        let calls = calls.iter().map(|c| c.to_string()).collect();
        assert_eq!(
            const_errors(&[("main.check", &format!("{share}{src}"))]),
            [(code.to_string(), marked.to_string(), calls)],
            "{src}"
        );
    }
}

#[test]
fn a_failing_data_file_is_an_error_where_it_failed() {
    let code = (
        "game/item.check",
        "class Item {\n  let price: Int\n  init { if this.price < 0 { panic(\"price\") } }\n}\nfunc half(n: Int) -> Int { 10 div n }",
    );
    let main = ("main.check", "import \"game/\"\nprint(1)");
    let list = ("game/items.con", "[\n  Item(1)\n  Item(-1)\n]");
    let errors = const_errors(&[main, code, list]);
    assert_eq!((&*errors[0].0, &*errors[0].1), ("panic_called", "Item(-1)"));
    let lines = ("game/lines.conx", "[half(5), half(0)]");
    let errors = const_errors(&[main, code, lines]);
    assert_eq!(
        errors,
        [(
            "division_by_zero".to_string(),
            "half(0)".to_string(),
            vec!["10 div n".to_string()]
        )]
    );
}

#[test]
fn one_failing_const_gives_one_error() {
    let marked = |src: &str| -> Vec<String> {
        let errors = const_errors(&[("main.check", src)]);
        errors.into_iter().map(|(_, marked, _)| marked).collect()
    };
    let reads = "const c = b + 1\nconst b = f()\nfunc f() -> Int { a }\nconst a = 1 div 0\nconst d = 2 div 0";
    assert_eq!(marked(reads), ["1 div 0", "2 div 0"]);
    let endless = "const a = { loop { } }\nconst b = 1 div 0";
    assert_eq!(marked(endless), ["loop { }"]);
}

#[test]
fn comparing_big_values_in_a_const_runs_out_of_steps() {
    let tree = "class Tree(kids: List<Tree>)
func tree(n: Int) -> Tree {
  if n == 0 { return Tree([]) }
  let t = tree(n - 1)
  Tree([t, t])
}\n";
    for make in [
        "Set((0..9000).toList())",
        "[(0..9000).toList()]",
        "tree(40)",
    ] {
        let src = format!(
            "{tree}const s = {{\n  let a = {make}\n  let b = {make}\n  var n = 0\n  for _ in 0..9000 {{ if a == b {{ n += 1 }} }}\n  n\n}}"
        );
        let files = MemFiles([("test.check".to_string(), src)].into());
        let checked = check_core::check_in_editor("test.check", &files, false);
        let codes: Vec<Code> = checked.diagnostics.iter().map(|d| d.code).collect();
        assert_eq!(codes, [Code::out_of_steps], "{make}");
    }
}

#[test]
fn a_const_that_builds_something_huge_runs_out_of_steps() {
    for huge in [
        "(0..100000000000).toList()",
        "(0..100000000000).step(2)",
        "{\n  var t = \"xxx\"\n  for _ in 0..7 { t = t.replace(\"x\", t) }\n  t\n}",
        "{\n  var l = [0]\n  for i in 0..40000 { l.insert(0, i) }\n  l\n}",
        "{\n  var l = (0..40000).toList()\n  while l.length() > 0 { l = l[1..] }\n  l\n}",
        "(0..40000).toList().fold([], func(l, x) {\n  var out = l\n  out.push(x)\n  out\n})",
        "{\n  var t = \"x\"\n  for _ in 0..20 { t += t }\n  let l = (0..1000).toList().map(func(_) => t)\n  \"{l}\"\n}",
    ] {
        let src = format!("const s = {huge}");
        assert_eq!(first_error(&src), "out_of_steps", "{huge}");
    }
    let removals = "const s = {\n  var s = Set((0..100000).toList())\n  for i in 0..20000 {\n    s.remove(-1)\n    s.remove(99999 - i)\n  }\n  s.length()\n}\nprint(s)";
    assert_eq!(output(removals), "80000");
    let step = "const s = (0..100000000000).step(0)";
    assert_eq!(first_error(step), "step_not_positive");

    for double in [
        "t = t + t",
        "t += t",
        "t = \"{t}{t}\"",
        "t = t.replace(\"x\", \"xx\")",
    ] {
        let src =
            format!("const s = {{\n  var t = \"x\"\n  for _ in 0..60 {{ {double} }}\n  t\n}}");
        assert_eq!(first_error(&src), "out_of_steps", "{double}");
    }
    let lines = "const s = {\n  var t = \"\"\n  for i in 0..5000 { t += \"{i},\" }\n  t.length()\n}\nprint(s)";
    assert_eq!(output(lines), "23890");
}

#[test]
fn a_variant_without_its_enum_needs_a_known_type() {
    assert_eq!(
        first_error(&format!("{SHAPES}let s = Circle(1.0)")),
        "unqualified_variant"
    );
    assert_eq!(
        output(&format!(
            "{SHAPES}let s = Shape.Circle(1.0)\nlet t: Shape = Rect(1.0, 2.0)\nprint([s, t, Shape.Square])"
        )),
        "[Circle(r = 1.0), Rect(1.0, 2.0), Square]"
    );
}

#[test]
fn printing_a_shared_class_that_reaches_itself_stops() {
    let src = "shared class Node {\n  var next: Node? = None\n}\nlet a = Node()\na.next = Some(a)\nprint(a)";
    assert_eq!(output(src), "Node(next = Some(...))");
}

#[test]
fn a_comparison_gives_a_bare_variant_the_other_sides_type() {
    let src = format!(
        "{SHAPES}let s: Shape = Circle(2.0)\nprint(s == Circle(2.0))\nprint(Square == s)\nprint(s != Rect(1.0, 1.0))"
    );
    assert_eq!(output(&src), "true\nfalse\ntrue");
}

#[test]
fn a_bare_none_is_the_expected_enums_variant_before_maybes() {
    let src = "enum Sky { Atmosphere\n None }\nlet sky: Sky = None\nlet maybe: Sky? = None\nprint(sky)\nprint(maybe ?? Sky.Atmosphere)";
    assert_eq!(output(src), "None\nAtmosphere");
}

#[test]
fn equality_never_compares_shared_classes_even_inside_other_values() {
    for src in ["[a] == [a]", "Some(a) == Some(a)", "W(a) == W(a)"] {
        assert_eq!(
            first_error(&format!(
                "shared class R(x: Int)\nclass W(r: R)\nlet a = R(1)\nprint({src})"
            )),
            "invalid_operand_types",
            "{src}"
        );
    }
}

#[test]
fn defaults_can_use_later_types_functions_and_consts() {
    let src = "class A {\n  let b: B = B(n = size())\n}\nclass B(n: Int)\nfunc size() -> Int { 3 }\n\
        class P {\n  const maxHp = 10\n  var hp = maxHp\n}\nprint(A())\nprint(P())";
    assert_eq!(output(src), "A(b = B(n = 3))\nP(hp = 10)");
}

#[test]
fn building_an_object_counts_toward_the_call_limit() {
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(|| {
            panics_with(
                "class A {\n  let n: Int = 0\n  init { let x = A() }\n}\nprint(A())",
                "stack_overflow",
            )
        })
        .expect("spawn")
        .join()
        .expect("test thread");
}

#[test]
fn library_files_hold_only_declarations_that_match_the_rust_bodies() {
    let checked = check_core::check_source("test.check", "");
    assert!(checked.diagnostics.is_empty());
    let mut declared = Vec::new();
    for stmt in &checked.library {
        match stmt {
            Stmt::Func(f) => declared.push(f),
            Stmt::Implement(i) => {
                declared.extend(i.members.methods.iter().chain(&i.members.statics))
            }
            Stmt::Class(c) => declared.extend(c.members.methods.iter().chain(&c.members.statics)),
            Stmt::Enum(e) => declared.extend(e.members.methods.iter().chain(&e.members.statics)),
            // An interface's methods without bodies are requirements, not host functions.
            Stmt::Interface(_) => {}
            _ => panic!("a library file holds something other than a declaration"),
        }
    }
    let mut names: Vec<&str> = declared
        .iter()
        .filter(|f| f.body.is_none())
        .map(|f| f.name.as_str())
        .collect();
    let mut bodies: Vec<&str> = check_core::host::FUNCTIONS
        .iter()
        .map(|(n, _)| *n)
        .chain(check_core::interp::BUILT_IN_METHODS.iter().copied())
        .collect();
    names.sort();
    bodies.sort();
    assert_eq!(names, bodies);
}

#[test]
fn a_users_function_or_method_replaces_the_librarys() {
    let src = "func input() -> String? { Some(\"mine\") }\nimplement String {\n  func upper() -> String { \"UP\" }\n}\n\
        print(input())\nprint(\"x\".upper())";
    assert_eq!(output(src), "Some(\"mine\")\nUP");
}

#[test]
fn external_functions_belong_only_in_library_files() {
    assert_eq!(
        first_error("external func f() -> Int"),
        "external_outside_library"
    );
}

#[test]
fn implement_needs_a_known_type_with_its_type_arguments() {
    assert_eq!(
        first_error("implement List {\n  func f() { }\n}"),
        "wrong_type_arguments"
    );
    assert_eq!(
        first_error("implement Nope {\n  func f() { }\n}"),
        "unknown_name"
    );
    assert_eq!(
        output("implement Int {\n  func double() -> Int { this * 2 }\n}\nprint(21.double())"),
        "42"
    );
    assert_eq!(
        output("implement List<T> {\n  func second() -> T? { this[1] }\n}\nprint([1, 2].second())"),
        "Some(2)"
    );
}

#[test]
fn panic_from_the_library_still_never_returns() {
    let src = "func f(x: Int) -> Int {\n  if x > 0 { return x }\n  panic(\"no\")\n}\nprint(f(1))";
    assert_eq!(output(src), "1");
    panics_with("panic()", "panic_called");
}

#[test]
fn input_and_parse_behave_as_before() {
    let mut out = Vec::new();
    let src = "print(input(\"> \"))\nprint(input())\nprint(input())\nprint(Int.parse(\" 42 \"))\nprint(Float.parse(\"x\"))";
    run_source(
        "test.check",
        src,
        &mut Cursor::new(b"a\nb\n".to_vec()),
        &mut out,
    );
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        "> Some(\"a\")\nSome(\"b\")\nNone\nSome(42)\nNone\n"
    );
}

#[test]
fn wrong_calls_to_library_functions_are_errors() {
    assert_eq!(first_error("print(\"abc\".upper(1))"), "wrong_arguments");
    assert_eq!(first_error("panic(1)"), "type_mismatch");
    assert_eq!(first_error("print(\"abc\".shout())"), "unknown_method");
}

#[test]
fn a_users_variable_can_take_a_library_functions_name() {
    assert_eq!(output("let input = 5\nprint(input)"), "5");
    let report = run_source(
        "test.check",
        "func f() {\n  let panic = 3\n  print(panic)\n}\nf()",
        &mut Cursor::new(Vec::new()),
        &mut Vec::new(),
    );
    assert!(report.diagnostics.is_empty());
}

#[test]
fn built_in_type_names_cant_be_reused_for_classes() {
    assert_eq!(
        first_error("class Int {\n  func toFloat() -> String { \"x\" }\n}"),
        "redefined_builtin"
    );
}

#[test]
fn external_marks_only_functions() {
    assert_eq!(
        first_error("class C {\n  external const k = 1\n}"),
        "unexpected_token"
    );
    assert_eq!(output("let external = 1\nprint(external)"), "1");
}

fn warnings(src: &str) -> Vec<String> {
    diagnostics(src, Severity::Warning)
}

#[test]
fn only_a_class_with_fields_and_nothing_else_needs_the_header_form() {
    assert_eq!(warnings("class P { let x: Int }"), ["fields_only_body"]);
    for src in [
        "class Empty {}",
        "class P(x: Int)",
        "class P {\n  let x: Int\n  func get() -> Int { this.x }\n}",
        "class P {\n  let x: Int\n  static func make() -> P { P(1) }\n}",
        "class P {\n  let x: Int\n  const k = 1\n}",
        "class P {\n  var x = 0\n  init { this.x = 1 }\n}",
        "interface I { let x: Int }\nclass P: I { let x: Int }",
        "class P { let let: Int }",
        "class P {\n  var var = 1\n  let y: Int\n}",
        "enum E { One, Two }",
    ] {
        assert_eq!(warnings(src), Vec::<String>::new(), "{src}");
    }
    assert_eq!(
        warnings("class P {\n  let x: Int\n  let = 1\n}"),
        Vec::<String>::new()
    );
}

#[test]
fn a_class_header_takes_private_let_fields_and_keyword_names() {
    assert_eq!(
        output("class P(private x: Int = 1, type: Int)\nprint(P(type = 2).type)"),
        "2"
    );
    assert_eq!(
        first_error("class P(private x: Int = 1)\nprint(P().x)"),
        "private_member"
    );
    assert_eq!(
        first_error("class P(private shared x: Int = 1)"),
        "unexpected_token"
    );
    assert_eq!(
        output("class Bag(a: Int, private ...rest: List<Int> = [])\nprint(Bag(1).a)"),
        "1"
    );
}

const POINT: &str = "class Point(x: Int, y: Int = 0)\n";

#[test]
fn records_print_compare_and_read_fields() {
    prints("(1, 2)", "(1, 2)");
    prints("(x = 1, y = \"a\")", "(x = 1, y = \"a\")");
    prints("(x = 1, y = 2).y", "2");
    prints("((1, 2), 3).0.1", "2");
    assert_eq!(first_error("print((1, 2).01)"), "leading_zero");
    assert_eq!(
        first_error("let p: (0: Int, 1: Int) = (1, 2)"),
        "unexpected_token"
    );
    prints("(1, 2) == (1, 2)", "true");
    prints("(1 + 2)", "3");
}

#[test]
fn record_types_match_by_field_names_types_and_order() {
    assert_eq!(
        output("let p: (x: Int, y: Int) = (x = 1, y = 2)\nprint(p.y)"),
        "2"
    );
    assert_eq!(output("let p: (Int, String) = (1, \"a\")\nprint(p.1)"), "a");
    assert_eq!(
        first_error("let p: (y: Int, x: Int) = (x = 1, y = 2)"),
        "type_mismatch"
    );
    assert_eq!(
        first_error("let p: (x: Int, Int) = (x = 1, y = 2)"),
        "mixed_fields"
    );
    assert_eq!(first_error("let p = (1, y = 2)"), "mixed_fields");
}

#[test]
fn a_record_literal_builds_the_expected_class_but_a_record_value_never_does() {
    let src = format!(
        "{POINT}func f(p: Point) -> Point {{ p }}\nfunc g() -> Point {{ (4, 5) }}\n\
         print(f((1, 2)))\nprint(f((x = 3)))\nprint(g())"
    );
    assert_eq!(
        output(&src),
        "Point(x = 1, y = 2)\nPoint(x = 3, y = 0)\nPoint(x = 4, y = 5)"
    );
    assert_eq!(
        output("class C(n: Int = 7)\nfunc make() -> C { () }\nprint(make())"),
        "C(n = 7)"
    );
    assert_eq!(
        output(&format!(
            "{POINT}func maybe() -> Point? {{ (1, 2) }}\nprint(maybe())"
        )),
        "Some(Point(x = 1, y = 2))"
    );
    for misuse in [
        "let t = (1, 2)\nlet p: Point = t",
        "let t = (1, 2)\nfunc f(p: Point) { }\nf(t)",
        "func h(t: (Int, Int)) -> Point { t }",
    ] {
        assert_eq!(
            first_error(&format!("{POINT}{misuse}")),
            "record_to_class",
            "{misuse}"
        );
    }
    assert_eq!(first_error("let r = ()"), "type_needed");
}

#[test]
fn record_fields_never_change() {
    assert_eq!(first_error("var t = (1, 2)\nt.0 = 3"), "assign_to_let");
    assert_eq!(first_error("var t = (x = 1)\nt.x = 3"), "assign_to_let");
}

#[test]
fn a_copy_changes_only_the_named_fields() {
    assert_eq!(
        output("let p = (x = 1, y = 2)\nprint((...p, y = 5))\nprint(p)"),
        "(x = 1, y = 5)\n(x = 1, y = 2)"
    );
    let temp = "class Temp {\n  var c: Int\n  var label = \"\"\n  init { this.label = \"{this.c}C\" }\n}\n";
    assert_eq!(
        output(&format!("{temp}print((...Temp(5), c = 7).label)")),
        "7C"
    );
    let shared = "shared class Box(var n: Int)\nlet a = Box(1)\nlet b = (...a, n = 2)\nprint(same(a, b))\nprint(a.n)";
    assert_eq!(output(shared), "false\n1");
    for (src, code) in [
        ("(...p, z = 1)", "unknown_field"),
        ("(...p, x = 5, x = 6)", "wrong_arguments"),
        ("(...p, y = \"a\")", "type_mismatch"),
        ("(...p, 1)", "wrong_arguments"),
        ("(...p, ...p)", "spread_not_first"),
        ("(y = 1, ...p)", "spread_not_first"),
    ] {
        assert_eq!(
            first_error(&format!("let p = (x = 1, y = 2)\nprint({src})")),
            code,
            "{src}"
        );
    }
}

#[test]
fn a_rest_parameter_uses_its_default_only_when_no_rest_arguments_are_given() {
    let src = "func names(first: Int, ...xs: List<String> = [\"none\"]) -> String { \"{first} {xs}\" }\n\
               class Bag(a: Int, ...items: List<Int> = [7])\n\
               print(names(1))\nprint(names(2, \"a\", \"b\"))\nprint(Bag(1).items)\nprint(Bag(1, 2).items)";
    assert_eq!(output(src), "1 [\"none\"]\n2 [\"a\", \"b\"]\n[7]\n[2]");
}

#[test]
fn a_spread_fills_arguments_by_position_or_name() {
    let src = format!(
        "{POINT}func sum(first: Int, ...more: List<Int>) -> Int {{ first + more.length() }}\n\
         print(sum(...(1, 2, 3)))\nprint(Point(...(y = 2, x = 1)))\nprint(Point(...(5, 6)))"
    );
    assert_eq!(output(&src), "3\nPoint(x = 1, y = 2)\nPoint(x = 5, y = 6)");
    for (call, code) in [
        ("Point(1, ...(2, 3))", "spread_not_first"),
        ("Point(...(1, 2, 3))", "wrong_arguments"),
        ("Point(...(x = 1, y = 2), x = 3)", "wrong_arguments"),
        ("Point(...(\"a\", 2))", "type_mismatch"),
        ("Point(...5)", "type_mismatch"),
    ] {
        assert_eq!(
            first_error(&format!("{POINT}print({call})")),
            code,
            "{call}"
        );
    }
}

#[test]
fn patterns_take_records_classes_and_lists_apart() {
    let src = format!(
        "{POINT}func describe(words: List<String>) -> String {{\n  match words {{\n\
         \x20   [] => \"none\"\n    [\"add\", ...rest] => \"add {{rest}}\"\n    [first, ..._, last] => \"{{first}}..{{last}}\"\n    [only] => only\n  }}\n}}\n\
         print(describe([]))\nprint(describe([\"add\", \"a\", \"b\"]))\nprint(describe([\"x\", \"y\", \"z\"]))\nprint(describe([\"x\"]))\n\
         print(match Point(1, 2) {{ Point(0, _) => \"on axis\", Point(x, y) => \"{{x}},{{y}}\" }})\n\
         print(match (1, (2, 3)) {{ (a, (b, c)) => a + b + c }})"
    );
    assert_eq!(output(&src), "none\nadd [\"a\", \"b\"]\nx..z\nx\n1,2\n6");
}

#[test]
fn a_class_rest_field_matches_like_a_list() {
    let src = format!(
        "{POINT}class Polygon(name: String, ...points: List<Point>)\n\
         let tri = Polygon(\"tri\", (0, 0), (1, 0), (0, 1))\n\
         print(match tri {{ Polygon(_, first, ...rest) => \"{{first.x}} {{rest.length()}}\", Polygon(name) => name }})"
    );
    assert_eq!(output(&src), "0 2");
    let copy = format!(
        "{POINT}class Polygon(name: String, ...points: List<Point>)\nlet a = Polygon(\"a\", (0, 0))\n\
         print((...a, points = [(1, 1), (2, 2)]).points.length())"
    );
    assert_eq!(output(&copy), "2");
}

#[test]
fn exhaustiveness_covers_records_classes_and_lists() {
    let cases = [
        ("match (true, 1) { (true, _) => 1 }", Some("(false, _)")),
        ("match Point(1) { Point(0, _) => 1 }", Some("Point(_, _)")),
        ("match [1] { [] => 1, [x] => x }", Some("[_, _, ...]")),
        ("match [\"a\"] { [\"add\", ...rest] => 1 }", Some("[]")),
        ("match [1] { [] => 1, [_, ..._] => 2 }", None),
        ("match [1] { [x, ...rest] => x, [] => 0 }", None),
        ("match [1] { [] | [_, ..._] => 1 }", None),
    ];
    for (m, missing) in cases {
        assert_eq!(
            missing_case(&format!("{POINT}print({m})")).as_deref(),
            missing,
            "{m}"
        );
    }
}

#[test]
fn a_pattern_with_the_wrong_number_of_fields_is_only_an_error() {
    for src in [
        "print(match (true, true, true) { (true, true) => 1, (false, _) => 2 })",
        "enum S { A(x: Int, y: Int) }\nprint(match S.A(1, 2) { A(x) => 1 })",
    ] {
        assert_eq!(first_error(src), "wrong_arguments", "{src}");
    }
}

#[test]
fn let_var_and_for_destructure_with_patterns_that_cant_fail() {
    assert_eq!(output("let (a, b) = (1, 2)\nprint(a + b)"), "3");
    assert_eq!(
        output("var (a, b) = (1, 2)\na = 5\nb = 6\nprint(a + b)"),
        "11"
    );
    assert_eq!(first_error("let (a, b) = (1, 2)\na = 5"), "assign_to_let");
    assert_eq!(
        output("for (name, n) in [(\"a\", 1), (\"b\", 2)] { print(\"{name}{n}\") }"),
        "a1\nb2"
    );
    for refutable in [
        "let Some(x) = Int.parse(\"1\")",
        "let [x] = [1]",
        "for [x] in [[1]] { }",
    ] {
        assert_eq!(
            first_error(refutable),
            "non_exhaustive_match",
            "{refutable}"
        );
    }
}

#[test]
fn a_record_literal_beside_its_class_is_a_style_warning() {
    assert_eq!(
        warnings(&format!("{POINT}let p: Point = (1, 2)")),
        ["record_beside_class"]
    );
    for elsewhere in [
        "func f(p: Point) { }\nf((1, 2))",
        "func g() -> Point { (1, 2) }",
        "let p = Point(1)\nlet q: Point = (...p, y = 2)",
    ] {
        assert!(
            warnings(&format!("{POINT}{elsewhere}")).is_empty(),
            "{elsewhere}"
        );
    }
}

#[test]
fn a_bad_variant_field_is_an_error_not_a_hang() {
    assert_eq!(
        first_error("enum E {\n  A(ref x: Int)\n}"),
        "unexpected_token"
    );
}

#[test]
fn a_list_type_can_be_written_with_brackets_read_left_to_right() {
    assert_eq!(
        output(
            "class Bag(items: Int[] = [])\nlet m: Int?[] = [1, None]\nlet n: Int[]? = None\nlet g: Int[][] = [[1], []]\nprint(Bag().items)\nprint(m)\nprint(n)\nprint(g)"
        ),
        "[]\n[Some(1), None]\nNone\n[[1], []]"
    );
}

#[test]
fn branches_whose_value_is_unused_may_have_different_types() {
    assert_eq!(
        output(
            "enum E {\n  A\n  B\n}\nfor x in [E.A, E.B] {\n  match x {\n    A => print(\"a\")\n    _ => 5\n  }\n  if x == E.A { 1 } else { \"b\" }\n}"
        ),
        "a"
    );
    assert_eq!(
        first_error("let v = match 1 {\n  1 => \"a\"\n  _ => 5\n}"),
        "branch_type_mismatch"
    );
}

/// Runs `files[0]` as the entry file, the others beside it.
fn run_files(files: &[(&str, &str)], allow_private: bool) -> (Report, Vec<u8>) {
    let mem = MemFiles(
        files
            .iter()
            .map(|(p, s)| (p.to_string(), s.to_string()))
            .collect(),
    );
    let mut out = Vec::new();
    let report = run_program(
        files[0].0,
        &mem,
        allow_private,
        None,
        &mut Cursor::new(Vec::new()),
        &mut out,
    );
    (report, out)
}

fn files_output(files: &[(&str, &str)]) -> String {
    let (report, out) = run_files(files, false);
    finished(report, out, files[0].1)
}

fn files_error(files: &[(&str, &str)]) -> String {
    let (report, _) = run_files(files, false);
    report
        .diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error)
        .map(|d| d.code.to_string())
        .unwrap_or_default()
}

const GEO: (&str, &str) = (
    "geo/point.check",
    "namespace geo\n\nclass Point(x: Int, y: Int)\nfunc origin() -> Point { Point(0, 0) }\nprivate func secret() -> Int { 1 }\nfunc one() -> Int { secret() }",
);
const ART: (&str, &str) = (
    "art/point.check",
    "namespace art\n\nclass Point(name: String)\nfunc origin() -> Point { Point(\"o\") }",
);

#[test]
fn an_imported_name_works_unqualified_until_it_clashes() {
    assert_eq!(
        files_output(&[
            (
                "main.check",
                "import \"geo/\"\nprint(origin())\nprint(one())"
            ),
            GEO
        ]),
        "geo.Point(x = 0, y = 0)\n1"
    );
    assert_eq!(
        files_error(&[
            (
                "main.check",
                "import \"geo/\"\nimport \"art/\"\nprint(origin())"
            ),
            GEO,
            ART
        ]),
        "ambiguous_name"
    );
    assert_eq!(
        files_output(&[
            (
                "main.check",
                "import \"geo/\"\nimport \"art/\"\nlet p: art.Point = art.origin()\nprint(p)\nprint(geo.origin() == geo.Point(0, 0))"
            ),
            GEO,
            ART
        ]),
        "art.Point(name = \"o\")\ntrue"
    );
}

#[test]
fn the_files_own_namespace_wins_a_clash() {
    assert_eq!(
        files_output(&[
            (
                "main.check",
                "import \"geo/\"\nfunc origin() -> Int { 7 }\nprint(origin())"
            ),
            GEO
        ]),
        "7"
    );
}

#[test]
fn a_private_name_is_only_visible_inside_its_unit() {
    let main = ("main.check", "import \"geo/\"\nprint(secret())");
    assert_eq!(files_error(&[main, GEO]), "private_name");
    let main = ("main.check", "import private \"geo/\"\nprint(secret())");
    assert_eq!(files_error(&[main, GEO]), "private_import_in_run");
    let (report, out) = run_files(&[main, GEO], true);
    assert_eq!(finished(report, out, main.1), "1");
}

#[test]
fn a_unit_only_sees_its_own_files_and_the_library() {
    let other = ("other/a.check", "func f() -> Int { one() }");
    let main = ("main.check", "import \"geo/\"\nimport \"other/\"\nprint(1)");
    assert_eq!(files_error(&[main, GEO, other]), "unknown_name");
}

#[test]
fn a_local_named_like_a_namespace_wins_with_a_warning() {
    let main = (
        "main.check",
        "import \"geo/\"\nlet geo = (origin = 5)\nprint(geo.origin)",
    );
    let (report, out) = run_files(&[main, GEO], false);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.to_string() == "shadowed_name")
    );
    assert_eq!(finished(report, out, main.1), "5");
}

#[test]
fn folder_imports_are_shallow_unless_they_end_in_dots() {
    let deep = ("lib/more/b.check", "func b() -> Int { 2 }");
    let top = ("lib/a.check", "func a() -> Int { 1 }");
    let tool = ("lib/tool.check", "print(\"never part of the unit\")");
    assert_eq!(
        files_error(&[
            ("main.check", "import \"lib/\"\nprint(b())"),
            top,
            deep,
            tool
        ]),
        "unknown_name"
    );
    assert_eq!(
        files_output(&[
            ("main.check", "import \"lib/...\"\nprint(a() + b())"),
            top,
            deep,
            tool
        ]),
        "3"
    );
}

#[test]
fn imports_must_name_one_existing_unit() {
    let a = ("lib/a.check", "func a() -> Int { 1 }");
    let entry = ("lib/run.check", "print(1)");
    assert_eq!(
        files_error(&[("main.check", "import \"lib\""), a]),
        "folder_without_slash"
    );
    assert_eq!(
        files_error(&[("main.check", "import \"nope/\""), a]),
        "missing_import"
    );
    assert_eq!(
        files_error(&[("main.check", "import \"lib/run.check\""), a, entry]),
        "imported_entry_file"
    );
    assert_eq!(
        files_error(&[("main.check", "import \"lib/\"\nimport \"lib/a.check\""), a]),
        "overlapping_imports"
    );
}

#[test]
fn a_namespace_line_must_come_first() {
    assert_eq!(
        first_error("func f() {}\nnamespace late"),
        "misplaced_namespace"
    );
}

const COUNTER: &str = "shared class Counter {\n  readonly var count: Int = 0\n  private var step: Int = 1\n  private let log: String[] = []\n}\nimplement Counter {\n  func tick() { this.count += this.step }\n  private func reset() { this.count = 0 }\n}\n";

#[test]
fn a_private_field_or_method_is_only_usable_inside_its_type() {
    assert_eq!(
        output(&format!(
            "{COUNTER}var c = Counter()\nc.tick()\nc.tick()\nprint(c.count)"
        )),
        "2"
    );
    for (code, src) in [
        ("private_member", "let c = Counter()\nprint(c.step)"),
        ("private_member", "var c = Counter()\nc.reset()"),
        ("private_member", "let c = Counter(step = 2)"),
        ("private_member", "let c = (...Counter(), step = 2)"),
    ] {
        assert_eq!(first_error(&format!("{COUNTER}{src}")), code, "{src}");
    }
    assert_eq!(
        first_error("class P {\n  private let x: Int\n}"),
        "private_field_without_default"
    );
}

#[test]
fn a_readonly_var_is_set_at_construction_and_changed_only_by_its_class() {
    assert_eq!(
        output(&format!("{COUNTER}print(Counter(count = 5).count)")),
        "5"
    );
    assert_eq!(output(&format!("{COUNTER}print(Counter(5).count)")), "5");
    for src in [
        "var c = Counter()\nc.count = 3",
        "let c = (...Counter(), count = 2)",
    ] {
        assert_eq!(
            first_error(&format!("{COUNTER}{src}")),
            "readonly_field",
            "{src}"
        );
    }
}

#[test]
fn modifiers_are_ordinary_names_outside_declarations() {
    assert_eq!(
        output("let private = 1\nlet readonly = 2\nprint(private + readonly)"),
        "3"
    );
}

#[test]
fn private_names_in_two_units_dont_clash_but_public_ones_do() {
    let a = (
        "a/a.check",
        "private func helper() -> Int { 1 }\nfunc fromA() -> Int { helper() }",
    );
    let b = (
        "b/b.check",
        "private func helper() -> Int { 2 }\nfunc fromB() -> Int { helper() }",
    );
    let main = (
        "main.check",
        "import \"a/\"\nimport \"b/\"\nprint(fromA() + fromB())",
    );
    assert_eq!(files_output(&[main, a, b]), "3");
    let c = ("c/c.check", "func fromA() -> Int { 9 }");
    let main = ("main.check", "import \"a/\"\nimport \"c/\"\nprint(1)");
    assert_eq!(files_error(&[main, a, c]), "duplicate_name");
}

#[test]
fn a_variant_of_the_files_own_enum_wins_over_an_imported_type() {
    let shapes = ("shapes/s.check", "namespace shapes\n\nclass Circle(r: Int)");
    let main = (
        "main.check",
        "import \"shapes/\"\nenum Shape {\n  Circle(r: Int)\n  Dot\n}\nlet s: Shape = Circle(2)\nmatch s {\n  Circle(r) => print(r)\n  Dot => print(0)\n}\nprint(shapes.Circle(3).r)",
    );
    assert_eq!(files_output(&[main, shapes]), "2\n3");
}

#[test]
fn a_class_pattern_can_be_qualified_by_its_namespace() {
    let main = (
        "main.check",
        "import \"geo/\"\nimport \"art/\"\nmatch geo.origin() {\n  geo.Point(x, y) => print(x + y)\n}",
    );
    assert_eq!(files_output(&[main, GEO, ART]), "0");
    let main = (
        "main.check",
        "import \"geo/\"\nimport \"art/\"\nmatch geo.origin() {\n  Point(x, y) => print(x + y)\n}",
    );
    assert_eq!(files_error(&[main, GEO, ART]), "ambiguous_name");
}

#[test]
fn a_private_const_is_only_readable_inside_its_type() {
    let src = "class P {\n  let x: Int = 1\n  private const secret: Int = 42\n}\n";
    assert_eq!(
        first_error(&format!("{src}print(P.secret)")),
        "private_member"
    );
}

#[test]
fn field_modifiers_are_errors_elsewhere() {
    for src in [
        "func f(private var x: Int) -> Int { x }",
        "class P(x: Int)\nprivate implement P {\n  func f() {}\n}",
    ] {
        assert_eq!(first_error(src), "unexpected_token", "{src}");
    }
    assert_eq!(
        first_error("class P {\n  readonly let x: Int = 1\n}"),
        "readonly_let"
    );
}

#[test]
fn changing_a_readonly_list_from_outside_is_a_readonly_error() {
    let src =
        "shared class Bag {\n  readonly var items: Int[] = []\n}\nlet b = Bag()\nb.items.push(1)";
    assert_eq!(first_error(src), "readonly_field");
}

#[test]
fn an_entry_file_cant_import_itself() {
    assert_eq!(
        files_error(&[("main.check", "import \"main.check\"\nprint(1)")]),
        "imported_entry_file"
    );
}

#[test]
fn library_files_dont_warn_about_a_users_namespace() {
    let text = (
        "text/t.check",
        "namespace text\n\nfunc hi() -> String { \"hi\" }",
    );
    let (report, _) = run_files(
        &[("main.check", "import \"text/\"\nprint(hi())"), text],
        false,
    );
    assert!(report.diagnostics.is_empty());
}

const BLOCK: &str = "enum Sound {\n  Stone\n  Wood\n}\nclass BlockDef(hardness: Float, sound: Sound = Sound.Wood, drops: String[] = [])\n";

#[test]
fn a_data_file_is_a_const_named_after_the_file() {
    let settings = ("game/settings.con", "volume = 0.8\nshowFps = true");
    let stone = (
        "game/stone.con",
        "BlockDef(\n  hardness = 1.5\n  sound = Stone\n)",
    );
    let code = ("game/blocks.check", BLOCK);
    let main = (
        "main.check",
        "import \"game/\"\nprint(settings.volume)\nprint(stone)",
    );
    assert_eq!(
        files_output(&[main, settings, stone, code]),
        "0.8\nBlockDef(hardness = 1.5, sound = Stone, drops = [])"
    );
}

#[test]
fn a_con_file_holds_only_literals() {
    let code = (
        "game/blocks.check",
        "func half(x: Float) -> Float { x / 2.0 }",
    );
    for value in ["half(3.0)", "half", "[1 + 2]"] {
        let data = ("game/bad.con", value);
        let main = ("main.check", "import \"game/\"\nprint(1)");
        assert_eq!(
            files_error(&[main, data, code]),
            "code_in_pure_data",
            "{value}"
        );
    }
    let data = ("game/ok.con", "[(a = -1, b = 2.5, c = \"x\", d = true)]");
    let main = ("main.check", "import \"game/\"\nprint(ok)");
    assert_eq!(
        files_output(&[main, data, code]),
        "[(a = -1, b = 2.5, c = \"x\", d = true)]"
    );
}

#[test]
fn a_conx_file_can_compute_its_value_from_its_unit() {
    let code = (
        "game/blocks.check",
        "func half(x: Float) -> Float { x / 2.0 }",
    );
    let base = ("game/base.con", "hardness = 3.0");
    let soft = ("game/soft.conx", "hardness = half(base.hardness)");
    let main = ("main.check", "import \"game/\"\nprint(soft.hardness)");
    assert_eq!(files_output(&[main, code, base, soft]), "1.5");
}

#[test]
fn a_units_cml_file_is_checked_against_its_classes() {
    let code = (
        "ui/ui.check",
        "interface Element {}
class Text: Element {
  let text: String
  let size: Int = 16
}
class Panel: Element {
  let children: Element[] = []
}",
    );
    let menu = (
        "ui/menu.cml",
        "<Panel>\n  <Text>Play</Text>\n  <Text size=32>Quit</Text>\n</Panel>",
    );
    let main = ("main.check", "import \"ui/\"\nprint(menu)");
    assert_eq!(
        files_output(&[main, code, menu]),
        "Panel(children = [Text(text = \"Play\", size = 16), Text(text = \"Quit\", size = 32)])"
    );
    let bad = (
        "ui/menu.cml",
        "<Panel><Text size=\"big\">Play</Text></Panel>",
    );
    assert_eq!(files_error(&[main, code, bad]), "type_mismatch");
}

#[test]
fn a_cmlx_file_computes_its_values_from_its_unit() {
    let code = (
        "ui/ui.check",
        "class Text(text: String, size: Int = 16)\nfunc big() -> Int { 32 }",
    );
    let title = (
        "ui/title.cmlx",
        "<Text size={big()}>{big() div 2} apples</Text>",
    );
    let main = (
        "main.check",
        "import \"ui/\"\nprint(\"{title.text} {title.size}\")",
    );
    assert_eq!(files_output(&[main, code, title]), "16 apples 32");
}

#[test]
fn a_program_makes_a_component_like_any_class() {
    let code = (
        "ui/ui.check",
        "interface Element {}\nclass Text(text: String): Element\nclass Box(children: Element[]): Element",
    );
    let row = (
        "ui/Row.cmlx",
        "<Script>class Row: Element {\n  let title: String\n  let children: Element[] = []\n}</Script>\n<Box><Text>{title}</Text>{children}</Box>",
    );
    let main = (
        "main.check",
        "import \"ui/\"\nlet row = Row(title = \"hi\")\nprint(row.title)",
    );
    assert_eq!(files_output(&[main, code, row]), "hi");
}

#[test]
fn data_values_cant_depend_on_each_other_in_a_loop() {
    let code = ("game/blocks.check", "func f() -> Int { a }");
    let a = ("game/a.conx", "b + 1");
    let b = ("game/b.conx", "a + 1");
    let main = ("main.check", "import \"game/\"\nprint(1)");
    assert_eq!(files_error(&[main, code, a, b]), "const_cycle");
    let c = ("game/c.conx", "f() + 1");
    let a = ("game/a.conx", "c + 1");
    let (report, _) = run_files(&[main, code, a, c], false);
    assert!(
        matches!(report.outcome, Outcome::CheckFailed),
        "a cycle through a call"
    );
}

#[test]
fn data_files_need_valid_names_and_code_beside_them() {
    let code = ("game/blocks.check", "func f() -> Int { 1 }");
    let main = ("main.check", "import \"game/\"\nprint(1)");
    for name in ["game/my-file.con", "game/class.con", "game/Ok.con"] {
        assert_eq!(
            files_error(&[main, code, (name, "1")]),
            "bad_data_name",
            "{name}"
        );
    }
    let only_data = ("blocks/stone.con", "1");
    let main = ("main.check", "import \"blocks/\"\nprint(1)");
    assert_eq!(files_error(&[main, only_data]), "data_folder");
    let main = ("main.check", "import \"blocks/stone.con\"\nprint(stone)");
    assert_eq!(files_output(&[main, only_data]), "1");
}

#[test]
fn a_data_file_can_be_imported_from_another_namespace() {
    let data = ("conf/settings.con", "namespace conf\n\nvolume = 3");
    let main = (
        "main.check",
        "import \"conf/settings.con\"\nprint(conf.settings.volume)\nprint(settings.volume)",
    );
    assert_eq!(files_output(&[main, data]), "3\n3");
}

const GAME_MANIFEST: (&str, &str) = (
    "game/package.con",
    "namespace game\n\nversion = \"0.1.0\"\nentry = \"main.check\"\nimports = [\"src/\", \"../vectors/\"]",
);
const VECTORS: (&str, &str) = (
    "vectors/vec.check",
    "namespace vectors\n\nclass Vec(x: Int, y: Int)\nfunc add(a: Vec, b: Vec) -> Vec { Vec(a.x + b.x, a.y + b.y) }",
);

#[test]
fn a_manifest_names_the_namespace_and_the_units_its_code_sees() {
    let src = (
        "game/src/play.check",
        "func start() -> vectors.Vec { add(Vec(1, 2), Vec(3, 4)) }\nprivate func secret() -> Int { 1 }",
    );
    let main = (
        "main.check",
        "import \"game/package.con\"\nprint(game.start())\nprint(game.package.version)",
    );
    assert_eq!(
        files_output(&[main, GAME_MANIFEST, src, VECTORS]),
        "vectors.Vec(x = 4, y = 6)\n0.1.0"
    );
    let main = ("main.check", "import \"game/package.con\"\nprint(secret())");
    assert_eq!(
        files_error(&[main, GAME_MANIFEST, src, VECTORS]),
        "private_name"
    );
}

#[test]
fn a_folder_import_passes_on_its_manifests_imports() {
    let lib = ("game/play.check", "func start() -> Int { 1 }");
    let manifest = (
        "game/package.con",
        "namespace game\n\nimports = [\"../vectors/\"]",
    );
    let main = (
        "main.check",
        "import \"game/\"\nprint(add(Vec(1, 1), Vec(2, 2)).x)\nprint(start())",
    );
    assert_eq!(files_output(&[main, manifest, lib, VECTORS]), "3\n1");
    let other = ("other/v.check", "namespace other\n\nclass Vec(z: Int)");
    let main = (
        "main.check",
        "import \"game/\"\nimport \"other/\"\nprint(Vec(1))",
    );
    let (report, _) = run_files(&[main, manifest, lib, VECTORS, other], false);
    let clash = report
        .diagnostics
        .iter()
        .find(|d| d.code.to_string() == "ambiguous_name")
        .expect("a clash");
    assert_eq!(
        clash.detail.as_deref(),
        Some("other.Vec, vectors.Vec (via game/)")
    );
}

#[test]
fn a_package_namespace_rules_its_files() {
    let manifest = ("game/package.con", "namespace game");
    let main = ("main.check", "import \"game/\"\nprint(game.f())");
    assert_eq!(
        files_output(&[main, manifest, ("game/a.check", "func f() -> Int { 1 }")]),
        "1"
    );
    assert_eq!(
        files_error(&[
            main,
            manifest,
            ("game/a.check", "namespace other\n\nfunc f() -> Int { 1 }")
        ]),
        "namespace_outside_package"
    );
    let (report, _) = run_files(
        &[
            main,
            manifest,
            ("game/a.check", "namespace game\n\nfunc f() -> Int { 1 }"),
        ],
        false,
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.to_string() == "repeated_namespace")
    );
}

#[test]
fn manifests_are_checked_as_packages() {
    let main = ("main.check", "import \"game/\"\nprint(1)");
    let code = ("game/a.check", "func f() -> Int { 1 }");
    for (manifest, expected) in [
        ("imports = 3", "type_mismatch"),
        ("imprts = [\"x/\"]", "unknown_argument"),
        ("imports = [1]", "type_mismatch"),
    ] {
        let m = ("game/package.con", manifest);
        assert_eq!(files_error(&[main, m, code]), expected, "{manifest}");
    }
    let m = ("game/package.con", "hostImport = \"check:playground\"");
    assert_eq!(files_error(&[main, m, code]), "unknown_host");
    let m = ("game/package.con", "imports = [\"../nope/\"]");
    assert_eq!(files_error(&[main, m, code]), "missing_import");
}

#[test]
fn units_load_once_and_cant_import_each_other_in_a_loop() {
    let a = ("a/package.con", "namespace a\n\nimports = [\"../b/\"]");
    let b = ("b/package.con", "namespace b\n\nimports = [\"../a/\"]");
    let code_a = ("a/a.check", "func fa() -> Int { 1 }");
    let code_b = ("b/b.check", "func fb() -> Int { 2 }");
    let main = ("main.check", "import \"a/\"\nprint(1)");
    assert_eq!(files_error(&[main, a, b, code_a, code_b]), "import_cycle");
    let c = ("c/package.con", "namespace c\n\nimports = [\"../d/\"]");
    let code_c = ("c/c.check", "func fc() -> Int { d.fd() }");
    let d = ("d/d.check", "namespace d\n\nfunc fd() -> Int { 4 }");
    let main = (
        "main.check",
        "import \"c/\"\nimport \"d/\"\nprint(fc() + fd())",
    );
    assert_eq!(files_output(&[main, c, code_c, d]), "8");
}

#[test]
fn packages_without_a_namespace_keep_their_package_const_to_themselves() {
    let a = ("a/package.con", "version = \"1\"");
    let b = ("b/package.con", "version = \"2\"");
    let main = (
        "main.check",
        "import \"a/\"\nimport \"b/\"\nprint(fa() + fb())",
    );
    let code_a = ("a/a.check", "func fa() -> String { package.version }");
    let code_b = ("b/b.check", "func fb() -> String { package.version }");
    assert_eq!(files_output(&[main, a, b, code_a, code_b]), "12");
}

#[test]
fn only_path_and_built_in_imports_are_supported() {
    let main = ("main.check", "import \"pkg:geometry@1.2\"\nprint(1)");
    assert_eq!(files_error(&[main]), "unsupported_import");
    let main = (
        "main.check",
        "import \"check:std\"\nimport \"check:cli\"\nprint(1)",
    );
    assert_eq!(files_output(&[main]), "1");
    let main = ("main.check", "import \"check:http\"\nprint(1)");
    assert_eq!(files_error(&[main]), "missing_import");
    let main = ("main.check", "import host \"check:cli\"\nprint(1)");
    assert_eq!(files_output(&[main]), "1");
    let main = ("main.check", "import host \"check:playground\"\nprint(1)");
    assert_eq!(files_error(&[main]), "unknown_host");
}

#[test]
fn deep_imports_skip_subfolders_with_their_own_manifest() {
    let top = ("lib/a.check", "func a() -> Int { 1 }");
    let sub = ("lib/inner/b.check", "func b() -> Int { 2 }");
    let manifest = ("lib/inner/package.con", "namespace inner");
    let main = ("main.check", "import \"lib/...\"\nprint(b())");
    assert_eq!(files_error(&[main, top, sub, manifest]), "unknown_name");
}

#[test]
fn a_folder_runs_its_manifests_entry_file() {
    let mem = |files: &[(&str, &str)]| {
        MemFiles(
            files
                .iter()
                .map(|(p, s)| (p.to_string(), s.to_string()))
                .collect(),
        )
    };
    let ok = mem(&[
        ("game/package.con", "entry = \"main.check\""),
        ("game/main.check", "print(1)"),
    ]);
    assert_eq!(entry_of("game", &ok), Ok("game/main.check".to_string()));
    let no_entry = mem(&[("game/package.con", "version = \"1\"")]);
    assert_eq!(
        entry_of("game/", &no_entry).map_err(|c| c.to_string()),
        Err("no_entry".to_string())
    );
    let missing = mem(&[("game/package.con", "entry = \"run.check\"")]);
    assert_eq!(
        entry_of("game/", &missing).map_err(|c| c.to_string()),
        Err("missing_entry".to_string())
    );
}

#[test]
fn a_manifest_at_the_root_can_list_its_own_folder() {
    let manifest = (
        "package.con",
        "entry = \"main.check\"\nimports = [\"./\", \"src/\"]",
    );
    let main = ("main.check", "import \"package.con\"\nprint(f() + g())");
    let top = ("a.check", "func f() -> Int { 1 }");
    let src = ("src/b.check", "func g() -> Int { 2 }");
    assert_eq!(files_output(&[main, manifest, top, src]), "3");
}

#[test]
fn a_listed_sub_package_manifest_is_its_own_unit() {
    let game = (
        "game/package.con",
        "namespace game\n\nimports = [\"tools/package.con\"]",
    );
    let tools = (
        "game/tools/package.con",
        "namespace tools\n\nimports = [\"./\"]",
    );
    let t = ("game/tools/t.check", "func t() -> Int { 1 }");
    let main = ("main.check", "import \"game/\"\nprint(t())");
    assert_eq!(files_output(&[main, game, tools, t]), "1");
}

#[test]
fn a_data_file_and_a_function_cant_share_a_name_in_either_order() {
    let main = ("main.check", "import \"game/\"\nprint(1)");
    let data = ("game/a.con", "1");
    let func = ("game/b.check", "func a() -> Int { 2 }");
    assert_eq!(files_error(&[main, data, func]), "duplicate_name");
    let data = ("game/z.con", "1");
    let func = ("game/b.check", "func z() -> Int { 2 }");
    assert_eq!(files_error(&[main, data, func]), "duplicate_name");
}

#[test]
fn a_types_own_const_wins_over_a_data_file_inside_the_type() {
    let data = ("game/max.con", "\"data\"");
    let code = (
        "game/b.check",
        "class Foo {\n  let x: Int = 0\n  const max = 5\n  const twice = max * 2\n}",
    );
    let main = (
        "main.check",
        "import \"game/\"\nprint(Foo.twice)\nprint(max)",
    );
    assert_eq!(files_output(&[main, data, code]), "10\ndata");
}

#[test]
fn a_con_file_cant_call_a_static_method() {
    let code = (
        "game/b.check",
        "class Item(n: Int)\nimplement Item {\n  static func make() -> Item { Item(1) }\n}",
    );
    let data = ("game/x.con", "Item.make()");
    let main = ("main.check", "import \"game/\"\nprint(1)");
    assert_eq!(files_error(&[main, code, data]), "code_in_pure_data");
}

#[test]
fn failing_data_values_are_reported_in_load_order() {
    let b = ("x/b.conx", "1 div zero");
    let a = ("y/a.conx", "try Int.parse(none)");
    let x = ("x/x.check", "const zero = 0");
    let y = ("y/y.check", "const none = \"\"");
    let main = ("main.check", "import \"x/\"\nimport \"y/\"\nprint(1)");
    let errors = const_errors(&[main, b, a, x, y]);
    let codes: Vec<&str> = errors.iter().map(|(code, ..)| &**code).collect();
    assert_eq!(codes, ["division_by_zero", "data_try_failed"]);
}

#[test]
fn import_host_is_written_once_and_only_without_a_manifest() {
    let twice = (
        "main.check",
        "import host \"check:cli\"\nimport host \"check:cli\"\nprint(1)",
    );
    assert_eq!(files_error(&[twice]), "misplaced_host_import");
    let main = ("game/main.check", "import host \"check:cli\"\nprint(1)");
    let manifest = ("game/package.con", "entry = \"main.check\"");
    assert_eq!(files_error(&[main, manifest]), "misplaced_host_import");
}

#[test]
fn running_a_folder_needs_a_manifest() {
    let files = MemFiles([("game/main.check".to_string(), "print(1)".to_string())].into());
    assert_eq!(
        entry_of("game", &files).map_err(|c| c.to_string()),
        Err("missing_manifest".to_string())
    );
}

const SHAPE_INTERFACE: &str = "interface Shape {
  func area() -> Float
  func describe() -> String { \"area {this.area()}\" }
}
class Circle: Shape {
  let r: Float
  func area() -> Float { 3.0 * this.r * this.r }
}
class Square(side: Float)
implement Shape for Square {
  func area() -> Float { this.side * this.side }
  func describe() -> String { \"square\" }
}
";

fn shapes_output(src: &str) -> String {
    output(&format!("{SHAPE_INTERFACE}{src}"))
}

fn shapes_error(src: &str) -> String {
    first_error(&format!("{SHAPE_INTERFACE}{src}"))
}

#[test]
fn a_generic_function_infers_its_type_from_the_arguments_or_the_expected_type() {
    let src = "func first<T>(xs: T[]) -> T? { if xs.isEmpty() { None } else { xs[0] } }
func none<T>() -> T? { None }
print(first([\"a\", \"b\"]))
let n: Int? = none()
print(n ?? 7)";
    assert_eq!(output(src), "Some(\"a\")\n7");
    assert_eq!(
        first_error("func empty<T>() -> T[] { [] }\nlet e = empty()"),
        "type_needed"
    );
}

#[test]
fn a_generic_class_and_enum_work_through_construction_fields_methods_and_patterns() {
    let src = "class Box<T>(value: T)
implement Box<T> { func get() -> T { this.value } }
implement Box<Int> { func doubled() -> Int { this.value * 2 } }
enum Tree<T> {
  Leaf
  Node(Tree<T>, T, Tree<T>)
}
func size<T>(t: Tree<T>) -> Int {
  match t {
    Leaf => 0
    Node(l, _, r) => size(l) + 1 + size(r)
  }
}
let b = Box(Box(4))
print(b.value.get())
print(Box(5).doubled())
let Box(inner) = Box(\"hi\")
print(inner)
let boxes: Box<Int>[] = [Box(1), Box(2)]
print(boxes.map(func(x) => x.get()))
let t: Tree<String> = Node(Leaf, \"a\", Node(Leaf, \"b\", Leaf))
print(size(t))";
    assert_eq!(output(src), "4\n10\nhi\n[1, 2]\n2");
    let added = "class Box<T>(value: T)\nimplement Box<Int> { func doubled() -> Int { 2 } }\n";
    assert_eq!(
        first_error(&format!("{added}print(Box(\"a\").doubled())")),
        "unknown_method"
    );
    assert_eq!(
        first_error("class Box<T>(value: T)\nlet b: Box = Box(1)"),
        "wrong_type_arguments"
    );
}

#[test]
fn a_type_argument_must_implement_every_interface_its_parameter_names() {
    let src = "func show<T: Shape + Printable>(x: T) -> String { \"{x.toString()} {x.area()}\" }
class Dot: Shape + Printable {
  let r: Float
  func area() -> Float { 0.0 }
  func toString() -> String { \"dot\" }
}
print(show(Dot(1.0)))";
    assert_eq!(shapes_output(src), "dot 0.0");
    assert_eq!(
        shapes_error(
            "func show<T: Shape + Printable>(x: T) -> Float { x.area() }\nshow(Circle(1.0))"
        ),
        "unmet_constraint"
    );
    assert_eq!(
        first_error("func f<T>(x: T) -> Int { x.size() }"),
        "unknown_method"
    );
    assert_eq!(
        first_error("func f<T>(x: T) -> Int { T.zero() }"),
        "unknown_name"
    );
}

#[test]
fn an_interface_type_holds_different_classes_and_calls_each_ones_method() {
    let src = "let shapes: Shape[] = [Circle(1.0), Square(2.0)]
for s in shapes { print(s.describe()) }
func total(xs: Shape[]) -> Float {
  var sum = 0.0
  for x in xs { sum += x.area() }
  sum
}
let circles = [Circle(1.0), Circle(1.0)]
print(total(circles))";
    assert_eq!(shapes_output(src), "area 3.0\nsquare\n6.0");
    assert_eq!(
        shapes_error("let xs = [Circle(1.0), Square(2.0)]"),
        "list_needs_type"
    );
}

#[test]
fn a_callee_changing_an_interface_list_leaves_the_callers_list_alone() {
    let src = "func grow(var xs: Shape[]) -> Int {
  xs.push(Square(1.0))
  xs.length()
}
let circles = [Circle(1.0)]
print(grow(circles))
print(circles.length())";
    assert_eq!(shapes_output(src), "2\n1");
}

#[test]
fn an_interface_can_require_fields_that_its_defaults_use() {
    let src = "interface Named {
  let name: String
  func greet() -> String { \"hi {this.name}\" }
}
class Player: Named { let name: String }
func hello(n: Named) -> String { n.name }
print(Player(\"ana\").greet())
print(hello(Player(\"bo\")))";
    assert_eq!(output(src), "hi ana\nbo");
    let named = "interface Named { let name: String }\n";
    assert_eq!(
        first_error(&format!("{named}enum E: Named {{ A }}")),
        "field_requirement_needs_class"
    );
    assert_eq!(
        first_error(&format!(
            "{named}class P: Named {{ private let name: String = \"x\" }}"
        )),
        "missing_implementation"
    );
}

#[test]
fn a_type_must_provide_what_its_interfaces_require_with_matching_types() {
    assert_eq!(
        shapes_error("class Blob: Shape { let r: Float }"),
        "missing_implementation"
    );
    assert_eq!(
        shapes_error("class Blob: Shape {\n  let r: Int\n  func area() -> Int { this.r }\n}"),
        "wrong_implementation"
    );
    assert_eq!(
        first_error("class A(x: Int)\nclass B: A { let y: Int }"),
        "not_an_interface"
    );
    assert_eq!(
        shapes_error("interface Round: Shape {}\nimplement Shape for Round {}"),
        "unknown_name"
    );
}

#[test]
fn two_parents_defaults_conflict_until_the_type_overrides_them() {
    let parents = "interface A { func hi() -> String { \"a\" } }
interface B { func hi() -> String { \"b\" } }
";
    assert_eq!(
        first_error(&format!("{parents}class C: A + B {{ let x: Int }}")),
        "conflicting_defaults"
    );
    let src = format!(
        "{parents}class C: A + B {{\n  let x: Int\n  func hi() -> String {{ \"c\" }}\n}}\nprint(C(1).hi())"
    );
    assert_eq!(output(&src), "c");
}

#[test]
fn a_built_in_type_can_implement_an_interface() {
    let src = "implement Shape for Int { func area() -> Float { this.toFloat() } }
let shapes: Shape[] = [3, Circle(1.0)]
for s in shapes { print(s.describe()) }";
    assert_eq!(shapes_output(src), "area 3.0\narea 3.0");
}

#[test]
fn an_interface_is_implemented_only_for_a_whole_generic_type() {
    let src = "class Box<T>(v: T)
implement Shape for Box<T> { func area() -> Float { 1.5 } }
let shapes: Shape[] = [Box(1), Box(\"a\")]
for s in shapes { print(s.area()) }";
    assert_eq!(shapes_output(src), "1.5\n1.5");
    assert_eq!(
        shapes_error(
            "class Box<T>(v: T)\nimplement Shape for Box<Int> { func area() -> Float { 1.0 } }"
        ),
        "implement_for_specific_arguments"
    );
}

#[test]
fn printable_values_print_and_interpolate_through_to_string() {
    let src = "class P: Printable {
  let n: Int
  func toString() -> String { \"P{this.n}\" }
}
print(P(1))
print(\"got {P(2)}\")
print([P(3), P(4)])
let m: P? = Some(P(5))
print(m)";
    assert_eq!(output(src), "P1\ngot P2\n[P3, P4]\nSome(P5)");
}

#[test]
fn eq_lets_a_shared_class_or_a_t_use_double_equals() {
    let src = "shared class Q: Eq { let x: Int }
func same<T: Eq>(a: T, b: T) -> Bool { a == b }
print(Q(1) == Q(1))
print(Q(1) == Q(2))
print(same(Q(3), Q(3)))
print(same(\"a\", \"b\"))";
    assert_eq!(output(src), "true\nfalse\ntrue\nfalse");
    assert_eq!(
        first_error("shared class P { let x: Int }\nprint(P(1) == P(1))"),
        "invalid_operand_types"
    );
    assert_eq!(
        first_error("func f<T>(a: T, b: T) -> Bool { a == b }"),
        "invalid_operand_types"
    );
    assert_eq!(
        first_error(
            "shared class P { let x: Int }\nfunc f<T: Eq>(a: T) -> Bool { a == a }\nf(P(1))"
        ),
        "unmet_constraint"
    );
}

#[test]
fn maybe_and_result_are_generic_enums_from_the_standard_library() {
    let src = "func orDefault<T>(x: T?, d: T) -> T { x ?? d }
implement Maybe<T> { func isSet() -> Bool { this is Some(_) } }
func double(n: Int) -> Result<Int, String> {
  if n < 5 { Ok(n * 2) } else { Err(\"too big\") }
}
print(orDefault(None, 3))
let m: Int? = Some(4)
print(m.isSet())
for n in [4, 5] {
  match double(n) {
    Ok(v) => print(\"ok {v}\")
    Err(e) => print(\"err {e}\")
  }
}";
    assert_eq!(output(src), "3\ntrue\nok 8\nerr too big");
}

#[test]
fn one_interface_implemented_for_one_type_in_two_units_is_an_error() {
    let other = (
        "other/impl.check",
        "namespace other\n\nimplement Printable for vectors.Vec { func toString() -> String { \"a\" } }",
    );
    let manifest = (
        "other/package.con",
        "namespace other\n\nimports = [\"../vectors/\"]",
    );
    let main = (
        "main.check",
        "import \"other/\"\nimport \"vectors/\"\nimplement Printable for Vec { func toString() -> String { \"b\" } }",
    );
    assert_eq!(
        files_error(&[main, manifest, other, VECTORS]),
        "duplicate_name"
    );
}

#[test]
fn any_method_or_field_default_can_call_an_interface_default() {
    let src = "interface Named {
  func id() -> String
  func label() -> String { \"<{this.id()}>\" }
}
class A: Named {
  func id() -> String { \"a\" }
  func shown() -> String { this.label() }
}
class Holder { let text: String = A().label() }
print(A().shown())
print(Holder().text)";
    assert_eq!(output(src), "<a>\n<a>");
}

#[test]
fn an_implement_can_name_the_types_parameters_its_own_way() {
    let src = "interface Container<E> { func get() -> E }
class Box<T> { let v: T }
implement Container<U> for Box<U> { func get() -> U { this.v } }
func unwrap(c: Container<Int>) -> Int { c.get() }
print(unwrap(Box(3)))";
    assert_eq!(output(src), "3");
    let twice = "interface Container<E> { func get() -> E }
class Box<T>: Container<T> {
  let v: T
  func get() -> T { this.v }
}
implement Container<U> for Box<U> {}";
    assert_eq!(first_error(twice), "duplicate_name");
}

#[test]
fn methods_added_for_different_type_arguments_can_share_a_name() {
    let src = "class Box<T>(v: T)
implement Box<T> { func describe() -> String { \"any\" } }
implement Box<Int> { func describe() -> String { \"int {this.v}\" } }
implement Box<String> { func describe() -> String { \"text {this.v}\" } }
print(Box(1).describe())
print(Box(\"a\").describe())
print(Box(true).describe())";
    assert_eq!(output(src), "int 1\ntext a\nany");
}

#[test]
fn double_equals_looks_through_nested_generics_for_shared_classes() {
    let src = "shared class Node { let x: Int }\nclass Box<T>(v: T)\nlet n = Node(1)\n";
    assert_eq!(
        first_error(&format!("{src}print(Box(Box(n)) == Box(Box(n)))")),
        "invalid_operand_types"
    );
}

#[test]
fn eq_objects_that_reach_themselves_compare_without_looping() {
    let src = "shared class Node: Eq {
  let id: Int
  var next: Node? = None
}
let a = Node(1)
let b = Node(1)
a.next = Some(a)
b.next = Some(b)
print(a == b)
print(a == Node(1))";
    assert_eq!(output(src), "true\nfalse");
}

#[test]
fn a_declared_maybe_list_can_hold_different_classes() {
    assert_eq!(
        shapes_output("let xs: Shape[]? = [Circle(1.0), Square(2.0)]\nprint((xs ?? []).length())"),
        "2"
    );
}

#[test]
fn an_interface_field_has_only_a_name_and_a_type() {
    assert_eq!(
        first_error("interface Named { let name: String = \"x\" }"),
        "interface_field_extras"
    );
    assert_eq!(
        first_error("interface Named { private let name: String }"),
        "interface_field_extras"
    );
}

#[test]
fn printable_values_print_through_to_string_inside_other_values() {
    let src = "class P: Printable {
  let n: Int
  func toString() -> String { \"P{this.n}\" }
}
class Box(v: P)
enum E { Has(P) }
print(Box(P(1)))
print(E.Has(P(2)))
print((a = P(3), b = \"s\"))";
    assert_eq!(output(src), "Box(v = P1)\nHas(P2)\n(a = P3, b = \"s\")");
}

const AGES: &str = "var ages = [\"ana\" = 31, \"bo\" = 27]\n";

#[test]
fn a_map_literal_prints_compares_and_copies_like_a_value() {
    let src = format!(
        "{AGES}let copy = ages\nages[\"cy\"] = 40\nprint(copy)\nprint(ages)\nlet none: Map<String, Int> = [=]\nprint(none)\nprint([\"a\" = 1, \"b\" = 2] == [\"b\" = 2, \"a\" = 1])"
    );
    assert_eq!(
        output(&src),
        "[\"ana\" = 31, \"bo\" = 27]\n[\"ana\" = 31, \"bo\" = 27, \"cy\" = 40]\n[=]\ntrue"
    );
    let unused = "var m = [=]\nprint(m)\nvar s = Set([])\nprint(s)";
    assert_eq!(output(unused), "[=]\nSet([])");
}

#[test]
fn a_map_key_can_be_any_expression() {
    let src = "func f(i: Int) => i\nlet a = 1\nprint([f(1) = \"f\", (a + 1) = \"sum\"])\nprint([(a == 2) = \"no\"])";
    assert_eq!(output(src), "[1 = \"f\", 2 = \"sum\"]\n[false = \"no\"]");
}

#[test]
fn map_lookups_writes_and_removals_keep_insertion_order() {
    let src = format!(
        "{AGES}print(ages[\"cy\"])\nages[\"ana\"] = 32\nlet bo = \"bo\"\nif ages.contains(bo) {{ ages[bo] += 1 }}\nprint(ages.remove(\"ana\"))\nages[\"ana\"] = 1\nprint(ages.keys())\nprint(ages.values())\nprint(\"{{ages.length()}} {{ages.isEmpty()}} {{ages.contains(\"bo\")}}\")"
    );
    assert_eq!(
        output(&src),
        "None\nSome(32)\n[\"bo\", \"ana\"]\n[28, 1]\n2 false true"
    );
    assert_eq!(
        first_error(&format!("{AGES}ages[\"cy\"] += 1")),
        "compound_on_missing_index"
    );
}

#[test]
fn contains_narrows_a_lookup_while_neither_map_nor_key_changes() {
    let narrowed = format!("{AGES}let k = \"bo\"\nif ages.contains(k) {{ print(ages[k] + 1) }}");
    assert_eq!(output(&narrowed), "28");
    let key_changes = format!(
        "{AGES}var k = \"bo\"\nif ages.contains(k) {{\n    k = \"zz\"\n    print(ages[k] + 1)\n}}"
    );
    assert_eq!(first_error(&key_changes), "invalid_operand_types");
    let map_changes = format!(
        "{AGES}let k = \"bo\"\nif ages.contains(k) {{\n    ages.remove(k)\n    print(ages[k] + 1)\n}}"
    );
    assert_eq!(first_error(&map_changes), "invalid_operand_types");
    for shadowed in [
        "if true { let k = \"zz\"\n print(ages[k] + 1) }",
        "for k in [\"zz\"] { print(ages[k] + 1) }",
    ] {
        let src = format!("{AGES}let k = \"bo\"\nif ages.contains(k) {{ {shadowed} }}");
        assert_eq!(first_error(&src), "invalid_operand_types");
    }
}

#[test]
fn for_walks_maps_sets_and_enumerated_lists_in_order() {
    let src = format!(
        "{AGES}for (name, age) in ages {{ print(\"{{name}} {{age}}\") }}\nfor t in Set([\"b\", \"a\", \"b\"]) {{ print(t) }}\nfor (i, x) in [\"x\", \"y\"].enumerate() {{ print(\"{{i}} {{x}}\") }}"
    );
    assert_eq!(output(&src), "ana 31\nbo 27\nb\na\n0 x\n1 y");
}

#[test]
fn a_set_keeps_one_of_each_item() {
    let src = "var tags = Set([\"red\", \"blue\", \"red\"])\ntags.add(\"green\")\ntags.add(\"red\")\nprint(tags)\nprint(tags.remove(\"blue\"))\nprint(tags.remove(\"blue\"))\nprint(\"{tags.contains(\"red\")} {tags.length()} {tags.isEmpty()}\")";
    assert_eq!(
        output(src),
        "Set([\"red\", \"blue\", \"green\"])\ntrue\nfalse\ntrue 2 false"
    );
}

#[test]
fn maps_and_sets_work_as_parameters_fields_and_type_names() {
    let src = "class Inv(items: Map<String, Int>, tags: Set<String>)\nfunc total(m: Map<String, Int>) -> Int {\n    var t = 0\n    for (_, v) in m { t += v }\n    t\n}\nlet inv = Inv([\"a\" = 2, \"b\" = 3], Set([]))\nprint(total(inv.items))\nprint(inv)";
    assert_eq!(
        output(src),
        "5\nInv(items = [\"a\" = 2, \"b\" = 3], tags = Set([]))"
    );
    assert_eq!(first_error("class Set {}"), "redefined_builtin");
}

#[test]
fn map_keys_and_set_items_need_exact_equality() {
    assert_eq!(first_error("let m = [1.5 = \"a\"]"), "invalid_key_type");
    assert_eq!(
        first_error("let m: Map<Float, Int> = [=]"),
        "invalid_key_type"
    );
    assert_eq!(
        first_error("shared class R { var n = 0 }\nlet s = Set([R()])"),
        "invalid_key_type"
    );
    assert_eq!(
        first_error("enum E { A, B(Float) }\nlet s = Set([E.A])"),
        "invalid_key_type"
    );
    let generic = "func f<K, V>(m: Map<K, V>) -> Int { m.length() }\nprint(f([\"a\" = 1]))\n";
    assert_eq!(output(generic), "1");
    assert_eq!(
        first_error(&format!("{generic}print(f([1.5 = 1]))")),
        "invalid_key_type"
    );
    let record_keys = "class P(x: Int, y: Int)\nprint(Set([P(1, 2), P(1, 2)]))";
    assert_eq!(output(record_keys), "Set([P(x = 1, y = 2)])");
    for made in [
        "class Box<K>(m: Map<K, Int>)\nprint(Box([1.5 = 1]))",
        "enum E<K> { A(s: Set<K>), B }\nprint(E.A(Set([1.5])))",
        "func f<K>(k: K) -> Int {\n    let s: Set<K> = Set([k])\n    s.length()\n}\nprint(f(1.5))",
    ] {
        assert_eq!(first_error(made), "invalid_key_type");
    }
    let body_use = "func uniq<T>(xs: T[]) -> Int { Set(xs).length() }\nprint(uniq([1, 1, 2]))\n";
    assert_eq!(output(body_use), "2");
    assert_eq!(
        first_error(&format!("{body_use}print(uniq([1.5]))")),
        "invalid_key_type"
    );
}

#[test]
fn a_generic_type_checks_its_bounds_where_a_value_is_made() {
    assert_eq!(
        first_error(
            "interface Named { func name() -> String }\nclass Box<T: Named>(x: T)\nprint(Box(1).x)"
        ),
        "unmet_constraint"
    );
}

#[test]
fn a_let_map_or_set_never_changes() {
    assert_eq!(
        first_error("let s = Set([1])\ns.add(2)"),
        "change_let_collection"
    );
    assert_eq!(
        first_error("let m = [\"a\" = 1]\nprint(m.remove(\"a\"))"),
        "change_let_collection"
    );
    assert_eq!(
        first_error("let m = [\"a\" = 1]\nm[\"b\"] = 2"),
        "assign_to_let"
    );
    let own_add = "shared class Bag {\n    var n = 0\n    func add(x: Int) { this.n += x }\n}\nlet b = Bag()\nb.add(2)\nprint(b.n)";
    assert_eq!(output(own_add), "2");
    assert_eq!(first_error("let m = [\"a\" = 1, 2]"), "unexpected_token");
}

#[test]
fn a_data_file_can_hold_a_map() {
    assert_eq!(
        files_output(&[
            (
                "main.check",
                "import \"shop.con\"\nprint(shop.prices[\"pear\"])"
            ),
            ("shop.con", "prices = [\"apple\" = 1, \"pear\" = 2]"),
        ]),
        "Some(2)"
    );
}

#[test]
fn replace_changes_every_match_unless_given_a_count() {
    let src = "print(\"a-b-c\".replace(\"-\", \"+\"))\nprint(\"a-b-c\".replace(\"-\", \"+\", 1))\nprint(\"a-b-c\".replace(\"-\", \"+\", count = 0))";
    assert_eq!(output(src), "a+b+c\na+b-c\na-b-c");
}

#[test]
fn braces_in_a_con_string_are_plain_text() {
    assert_eq!(
        files_output(&[
            ("main.check", "import \"./\"\nprint(lines.hello)"),
            ("lines.con", "hello = \"Hi, {name}!\""),
        ]),
        "Hi, {name}!"
    );
    assert_eq!(
        files_output(&[
            ("main.check", "import \"./\"\nprint(lines)"),
            ("lines.conx", "\"{1 + 1}\""),
        ]),
        "2"
    );
}

#[test]
fn a_body_is_braces_or_an_arrow_and_one_line() {
    for (src, expected) in [
        ("func double(x: Int) => x * 2\nprint(double(2))", "4"),
        ("func one() -> Int { 1 }\nprint(one())", "1"),
        ("print([1, 2].map(func(x) => x * 2))", "[2, 4]"),
        ("print([1].map(func(x) -> Int { x + 1 }))", "[2]"),
        (
            "func sign(n: Int) => if n < 0 { -1 } else { 1 }\nprint(sign(-3))",
            "-1",
        ),
        (
            "func name(n: Int) => match n {\n  0 => \"zero\"\n  _ => \"many\"\n}\nprint(name(0))",
            "zero",
        ),
        (
            "func big(n: Int) => n > 1\nmatch 2 {\n  x if big(x) { print(\"big\") }\n  _ => print(\"small\")\n}",
            "big",
        ),
        (
            "let y = 2\nmatch 2 {\n  x if x == y { print(\"same\") }\n  _ => print(\"no\")\n}",
            "same",
        ),
        (
            "match 1 { 1 { print(\"one\") }, _ => print(\"other\") }",
            "one",
        ),
    ] {
        assert_eq!(output(src), expected, "{src}");
    }
    for (src, code) in [
        ("func f(x: Int) => { x }", "arrow_before_braces"),
        ("let f = func(x: Int) => { x }", "arrow_before_braces"),
        (
            "match 1 {\n  1 => { print(1) }\n  _ => print(2)\n}",
            "arrow_before_braces",
        ),
        ("func f() -> Int => 1", "arrow_without_braces"),
        ("func f() -> Int 1", "arrow_without_braces"),
        ("func f(x: Int) x * 2", "body_without_arrow"),
        (
            "enum S { Square }\nmatch S.Square { Square 1.0 }",
            "body_without_arrow",
        ),
        ("func f(x: Int)\n  => x", "arrow_on_new_line"),
        (
            "let a = 1\nlet b = 2\nif a = b { print(1) }",
            "assignment_in_condition",
        ),
        (
            "let a = 1\nmatch 1 {\n  x if x = a { print(x) }\n  _ => print(0)\n}",
            "assignment_in_condition",
        ),
    ] {
        assert_eq!(first_error(src), code, "{src}");
    }
}

#[test]
fn an_arrow_line_means_that_line_in_braces() {
    for (arrow, braces) in [
        (
            "match 1 {\n  1 => m[\"a\"] = 5\n  _ => print(0)\n}",
            "match 1 {\n  1 { m[\"a\"] = 5 }\n  _ => print(0)\n}",
        ),
        (
            "func bump() => n += 1\nbump()",
            "func bump() { n += 1 }\nbump()",
        ),
        (
            "n = [1, 2].map(func(x) => x * 10)[1] ?? 0",
            "n = [1, 2].map(func(x) { x * 10 })[1] ?? 0",
        ),
        ("func f() => let x = 1\nf()", "func f() { let x = 1 }\nf()"),
    ] {
        let start = "var n = 0\nvar m = [\"a\" = 1]\n";
        let end = "\nprint(\"{n} {m}\")";
        assert_eq!(
            output(&format!("{start}{arrow}{end}")),
            output(&format!("{start}{braces}{end}"))
        );
    }
    assert_eq!(
        first_error("match 1 {\n  1 => print(1); print(2)\n  _ => print(3)\n}"),
        "semicolon_in_arrow_body"
    );
    assert_eq!(output("let f = func(x: Int) => x * 2; print(f(1))"), "2");
}

#[test]
fn bad_arms_are_reported_and_parsing_goes_on() {
    assert_eq!(
        diagnostics(
            "match 1 {\n  1 => { print(1) }\n  2 => { print(2) }\n  _ => print(3)\n}",
            Severity::Error
        ),
        ["arrow_before_braces", "arrow_before_braces"]
    );
}

#[test]
fn var_in_a_pattern_binds_a_copy_that_can_change() {
    let src = "enum Shape { Circle(r: Float), Square }
let s = Shape.Circle(1.0)
match s {
  Circle(var r) {
    r += 1.0
    print(r)
  }
  Square => print(\"square\")
}
print(s)
let m: Int? = Some(3)
if m is Some(var v) {
  v += 1
  print(v)
}
for var x in [1, 2] {
  x *= 10
  print(x)
}
for (k, var v) in [\"a\" = 1] {
  v += 1
  print(\"{k} {v}\")
}
match [1, 2, 3] {
  [first, ...var rest] {
    rest.push(first)
    print(rest)
  }
  _ => print(\"other\")
}";
    assert_eq!(
        output(src),
        "2.0\nCircle(r = 1.0)\n4\n10\n20\na 2\n[2, 3, 1]"
    );
    for (src, code) in [
        (
            "let p = (1, 2)\nlet (var a, b) = p",
            "var_in_declaration_pattern",
        ),
        ("match 1 { var _ => print(1) }", "unexpected_token"),
        (
            "enum E { A(n: Int), B(n: Int) }\nmatch E.A(1) { A(var n) | B(n) => print(n) }",
            "or_pattern_bindings",
        ),
        (
            "let m: Int? = Some(1)\nif m is Some(v) { v = 2 }",
            "assign_to_let",
        ),
        (
            "enum C { Red, Blue }\nmatch C.Red { var Red => print(1), _ => print(2) }",
            "unexpected_token",
        ),
        (
            "let m: Int? = None\nmatch m { var None => print(1), _ => print(2) }",
            "unexpected_token",
        ),
    ] {
        assert_eq!(first_error(src), code, "{src}");
    }
    for unchanged in [
        "let m: Int? = Some(1)\nif m is Some(var v) { print(v) }",
        "let m: Int? = Some(1)\nmatch m {\n  Some(var v) => print(v)\n  None => print(0)\n}",
        "for var x in [1] { print(x) }",
    ] {
        assert_eq!(warnings(unchanged), ["unused_var"], "{unchanged}");
    }
}

const SWAP: &str = "func swap(ref a: Int, ref b: Int) {\n  let t = a\n  a = b\n  b = t\n}\n";
const SET_NINE: &str = "func setNine(ref a: Int) { a = 9 }\n";

#[test]
fn holders_of_one_ref_see_each_others_changes() {
    let src = "class P(var x: Int)\nlet a = Shared([1])\nlet b = a\nb.push(2)\na[0] = 5\nlet p = Shared(P(1))\nlet q = p\nq.x = 3\nprint(\"{a} {p.x}\")";
    assert_eq!(output(src), "Shared([5, 2]) 3");
}

#[test]
fn a_refs_value_is_a_snapshot_and_assigning_it_reaches_every_holder() {
    let src = "let a = Shared([1])\nlet b = a\nvar copy = a.value\ncopy.push(2)\nprint(\"{a}\")\nb.value = [9]\nprint(\"{a}\")";
    assert_eq!(output(src), "Shared([1])\nShared([9])");
}

#[test]
fn same_tells_one_ref_from_two_equal_ones() {
    let src = "let a = Shared(1)\nlet b = a\nprint(same(a, b))\nprint(same(a, Shared(1)))";
    assert_eq!(output(src), "true\nfalse");
    assert_eq!(
        first_error("let a = Shared(1)\nprint(a == a)"),
        "invalid_operand_types"
    );
    assert_eq!(
        first_error("let m: Map<Shared<Int>, Int> = [=]"),
        "invalid_key_type"
    );
}

#[test]
fn a_ref_prints_inside_a_list() {
    assert_eq!(
        output("let xs = [Shared(1)]\nprint(\"{xs}\")"),
        "[Shared(1)]"
    );
}

#[test]
fn a_ref_prints_its_value_through_to_string() {
    let src = "class Boom: Printable {\n  func toString() -> String { \"boom\" }\n}\nprint(\"{Shared(Boom())}\")";
    assert_eq!(output(src), "Shared(boom)");
}

#[test]
fn a_shared_of_a_shared_class_is_a_warning() {
    let src = "shared class P(var n: Int)\nlet r = Shared(P(1))";
    assert_eq!(warnings(src), ["shared_wraps_shared_class"]);
}

#[test]
fn a_ref_parameter_changes_the_callers_variable_or_path() {
    let src = format!(
        "{SET_NINE}class Game(var scores: List<Int>)\nvar x = 1\nvar g = Game([1])\nvar l = [[1], [2]]\nsetNine(x)\nsetNine(g.scores[0])\nsetNine(l[1][0])\nprint(\"{{x}} {{g}} {{l}}\")"
    );
    assert_eq!(output(&src), "9 Game(scores = [9]) [[1], [9]]");
}

#[test]
fn a_ref_parameter_writes_back_through_return_and_further_refs() {
    let src = "func inner(ref a: Int) { a += 1 }\nfunc outer(ref a: Int) {\n  inner(a)\n  if a > 0 { return }\n  a = 0\n}\nvar x = 1\nouter(x)\nprint(x)";
    assert_eq!(output(src), "2");
}

#[test]
fn a_ref_path_is_resolved_once_and_can_go_through_a_let_ref() {
    let src = format!(
        "{SET_NINE}class P(var x: Int)\nvar n = 0\nfunc next() -> Int {{\n  n += 1\n  0\n}}\nvar xs = [1]\nsetNine(xs[next()])\nlet r = Shared(P(1))\nsetNine(r.x)\nprint(\"{{xs}} {{n}} {{r.x}}\")"
    );
    assert_eq!(output(&src), "[9] 1 9");
}

#[test]
fn a_named_ref_argument_puts_ref_after_the_name() {
    let src = "func f(n: Int, ref a: Int) { a = n }\nvar x = 1\nf(a = x, n = 3)\nprint(x)";
    assert_eq!(output(src), "3");
}

#[test]
fn a_ref_argument_must_be_a_var_or_a_path_in_one() {
    assert_eq!(
        first_error(&format!("{SET_NINE}let x = 1\nsetNine(x)")),
        "assign_to_let"
    );
    assert_eq!(
        first_error(&format!(
            "{SET_NINE}class P(x: Int)\nvar p = P(1)\nsetNine(p.x)"
        )),
        "assign_to_let"
    );
    assert_eq!(
        first_error(&format!("{SET_NINE}var x = 1\nsetNine(x + 1)")),
        "assign_to_let"
    );
    assert_eq!(
        first_error("func f(ref a: Int = 1) { a = 2 }"),
        "ref_default"
    );
    assert_eq!(first_error("func f(ref ...a: Int) {}"), "unexpected_token");
}

#[test]
fn overlapping_arguments_are_an_error_but_distinct_fields_are_fine() {
    assert_eq!(
        first_error(&format!("{SWAP}var x = 1\nswap(x, x)")),
        "overlapping_ref"
    );
    assert_eq!(
        first_error(&format!("{SWAP}var xs = [0, 0]\nvar i = 0\nswap(xs[i], i)")),
        "overlapping_ref"
    );
    assert_eq!(
        first_error(
            "func f(ref a: List<Int>, n: Int) { a.push(n) }\nvar xs = [1]\nf(xs, xs.length())"
        ),
        "overlapping_ref"
    );
    let src = format!(
        "{SWAP}class P(var x: Int, var y: Int)\nvar p = P(1, 2)\nswap(p.x, p.y)\nprint(\"{{p}}\")"
    );
    assert_eq!(output(&src), "P(x = 2, y = 1)");
    let src = "func f(ref a: Int, b: Int) { a = b }\nclass P(var x: Int, var y: Int)\nvar p = P(1, 2)\nvar xs = [5]\nf(p.x, p.y)\nf(xs[p.x - 2], p.y)\nprint(\"{p} {xs}\")";
    assert_eq!(output(src), "P(x = 2, y = 2) [2]");
}

#[test]
fn a_ref_index_out_of_range_panics_at_the_call() {
    panics_with(
        &format!("{SET_NINE}var xs = [1]\nsetNine(xs[5])"),
        "index_out_of_range",
    );
}

#[test]
fn a_shared_where_its_value_is_expected_suggests_value() {
    let src = "func count(xs: List<Int>) -> Int { xs.length() }\nlet r = Shared([1])\ncount(r)";
    assert_eq!(
        error_and_fix(src),
        (
            "shared_where_value_expected".to_string(),
            Some("r.value".to_string())
        )
    );
    let or_shared = |fix: &str| format!("{fix} {}", Text::detail_or_shared.get());
    for (src, value) in [
        ("print(r + 1)", or_shared("r.value")),
        ("print(1 < r)", or_shared("r.value")),
        ("var v = r\nv += 1", or_shared("v.value")),
        (
            "func f(p: Shared<Int>) -> Int { p + 1 }",
            "p.value".to_string(),
        ),
    ] {
        let src = format!("let r = Shared(1)\n{src}");
        assert_eq!(
            diagnostics(&src, Severity::Error),
            ["shared_where_value_expected"],
            "{src}"
        );
        assert_eq!(error_and_fix(&src).1, Some(value), "{src}");
    }
    for keyword in ["let", "var"] {
        let src = format!("{SET_NINE}{keyword} b = Shared(1)\nsetNine(b)");
        assert_eq!(
            first_error(&src),
            "shared_where_value_expected",
            "{keyword}"
        );
        assert_eq!(first_error_fix(&src), ["b.value"], "{keyword}");
    }
}

#[test]
fn a_function_with_ref_parameters_cant_be_a_value() {
    assert_eq!(
        first_error(&format!("{SET_NINE}let f = setNine")),
        "ref_func_as_value"
    );
    assert_eq!(
        first_error("func track(shared t: Int) { t += 1 }\nlet f = track"),
        "ref_func_as_value"
    );
}

const COUNTER_VALUE: &str = "class Counter {
  var n: Int = 0
  func bump() { this.n += 1 }
  func twice() { this.bump(); this.bump() }
  func doubled() -> Int { this.n * 2 }
}
";

#[test]
fn a_method_that_changes_this_writes_back_to_its_receiver() {
    let src = format!(
        "{COUNTER_VALUE}class Game(var counters: Counter[])\nvar c = Counter()\nc.twice()\n\
        var g = Game([Counter(), Counter()])\ng.counters[1].bump()\n\
        for ref each in g.counters {{ each.bump() }}\n\
        let box = Shared(Counter())\nbox.bump()\nbox.value.bump()\n\
        print(\"{{c.n}} {{g.counters}} {{box.n}}\")"
    );
    assert_eq!(output(&src), "2 [Counter(n = 1), Counter(n = 2)] 2");
}

#[test]
fn a_method_that_changes_this_needs_a_place() {
    for call in [
        "let k = Counter()\nk.bump()",
        "Counter().bump()",
        "func f(k: Counter) { k.twice() }",
    ] {
        assert_eq!(
            first_error(&format!("{COUNTER_VALUE}{call}")),
            "changes_let",
            "{call}"
        );
    }
    assert_eq!(
        output(&format!(
            "{COUNTER_VALUE}let k = Counter()\nprint(k.doubled())"
        )),
        "0"
    );
}

#[test]
fn methods_are_inferred_to_change_this_through_calls_and_recursion() {
    let src = "class Walk {
  var steps: Int[] = []
  func step(n: Int) -> Void { if n > 0 { this.steps.push(n); this.next(n - 1) } }
  func next(n: Int) -> Void { this.step(n) }
  func start() { this.next(2) }
}
var w = Walk()
w.start()
print(w.steps)
let k = Walk()
";
    assert_eq!(output(src), "[2, 1]");
    for call in ["k.start()", "k.next(1)", "k.step(1)"] {
        assert_eq!(
            first_error(&format!("{src}{call}")),
            "changes_let",
            "{call}"
        );
    }
}

#[test]
fn a_method_that_changes_this_after_a_call_back_into_its_caller_is_inferred() {
    let src = "class C {
  var n: Int = 0
  func a(k: Int) -> Void { if k > 0 { this.b(k - 1) } }
  func b(k: Int) -> Void {
    this.a(k)
    this.n += 1
  }
}
var k = C()
k.b(2)
let j = C()
j.a(2)";
    assert_eq!(first_error(src), "changes_let");
}

#[test]
fn a_change_to_this_survives_an_early_return() {
    let src = "class C {\n  var n: Int = 0\n  func bump() {\n    this.n = 5\n    if this.n > 0 { return }\n    this.n = 9\n  }\n}\nvar c = C()\nc.bump()\nprint(c.n)";
    assert_eq!(output(src), "5");
}

#[test]
fn writes_through_a_shared_dont_change_this() {
    let src = "shared class Owner(var hits: Int)\nclass Tool {
  let owner: Owner
  func apply() { this.box.value += 1; this.owner.hits += 1 }
  let box: Shared<Int>
}
let t = Tool(Owner(0), Shared(0))
t.apply()
print(\"{t.box} {t.owner.hits}\")";
    assert_eq!(output(src), "Shared(1) 1");
}

#[test]
fn a_receiver_overlapping_a_ref_argument_is_an_error() {
    let src = "class C {\n  var n: Int = 0\n  func add(ref x: Int) { this.n += x }\n}\nvar c = C()\nc.add(c.n)";
    assert_eq!(first_error(src), "overlapping_ref");
}

#[test]
fn interface_methods_never_change_this() {
    let src = "interface Ticks { func tick() }\nclass V: Ticks {\n  var n: Int = 0\n  func tick() { this.n += 1 }\n}";
    assert_eq!(first_error(src), "interface_changes_this");
    let shared = "interface Ticks { func tick() }\nshared class S: Ticks {\n  var n: Int = 0\n  func tick() { this.n += 1 }\n}\nlet s = S()\ns.tick()\nprint(s.n)";
    assert_eq!(output(shared), "1");
}

#[test]
fn a_lambda_in_a_method_cant_change_this() {
    let src = "class C {\n  var n: Int = 0\n  func later() -> func() { func() { this.n += 1 } }\n}";
    assert_eq!(first_error(src), "assign_to_captured");
}

#[test]
fn a_change_through_a_shared_isnt_a_reassignment() {
    for src in [
        "var b = Shared(2)\nb.value += 1",
        "var c = Shared([1])\nc.push(2)",
        "shared class P(var n: Int)\nvar p = P(1)\np.n += 1",
    ] {
        assert_eq!(warnings(src), ["unused_var"], "{src}");
    }
    assert_eq!(
        warnings("var d = Shared(2)\nd = Shared(3)"),
        Vec::<String>::new()
    );
}

const GAME: &str =
    "class Pos(var x: Int, var y: Int)\nclass Game(var players: Pos[], var score: Int)\n";

#[test]
fn a_ref_binding_changes_the_original() {
    let src = format!(
        "{GAME}func moved(g: Game) -> Game {{\n  var game = g\n  ref p = game.players[1]\n  p.x += 1\n  p.y = 7\n  return game\n}}\n\
        var game = Game([Pos(0, 0), Pos(1, 1)], 0)\ngame = moved(game)\n\
        for i in 0..3 {{\n  ref first = game.players[0]\n  first = Pos(i, i)\n  if i == 1 {{ break }}\n}}\n\
        ref s = game.score\ns += 5\nprint(game)"
    );
    assert_eq!(
        output(&src),
        "Game(players = [Pos(x = 1, y = 1), Pos(x = 2, y = 7)], score = 5)"
    );
}

#[test]
fn nested_ref_bindings_write_back_innermost_first() {
    let src = "class Row(var cells: Int[])\nfunc fill() -> Row[] {\n  var rows = [Row([0, 0])]\n  if true {\n    ref row = rows[0]\n    ref cell = row.cells[1]\n    cell = 9\n    return rows\n  }\n  rows\n}\nprint(fill())";
    assert_eq!(output(src), "[Row(cells = [0, 9])]");
}

#[test]
fn until_its_last_use_a_ref_binding_is_the_only_way_to_its_target() {
    for rest in [
        "print(game.players)",
        "game.players.push(Pos(0, 0))",
        "print(game)",
    ] {
        let src = format!(
            "{GAME}var game = Game([Pos(0, 0)], 0)\nref p = game.players[0]\n{rest}\np.x = 1"
        );
        assert_eq!(first_error(&src), "ref_binding_overlap", "{rest}");
    }
    let apart = format!(
        "{GAME}var game = Game([Pos(0, 0)], 0)\nref p = game.players[0]\ngame.score = 2\np.x = 1\nprint(game)"
    );
    assert_eq!(
        output(&apart),
        "Game(players = [Pos(x = 1, y = 0)], score = 2)"
    );
    let captured = format!(
        "{GAME}var game = Game([Pos(0, 0)], 0)\nref p = game.players[0]\nlet f = func() {{ print(p) }}"
    );
    assert_eq!(first_error(&captured), "ref_binding_captured");
}

#[test]
fn a_let_needs_a_value_to_name() {
    for src in [
        "func nothing() {}\nlet v = nothing()",
        "var v = print(\"hi\")",
        "func f() {\n  let v = print(\"hi\")\n}",
    ] {
        assert_eq!(first_error(src), "no_value_to_bind", "{src}");
    }
}

#[test]
fn a_ref_binding_needs_a_var_place() {
    assert_eq!(
        first_error(&format!("{GAME}let game = Game([], 0)\nref s = game.score")),
        "assign_to_let"
    );
    panics_with(
        &format!("{GAME}var game = Game([], 0)\nref p = game.players[3]"),
        "index_out_of_range",
    );
}

#[test]
fn ref_and_shared_still_name_variables() {
    assert_eq!(
        output("var ref = 1\nref = 2\nlet shared = ref + 1\nprint(shared)"),
        "3"
    );
}

#[test]
fn changing_a_copy_that_is_never_read_warns() {
    let warned = [
        "var c = ps[0] ?? P(0)\nc.n += 1",
        "var c = ps[0] ?? P(0)\nprint(c)\nc.n += 1",
        "var c = ps[0].orPanic()\nc.n = 2",
        "var c = box.p\nc.n += 1",
        "var c = box.p\nc.bump()",
    ];
    for src in warned {
        let src = format!("{COPIES}{src}");
        assert!(
            warnings(&src).contains(&"changed_copy".to_string()),
            "{src}"
        );
    }
    let quiet = [
        "var c = box.p\nc.n += 1\nprint(c.n)",
        "var c = box.p\nc.n += 1\nbox.p = c",
        "var c = box.p\nif true { c.n = 1 } else { print(c) }",
        "var c = box.p\nfor i in 0..2 {\n  print(c.n)\n  c.n += i\n}",
        "var c = box.p\nc.n = 1\nlet f = func() { print(c) }",
        "var c = box.p\nprint(c.doubled())",
    ];
    for src in quiet {
        let src = format!("{COPIES}{src}");
        assert!(
            !warnings(&src).contains(&"changed_copy".to_string()),
            "{src}"
        );
    }
}

#[test]
fn a_changed_copy_of_a_plain_path_offers_a_ref_binding() {
    let warned = |src: &str| {
        let src = format!("{COPIES}{src}");
        let report = run_source(
            "test.check",
            &src,
            &mut Cursor::new(Vec::new()),
            &mut Vec::new(),
        );
        let d = report
            .diagnostics
            .into_iter()
            .find(|d| d.code.to_string() == "changed_copy");
        d.expect("warned")
            .fix
            .iter()
            .map(|e| e.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(warned("var c = box.p\nc.n += 1"), ["ref"]);
    assert_eq!(
        warned("let fixed = Box(P(1))\nvar c = fixed.p\nc.n += 1"),
        Vec::<String>::new()
    );
    assert_eq!(
        warned("var c = ps[0] ?? P(0)\nc.n += 1"),
        Vec::<String>::new()
    );
}

const COPIES: &str = "class P {\n  var n: Int\n  func bump() { this.n += 1 }\n  func doubled() -> Int { this.n * 2 }\n}\nclass Box(var p: P)\nvar ps = [P(1)]\nvar box = Box(P(1))\nprint(ps)\nbox = Box(P(2))\nps = []\n";

#[test]
fn a_lambda_shares_a_shared_local() {
    let src = "shared clicks = 0\nlet click = func() { clicks += 1 }\nclick()\nclicks += 10\nclick()\nprint(clicks)\n\
        func pair() -> (func(), func() -> Int) {\n  shared n: Int = 0\n  (func() { n += 1 }, func() -> Int { n })\n}\n\
        let (bump, read) = pair()\nbump()\nbump()\nprint(read())";
    assert_eq!(output(src), "12\n2");
}

#[test]
fn a_shared_parameter_shares_the_callers_box() {
    let src = "func track(shared total: Int) { total += 1 }\nfunc show(n: Int) -> Int { n }\n\
        shared clicks = 0\ntrack(clicks)\ntrack(shared clicks)\nlet box = Shared(5)\ntrack(box)\n\
        func setNine(ref x: Int) { x = 9 }\nshared other = 0\nsetNine(other)\n\
        print(\"{clicks} {box} {show(clicks)} {other}\")";
    assert_eq!(output(src), "2 Shared(6) 2 9");
    let missing = "func track(shared total: Int) { total += 1 }\ntrack(5)";
    assert_eq!(first_error(missing), "missing_shared");
    assert_eq!(first_error("let m = 1\nlet s = shared m"), "not_shared");
}

#[test]
fn a_shared_field_is_shared_by_the_objects_given_its_box() {
    let src = "class Button(label: String, shared presses: Int)\nshared clicks = 0\n\
        let a = Button(\"A\", presses = clicks)\nlet b = Button(\"B\", presses = shared clicks)\n\
        let c = Button(\"C\", presses = 0)\na.presses += 2\nc.presses += 5\nlet copy = c\ncopy.presses += 1\n\
        print(\"{b.presses} {clicks} {c} {a == Button(\"A\", presses = 2)}\")";
    assert_eq!(output(src), "2 2 Button(label = \"C\", presses = 6) true");
}

#[test]
fn a_class_with_a_shared_field_cant_be_a_key() {
    assert_eq!(
        first_error("class B(shared n: Int)\nlet m: Map<B, Int> = [=]"),
        "invalid_key_type"
    );
}

#[test]
fn value_on_a_shared_name_offers_to_drop_it() {
    assert_eq!(first_error_fix("shared n = 0\nprint(n.value)"), [""]);
    assert_eq!(
        output(
            "class Wrapper(var value: Int)\nshared w = Wrapper(1)\nshared b = Shared(2)\nprint(\"{w.value} {b}\")"
        ),
        "1 2"
    );
    assert_eq!(
        first_error_fix("shared b = Shared(2)\nprint(b.value)"),
        [""]
    );
}

#[test]
fn a_lambda_parameter_cant_be_shared() {
    assert_eq!(
        first_error("let f = func(shared t: Int) { t += 1 }"),
        "unexpected_token"
    );
}

#[test]
fn shared_still_names_variables() {
    assert_eq!(
        output("let shared = 2\nprint(shared + 1)\nfunc f(x: Int) -> Int { x }\nprint(f(shared))"),
        "3\n2"
    );
    assert_eq!(output("let ref = 1\nlet shared = ref\nprint(shared)"), "1");
}

#[test]
fn a_ref_parameter_of_a_shared_class_is_a_warning() {
    let src = "shared class P(var n: Int)\nfunc f(ref p: P) { p.n = 2 }";
    assert_eq!(warnings(src), ["ref_param_of_shared_class"]);
}

#[test]
fn for_ref_writes_each_element_back() {
    let src = "class T(name: String, var done: Bool)\nvar ts = [T(\"a\", false), T(\"b\", false)]\nfor ref t in ts { t.done = true }\nprint(\"{ts}\")";
    assert_eq!(
        output(src),
        "[T(name = \"a\", done = true), T(name = \"b\", done = true)]"
    );
}

#[test]
fn for_ref_keeps_the_changes_made_before_a_break() {
    let src = "var xs = [1, 2, 3]\nfor ref x in xs {\n  x *= 10\n  if x == 20 { break }\n}\nprint(\"{xs}\")";
    assert_eq!(output(src), "[10, 20, 3]");
}

#[test]
fn for_ref_can_pass_its_list_to_a_plain_parameter_but_not_a_ref_one() {
    let clear = "func clear(ref a: List<Int>) { a = [] }\nclass C {\n  func clear(ref a: List<Int>) { a = [] }\n}\nlet c = C()\nvar xs = [1]\n";
    for call in ["clear(xs)", "c.clear(xs)"] {
        let src = format!("{clear}for ref x in xs {{ {call} }}");
        assert_eq!(first_error(&src), "changed_in_for_ref", "{call}");
    }
    let src = "func addLen(ref total: Int, items: Int[]) { total += items.length() }\nvar xs = [1, 2]\nvar sum = 0\nfor ref x in xs {\n  addLen(sum, xs)\n  x += 1\n}\nprint(\"{xs} {sum}\")";
    assert_eq!(output(src), "[2, 3] 4");
}

#[test]
fn for_ref_cant_call_a_method_that_changes_its_lists_owner() {
    let src = "class P(var x: Int)\nclass G {\n  var ps: P[] = [P(1)]\n  func clear() { this.ps = [] }\n}\nvar g = G()\nfor ref p in g.ps {\n  g.clear()\n  p.x = 5\n}";
    assert_eq!(first_error(src), "changed_in_for_ref");
}

#[test]
fn for_ref_cant_change_its_list_or_go_through_a_let() {
    assert_eq!(
        first_error("var xs = [1, 2]\nfor ref x in xs { xs.push(x) }"),
        "changed_in_for_ref"
    );
    assert_eq!(
        first_error("let xs = [1]\nfor ref x in xs { x = 2 }"),
        "assign_to_let"
    );
    assert_eq!(
        first_error("var xs = [1, 2]\nfor ref x in xs {\n  for ref y in xs { y += 1 }\n}"),
        "changed_in_for_ref"
    );
    assert!(warnings("var xs = [1]\nfor ref x in xs { print(x) }").is_empty());
}

#[test]
fn for_ref_goes_through_a_ref() {
    let src = "class G(var r: Shared<List<Int>>)\nlet r = Shared([1, 2])\nvar g = G(Shared([3]))\nfor ref x in r { x += 1 }\nfor ref x in g.r { x += 1 }\nprint(\"{r} {g}\")";
    assert_eq!(output(src), "Shared([2, 3]) G(r = Shared([4]))");
}

#[test]
fn for_ref_panics_when_its_element_is_gone() {
    let src = "shared class Box(var items: List<Int>)\nclass Holder(var box: Box)\nfunc empty(b: Box) { b.items = [] }\nvar h = Holder(Box([1, 2]))\nlet b = h.box\nfor ref x in h.box.items { empty(b) }";
    panics_with(src, "for_ref_element_gone");
}

#[test]
fn a_name_called_ref_still_works() {
    assert_eq!(
        output("func f(ref: Int) => ref + 1\nlet ref = 2\nprint(f(ref))"),
        "3"
    );
}

#[test]
fn a_write_through_a_call_reaches_only_shared_values() {
    let src = "shared class Box(var n: Int)\nshared class Game {\n  var title: String\n  var box: Box\n  func theBox() -> Box { this.box }\n  func reset() { this.theBox().n = 0 }\n}\nlet g = Game(\"hi\", Box(9))\ng.reset()\nfunc make(b: Box) -> Box { b }\nmake(g.box).n = 7\nprint(\"{g}\")";
    assert_eq!(output(src), "Game(title = \"hi\", box = Box(n = 7))");
    let log = "var log = Shared([1])\nfunc theLog() -> Shared<List<Int>> { log }\ntheLog().push(2)\nprint(\"{log}\")";
    assert_eq!(output(log), "Shared([1, 2])");
    assert_eq!(
        first_error("class P(var n: Int)\nfunc make() -> P { P(1) }\nmake().n = 7"),
        "assign_to_let"
    );
    for change in ["xs().pop()", "[1, 2].pop()", "xs().push(3)"] {
        let src = format!("func xs() -> List<Int> {{ [1, 2] }}\nprint({change})");
        assert_eq!(first_error(&src), "change_let_collection", "{change}");
    }
}

#[test]
fn paths_run_left_to_right_and_their_base_once() {
    let src = "var log = Shared([\"\"])\nfunc note(s: String, n: Int) -> Int {\n  log.push(s)\n  n\n}\nvar xs = [0]\nvar grid = [[0]]\nxs[note(\"index\", 0)] = note(\"value\", 1)\ngrid[note(\"index\", 0)].push(note(\"value\", 1))\nshared class Box(var n: Int)\nlet b = Box(1)\nfunc make() -> Box {\n  log.push(\"make\")\n  b\n}\nmake().n = 7\nprint(\"{log} {xs} {grid} {b}\")";
    assert_eq!(
        output(src),
        "Shared([\"\", \"index\", \"value\", \"index\", \"value\", \"make\"]) [1] [[0, 1]] Box(n = 7)"
    );
}

#[test]
fn a_failed_is_binds_nothing() {
    let src = "let a = 10\nlet t = (5, 2)\nif t is (a, 1) or a == 10 { print(a) }";
    assert_eq!(output(src), "10");
}

#[test]
fn a_default_sees_names_where_its_declared() {
    let src = "func base() -> Int { 5 }\nfunc f(n: Int = base()) -> Int { n }\nfunc caller() -> Int {\n  let base = func() => 99\n  f()\n}\nprint(caller())";
    assert_eq!(output(src), "5");
}

#[test]
fn deep_programs_reach_the_call_limit_without_overflowing() {
    let src = |levels: i64| {
        format!(
            "func f(n: Int) -> Int {{\n  match n {{\n    0 => 0\n    _ {{\n      var t = 0\n      for i in 0..1 {{ t = [1].map(func(x) => x + f(n - 1))[0] ?? 0 }}\n      t\n    }}\n  }}\n}}\nprint(f({levels}))"
        )
    };
    assert_eq!(output(&src(3_300)), "3300");
    panics_with(&src(3_400), "stack_overflow");
    let list = |len: i64, end: &str| {
        format!(
            "enum L {{ Nil, Cons(Int, L) }}\nvar l: L = Nil\nvar i = 0\nwhile i < {len} {{\n  l = Cons(i, l)\n  i += 1\n}}\n{end}"
        )
    };
    assert_eq!(output(&list(200_000, "let m = l\nprint(l == m)")), "true");
    assert_eq!(
        output(&list(200_000, "let s = \"{l}\"\nprint(\"done\")")),
        "done"
    );
}

#[test]
fn try_cant_be_used_in_init() {
    let src = "class P {\n  let name: String\n  var hp: Int = 0\n  init {\n    this.hp = try Int.parse(this.name)\n  }\n}";
    assert_eq!(first_error(src), "try_outside_failable");
}

#[test]
fn functions_cant_be_compared() {
    assert_eq!(
        first_error("func one() -> Int { 1 }\nprint(one == one)"),
        "invalid_operand_types"
    );
}

#[test]
fn a_lambda_cant_change_what_it_captured() {
    assert_eq!(
        first_error("var count = 0\nlet inc = func() { count += 1 }"),
        "assign_to_captured"
    );
    assert_eq!(
        first_error("func f() {\n  var xs = [1]\n  let add = func(n: Int) { xs.push(n) }\n}"),
        "assign_to_captured"
    );
    assert!(warnings("var n = 0\nlet f = func() { n += 1 }").is_empty());
    let own = "let f = func() -> Int {\n  var n = 0\n  n += 1\n  n\n}\nprint(f())";
    assert_eq!(output(own), "1");
}

#[test]
fn a_function_that_empties_a_narrowed_list_is_caught_before_it_runs() {
    let src = "var xs = [1, 2, 3]\nfunc clear() { xs = [] }\nfor i in xs.indices() {\n  clear()\n  print(xs[i] * 2)\n}";
    assert_eq!(first_error(src), "invalid_operand_types");
}

#[test]
fn powers_of_zero_one_and_minus_one_never_overflow() {
    let src = "func pw(a: Int, b: Int) -> Int { a ** b }\nprint(\"{pw(0, 9999999999)} {pw(1, 9999999999)} {pw(-1, 5000000001)} {pw(0, 0)}\")";
    assert_eq!(output(src), "0 1 -1 1");
}

#[test]
fn the_smallest_int_can_be_written() {
    assert_eq!(
        output("print(-9223372036854775808)"),
        "-9223372036854775808"
    );
    assert_eq!(first_error("print(9223372036854775808)"), "literal_too_big");
    assert_eq!(
        first_error("print(-9223372036854775808 ** 1)"),
        "literal_too_big"
    );
}

/// Loads `item.con` while the schema unit's `stock.conx` holds `stock`, and returns the panic
/// code if loading panicked: loading builds every data value in the unit.
fn data_panic(stock: &str) -> Option<String> {
    let files = MemFiles(HashMap::from([
        (
            "shop/shop.check".to_string(),
            "class Item(name: String, price: Int)".to_string(),
        ),
        ("shop/stock.conx".to_string(), stock.to_string()),
    ]));
    let item = "Item(\"shield\", 3)";
    match check_core::check_data(&files, "shop/", "item", "item.con", item, "Item") {
        Err(Report {
            outcome: Outcome::Panicked(code),
            ..
        }) => Some(code.to_string()),
        Err(r) => panic!(
            "{:?}",
            r.diagnostics
                .iter()
                .map(|d| d.code.to_string())
                .collect::<Vec<_>>()
        ),
        Ok(_) => None,
    }
}

#[test]
fn loading_data_stops_on_a_failed_try_or_an_endless_loop() {
    assert_eq!(
        data_panic("[Item(\"sword\", try Int.parse(\"x\"))]").as_deref(),
        Some("data_try_failed")
    );
    assert_eq!(
        data_panic("[Item(\"sword\", { loop { } })]").as_deref(),
        Some("out_of_steps")
    );
    // Few loop passes, but each `keys()` copies 100,000 entries.
    let busy = "[Item(\"sword\", {\n  var m: Map<Int, Int> = [=]\n  for i in 0..100000 { m[i] = i }\n  var n = 0\n  for j in 0..200 { n += m.keys().length() }\n  n\n})]";
    assert_eq!(data_panic(busy).as_deref(), Some("out_of_steps"));
    // Map inserts are hashed, so this is quick (it took minutes with linear lookups).
    let inserts = "[Item(\"sword\", {\n  var m: Map<Int, Int> = [=]\n  for i in 0..100000 { m[i] = i }\n  m.length()\n})]";
    assert_eq!(data_panic(inserts), None);
    // `length()` doesn't scan, so it costs one step however long the list is.
    let fine = "[Item(\"sword\", {\n  var xs: List<Int> = []\n  for i in 0..5000 { xs.push(i) }\n  var i = 0\n  while i < xs.length() { i += 1 }\n  i\n})]";
    assert_eq!(data_panic(fine), None);
}

#[test]
fn nan_matches_no_float_range() {
    let src = "let x = 0.0 / 0.0\nprint(match x { 0.0..1.0 => \"in\", _ => \"out\" })";
    assert_eq!(output(src), "out");
}

#[test]
fn maps_and_sets_find_every_kind_of_key_and_keep_their_order() {
    let src = "enum Dir { Up, Down }\nlet keys = [true = 1, false = 2]\nlet dirs = [Dir.Up = 1, Dir.Down = 2]\nlet pairs = [(1, \"x\") = 1, (2, \"y\") = 2]\nclass P(x: Int)\nlet points = [P(1) = 1, P(2) = 2]\nprint(\"{keys[false]} {dirs[Dir.Down]} {pairs[(2, \"y\")]} {points[P(1)]}\")\nvar s = Set([3, 1, 2])\ns.remove(1)\ns.add(3)\ns.add(4)\nvar n = [\"a\" = 1, \"b\" = 2, \"c\" = 3]\nn.remove(\"a\")\nn[\"a\"] = 4\nprint(\"{s} {n}\")";
    assert_eq!(
        output(src),
        "Some(2) Some(2) Some(2) Some(1)\nSet([3, 2, 4]) [\"b\" = 2, \"c\" = 3, \"a\" = 4]"
    );
}

#[test]
fn a_lambda_keeps_what_it_captured_when_it_was_made() {
    let src = "var g = 1\nlet f = func() -> Int { g }\ng = 2\nvar fs: List<func() -> Int> = []\nfor i in 0..3 { fs.push(func() => i * 10) }\nfunc outer() -> func() -> func() -> Int {\n  let x = 5\n  func() => func() => x + 1\n}\nprint(\"{f()} {fs.map(func(h) => h())} {outer()()()}\")";
    assert_eq!(output(src), "1 [0, 10, 20] 6");
}

#[test]
fn a_lambda_changes_shared_values_it_captured_and_calls_its_own_captures() {
    let src = "shared class Box(var x: Int)\nfunc g() -> Int { 1 }\nfunc main() {\n  let r = Shared([1])\n  let b = Box(1)\n  let g = func() => 2\n  let f = func() {\n    r.push(2)\n    b.x = 7\n  }\n  f()\n  let h = func() => g()\n  print(\"{r} {b} {h()}\")\n}\nmain()";
    assert_eq!(output(src), "Shared([1, 2]) Box(x = 7) 2");
    let callback = "shared class Player {\n  var score: Int = 0\n  func bump() -> func() { func() { this.score += 1 } }\n}\nlet p = Player()\np.bump()()\nprint(p.score)";
    assert_eq!(output(callback), "1");
}

#[test]
fn a_variable_declared_without_a_value_is_set_on_every_path_before_a_read() {
    let src = "func grade(score: Int) -> String {\n  let g\n  if score > 90 { g = \"A\" } else if score > 80 { g = \"B\" } else { g = \"C\" }\n  g\n}\nfunc firstEven(xs: List<Int>) -> Int {\n  var found: Int\n  var i = 0\n  loop {\n    let x = xs[i] ?? 0\n    if x mod 2 == 0 {\n      found = x\n      break\n    }\n    i += 1\n  }\n  found\n}\nfunc sign(n: Int) -> Int {\n  let s\n  match n {\n    0 => s = 0\n    _ => if n > 0 { s = 1 } else { return -1 }\n  }\n  s\n}\nfor i in 0..2 {\n  let y\n  y = i * 10\n  print(y)\n}\nprint(\"{grade(95)} {grade(85)} {firstEven([1, 3, 4])} {sign(0)} {sign(5)} {sign(-5)}\")";
    assert_eq!(output(src), "0\n10\nA B 4 0 1 -1");
}

#[test]
fn reading_a_variable_that_might_not_be_set_is_an_error() {
    let wrap = |body: &str| first_error(&format!("func f(c: Bool) {{\n{body}\n}}"));
    assert_eq!(wrap("let x: Int\nif c { x = 1 }\nprint(x)"), "unset_read");
    assert_eq!(
        wrap("var x: Int\nwhile c { x = 1 }\nprint(x)"),
        "unset_read"
    );
    assert_eq!(wrap("let x: Int\nlet g = func() => x\nx = 1"), "unset_read");
    assert_eq!(wrap("var x: Int\nx += 1"), "unset_read");
    assert_eq!(wrap("let x: Int\nif c { x = 1 }\nx = 2"), "let_set_twice");
    assert_eq!(wrap("let x: Int\nfor i in 0..3 { x = i }"), "let_set_twice");
    assert_eq!(
        wrap("let x: Int\nfor i in 0..3 {\n  if c {\n    x = i\n    continue\n  }\n}"),
        "let_set_twice"
    );
    assert_eq!(
        wrap("let x: Int\nloop {\n  x = 1\n  break\n}\nprint(x)"),
        ""
    );
    assert_eq!(
        wrap("let x\nif c { x = 1 } else { x = \"a\" }"),
        "type_mismatch"
    );
    assert_eq!(first_error("let x: Int\nx = 1"), "top_level_without_value");
}

#[test]
fn a_var_set_only_inside_a_loop_counts_as_reassigned() {
    let src = "func f(xs: List<Int>) {\n  var last\n  for x in xs {\n    last = x\n    print(last)\n  }\n}";
    assert!(warnings(src).is_empty());
}

#[test]
fn a_maybe_of_a_maybe_is_written_with_two_question_marks() {
    let src = "let m: Map<String, Int?> = [\"a\" = None]\nlet x: Int?? = m[\"a\"]\nlet y: List<Int??> = [x]\nfunc f(v: Int??) -> Int?? { v }\nprint(\"{x} {y} {f(None)}\")";
    assert_eq!(output(src), "Some(None) [Some(None)] None");
}

#[test]
fn one_try_covers_every_failure_in_its_expression() {
    let src = "func add(a: Int, b: Int) -> Int { a + b }\nfunc sum(a: String, b: String) -> Result<Int, String> {\n  print(\"start {a}\")\n  Ok(try add(parse(a), parse(b) * 2))\n}\nfunc first(a: String) -> Int? { try add(Int.parse(a), 1) }\nprint(\"{sum(\"1\", \"2\")} {first(\"4\")} {first(\"x\")}\")\nprint(sum(\"1\", \"x\"))";
    assert_eq!(
        with_parse(src),
        "start 1\nOk(5) Some(5) None\nstart 1\nErr(\"bad x\")"
    );
    let passes_through = "func f(xs: List<Int?>) -> List<Int?> { xs }\nfunc g() -> Int? { try f([Int.parse(\"1\")])[0] }\nprint(g())";
    assert_eq!(output(passes_through), "Some(1)");
    let operands = "func ops(a: String) -> Int? { try Int.parse(a) * 2 + Int.parse(a) }\nfunc size(m: Map<String, List<Int>>) -> Int? { try m[\"a\"].length() }\nprint(\"{ops(\"2\")} {ops(\"x\")} {size([\"a\" = [1, 2]])} {size([=])}\")";
    assert_eq!(output(operands), "Some(6) None Some(2) None");
    let compared = "func a() -> Int? { None }\nfunc pick(same: Bool, n: Int) -> Int { if same { n } else { -n } }\nfunc f() -> Int? { try pick(a() == 1, Int.parse(\"2\")) }\nfunc g() -> Int? { try pick(a() == None, Int.parse(\"2\")) }\nprint(\"{f()} {g()}\")";
    assert_eq!(output(compared), "Some(-2) Some(2)");
    assert_eq!(
        diagnostics(
            "func a() -> Int? { 1 }\nfunc f() -> Result<Int, String> { Ok(try a() + 1) }",
            Severity::Error
        ),
        ["try_maybe_in_result"]
    );
    assert_eq!(
        error_and_fix("func at(i: Int) -> Int { i }\nfunc f() -> Int? { try at(parse(\"1\")) }"),
        (
            "try_result_in_maybe".into(),
            Some("parse(\"1\").ok()".into())
        )
    );
    assert_eq!(
        first_error("func f() -> Int { (func() -> Int { try Int.parse(\"1\") })() }"),
        "try_outside_failable"
    );
}

#[test]
fn a_try_inside_another_is_flagged() {
    assert_eq!(
        diagnostics(
            "func f(m: Map<String, String>) -> Int? { try Int.parse(try m[\"a\"]) }",
            Severity::Warning
        ),
        ["nested_try"]
    );
}

#[test]
fn a_value_wraps_into_a_maybe_in_comparisons_defaults_and_conversions() {
    let src = "func run(f: func() -> Int?) -> Int? { f() }\nfunc half(x: Float?) -> Float? { x }\nlet a: Int? = 5\nlet b: Int? = None\nlet f: Float? = a\nlet zs: List<Float?> = [a, 2.5]\nlet xs = [1, None, 3]\nlet s: Set<Int?> = Set([1, None])\nprint(\"{a == 5} {a != 5} {5 == a} {b == None} {a == b}\")\nprint(\"{a ?? b} {b ?? a} {b ?? b ?? 0} {f} {half(a)} {zs}\")\nprint(\"{xs} {run(func() => 5)} {s.length()}\")\nvar ys: List<Int?> = [None]\nlet i = 0\nprint(ys[i])";
    assert_eq!(
        output(src),
        "true false true true false\nSome(5) Some(5) 0 Some(5.0) Some(5.0) [Some(5.0), Some(2.5)]\n[Some(1), None, Some(3)] Some(5) 2\nSome(None)"
    );
    assert_eq!(
        first_error("var t = None\nt = \"\"\nlet n: Int? = t"),
        "type_mismatch"
    );
}

#[test]
fn a_compound_assignment_to_an_index_needs_the_index_narrowed() {
    assert_eq!(
        output("var r = [1, 2]\nfor i in r.indices() { r[i] += 1 }\nprint(r)"),
        "[2, 3]"
    );
    assert!(first_error_fix("var r = [1, 2]\nlet i = 1\nr[i] += 1").is_empty());
    assert_eq!(
        first_error_fix("var m = [\"a\" = 1]\nm[\"b\"] += 1"),
        ["m[\"b\"] = (m[\"b\"] ?? 0) + 1"]
    );
}

#[test]
fn a_shared_name_given_a_shared_box_shares_that_box() {
    let src = "func setNine(shared n: Int) { n = 9 }\nlet y = Shared(1)\nshared x = y\nsetNine(x)\nx += 1\nprint(\"{x} {y.value}\")";
    assert_eq!(output(src), "10 10");
}

#[test]
fn a_ref_to_a_global_the_function_also_writes_is_an_error() {
    let src = "var n = 0\nvar xs = [1]\nfunc touch() { xs.push(2) }\nfunc bump(ref a: Int) {\n  a += 1\n  n += 10\n}\nfunc h(ref l: List<Int>) { touch() }\n";
    assert_eq!(
        diagnostics(&format!("{src}bump(n)\nh(xs)"), Severity::Error),
        ["ref_global_written", "ref_global_written"]
    );
    assert_eq!(
        output(&format!("{src}var k = 0\nbump(k)\nprint(\"{{k}} {{n}}\")")),
        "1 10"
    );
}

#[test]
fn a_ref_place_changed_another_way_during_the_call_panics() {
    let callback = "var n = 0\nfunc calls(ref a: Int, f: func()) {\n  a += 1\n  f()\n}\nfunc addFive() { n += 5 }\ncalls(n, addFive)";
    panics_with(callback, "ref_changed_elsewhere");
    let field = "shared class Count(var n: Int)\nclass Holder(shared c: Count)\nfunc g(ref a: Int, h: Holder) {\n  a += 1\n  h.c.n += 10\n}\nlet c = Count(1)\nlet x = Holder(c)\nlet y = Holder(c)\ng(x.c.n, y)";
    panics_with(field, "ref_changed_elsewhere");
    let nan =
        "func add(ref x: Float, d: Float) { x += d }\nvar a = 0.0 / 0.0\nadd(a, 1.0)\nprint(a)";
    assert_eq!(output(nan), "NaN");
}

const CYCLE: &str = "class P {\n  var n = 0\n  func a(k: Int) -> Void {\n    if k > 0 { this.b(k - 1) }\n    this.n += 1\n  }\n  func b(k: Int) -> Void {\n    RECEIVER\n    this.a(k)\n  }\n}\nvar p = P()\np.a(2)\nprint(p.n)";

#[test]
fn a_call_in_a_cycle_on_a_let_is_an_error_once_the_method_changes_this() {
    let on_let = CYCLE.replace("RECEIVER", "let q = P()\n    q.a(0)");
    assert_eq!(first_error(&on_let), "changes_let");
    let through_shared = CYCLE.replace("RECEIVER", "let q = Shared(P())\n    q.value.a(0)");
    assert_eq!(output(&through_shared), "3");
}

#[test]
fn a_generic_type_at_a_line_end_ends_the_line() {
    let src = "interface I {\n  func a() -> List<Int>\n  func b() -> List<List<Int>>\n  func c() -> Int\n}\nclass C: I {\n  let xs: List<Int>\n  let y: Int\n  func a() -> List<Int> { this.xs }\n  func b() -> List<List<Int>> { [this.xs] }\n  func c() -> Int { this.y }\n}\nlet big = 3 >\n  2\nlet c = C([1], 4)\nprint(c.b())\nprint(c.c())\nprint(big)";
    assert_eq!(output(src), "[[1]]\n4\ntrue");
}

#[test]
fn a_function_left_in_a_block_by_a_broken_header_is_an_error_not_a_crash() {
    assert_eq!(
        first_error("class Box x\n{\n  func get() -> Int { 1 }\n}"),
        "unexpected_token"
    );
}

#[test]
fn type_arguments_can_span_lines() {
    let src = "func nested() -> Map<String, List<Int>\n> {\n  [\"a\" = [1]]\n}\nprint(nested())";
    assert_eq!(output(src), "[\"a\" = [1]]");
}

#[test]
fn a_class_pattern_outside_its_type_cant_name_a_private_field() {
    let counter = "class Counter {\n  var count = 0\n  private let step = 1\n  func tick() { this.count += this.step }\n}\nlet c = Counter()\n";
    assert_eq!(
        first_error(&format!(
            "{counter}match c {{\n  Counter(count, step) => print(step)\n}}"
        )),
        "private_member"
    );
    assert_eq!(
        output(&format!(
            "{counter}match c {{\n  Counter(count, _) => print(count)\n}}"
        )),
        "0"
    );
    let bag = "class Bag(a: Int, private var ...rest: List<Int> = [])\nlet b = Bag(1)\n";
    assert_eq!(
        first_error(&format!("{bag}match b {{\n  Bag(a, _, y) => print(y)\n}}")),
        "private_member"
    );
    assert_eq!(
        output(&format!("{bag}match b {{\n  Bag(a, ..._) => print(a)\n}}")),
        "1"
    );
}

#[test]
fn a_shared_class_const_keeps_its_object_and_its_var_fields_can_change() {
    let types = (
        "game/story.check",
        "shared class Story(lines: List<String>, var position = 0)",
    );
    let story = ("game/story.con", "Story(lines = [\"a\"])");
    let main = |code: &str| ("main.check", format!("import \"game/\"\n{code}"));
    let changes = main(
        "func show() { print(story.position) }\nstory.position += 1\nshow()\nlet again = story\nagain.position += 1\nshow()",
    );
    assert_eq!(
        files_output(&[(changes.0, &changes.1), types, story]),
        "1\n2"
    );
    let replaced = main("story = Story(lines = [])");
    assert_eq!(
        files_error(&[(replaced.0, &replaced.1), types, story]),
        "assign_to_let"
    );
    let shadowed = main("var story = 1\nstory += 1\nprint(story)");
    assert_eq!(
        files_output(&[(shadowed.0, &shadowed.1), types, story]),
        "2"
    );
}

#[test]
fn a_call_that_changes_a_narrowed_global_undoes_the_narrowing() {
    let map = "var m = [\"a\" = 1]\nfunc clear() { m.remove(\"a\") }\nfunc look() -> Int { m.length() }\nlet k = \"a\"\n";
    assert_eq!(
        first_error(&format!(
            "{map}if m.contains(k) {{\n  clear()\n  print(m[k] + 1)\n}}"
        )),
        "invalid_operand_types"
    );
    assert_eq!(
        output(&format!(
            "{map}if m.contains(k) {{\n  m[k] += 1\n  let v = m[k]\n  clear()\n  print(v)\n}}"
        )),
        "2"
    );
    assert_eq!(
        first_error(&format!(
            "{map}if m.contains(k) {{\n  for _ in 0..2 {{\n    print(m[k])\n    clear()\n  }}\n}}"
        )),
        "unhandled_maybe"
    );
    assert_eq!(
        first_error(&format!(
            "{map}if m.contains(k) {{\n  while m[k] > 0 {{\n    clear()\n  }}\n}}"
        )),
        "unhandled_maybe"
    );
    assert_eq!(
        output(&format!(
            "{map}if m.contains(k) {{\n  print(look())\n  print(m[k] + 1)\n}}"
        )),
        "1\n2"
    );
    let list = "var xs = [1, 2]\nclass Box {\n  func drop() { xs.pop() }\n}\nlet b = Box()\nfor i in xs.indices() {\n  print(xs[i] + 1)\n  b.drop()\n}";
    assert_eq!(first_error(list), "unhandled_maybe");
}

#[test]
fn a_call_through_a_function_value_that_changes_a_narrowed_global_undoes_the_narrowing() {
    let map = "var m = [\"a\" = 1]\nfunc clear() { m = [\"b\" = 2] }\nfunc apply(g: func()) { g() }\nfunc forward(g: func()) { apply(g) }\ninterface Wipe { func wipe() }\nclass W: Wipe {\n  func wipe() { clear() }\n}\nlet w: Wipe = W()\nclass H(f: func())\nfunc maker() -> func() { clear }\nlet k = \"a\"\n";
    let in_branch =
        |body: &str| format!("{map}if m.contains(k) {{\n  {body}\n  print(m[k] + 1)\n}}");
    for call in [
        "let f = clear\n  f()",
        "apply(clear)",
        "forward(clear)",
        "apply(H(clear).f)",
        "apply(func() => clear())",
        "w.wipe()",
        "let g = H(clear).f\n  g()",
        "for g in [clear] { g() }",
        "let g = maker()\n  g()",
        "var f = func() { }\n  for _ in 0..2 {\n    f()\n    f = clear\n  }",
    ] {
        assert_eq!(
            first_error(&in_branch(call)),
            "invalid_operand_types",
            "{call}"
        );
    }
    assert_eq!(output(&in_branch("let f = func() => clear()")), "2");
    assert_eq!(output(&in_branch("apply(func() { })")), "2");
    assert_eq!(output(&in_branch("forward(func() { })")), "2");
    assert_eq!(
        first_error(&format!(
            "{map}func run(g: func()) {{\n  if m.contains(k) {{\n    g()\n    print(m[k] + 1)\n  }}\n}}"
        )),
        "invalid_operand_types"
    );
}

#[test]
fn an_implement_block_can_bound_or_nest_its_type_parameters() {
    let has = "implement List<T: Eq> {\n  func has(x: T) -> Bool {\n    for y in this { if y == x { return true } }\n    false\n  }\n}\n";
    assert_eq!(output(&format!("{has}print([1, 2].has(2))")), "true");
    assert_eq!(
        first_error(&format!("{has}let f = func() {{ }}\nprint([f].has(f))")),
        "unmet_constraint"
    );
    let flat = "implement Maybe<Maybe<T>> {\n  func flat() -> T? {\n    match this {\n      Some(inner) => inner\n      None => None\n    }\n  }\n}\n";
    assert_eq!(
        output(&format!(
            "{flat}let x: Int?? = Some(Some(1))\nprint(x.flat())"
        )),
        "Some(1)"
    );
    assert_eq!(
        first_error(&format!("{flat}let y: Int? = Some(1)\nprint(y.flat())")),
        "unknown_method"
    );
}

#[test]
fn an_interface_names_the_implementing_type_as_this() {
    let src = |param: &str| {
        format!(
            "interface Bigger {{\n  func bigger(other: This) -> Bool\n}}\nclass P(n: Int)\nimplement Bigger for P {{\n  func bigger(other: {param}) -> Bool {{ true }}\n}}\nfunc pick<T: Bigger>(a: T, b: T) -> T {{\n  if a.bigger(b) {{ a }} else {{ b }}\n}}\nprint(pick(P(1), P(2)).n)"
        )
    };
    assert_eq!(output(&src("P")), "1");
    assert_eq!(first_error(&src("Int")), "wrong_implementation");
}

#[test]
fn comparable_types_order_with_compare_and_comparison_operators() {
    let p = "class P(n: Int)\nimplement Comparable for P {\n  func compare(other: P) -> Ordering { this.n.compare(other.n) }\n}\nfunc least<T: Comparable>(a: T, b: T) -> T { if a < b { a } else { b } }\n";
    assert_eq!(
        output(&format!(
            "{p}print(P(1) < P(2))\nprint(P(3) <= P(2))\nprint(least(P(5), P(4)).n)\nprint(least(\"x\", \"w\"))"
        )),
        "true\nfalse\n4\nw"
    );
    assert_eq!(
        output("print(2.compare(1))\nprint((0.0 / 0.0).compare(1.0))\nprint(\"a\".compare(\"b\"))"),
        "Greater\nGreater\nLess"
    );
    assert_eq!(
        first_error("class Q(n: Int)\nprint(Q(1) < Q(2))"),
        "invalid_operand_types"
    );
    assert_eq!(
        output("enum Mood {\n  Equal\n  Other\n}\nlet m: Mood = Equal\nprint(m)"),
        "Equal"
    );
}

#[test]
fn lists_find_test_order_and_sum_their_items() {
    let xs = "var xs = [3, 1, 2]\n";
    for (call, expected) in [
        ("xs.find(func(x) => x < 3)", "Some(1)"),
        ("xs.any(func(x) => x > 2)", "true"),
        ("xs.all(func(x) => x > 1)", "false"),
        ("xs.indexOf(2)", "Some(2)"),
        ("xs.indexOf(7)", "None"),
        ("xs.sorted()", "[1, 2, 3]"),
        ("xs.reversed()", "[2, 1, 3]"),
        ("xs.sum()", "6"),
        ("xs.min()", "Some(1)"),
        ("xs.max()", "Some(3)"),
        ("[1.5, 2.5].sum()", "4.0"),
        ("[\"b\", \"a\"].sorted()", "[\"a\", \"b\"]"),
        ("[0.0 / 0.0, 2.0, 1.0].sorted()", "[1.0, 2.0, NaN]"),
    ] {
        assert_eq!(output(&format!("{xs}print({call})")), expected, "{call}");
    }
    assert_eq!(
        output(&format!("{xs}xs.insert(1, 9)\nxs.insert(4, 8)\nprint(xs)")),
        "[3, 9, 1, 2, 8]"
    );
    assert_eq!(output("let e: List<Int> = []\nprint(e.min())"), "None");
    panics_with(&format!("{xs}xs.insert(5, 0)"), "index_out_of_range");
    assert_eq!(
        first_error("let ys = [1]\nys.insert(0, 2)"),
        "change_let_collection"
    );
    assert_eq!(first_error("print([\"a\"].sum())"), "unknown_method");
}

#[test]
fn lists_fold_count_take_skip_zip_and_flat_map() {
    let xs = "let xs = [1, 2, 3, 4]\nlet e: List<Int> = []\n";
    for (call, expected) in [
        ("xs.count(func(x) => x > 2)", "2"),
        ("xs.fold(0, func(a, x) => a + x)", "10"),
        ("xs.fold(\"\", func(a, x) => a + x.toString())", "1234"),
        ("xs.reduce(func(a, b) => a * b)", "Some(24)"),
        ("e.reduce(func(a, b) => a + b)", "None"),
        ("xs.take(2)", "[1, 2]"),
        ("xs.take(-1)", "[]"),
        ("xs.skip(3)", "[4]"),
        ("xs.skip(9)", "[]"),
        ("xs.zip([\"a\", \"b\"])", "[(1, \"a\"), (2, \"b\")]"),
        ("xs.flatMap(func(x) => [x, x])", "[1, 1, 2, 2, 3, 3, 4, 4]"),
    ] {
        assert_eq!(output(&format!("{xs}print({call})")), expected, "{call}");
    }
}

#[test]
fn sorted_by_keeps_equal_keys_in_their_order() {
    let src = "let ps = [(\"ana\", 31), (\"bo\", 25), (\"cy\", 31)]\nprint(ps.sortedBy(func(p) => p.1).map(func(p) => p.0))";
    assert_eq!(output(src), "[\"bo\", \"ana\", \"cy\"]");
}

#[test]
fn a_list_sliced_by_a_range_clamps_to_the_list() {
    let xs = "let xs = [\"a\", \"b\", \"c\", \"d\"]\nlet one = 1\nlet r = 0..2\n";
    for (slice, expected) in [
        ("xs[1..3]", "[\"b\", \"c\"]"),
        ("xs[1..=3]", "[\"b\", \"c\", \"d\"]"),
        ("xs[2..10]", "[\"c\", \"d\"]"),
        ("xs[-5..2]", "[\"a\", \"b\"]"),
        ("xs[3..one]", "[]"),
        ("xs[r]", "[\"a\", \"b\"]"),
    ] {
        assert_eq!(output(&format!("{xs}print({slice})")), expected, "{slice}");
    }
    assert_eq!(
        output("var xs = [1, 2]\nlet ys = xs[0..1]\nxs.push(3)\nprint(ys)"),
        "[1]"
    );
}

#[test]
fn an_open_range_runs_until_break_and_slices_to_the_end() {
    let src = "for i in 5.. {\n  if i > 7 { break }\n  print(i)\n}\nprint([1, 2, 3][1..])\nprint(\"hello\"[3..])\nprint((2..).take(3))\nprint((2..).take(0))";
    assert_eq!(output(src), "5\n6\n7\n[2, 3]\nlo\n[2, 3, 4]\n[]");
}

#[test]
fn ranges_step_and_reverse_into_lists() {
    for (call, expected) in [
        ("(0..10).step(3)", "[0, 3, 6, 9]"),
        ("(0..=9).step(3)", "[0, 3, 6, 9]"),
        ("(0..3).reversed()", "[2, 1, 0]"),
        ("(1..=3).reversed()", "[3, 2, 1]"),
        ("(0..6).step(2).reversed()", "[4, 2, 0]"),
    ] {
        assert_eq!(output(&format!("print({call})")), expected, "{call}");
    }
    panics_with("print((0..3).step(0))", "step_not_positive");
    panics_with("print((0..3).step(-1))", "step_not_positive");
    panics_with("print((5..).reversed())", "open_range_without_end");
    panics_with("print((5..).step(2))", "open_range_without_end");
}

#[test]
fn sorting_keeps_equal_items_in_their_order() {
    let src = "class P(key: Int, tag: String)\nimplement Comparable for P {\n  func compare(other: P) -> Ordering { this.key.compare(other.key) }\n}\nlet ps = [P(2, \"a\"), P(1, \"b\"), P(2, \"c\"), P(1, \"d\")]\nprint(ps.sorted().map(func(p) => p.tag))\nprint(ps.min())";
    assert_eq!(
        output(src),
        "[\"b\", \"d\", \"a\", \"c\"]\nSome(P(key = 1, tag = \"b\"))"
    );
}

#[test]
fn std_methods_that_take_a_function_keep_narrowing() {
    let src = "var m = [\"a\" = 1]\nlet k = \"a\"\nif m.contains(k) {\n  print([1].map(func(x) => x + 1).filter(func(x) => x > 0).any(func(x) => x > 1))\n  print(m[k] + 1)\n}";
    assert_eq!(output(src), "true\n2");
}

#[test]
fn flatten_removes_one_layer_of_maybe() {
    assert_eq!(
        output(
            "let x: Int?? = Some(Some(1))\nprint(x.flatten())\nlet y: Int?? = Some(None)\nprint(y.flatten())"
        ),
        "Some(1)\nNone"
    );
    assert_eq!(
        first_error("let x: Int? = Some(1)\nprint(x.flatten())"),
        "unknown_method"
    );
}

#[test]
fn a_panic_inside_std_points_at_the_users_call() {
    assert_eq!(
        panic_text("print([9223372036854775807, 1].sum())"),
        "panic[integer_overflow]: [This number got too big for an Int]\n --> test.check:1:7\n"
    );
    let text = panic_text("print([1, 0].map(func(x) => 10 / x))");
    assert!(!text.contains("lib/std"), "{text}");
}

#[test]
fn comparison_operators_use_a_users_compare_on_maybe_and_list() {
    let src = "implement Comparable for Maybe<T> {\n  func compare(other: T?) -> Ordering { Less }\n}\nimplement Comparable for List<T> {\n  func compare(other: List<T>) -> Ordering { this.length().compare(other.length()) }\n}\nlet a: Int? = Some(1)\nprint(a < a)\nprint([1, 2] < [5])\nprint([[1, 2], [3]].sorted())";
    assert_eq!(output(src), "true\nfalse\n[[3], [1, 2]]");
}

#[test]
fn an_implement_bound_must_be_on_a_parameter() {
    assert_eq!(
        first_error("implement List<Int: Eq> {\n  func z() -> Int { 1 }\n}"),
        "bound_on_concrete_type"
    );
}

#[test]
fn a_generic_caller_of_contains_needs_eq() {
    let has = |bound: &str| {
        format!(
            "func has<T{bound}>(xs: List<T>, x: T) -> Bool {{ xs.contains(x) }}\nprint(has([1], 1))"
        )
    };
    assert_eq!(first_error(&has("")), "unmet_constraint");
    assert_eq!(output(&has(": Eq")), "true");
}

#[test]
fn a_method_with_a_std_methods_name_replaces_it_with_a_warning() {
    let src =
        "implement List<T> {\n  func push(item: T) { }\n}\nvar xs = [1]\nxs.push(2)\nprint(xs)";
    assert_eq!(warnings(src), ["replaces_std_method"]);
    assert_eq!(output(src), "[1]");
}

#[test]
fn optional_chaining_reads_through_some_and_stops_at_none() {
    let src = "class Tag(name: String)\nclass Item(tag: Tag?)\nlet items = [Item(Some(Tag(\"a\"))), Item(None)]\nprint(items.first()?.tag?.name)\nprint(items.last()?.tag?.name)\nlet none: Item? = None\nprint(none?.tag?.name)\nlet words: String[]? = Some([\"x\", \"y\"])\nprint(words?[1])\nprint(words?.length())";
    assert_eq!(output(src), "Some(\"a\")\nNone\nNone\nSome(\"y\")\nSome(2)");
}

#[test]
fn optional_chaining_needs_a_maybe_and_cant_change_its_value() {
    assert_eq!(
        first_error("let n = 1\nprint(n?.toFloat())"),
        "type_mismatch"
    );
    assert_eq!(
        first_error("var xs: Int[]? = Some([])\nxs?.push(1)"),
        "optional_changing_call"
    );
    assert_eq!(
        first_error("class P(n: Int)\nvar p: P? = Some(P(1))\np?.n = 2"),
        "optional_assignment"
    );
    assert_eq!(
        first_error("var xs: Int[]? = Some([1])\nxs?[0] += 1"),
        "optional_assignment"
    );
}

#[test]
fn optional_chaining_never_doubles_a_maybe() {
    let src = "class Tag(name: String)\nclass Item(tag: Tag?)\nlet item: Item? = Some(Item(Some(Tag(\"a\"))))\nprint(item?.tag)";
    assert_eq!(output(src), "Some(Tag(name = \"a\"))");
}

#[test]
fn json_parses_into_dyn_keeping_nulls_as_none() {
    let src = r#"let d = Json.parse(r"""
  {"n": 1, "x": 1.5, "items": [1, null, "a", true], "gone": null}
  """).orPanic()
print(d.n)
print(d.x)
print(d.items)
print(d.gone)
print(d.hasKey("gone"))
print(d.hasKey("other"))"#;
    assert_eq!(
        output(src),
        "Some(Int(1))\nSome(Float(1.5))\nSome(List([Some(Int(1)), None, Some(String(\"a\")), Some(Bool(true))]))\nNone\ntrue\nfalse"
    );
}

#[test]
fn json_that_isnt_a_value_is_a_parse_error_at_its_position() {
    let src = r#"print(Json.parse(r"""
  {"a": }
  """))
print(Json.parse("null"))
print(Json.parse(""))"#;
    assert_eq!(
        output(src),
        "Err(check.std.ParseError(line = 1, column = 7))\nErr(check.std.ParseError(line = 1, column = 1))\nErr(check.std.ParseError(line = 1, column = 1))"
    );
}

#[test]
fn untyped_con_parses_any_names_into_the_json_shape() {
    let src = r#"let d = Data.parse(r"""
  kind = Kind.Game(maxPlayers = 8)
  link = Link("x")
  sky = Sky.None
  place = place.Place(size = (4, -2))
  mixed = [1, "a", None]
  label = None
  """).orPanic()
print(d.kind)
print(d.link)
print(d.sky)
print(d.place)
print(d.mixed)
print(d.hasKey("label"))"#;
    assert_eq!(
        output(src),
        [
            "Some(Object([\"type\" = Some(String(\"Kind.Game\")), \"maxPlayers\" = Some(Int(8))]))",
            "Some(Object([\"type\" = Some(String(\"Link\")), \"0\" = Some(String(\"x\"))]))",
            "Some(String(\"None\"))",
            "Some(Object([\"type\" = Some(String(\"place.Place\")), \"size\" = Some(List([Some(Int(4)), Some(Int(-2))]))]))",
            "Some(List([Some(Int(1)), Some(String(\"a\")), None]))",
            "true",
        ]
        .join("\n")
    );
}

#[test]
fn untyped_con_refuses_code_and_a_type_argument() {
    let src = r#"print(Data.parse("x = 1 + 2"))
print(Data.parse("x = Game(type = 3)"))"#;
    assert_eq!(
        output(src),
        "Err(check.std.ParseError(line = 1, column = 5))\nErr(check.std.ParseError(line = 1, column = 17))"
    );
}

const DYN_TYPES: &str = "enum Shape {
  Square
  Circle(radius: Float)
}
enum Link {
  Web(String)
  None
}
class Item(name: String, size: (Int, Int), shape: Shape = Shape.Square, link: Link = Link.None)
class Typed(type: String)
class User {
  let name: String
  let age: Int = 0
  let items: Item[] = []
  var greeting = \"\"
  init { this.greeting = \"Hi {this.name}\" }
}
";

#[test]
fn as_reads_a_dyn_as_any_type_with_defaults_and_init() {
    let src = format!(
        r#"{DYN_TYPES}let d = Json.parse(r"""
  {{"user": {{"name": "Ana", "items": [{{"name": "a", "size": [1, 2], "shape": {{"type": "Circle", "radius": 2}}}}, {{"name": "b", "size": [3, 4], "shape": "Square"}}]}}}}
  """).orPanic()
print(d.user?.name as String ?? "anon")
print(d.nobody?.name as String ?? "anon")
print(d.user?.items?[1] as Item)
print(d.user as? User)"#
    );
    assert_eq!(
        output(&src),
        [
            "Ana",
            "anon",
            "Some(Item(name = \"b\", size = (3, 4), shape = Square, link = None))",
            "Ok(User(name = \"Ana\", age = 0, items = [Item(name = \"a\", size = (1, 2), shape = Circle(radius = 2.0), link = None), Item(name = \"b\", size = (3, 4), shape = Square, link = None)], greeting = \"Hi Ana\"))",
        ]
        .join("\n")
    );
}

#[test]
fn as_result_names_the_path_and_type_that_didnt_fit() {
    let src = format!(
        r#"{DYN_TYPES}let d = Json.parse(r"""
  {{"name": "Ana", "items": [{{"name": "a", "size": [1, 2]}}, {{"name": "b", "size": [1]}}]}}
  """).orPanic()
print(d as? User)"#
    );
    assert_eq!(
        output(&src),
        "Err(check.std.ShapeError(path = \"items[1].size\", expected = \"(Int, Int)\"))"
    );
}

#[test]
fn numbers_convert_only_from_int_to_float() {
    let src = r#"print(Json.parse("2").orPanic() as Float)
print(Json.parse("2.0").orPanic() as Int)
print(Json.parse("9999999999999999999").orPanic() as Int)"#;
    assert_eq!(output(src), "Some(2.0)\nNone\nNone");
}

#[test]
fn a_type_key_is_a_field_for_a_class_and_a_tag_for_an_enum() {
    let src = format!(
        r#"{DYN_TYPES}let d = Json.parse(r"""
  {{"type": "Circle", "radius": 1}}
  """).orPanic()
print(d as Typed)
print(d as Shape)
print(Data.parse("x = Web(\"u\")").orPanic().x as Link)
print(Data.parse("x = Typed(\"t\")").orPanic().x as Typed)
print(Json.parse(r"""{{"type": "Other.Circle", "radius": 1}}""").orPanic() as Shape)"#
    );
    assert_eq!(
        output(&src),
        "Some(Typed(type = \"Circle\"))\nSome(Circle(radius = 1.0))\nSome(Web(\"u\"))\nSome(Typed(type = \"t\"))\nNone"
    );
}

#[test]
fn a_typed_value_converts_to_dyn_and_back() {
    let src = format!(
        r#"{DYN_TYPES}let item = Item("a", (1, 2), shape = Shape.Circle(2.0), link = Link.Web("u"))
let d: Dyn = item
print(d as? Item)
let r: Dyn = (name = "x", tags = ["a"])
print(r.tags?[0])
let scores: Dyn = ["ana" = 3]
print(scores.ana as Int)
let xs: Int?[] = [1, None]
let l: Dyn = xs
print(l as Int?[])
let first: Dyn? = xs[0]
print(first)"#
    );
    assert_eq!(
        output(&src),
        "Ok(Item(name = \"a\", size = (1, 2), shape = Circle(radius = 2.0), link = Web(\"u\")))\nSome(String(\"a\"))\nSome(3)\nSome([Some(1), None])\nSome(Int(1))"
    );
}

#[test]
fn dyn_needs_a_check_before_use() {
    assert_eq!(
        first_error("let d = Json.parse(\"1\").orPanic()\nprint(d + 1)"),
        "invalid_operand_types"
    );
    assert_eq!(
        first_error("shared class C(n: Int)\nlet d: Dyn = C(1)"),
        "type_mismatch"
    );
    assert_eq!(first_error("let n = 1\nprint(n as Int)"), "type_mismatch");
    assert_eq!(
        first_error("let xs: Int[] = []\nlet d: Dyn = xs.first()"),
        "unhandled_maybe"
    );
    assert_eq!(
        first_error("let d = Json.parse(\"1\").orPanic()\nprint(d == d)"),
        "invalid_operand_types"
    );
    assert_eq!(
        first_error("let d = Json.parse(\"1\").orPanic()\nprint(d as? Map<Int, Int>)"),
        "type_mismatch"
    );
    let src = "let d = Json.parse(\"3\").orPanic()\nmatch d {\n  Int(n) => print(n + 1)\n  _ => print(\"other\")\n}";
    assert_eq!(output(src), "4");
}

#[test]
fn as_reads_a_field_whose_type_comes_from_its_default() {
    let src = r#"class Note(title: String, var tags = [""])
let d = Json.parse(r"""{"title": "a", "tags": ["x", "y"]}""").orPanic()
print(d as Note)"#;
    assert_eq!(
        output(src),
        "Some(Note(title = \"a\", tags = [\"x\", \"y\"]))"
    );
}

#[test]
fn a_char_prints_bare_alone_and_quoted_inside_values() {
    prints("'a'", "a");
    prints("['a', '\\'', '\\n', 'é']", "['a', '\\'', '\\n', 'é']");
    prints("Some('z')", "Some('z')");
    assert_eq!(
        output("class Sep {\n  const comma = ','\n}\nprint(Sep.comma)"),
        ","
    );
    assert_eq!(output("let c = '😀'\nprint(\"got {c}\")"), "got 😀");
}

#[test]
fn chars_compare_by_code_point_and_work_as_keys_and_patterns() {
    prints("'a' < 'b'", "true");
    prints("'a' == 'a'", "true");
    prints("['c', 'a', 'b'].sorted()", "['a', 'b', 'c']");
    prints("['x' = 1]['x']", "Some(1)");
    assert_eq!(
        output("match 'b' {\n  'a' => print(1)\n  'b' => print(2)\n  _ => print(3)\n}"),
        "2"
    );
}

#[test]
fn and_and_or_skip_a_right_side_that_could_leave_the_function() {
    assert_eq!(
        output(
            "func g() -> Bool? {\n  print(\"g called\")\n  None\n}\nfunc f(x: Bool) -> Bool? {\n  Some(x and (try g()))\n}\nfunc h(x: Bool) -> Bool? {\n  Some(x or (try g()))\n}\nprint(f(false))\nprint(h(true))\nfor i in 0..3 {\n  if i == 0 or (if i == 0 { break } else { true }) {\n    print(\"loop {i}\")\n  }\n}\n"
        ),
        "Some(false)\nSome(true)\nloop 0\nloop 1\nloop 2"
    );
}

#[test]
fn a_call_with_try_in_an_argument_still_runs_ref_indexes_and_values_in_order() {
    assert_eq!(
        output(
            "func idx() -> Int {\n  print(\"idx\")\n  0\n}\nfunc val(s: String) -> String {\n  print(\"val\")\n  s\n}\nfunc maybe(s: String) -> Int? { Int.parse(s) }\nfunc bump(ref n: Int, s: String, k: Int) {\n  n += k\n}\nfunc go(s: String) -> Int? {\n  var xs = [1, 2]\n  bump(xs[idx()], val(s), try maybe(s))\n  print(xs)\n  Some(1)\n}\nprint(go(\"5\"))\n"
        ),
        "idx\nval\n[6, 2]\nSome(1)"
    );
}

#[test]
fn a_char_literal_holds_exactly_one_scalar_value() {
    assert_eq!(first_error("let c = 'ab'"), "not_one_char");
    assert_eq!(first_error("let c = ''"), "not_one_char");
    assert_eq!(first_error("let c = '👍🏽'"), "not_one_char");
    assert_eq!(first_error("let c = 'a"), "unclosed_char");
}

#[test]
fn length_and_chars_count_unicode_scalar_values() {
    prints("\"café👍🏽\".length()", "6");
    prints("\"café\".chars()", "['c', 'a', 'f', 'é']");
}

#[test]
fn indexing_a_string_gives_a_char_by_position_or_none() {
    prints("\"café\"[3]", "Some('é')");
    prints("\"café\"[4]", "None");
    prints("\"café\"[-1]", "None");
}

#[test]
fn slicing_a_string_clamps_to_its_length() {
    prints("\"abcdef\"[1..3]", "bc");
    prints("\"abcdef\"[1..=3]", "bcd");
    prints("\"abc\"[1..10]", "bc");
    prints("\"abc\"[5..9]", "");
    prints("\"aé😀b\"[1..3]", "é😀");
    prints("\"abc\"[1..4294967296]", "bc");
    assert_eq!(
        output("let start = 5000000000\nprint(\"abc\"[start..2] == \"\")"),
        "true"
    );
}

#[test]
fn string_methods_search_split_and_pad() {
    prints("\"hello\".startsWith(\"he\")", "true");
    prints("\"hello\".endsWith(\"he\")", "false");
    prints("\"héllo\".indexOf(\"llo\")", "Some(2)");
    prints("\"hello\".indexOf(\"z\")", "None");
    prints("\"a\\nb\\r\\nc\\n\".lines()", "[\"a\", \"b\", \"c\"]");
    prints("\"ab\".repeat(3)", "ababab");
    prints("\"7\".padStart(3, \"0\")", "007");
    prints("\"ab\".padEnd(5, \"xy\") + \"|\"", "abxyx|");
    prints("\"long\".padStart(2)", "long");
    prints("\"héllo\".reversed()", "olléh");
}

#[test]
fn char_methods_classify_and_change_case() {
    prints("'é'.isLetter()", "true");
    prints("'7'.isDigit()", "true");
    prints("' '.isWhitespace()", "true");
    prints("'é'.upper()", "É");
    prints("'ß'.upper()", "ß");
    prints("\"ß\".upper()", "SS");
    prints("'A'.code()", "65");
}

#[test]
fn to_string_matches_interpolation() {
    for value in ["5", "(-2.5)", "1e21", "true", "\"hi\"", "'x'"] {
        prints(&format!("{value}.toString() == \"{{{value}}}\""), "true");
    }
}

#[test]
fn fixed_rounds_the_exact_value_of_the_float() {
    prints("3.14159.fixed(2)", "3.14");
    prints("2.675.fixed(2)", "2.67");
    prints("2.5.fixed(0)", "2");
    prints("1.0.fixed(3)", "1.000");
    prints("(0.0 / 0.0).fixed(2)", "NaN");
    panics_with("print(1.5.fixed(-1))", "digits_out_of_range");
    panics_with("print(1.0.fixed(70000))", "digits_out_of_range");
    prints("(-0.0).abs()", "0.0");
}

#[test]
fn math_methods_follow_the_number_rules() {
    prints("(-3).abs()", "3");
    prints("(-2.5).abs()", "2.5");
    prints("2.0.sqrt()", "1.4142135623730951");
    prints("(-1.0).sqrt()", "NaN");
    prints("15.clamp(0, 10)", "10");
    prints("(-0.5).clamp(0.0, 1.0)", "0.0");
    prints("min(3, 7)", "3");
    prints("max('a', 'z')", "z");
    prints("Float.pi", "3.141592653589793");
    panics_with(
        "let n = -9223372036854775807 - 1\nprint(n.abs())",
        "integer_overflow",
    );
}

fn seeded(src: &str) -> String {
    let mem = MemFiles(HashMap::from([("test.check".to_string(), src.to_string())]));
    let mut out = Vec::new();
    let report = run_program(
        "test.check",
        &mem,
        false,
        Some(42),
        &mut Cursor::new(Vec::new()),
        &mut out,
    );
    finished(report, out, src)
}

#[test]
fn random_gives_the_same_numbers_for_the_same_seed() {
    let src = "var rolls: List<Int> = []\nfor _ in 0..8 {\n  rolls.push(random(1..=6))\n}\nprint(rolls)\nprint(randomFloat())";
    assert_eq!(seeded(src), "[2, 2, 1, 1, 5, 1, 2, 3]\n0.3399310389170206");
    panics_with("print(random(3..3))", "empty_random_range");
}

#[test]
fn a_name_bound_to_a_value_that_never_arrives_can_still_be_used() {
    assert_eq!(
        output(
            "func pick(n: Int) -> Int {\n  let x = if n > 0 { return 1 } else { return 2 }\n  print(x)\n  x\n}\nprint(pick(1))"
        ),
        "1"
    );
    panics_with("let y = panic(\"boom\")\nlet z = y", "panic_called");
}

/// Each test's name, its failure text, and what it printed, for the tests in `files`, run from
/// the first file.
fn test_results(files: &[(&str, &str)]) -> Vec<(String, Option<String>, String)> {
    let mem = MemFiles(
        files
            .iter()
            .map(|(p, s)| (p.to_string(), s.to_string()))
            .collect(),
    );
    let report = run_tests(files[0].0, mem);
    let errors: Vec<String> = (report.diagnostics.iter())
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.code.to_string())
        .collect();
    assert!(errors.is_empty(), "unexpected errors {errors:?}");
    (report.tests.into_iter())
        .map(|t| (t.name, t.failure, t.output))
        .collect()
}

fn failures(src: &str) -> Vec<(String, Option<String>)> {
    (test_results(&[("test.check", src)]).into_iter())
        .map(|(name, failure, _)| (name, failure))
        .collect()
}

fn failure_code(failure: &Option<String>) -> Option<&str> {
    let failure = failure.as_deref()?;
    failure.strip_prefix("panic[")?.split(']').next()
}

#[test]
fn a_test_passes_unless_an_assert_fails() {
    let results = failures(
        "test func holds() { assert(1 + 1 == 2) }\ntest func fails() { assert(1 + 1 == 3, \"maths\") }",
    );
    assert_eq!(results[0], ("test.check holds".to_string(), None));
    assert_eq!(results[1].0, "test.check fails");
    assert_eq!(failure_code(&results[1].1), Some("assert_failed"));
    assert!(results[1].1.as_deref().unwrap().contains(": maths\n"));
}

#[test]
fn a_failed_expect_shows_both_values_and_points_at_the_expect() {
    let results = failures(
        "func double(n: Int) -> Int { n * 2 }\n\ntest func doubles() {\n  expect(double(3), 7)\n}",
    );
    let expected = format!(
        "panic[expect_failed]: {}\n    {} 7\n    {} 6\n --> test.check:4:3\n",
        Code::expect_failed.message(),
        Text::label_expected.get(),
        Text::label_actual.get()
    );
    assert_eq!(results[0].1.as_deref(), Some(expected.as_str()));
    let results = failures("test func words() { expect([\"a\"], [\"b\"]) }");
    let failure = results[0].1.as_deref().unwrap();
    assert!(failure.contains(&format!("{} [\"b\"]\n", Text::label_expected.get())));
}

#[test]
fn a_failed_expect_on_text_with_line_breaks_shows_a_line_diff() {
    let results = failures(
        "test func lines() {\n  expect(\"one\\ntwo \\\"2\\\"\\nthree\", \"one\\n2\\nthree\\n\\{four}\")\n}",
    );
    let expected = format!(
        "panic[expect_failed]: {}\n    - {}\n    + {}\n      one\n    - 2\n    + two \"2\"\n      three\n    - {{four}}\n --> test.check:2:3\n",
        Code::expect_failed.message(),
        Text::label_expected.get(),
        Text::label_actual.get()
    );
    assert_eq!(results[0].1.as_deref(), Some(expected.as_str()));
}

#[test]
fn a_failed_expect_keeps_values_with_line_breaks_apart() {
    let results = failures(
        "class Line: Printable {\n  let n: Int\n  func toString() -> String { \"{this.n}\\n:\" }\n}\n\
         test func lines() { expect(Line(1), Line(2)) }",
    );
    let expected = format!(
        "panic[expect_failed]: {}\n    {} 2\n:\n    {} 1\n:\n --> test.check:5:21\n",
        Code::expect_failed.message(),
        Text::label_expected.get(),
        Text::label_actual.get()
    );
    assert_eq!(results[0].1.as_deref(), Some(expected.as_str()));
}

#[test]
fn a_panic_in_a_called_function_fails_only_its_test() {
    let results = failures(
        "func split(n: Int) -> Int { 10 div n }\ntest func splits() { print(split(0)) }\ntest func runsAfter() { expect(1, 1) }",
    );
    let failure = results[0].1.as_deref().unwrap();
    assert!(failure.starts_with("panic[division_by_zero]"), "{failure}");
    assert!(
        failure.ends_with(" --> test.check:1:29\n    at test.check:2:28\n"),
        "{failure}"
    );
    assert_eq!(results[1].1, None);
}

#[test]
fn a_test_ending_on_a_failed_try_fails_where_it_stopped() {
    let results = failures("test func parses() {\n  let n = try Int.parse(\"x\")\n  print(n)\n}");
    let expected = format!("{} at test.check:2:11\n", Text::test_stopped.get());
    assert_eq!(results[0].1.as_deref(), Some(expected.as_str()));
}

#[test]
fn a_test_returning_none_fails_at_the_test() {
    let results = failures(
        "test func parses() {\n  let n = try Int.parse(\"1\")\n  if n == 1 { return None }\n}",
    );
    let expected = format!("{} at test.check:1:6\n", Text::test_stopped.get());
    assert_eq!(results[0].1.as_deref(), Some(expected.as_str()));
}

#[test]
fn every_test_starts_from_the_same_seed() {
    let results = test_results(&[(
        "test.check",
        "test func one() { print(random(1..1000)) }\ntest func two() { print(random(1..1000)) }",
    )]);
    assert_eq!(results[0].2, results[1].2);
}

#[test]
fn a_tests_output_is_kept() {
    let results = test_results(&[(
        "test.check",
        "test func fails() {\n  print(\"before\")\n  assert(false)\n}",
    )]);
    assert_eq!(results[0].2, "before\n");
}

#[test]
fn top_level_statements_run_in_a_program_but_not_in_its_tests() {
    let src = "print(\"top\")\ntest func inner() { print(\"test\") }";
    assert_eq!(test_results(&[("test.check", src)])[0].2, "test\n");
    assert_eq!(output(src), "top");
}

#[test]
fn tests_in_imported_code_run_and_tests_in_std_dont() {
    let names: Vec<String> = test_results(&[
        (
            "main.check",
            "import \"lib/\"\ntest func inMain() { expect(triple(1), 3) }",
        ),
        (
            "lib/lib.check",
            "func triple(n: Int) -> Int { n * 3 }\ntest func inLib() { expect(triple(2), 6) }",
        ),
    ])
    .into_iter()
    .map(|(name, ..)| name)
    .collect();
    assert_eq!(names, ["lib/lib.check inLib", "main.check inMain"]);
}

#[test]
fn run_gives_a_programs_output_or_the_error_it_stopped_with() {
    let results = test_results(&[
        (
            "test.check",
            "test func greets() {\n  let r = run(\"hello/\", input = [\"Ana\"])\n  expect(r.output, \"Hi Ana\")\n  expect(r.error, None)\n}\n\
             test func panics() { expect(run(\"panics.check\").error, Some(\"panic_called\")) }\n\
             test func stops() { expect(run(\"stops.check\").error, Some(\"try_stopped\")) }\n\
             test func doesntCheck() { expect(run(\"broken.check\").error, Some(\"type_mismatch\")) }\n\
             test func missing() { expect(run(\"nope.check\").error, Some(\"missing_import\")) }",
        ),
        (
            "hello/main.check",
            "let name = input() ?? \"nobody\"\nprint(\"Hi {name}\")",
        ),
        ("panics.check", "print(\"x\")\npanic(\"boom\")"),
        ("stops.check", "let n = try Int.parse(\"x\")"),
        ("broken.check", "let n: Int = \"x\""),
    ]);
    for (name, failure, _) in results {
        assert_eq!(failure, None, "{name}");
    }
}

#[test]
fn no_test_runs_when_a_const_fails() {
    let src = "class Game {\n  const bad = 1 div 0\n}\ntest func doesnt() { expect(1, 1) }";
    let files = MemFiles([("test.check".to_string(), src.to_string())].into());
    let report = run_tests("test.check", files);
    assert!(report.tests.is_empty());
    assert_eq!(report.diagnostics[0].code, Code::division_by_zero);
}

#[test]
fn a_test_using_top_level_variables_is_an_error() {
    let globals = "let lives = 3\nvar score = 0\nfunc getLives() -> Int { lives }\n";
    for test in [
        "test func t() { expect(lives, 3) }",
        "test func t() { expect(getLives(), 3) }",
        "func bump() { score += 1 }\ntest func t() { bump() }",
        "test func t() {\n  let f = getLives\n  expect(f(), 3)\n}",
        "test func t() {\n  let f = func() => lives\n  expect(f(), 3)\n}",
        "func count(n: Int) -> Int { if n == 0 { lives } else { count(n - 1) } }\ntest func t() { expect(count(2), 3) }",
        "class P(name: String)\nimplement P {\n  func lives() -> Int { getLives() }\n}\ntest func t() { expect(P(\"a\").lives(), 3) }",
        "class Q {\n  var n: Int\n  init { score += 1 }\n}\ntest func t() { let q = Q(1) }",
    ] {
        assert_eq!(
            first_error(&format!("{globals}{test}")),
            "test_uses_top_level",
            "{test}"
        );
    }
}

#[test]
fn a_test_calling_a_function_value_it_was_given_is_fine() {
    let src = "func apply(f: func() -> Int) -> Int { f() }\nclass Box(f: func() -> Int)\n\
               test func t() {\n  expect(apply(func() => 3), 3)\n  let f = Box(func() => 4).f\n  expect(f(), 4)\n}";
    assert_eq!(first_error(src), "");
}

#[test]
fn a_test_takes_nothing_and_nothing_calls_it() {
    assert_eq!(
        first_error("test func t(n: Int) { }"),
        "test_with_parameters"
    );
    assert_eq!(
        first_error("test func t() -> Int { 1 }"),
        "test_with_parameters"
    );
    assert_eq!(
        first_error("test func t() { }\ntest func u() { t() }"),
        "test_called"
    );
    assert_eq!(first_error("test func t() { }\nlet f = t"), "test_called");
}

#[test]
fn run_is_only_for_tests() {
    assert_eq!(
        first_error("print(run(\"a.check\").output)"),
        "run_outside_test"
    );
    assert_eq!(
        first_error("func f() { print(run(\"a.check\").output) }"),
        "run_outside_test"
    );
}

#[test]
fn test_is_a_test_only_before_a_top_level_func() {
    assert_eq!(output("let test = 4\nprint(test)"), "4");
    assert_eq!(
        first_error("class C {\n  test func t() { }\n}"),
        "unexpected_token"
    );
    assert_eq!(
        first_error("func f() {\n  test func t() { }\n}"),
        "unexpected_token"
    );
}

#[test]
fn expect_needs_values_that_can_be_compared() {
    assert_eq!(
        first_error("shared class C(n: Int)\ntest func t() { expect(C(1), C(1)) }"),
        "unmet_constraint"
    );
}

#[test]
fn a_string_in_a_data_file_names_an_enums_variant() {
    let code = (
        "game/level.check",
        "enum Sky { Clear, Storm(wind: Int), Night }\n\
         class Level(name: String, sky: Sky, next: Sky? = None, seen: Map<Sky, Int> = [=])\n\
         func describe(sky: Sky) -> String {\n  match sky { Clear => \"clear\", Storm(w) => \"storm {w}\", Night => \"night\" }\n}",
    );
    let main = (
        "main.check",
        "import \"game/\"\nprint(level.name)\nprint(describe(level.sky))\nprint(level.next)\nprint(level.seen)",
    );
    let level =
        "Level(name = \"Night\", sky = \"Night\", next = \"Clear\", seen = [\"Clear\" = 2])";
    assert_eq!(
        files_output(&[main, code, ("game/level.con", level)]),
        "Night\nnight\nSome(Clear)\n[Clear = 2]"
    );
    assert_eq!(
        files_error(&[main, code, ("game/level.conx", level)]),
        "type_mismatch"
    );
    let in_code = "import \"game/\"\nprint(Level(name = \"One\", sky = \"Night\"))";
    assert_eq!(
        files_error(&[("main.check", in_code), code]),
        "type_mismatch"
    );
}

const COUNTDOWN: &str = "class Countdown(var n: Int)
implement Iterator<Int> for Countdown {
  func next() -> Int? {
    if this.n == 0 { return None }
    this.n -= 1
    Some(this.n + 1)
  }
}
shared class Ticker(var n: Int)
implement Iterator<Int> for Ticker {
  func next() -> Int? {
    if this.n == 0 { return None }
    this.n -= 1
    Some(this.n + 1)
  }
}
class Bag(items: Int[])
implement Iterable<Int> for Bag {
  func iterator() -> Iterator<Int> { this.items.iterator() }
}
func listed(xs: Iterable<Int>) -> Int[] { xs.toList() }
func added<I: Iterable<Int>>(xs: I) -> Int {
  var sum = 0
  for x in xs { sum += x }
  sum
}
";

fn iterates(src: &str) -> String {
    output(&format!("{COUNTDOWN}{src}"))
}

fn iterator_error(src: &str) -> String {
    first_error(&format!("{COUNTDOWN}{src}"))
}

#[test]
fn for_goes_through_a_users_iterator_or_iterable() {
    let src = "for i in Countdown(3) { print(i) }
for i in Ticker(2) { print(i) }
let bag = Bag([7, 8])
for i in bag { print(i) }
for i in bag { print(i) }
let it: Iterator<Int> = Countdown(1)
for i in it { print(i) }
print(added(bag))";
    assert_eq!(iterates(src), "3\n2\n1\n2\n1\n7\n8\n7\n8\n1\n15");
    assert_eq!(
        iterator_error("class Empty {}\nfor x in Empty() {}"),
        "not_iterable"
    );
}

#[test]
fn a_for_leaves_a_value_class_iterator_as_it_was_and_advances_a_shared_one() {
    let src = "let value = Countdown(2)
for i in value { print(i) }
print(value.n)
let ticker = Ticker(2)
for i in ticker { print(i) }
print(ticker.n)";
    assert_eq!(iterates(src), "2\n1\n2\n2\n1\n0");
}

#[test]
fn next_advances_a_var_and_not_a_copy_made_before() {
    let src = "var it: Iterator<Int> = Countdown(3)
let copy = it
print(it.next())
print(it.next())
for i in copy { print(i) }
var its: Iterator<Int>[] = [Countdown(5), Ticker(9)]
print(its[0].next())
print(its[0].next())
print(its[1].next())
func firstTwo<I: Iterator<Int>>(from: I) -> (Int?, Int?) {
  var it = from
  let first = it.next()
  (first, it.next())
}
print(firstTwo(Countdown(8)))
print(firstTwo(Ticker(6)))
func secondOf<I: Iterator<Int>>(var its: I[]) -> Int? {
  its[0].next()
  its[0].next()
}
print(secondOf([Countdown(8)]))
print(secondOf([Ticker(6)]))";
    assert_eq!(
        iterates(src),
        "Some(3)\nSome(2)\n3\n2\n1\nSome(5)\nSome(4)\nSome(9)\n(Some(8), Some(7))\n(Some(6), Some(5))\nSome(7)\nSome(5)"
    );
}

#[test]
fn calling_next_needs_a_var() {
    for src in [
        "let it = Countdown(3)\nit.next()",
        "let it: Iterator<Int> = Countdown(3)\nit.next()",
        "let it: Iterator<Int> = Ticker(3)\nit.next()",
        "let its: Iterator<Int>[] = [Ticker(3)]\nits[0].next()",
        "func f<I: Iterator<Int>>(it: I) { it.next() }",
        "func f() -> Iterator<Int> { Countdown(3) }\nf().next()",
    ] {
        assert_eq!(iterator_error(src), "changes_let", "{src}");
    }
    assert_eq!(
        iterates("let it = Ticker(3)\nprint(it.next())\nprint(it.n)"),
        "Some(3)\n2"
    );
    assert_eq!(
        iterator_error("var it: Iterator<Int>? = Some(Countdown(3))\nit?.next()"),
        "optional_changing_call"
    );
}

#[test]
fn an_iterator_can_wrap_another() {
    let src = "class Doubled(var inner: Iterator<Int>)
implement Iterator<Int> for Doubled {
  func next() -> Int? { Some(try this.inner.next() * 2) }
}
class Paired<A, B>(var a: Iterator<A>, var b: Iterator<B>)
implement Iterator<(A, B)> for Paired<A, B> {
  func next() -> (A, B)? { Some((try this.a.next(), try this.b.next())) }
}
var doubled = Doubled(Countdown(3))
let copy = doubled
print(doubled.next())
for i in Doubled(copy) { print(i) }
for (n, word) in Paired(Doubled(Ticker(5)), [\"a\", \"b\"].iterator()) { print(\"{n}{word}\") }";
    assert_eq!(iterates(src), "Some(6)\n12\n8\n4\n10a\n8b");
}

#[test]
fn a_for_over_an_iterator_stops_at_none_break_or_return() {
    let src = "class Naturals(var n: Int = 0)
implement Iterator<Int> for Naturals {
  func next() -> Int? {
    this.n += 1
    Some(this.n)
  }
}
class Gaps(var left: Int)
implement Iterator<Int?> for Gaps {
  func next() -> Int?? {
    if this.left == 0 { return None }
    this.left -= 1
    Some(if this.left mod 2 == 0 { None } else { Some(this.left) })
  }
}
for gap in Gaps(3) { print(gap) }
for n in Naturals() {
  if n mod 2 == 0 { continue }
  if n > 5 { break }
  print(n)
}
let found = for n in Naturals() { if n * n > 50 { break n } }
print(found)
let missing = for n in Countdown(3) { if n > 5 { break n } }
print(missing)
func firstOver(limit: Int) -> Int {
  for a in Naturals() {
    for b in Countdown(a) { if a * b > limit { return a * 100 + b } }
  }
  0
}
print(firstOver(10))";
    assert_eq!(
        iterates(src),
        "None\nSome(1)\nNone\n1\n3\n5\nSome(8)\nNone\n404"
    );
}

#[test]
fn iterators_with_different_items_work_side_by_side() {
    let src = "class Halves(var x: Float)
implement Iterator<Float> for Halves {
  func next() -> Float? {
    if this.x < 1.0 { return None }
    this.x = this.x / 2.0
    Some(this.x)
  }
}
class Words(var left: String[])
implement Iterator<String> for Words {
  func next() -> String? { this.left.pop() }
}
class Repeated<T>(item: T, var times: Int)
implement Iterator<T> for Repeated<T> {
  func next() -> T? {
    if this.times == 0 { return None }
    this.times -= 1
    Some(this.item)
  }
}
func shown<T>(it: Iterator<T>) -> String {
  var out = \"\"
  for x in it { out += \"{[x]}\" }
  out
}
print(shown(Halves(4.0)))
print(shown(Words([\"b\", \"a\"])))
print(shown(Countdown(2)))
print(shown(Repeated(true, 2)))
print(shown(Repeated(\"hi\", 1)))";
    assert_eq!(
        iterates(src),
        "[2.0][1.0][0.5]\n[\"a\"][\"b\"]\n[2][1]\n[true][true]\n[\"hi\"]"
    );
}

#[test]
fn an_interface_of_numbers_and_floats_calls_only_the_matching_types() {
    let src = "interface Source<T> { func get() -> T }
class Whole(n: Int)
implement Source<Int> for Whole { func get() -> Int { this.n } }
class Part(x: Float)
implement Source<Float> for Part { func get() -> Float { this.x } }
let whole: Source<Int> = Whole(1)
let part: Source<Float> = Part(0.5)
print(whole.get())
print(part.get())";
    assert_eq!(output(src), "1\n0.5");
}

#[test]
fn built_in_collections_are_iterable() {
    let src = "for xs in [listed([1, 2]), listed(Set([3, 4])), listed(5..8), listed(5..=8), listed(3..3)] { print(xs) }
print(added([1, 2]) + added(Set([3, 4])) + added(5..8))
let ages: Iterable<(String, Int)> = [\"ana\" = 31, \"bo\" = 27]
for (name, age) in ages { print(\"{name} {age}\") }
print([\"ana\" = 31].toList())
print(added(9223372036854775806..=9223372036854775807 - 1))
let most = -9223372036854775807 - 1
print(listed(most..most))
print(listed(most..=most))
let open: Iterable<Int> = (9223372036854775806..)
for i in open { print(i) }";
    assert_eq!(
        iterates(src),
        "[1, 2]\n[3, 4]\n[5, 6, 7]\n[5, 6, 7, 8]\n[]\n28\nana 31\nbo 27\n[(\"ana\", 31)]\n9223372036854775806\n[]\n[-9223372036854775808]\n9223372036854775806\n9223372036854775807"
    );
    panics_with("print((0..).toList())", "open_range_without_end");
}

#[test]
fn to_list_collects_an_iterables_items() {
    let src = "class Indexed<T>(items: T[])
implement Iterable<(Int, T)> for Indexed<T> {
  func iterator() -> Iterator<(Int, T)> { this.items.enumerate().iterator() }
}
implement Iterable<Char> for String {
  func iterator() -> Iterator<Char> { this.chars().iterator() }
}
func collected<T>(xs: Iterable<T>) -> T[] { xs.toList() }
func size<T, I: Iterable<T>>(xs: I) -> Int { xs.toList().length() }
print(size(Bag([1, 2])) + size([\"a\"]) + size(['x' = 2]))
print(Bag([1, 2]).toList().map(func(n) => n * 2))
print(Indexed([\"a\", \"b\"]).toList())
print(collected(Indexed([1.5])))
for (i, c) in Indexed(['x']) { print(\"{i}{c}\") }
for c in \"hi\" { print(c) }
print(\"hey\".toList())
print(collected(\"yo\"))";
    assert_eq!(
        iterates(src),
        "4\n[2, 4]\n[(0, \"a\"), (1, \"b\")]\n[(0, 1.5)]\n0x\nh\ni\n['h', 'e', 'y']\n['y', 'o']"
    );
}

#[test]
fn only_an_iterators_next_can_change_this() {
    let named_next = "interface Steps { func next() -> Int }
class S(var n: Int)
implement Steps for S { func next() -> Int { this.n += 1; this.n } }";
    assert_eq!(first_error(named_next), "interface_changes_this");
    let own_iterator = "interface Iterator<T> { func next() -> T? }
class S(var n: Int)
implement Iterator<Int> for S {
  func next() -> Int? {
    this.n += 1
    None
  }
}";
    assert_eq!(first_error(own_iterator), "interface_changes_this");
    let both = "interface Steps { func next() -> Int? }\nimplement Steps for Countdown {}";
    assert_eq!(iterator_error(both), "interface_changes_this");
}

const BUMP: &str = "interface Bump {
  var n: Int
  func bump() { this.n += 1 }
  func twice() {
    this.bump()
    this.bump()
  }
}
";

#[test]
fn a_default_that_changes_this_is_only_for_shared_classes() {
    for src in [
        "class C(var n: Int): Bump",
        "class C(var n: Int)\nimplement Bump for C {}",
    ] {
        assert_eq!(
            first_error(&format!("{BUMP}{src}")),
            "interface_changes_this"
        );
    }
    let src = "shared class S(var n: Int)
implement Bump for S {}
implement S { func thrice() { this.twice(); this.bump() } }
func bumped<B: Bump>(b: B) { b.bump() }
let s = S(0)
s.bump()
print(s.n)
let b: Bump = s
b.twice()
print(s.n)
bumped(s)
bumped(b)
print(b.n)
s.thrice()
print(s.n)";
    assert_eq!(output(&format!("{BUMP}{src}")), "1\n3\n5\n8");
}

#[test]
fn an_interface_can_extend_iterator() {
    let src = "interface Peeking: Iterator<Int> {
  func left() -> Int
  func rest() -> String { \"{this.left()} left\" }
}
implement Peeking for Countdown { func left() -> Int { this.n } }
interface Counting: Iterator<Int> {
  var n: Int
  func next() -> Int? {
    this.n += 1
    Some(this.n)
  }
  func skipped() -> Int? {
    this.next()
    this.next()
  }
}
shared class Counter(var n: Int)
implement Counting for Counter {}
var it: Peeking = Countdown(3)
print(it.next())
print(it.rest())
for i in it { print(i) }
print(it.left())
let counter = Counter(0)
print(counter.next())
print(counter.skipped())
var counting: Counting = counter
print(counting.next())
for i in counting { if i > 5 { break } }
print(counter.n)";
    assert_eq!(
        iterates(src),
        "Some(3)\n2 left\n2\n1\n2\nSome(1)\nSome(3)\nSome(4)\n6"
    );
    let skip = "interface Skipping: Iterator<Int> { func skip() { this.next() } }\nimplement Skipping for Countdown {}";
    assert_eq!(iterator_error(skip), "interface_changes_this");
}

#[test]
fn a_type_with_both_interfaces_is_used_as_the_one_its_type_names() {
    let src = "class Both(var n: Int)
implement Iterator<Int> for Both {
  func next() -> Int? {
    if this.n == 0 { return None }
    this.n -= 1
    Some(this.n)
  }
}
implement Iterable<Int> for Both {
  func iterator() -> Iterator<Int> { [10, 20].iterator() }
}
func through<I: Iterator<Int>>(it: I) { for i in it { print(i) } }
for i in Both(1) { print(i) }
through(Both(1))
print(added(Both(1)))
print(listed(Both(1)))
print(Both(1).toList())";
    assert_eq!(iterates(src), "0\n0\n30\n[10, 20]\n[10, 20]");
}

#[test]
fn a_for_counts_as_calling_next_before_each_pass() {
    let clearing = "var xs = [\"a\" = 1]
class Clearing(var left: Int)
implement Iterator<Int> for Clearing {
  func next() -> Int? {
    xs = [=]
    if this.left == 0 { return None }
    this.left -= 1
    Some(this.left)
  }
}
let key = \"a\"
if xs.contains(key) {
  for _ in Clearing(2) {
    let n: Int = xs[key]
  }
}";
    assert_eq!(first_error(clearing), "unhandled_maybe");
    let clearing_default = "var xs = [\"a\" = 1]
interface Clears: Iterator<Int> {
  func next() -> Int? {
    xs = [=]
    Some(1)
  }
}
class C(n: Int)
implement Clears for C {}
let it: Iterator<Int> = C(1)
let key = \"a\"
if xs.contains(key) {
  for _ in it {
    let n: Int = xs[key]
  }
}";
    assert_eq!(first_error(clearing_default), "unhandled_maybe");
    let reading = "let limit = 2
class Limited(var n: Int = 0)
implement Iterator<Int> for Limited {
  func next() -> Int? {
    if this.n == limit { return None }
    this.n += 1
    Some(this.n)
  }
}
";
    for test in [
        "test func t() { for i in Limited() { expect(i > 0, true) } }",
        "test func t() {\n  let it: Iterator<Int> = Limited()\n  for i in it { expect(i > 0, true) }\n}",
    ] {
        assert_eq!(
            first_error(&format!("{reading}{test}")),
            "test_uses_top_level"
        );
    }
    let unrelated = "test func t() {
  expect([1, 2].toList(), [1, 2])
  expect(Set([1]).toList().length() + (0..3).toList().length(), 4)
  for x in [1] { expect(x, 1) }
}";
    assert_eq!(
        failures(&format!("{reading}{unrelated}")),
        [("test.check t".to_string(), None)]
    );
}

#[test]
fn a_next_that_replaces_the_iterator_it_was_called_on_panics() {
    for class in ["class", "shared class"] {
        let src = format!(
            "{class} G(n: Int)
implement Iterator<Int> for G {{
  func next() -> Int? {{
    it = G(this.n + 1)
    Some(this.n)
  }}
}}
var it: Iterator<Int> = G(1)
it.next()"
        );
        panics_with(&src, "ref_changed_elsewhere");
    }
}

#[test]
fn std_names_dont_clash_with_a_programs_own() {
    let src = "let item = 1\nlet start = 2\nlet bounds = 3\nprint(item + start + bounds)";
    assert_eq!(output(src), "6");
    assert_eq!(warnings(src), Vec::<String>::new());
}

#[test]
fn a_panic_in_next_names_the_loop_that_called_it() {
    let src = "class Bad(var n: Int)
implement Iterator<Int> for Bad {
  func next() -> Int? { Some(1 div this.n) }
}
for i in Bad(0) { print(i) }";
    let text = panic_text(src);
    assert!(text.contains("test.check:3:30"), "{text}");
    assert!(text.contains("at test.check:5:10"), "{text}");
}

#[test]
fn a_call_through_an_interface_uses_the_classs_default_then_the_interfaces() {
    let src = "interface Shape { func scaled(by: Int = 2) -> Int }
class Own(n: Int)
implement Shape for Own { func scaled(by: Int = 10) -> Int { this.n * by } }
class Plain(n: Int)
implement Shape for Plain { func scaled(factor: Int) -> Int { this.n * factor } }
func show<T: Shape>(shape: T) { print(\"{shape.scaled()} {shape.scaled(3)} {shape.scaled(by = 4)}\") }
let shapes: Shape[] = [Own(1), Plain(1)]
for s in shapes { print(\"{s.scaled()} {s.scaled(3)} {s.scaled(by = 4)}\") }
for s in shapes { show(s) }
show(Own(1))
show(Plain(1))
print(Own(1).scaled())";
    let both = "10 3 4\n2 3 4";
    assert_eq!(output(src), format!("{both}\n{both}\n{both}\n10"));
    let required = "interface Shape { func scaled(by: Int) -> Int }
class Own(n: Int)
implement Shape for Own { func scaled(by: Int = 10) -> Int { this.n * by } }
let s: Shape = Own(1)
s.scaled()";
    assert_eq!(first_error(required), "wrong_arguments");
}

#[test]
fn an_interface_methods_defaults_can_use_its_type_parameters_and_rest_arguments() {
    let src = "interface Maker<T> { func make(last: T? = None, ...more: T[]) -> T[] }
class Numbers(x: Int)
implement Maker<Int> for Numbers {
  func make(last: Int?, ...more: Int[] = [8, 9]) -> Int[] { [this.x, last ?? 0, more.length()] }
}
class Words(x: String)
implement Maker<String> for Words {
  func make(last: String? = Some(\"own\"), ...more: String[]) -> String[] { [this.x, last ?? \"\"] }
}
func made<M: Maker<Int>>(maker: M) -> Int[] { maker.make() }
let numbers: Maker<Int> = Numbers(1)
let words: Maker<String> = Words(\"w\")
print(numbers.make())
print(numbers.make(Some(5), 6))
print(made(Numbers(2)))
print(words.make())";
    assert_eq!(
        output(src),
        "[1, 0, 2]\n[1, 5, 1]\n[2, 0, 2]\n[\"w\", \"own\"]"
    );
}

#[test]
fn defaults_run_after_the_given_arguments() {
    let src = "func loud(n: Int) -> Int {
  print(n)
  n
}
interface Adds { func add(a: Int = loud(1), b: Int = 2) -> Int }
class Adder(n: Int)
implement Adds for Adder { func add(a: Int = loud(3), b: Int) -> Int { a + b } }
func add(a: Int = loud(1), b: Int = 2) -> Int { a + b }
let adds: Adds = Adder(0)
print(add(b = loud(5)))
print(adds.add(b = loud(5)))";
    assert_eq!(output(src), "5\n1\n6\n5\n3\n8");
}

#[test]
fn an_implementations_rest_and_ref_parameters_must_match_the_interfaces() {
    for (declared, own) in [
        ("...xs: Int[]", "xs: Int"),
        ("xs: Int", "...xs: Int[]"),
        ("xs: Int", "ref xs: Int"),
        ("ref xs: Int", "xs: Int"),
        ("xs: Int", "shared xs: Int"),
    ] {
        let src = format!(
            "interface Takes {{ func take({declared}) }}\nclass C(n: Int)\nimplement Takes for C {{ func take({own}) {{ print(xs) }} }}"
        );
        assert_eq!(
            first_error(&src),
            "wrong_implementation",
            "{declared} / {own}"
        );
    }
}

#[test]
fn a_method_promising_an_interface_can_return_a_built_in_type() {
    let src = "interface Shape { func area() -> Int }
implement Shape for Int { func area() -> Int { this * 2 } }
implement Shape for Map<K, V> { func area() -> Int { this.length() } }
class Square(side: Int)
implement Shape for Square { func area() -> Int { this.side * this.side } }
interface Source {
  func one() -> Shape
  func maybe() -> Shape?
  func many() -> Shape[]
}
class Numbers(n: Int)
implement Source for Numbers {
  func one() -> Int { this.n }
  func maybe() -> Int? { Some(this.n + 1) }
  func many() -> Int[] { [this.n, 7] }
}
class Mixed(n: Int)
implement Source for Mixed {
  func one() -> Map<String, Int> { [\"a\" = this.n] }
  func maybe() -> Square? { Some(Square(this.n)) }
  func many() -> Shape[] { [1, Square(2)] }
}
func show<S: Source>(source: S) {
  print(\"{source.one()} {source.one().area()} {source.maybe()} {source.many()}\")
  if source.maybe() is Some(shape) { print(shape.area()) }
  for shape in source.many() { print(shape.area()) }
}
let sources: Source[] = [Numbers(3), Mixed(4)]
for source in sources { show(source) }
show(Numbers(3))";
    let numbers = "3 6 Some(4) [3, 7]\n8\n6\n14";
    let mixed = "[\"a\" = 4] 1 Some(Square(side = 4)) [1, Square(side = 2)]\n16\n2\n4";
    assert_eq!(output(src), format!("{numbers}\n{mixed}\n{numbers}"));
}

#[test]
fn an_iterator_of_an_interface_can_give_a_built_in_type() {
    let src = "interface Shape { func area() -> Int }
implement Shape for Int { func area() -> Int { this * 2 } }
class Down(var n: Int)
implement Iterator<Shape> for Down {
  func next() -> Int? {
    if this.n == 0 { return None }
    this.n -= 1
    Some(this.n + 1)
  }
}
for shape in Down(2) { print(shape.area()) }
var shapes: Iterator<Shape> = Down(2)
if shapes.next() is Some(shape) { print(shape.area()) }
for shape in shapes { print(shape.area()) }
let number: Int? = Some(3)
let shape: Shape? = number
if shape is Some(s) { print(s.area()) }";
    assert_eq!(output(src), "4\n2\n4\n2\n6");
}

#[test]
fn a_try_in_a_default_is_an_error_even_when_the_caller_could_pass_it_up() {
    let half = "func half(n: Int) -> Int? { Some(n div 2) }\n";
    for default in [
        "func f(n: Int = try half(4)) -> Int? { n }\nprint(f())",
        "func f(...ns: Int[] = [try half(4)]) -> Int { ns.length() }",
        "func f(...ns = [try half(4)]) -> Int { ns.length() }",
        "class C(n: Int = try half(4))",
        "interface I { func f(n: Int = try half(4)) }",
    ] {
        let src = format!("{half}{default}");
        assert_eq!(first_error(&src), "try_outside_failable", "{default}");
    }
    let lambda =
        "func f(g: func() -> Int? = func() => Some(try half(4))) -> Int? { g() }\nprint(f())";
    assert_eq!(output(&format!("{half}{lambda}")), "Some(2)");
}
