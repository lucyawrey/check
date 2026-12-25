use std::collections::HashMap;

use check_core::diag::Severity;
use check_core::modules::MemFiles;
use check_core::{Outcome, Report, check_source, lower::lower, run_source};
use check_wasm::{MemoryInputPipe, MemoryOutputPipe, RUNTIME, compile, execute, run_program};

fn output(pipe: &MemoryOutputPipe) -> String {
    String::from_utf8(pipe.contents().to_vec()).unwrap()
}

fn run_wasm(src: &str, input: &str) -> (Report, String) {
    let files = MemFiles(HashMap::from([("test.check".to_string(), src.to_string())]));
    let stdout = MemoryOutputPipe::new(1 << 20);
    let report = run_program(
        "test.check",
        &files,
        false,
        None,
        MemoryInputPipe::new(input.to_string()),
        stdout.clone(),
    );
    if let Outcome::CheckFailed = report.outcome {
        let errors: String = (report.diagnostics.iter())
            .map(|d| d.render(&report.sources, false))
            .collect();
        panic!("{src}\ndoesn't compile:\n{errors}");
    }
    (report, output(&stdout))
}

fn same(src: &str) {
    same_with_input(src, "");
}

fn same_with_input(src: &str, input: &str) {
    let mut interpreted = Vec::new();
    let report = run_source("test.check", src, &mut input.as_bytes(), &mut interpreted);
    let (wasm, wasm_output) = run_wasm(src, input);
    assert_eq!(
        wasm_output,
        String::from_utf8(interpreted).unwrap(),
        "{src}"
    );
    match (report.panic_text, wasm.panic_text) {
        (None, None) => {}
        (Some(expected), Some(text)) => assert!(
            expected.starts_with(&text),
            "{src}\nthe interpreter gave:\n{expected}WASM gave:\n{text}"
        ),
        (expected, text) => panic!("{src}\nthe interpreter gave {expected:?}, WASM {text:?}"),
    }
}

#[test]
fn hello_world_prints_the_same() {
    same(include_str!("../../../silver_tests/hello_world/main.check"));
}

#[test]
fn numbers_compute_and_print_the_same() {
    same(
        "let a = 7\nlet b = -2\n\
         print(a + b)\nprint(a - b)\nprint(a * b)\nprint(a / b)\nprint(a div b)\nprint(a mod b)\n\
         print(-a div 2)\nprint(-a mod 3)\nprint(a mod -1)\nprint(2 ** 10)\nprint((-1) ** 3)\n\
         print(a & 3)\nprint(a | 8)\nprint(a ^ 5)\nprint(~a)\nprint(1 << 62)\nprint(-8 >> 1)\n\
         print(a + 0.5)\nprint(2.0 ** 0.5)\nprint(-(1.5))\nprint(a < b)\nprint(a >= 7)\nprint(a == 7.0)\n\
         print(1.0)\nprint(0.1 + 0.2)\nprint(1e21)\nprint(1e-7)\nprint(123456.0)\nprint(1.0 / 0.0)\n\
         print(-1.0 / 0.0)\nlet nan = 0.0 / 0.0\nprint(nan)\nprint(nan == nan)\nprint(nan != nan)\n\
         print(nan < 1.0)\nprint(true == false)\nprint(not true)\nprint(true and a > 1)\nprint(false or b < 0)",
    );
}

#[test]
fn integer_panics_match_the_interpreter() {
    for src in [
        "let big = 9223372036854775807\nprint(\"before\")\nprint(big + 1)",
        "let low = -9223372036854775807 - 1\nprint(-low)",
        "let z = 0\nprint(1 div z)",
        "let z = 0\nprint(1 mod z)",
        "let z = 0\nprint(1 / z)",
        "let e = -1\nprint(2 ** e)",
        "let s = 64\nprint(1 << s)",
        "var n = 9223372036854775807\nn += 1",
        "print(3 ** 40)",
    ] {
        same(src);
    }
}

#[test]
fn strings_build_compare_and_print_the_same() {
    same(
        "let name = \"Check\"\nvar s = \"\"\nfor i in 0..3 { s = s + \"{i}\" }\nprint(s)\n\
         print(\"{name} has {name == \"Check\"} {1.5} {2 + 3}\")\n\
         print(\"apple\" < \"banana\")\nprint(\"b\" <= \"a\")\nprint(name != \"check\")\n\
         var t = name\nt += \"!\"\nprint(t)\nprint(name)",
    );
}

#[test]
fn functions_and_recursion_run_the_same() {
    same(
        "func fib(n: Int) -> Int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }\n\
         func greet(who: String) -> String { let hi = \"Hi, \"\n  hi + who }\n\
         func firstOver(limit: Int) -> Int {\n  for i in 0..100 {\n    let label = \"{i}\"\n    if i * i > limit { return i }\n  }\n  -1\n}\n\
         func shout(s: String) { print(s + \"!\") }\n\
         print(fib(15))\nprint(greet(\"Lucy\"))\nprint(firstOver(50))\nshout(\"hey\")",
    );
}

#[test]
fn deep_recursion_overflows_the_stack() {
    same("func down(n: Int) -> Int { down(n + 1) + 1 }\nprint(down(0))");
}

#[test]
fn control_flow_with_early_exits_runs_the_same() {
    same(
        "var i = 0\nwhile true {\n  i += 1\n  let s = \"at {i}\"\n  if i mod 2 == 0 { continue }\n  if i > 7 { break }\n  print(s)\n}\n\
         for j in 1..=3 {\n  for k in 0..3 {\n    if k == j { break }\n    print(\"{j} {k}\")\n  }\n}\n\
         for j in 9223372036854775806..=9223372036854775807 { print(j) }\n\
         let high = 5
for j in high..2 { print(j) }\n\
         let size = if i > 5 { \"big\" } else { \"small\" }\nprint(size)",
    );
}

fn stays_bounded(src: &str) {
    let mut interpreted = Vec::new();
    run_source("test.check", src, &mut std::io::empty(), &mut interpreted);
    let checked = check_source("test.check", src);
    let errors = (checked.diagnostics.iter()).filter(|d| d.severity == Severity::Error);
    assert_eq!(errors.count(), 0, "{src} has errors");
    let program = lower(&checked.program, &checked.library, &checked.info).unwrap();
    let stdout = MemoryOutputPipe::new(1 << 10);
    let run = execute(
        &compile(&program, RUNTIME).unwrap(),
        0,
        std::io::empty(),
        stdout.clone(),
    )
    .unwrap();
    assert_eq!(output(&stdout), String::from_utf8(interpreted).unwrap());
    assert!(run.pages < 40, "memory grew to {} pages", run.pages);
}

#[test]
fn memory_stays_bounded_while_strings_come_and_go() {
    stays_bounded(
        "var keep = \"\"\nfor i in 0..200000 {\n  let s = \"item {i} \" + \"and more text\"\n  keep = s\n}\nprint(keep)",
    );
}

#[test]
fn memory_stays_bounded_through_parameters_and_discarded_results() {
    stays_bounded(
        "func echo(s: String) -> String { s }\nfunc ignore(s: String) { }\n\
         var keep = \"\"\nfor i in 0..200000 {\n  ignore(\"ignored {i}\")\n  echo(\"dropped {i}\")\n  keep = echo(\"kept {i}\")\n}\nprint(keep)",
    );
}

#[test]
fn memory_stays_bounded_through_early_exits() {
    stays_bounded(
        "func first(n: Int) -> String {\n  for i in 0..3 {\n    let s = \"n{n} i{i}\"\n    if i == 1 { return s }\n  }\n  \"none\"\n}\n\
         var keep = \"\"\nfor i in 0..200000 {\n  let a = \"a{i}\"\n  if i mod 2 == 0 { continue }\n  keep = first(i)\n  while true {\n    let b = \"b{i}\"\n    break\n  }\n}\nprint(keep)",
    );
}

#[test]
fn memory_stays_bounded_while_comparing_strings() {
    stays_bounded(
        "var n = 0\nfor i in 0..200000 {\n  if \"k{i}\" == \"k5\" or \"a{i}\" < \"b\" { n += 1 }\n}\nprint(n)",
    );
}

#[test]
fn generic_functions_run_the_same_at_each_type() {
    same(
        "func same<T>(x: T) -> T { x }\n\
         func twice<T>(x: T) -> String { \"{same(x)} {same(x)}\" }\n\
         func pick<A, B>(useFirst: Bool, a: A, b: B) -> String { if useFirst { \"{a}\" } else { \"{b}\" } }\n\
         print(same(3) + 1)\nprint(same(\"hi\"))\nprint(same(2.5))\nprint(twice(true))\nprint(twice(\"ho\"))\n\
         print(pick(true, 1, \"one\"))\nprint(pick(false, 1, \"one\"))",
    );
}

#[test]
fn memory_stays_bounded_through_generic_functions() {
    stays_bounded("func same<T>(x: T) -> T { x }\nfor i in 0..100000 { let s = same(\"x{i}\") }");
}

#[test]
fn maybes_unwrap_default_and_print_the_same() {
    same(
        r#"let some: String? = "hi"
let none: Int? = None
print(some)
print(none)
print("{some} and {none}")
print(none ?? 5)
print(some ?? "fallback")
print(none ?? None ?? 7)
print(some == "hi")
print(none == None)
print(none == 3)
let nested: Int?? = Some(None)
print(nested)
print(nested ?? 1)
print(if none == None { 3 })
print(some.orPanic())
var xs: Int?[] = [None, Some(1)]
print(xs.first())
print(xs.pop())
print(xs.pop())
print(xs.pop())"#,
    );
}

#[test]
fn maybe_panics_match_the_interpreter() {
    for src in [
        "let n: Int? = None\nprint(n.orPanic())",
        "let n: String? = None\nprint(n.orPanic(\"needs a name\"))",
        "let xs = [1, 2]\nfor i in xs.indices() { print(xs[i]) }\nvar ys = xs\nys[2] = 5",
        "var xs = [1]\nxs.insert(3, 2)",
        "print(1)\npanic()",
        "func check(n: Int) { if n > 1 { panic(\"too big: {n}\") } }\ncheck(1)\ncheck(2)",
    ] {
        same(src);
    }
}

#[test]
fn records_and_classes_build_change_and_print_the_same() {
    same(
        r#"class Point(var x: Int, var y: Int = 0)
class Task {
  let title: String
  var done = false
  var tags: String[] = []
  private var log = ""
  init { this.log = "made {this.title}" }
  func describe() -> String { "{this.title}: {this.done} {this.log}" }
  func finish() {
    this.done = true
    this.tags.push("finished")
  }
}
class Pair<T>(first: T, second: T)
func swap<T>(p: Pair<T>) -> Pair<T> { Pair(first = p.second, second = p.first) }
var p = Point(x = 1)
p.y += 2
print(p)
let r = (name = "a", size = 2)
print(r)
print(r.name)
let t = (1, "two", 3.5)
print(t)
var task = Task(title = "write")
print(task.describe())
task.finish()
print(task)
print(swap(Pair(first = 1, second = 2)))
print(swap(Pair(first = "a", second = "b")))
print(Point(x = 1, y = 2) == Point(x = 1, y = 2))
print(r == (name = "a", size = 3))"#,
    );
}

#[test]
fn copies_stay_unchanged_when_the_original_changes() {
    same(
        r#"class Task(title: String, var done: Bool = false)
class Board(var tasks: Task[] = [], var name: String = "board")
func finishAll(ref tasks: Task[]) {
  for i in tasks.indices() { tasks[i].done = true }
}
var board = Board()
board.tasks.push(Task(title = "a"))
board.tasks.push(Task(title = "b"))
let before = board
board.tasks[0].done = true
print(board)
print(before)
var copy = board.tasks
finishAll(copy)
print(copy)
print(board.tasks)
finishAll(board.tasks)
print(board)
print(before)"#,
    );
}

#[test]
fn lists_index_change_and_loop_the_same() {
    same(
        r#"var xs = [3, 1, 4]
print(xs.length())
print(xs[0])
print(xs[3])
xs.push(1)
xs.insert(0, 9)
print(xs)
print(xs.removeAt(1))
print(xs.removeAt(10))
print(xs.isEmpty())
print(xs.last())
for x in xs { print(x * 2) }
var words: String[] = []
for i in 0..20 { words.push("w{i}") }
print(words.length())
print(words[19])
while words.length() > 2 { words.pop() }
print(words)
let grid = [[1, 2], [3]]
print(grid)
print(grid == [[1, 2], [3]])
let floats = [1.5, 2.0]
print(floats)
let empty: Int[] = []
print(empty.first())
for x in empty { print(x) }
for w in words {
  if w == "w0" { continue }
  print(w)
  break
}"#,
    );
}

#[test]
fn memory_stays_bounded_while_values_come_and_go() {
    stays_bounded(
        r#"class Task(title: String, var tags: String[] = [])
var keep: Task[] = []
for i in 0..20000 {
  var tasks: Task[] = []
  for j in 0..5 { tasks.push(Task(title = "t{j}", tags = ["x{i}"])) }
  let copy = tasks
  tasks[0].tags.push("more")
  let n: Int? = Some(i)
  let m = n ?? 0
  let pair = (a = "a{i}", b = Some("b"))
  keep = copy
}
print(keep.length())"#,
    );
}

#[test]
fn methods_refs_and_recursive_classes_run_the_same() {
    same(
        r#"class Node(value: Int, next: Node? = None)
class Counter {
  var n = 0
  func bump() { this.n += 1 }
  func twice() -> Int {
    this.bump()
    this.bump()
    this.n
  }
}
class Box<T> {
  var item: T
  func get() -> T { this.item }
  func put(item: T) { this.item = item }
}
func find(xs: String[], want: String) -> Int? {
  var i = 0
  for x in xs {
    if x == want { return Some(i) }
    i += 1
  }
  None
}
func grow(ref xs: Int[], n: Int) -> Int {
  for i in 0..n { xs.push(i) }
  xs.length()
}
var list = Node(1, Some(Node(2, Some(Node(3)))))
print(list)
var cs = [Counter(), Counter()]
for i in cs.indices() { cs[i].bump() }
print(cs)
var c = Counter()
print(c.twice())
print(c)
var b = Box(item = "x")
b.put("y")
print(b.get())
var bi = Box(item = 1)
bi.put(bi.get() + 1)
print(bi)
print(find(["a", "b", "c"], "b"))
print(find(["a"], "z"))
var nums: Int[] = []
print(grow(nums, 3))
print(nums)
let maybe = if nums.length() > 2 { "long" }
print(maybe)
let nested = [Some([1]), None]
print(nested)
print([(1, "a")] == [(1, "a")])"#,
    );
}

#[test]
fn memory_stays_bounded_through_text_equality_and_changes() {
    stays_bounded(
        r#"class Tag {
  var name: String
  var seen: String[] = []
  init { this.seen.push(this.name) }
  func rename(to: String) { this.name = to }
}
func addTo(ref tags: Tag[], name: String) { tags.push(Tag(name = name)) }
var same = 0
for i in 0..5000 {
  var tags: Tag[] = []
  addTo(tags, "a{i}")
  addTo(tags, "b")
  tags[0].rename("c{i}")
  let text = "{tags} {tags.first()} {(n = i, m = tags.first() == None)}"
  if tags == tags and text != "" { same += 1 }
  let popped = tags.pop() ?? Tag(name = "none")
  let removed = tags.removeAt(0).orPanic()
  let nested: String?? = Some(Some("x{i}"))
  let flat = nested ?? None ?? "y"
}
print(same)"#,
    );
}

#[test]
fn side_effects_run_in_source_order() {
    same(
        r#"class C(var n: Int)
var cs = [C(1)]
var xs = [[1]]
func i() -> Int {
  print("i")
  0
}
func v() -> Int {
  print("v")
  5
}
func f(x: Int, y: Int) -> Int { x + y }
cs[i()].n += 1
cs[i()].n = v()
xs[i()].push(v())
print(f(y = v(), x = i()))
let nan: Float? = 0.0 / 0.0
print(nan == nan)
let a = [0.0 / 0.0]
print(a == a)
let b = a
print(a == b)
print([0.0 / 0.0] == [0.0 / 0.0])
class P(x: Int, y: Int)
print(P(y = v(), x = i()))
func g(b: Int, ref a: Int) { a += b }
var ns = [0, 0]
g(a = ns[i()], b = v())
print(ns)
func why() -> String? {
  print("why")
  "why"
}
print(Some(3).orPanic(why()))"#,
    );
}

#[test]
fn a_global_lent_by_ref_stays_readable_during_the_call() {
    same(
        r#"var xs = [1]
func f(ref a: Int[]) {
  a.push(2)
  print(xs)
}
f(xs)
print(xs)
class Counter {
  var n = 0
  var name = "hi"
  func bump() {
    this.n += 1
    print(c.name)
  }
}
var c = Counter()
c.bump()
print(c)
class Board(var tasks: String[][])
var board = Board([["a"]])
func add(ref list: String[]) {
  list.push("b")
  print(board)
}
add(board.tasks[0])
print(board)"#,
    );
}

#[test]
fn memory_stays_bounded_while_lending_globals_by_ref() {
    stays_bounded(
        "var xs = [\"a\"]\nfunc f(ref a: String[]) { a[0] = \"b {a.length()}\" }\nfunc g(ref a: String[]) { }\n\
         for i in 0..100000 {\n  f(xs)\n  g(xs)\n}\nprint(xs)",
    );
}

#[test]
fn input_reads_lines_from_stdin_until_none() {
    let src = "print(input(\"name? \"))\nprint(input())\nprint(input())\nprint(input())";
    same_with_input(src, "Ana\r\n\nlast");
}

#[test]
fn string_and_number_methods_match_the_interpreter() {
    same(
        "let s = \"  Hello World  \"\nprint(s.upper())\nprint(s.trim().lower())\nprint(s.isBlank())\n\
         print(\"\".isEmpty())\nprint(s.contains(\"lo W\"))\nprint(\"a,b,,c\".split(\",\"))\nprint(s.split())\n\
         print(\"aaa\".replace(\"a\", \"b\", 2))\nprint(\"aaa\".replace(\"a\", \"b\", -1))\nprint(\"aaa\".replace(\"a\", \"b\"))\n\
         print(Int.parse(\" 42 \"))\nprint(Int.parse(\"x\"))\nprint(Float.parse(\"2.5\"))\n\
         print(2.5.round())\nprint(-2.5.floor())\nprint(2.1.ceil())\nprint(-2.7.truncate())\nprint(3.toFloat())",
    );
    same("let big = 1e300\nprint(big.round())");
}

#[test]
fn memory_stays_bounded_with_shared_objects_and_boxes() {
    stays_bounded(
        "shared class Counter(var n: Int, var label: String)\nclass Holder(c: Counter, shared hits: Int)\n\
         func bump(shared total: Int) { total += 1 }\nvar keep = Counter(0, \"\")\n\
         for i in 0..100000 {\n  let c = Counter(i, \"c{i}\")\n  let h = Holder(c, hits = 0)\n  shared s = i\n  bump(s)\n\
           let b = Shared([\"b{i}\"])\n  b.push(\"more\")\n  h.c.n += 1\n  keep = c\n}\nprint(keep.n)",
    );
}

#[test]
fn enums_match_and_try_behave_the_same() {
    same(
        "enum Tree {\n  Leaf\n  Node(Tree, String, Tree)\n}\nenum Pick { One(name: String), Two(Int, Int) }\n\
         func count(t: Tree) -> Int {\n  match t {\n    Leaf => 0\n    Node(l, _, r) => count(l) + 1 + count(r)\n  }\n}\n\
         let t = Tree.Node(Tree.Node(Tree.Leaf, \"a\", Tree.Leaf), \"b\", Tree.Leaf)\nprint(t)\nprint(count(t))\n\
         print(Pick.One(\"x\"))\nprint(Pick.Two(1, 2) == Pick.Two(1, 2))\nprint(Pick.Two(1, 2) == Pick.Two(2, 1))\n\
         func parse(s: String) -> Result<Int, String> {\n  match Int.parse(s) { Some(n) => Ok(n), None => Err(\"bad {s}\") }\n}\n\
         func sum(a: String, b: String) -> Result<Int, String> { Ok(try parse(a) + try parse(b)) }\n\
         func half(s: String) -> Int? { let n = try Int.parse(s)\n  n div 2 }\n\
         print(sum(\"1\", \"2\"))\nprint(sum(\"1\", \"x\"))\nprint(half(\"8\"))\nprint(half(\"x\"))\nprint(parse(\"x\") ?? 7)\n\
         for words in [[], [\"a\"], [\"a\", \"b\", \"c\"]] {\n  let said = match words {\n    [] => \"none\"\n    [w] => \"one {w}\"\n    [first, ...rest] => \"{first} then {rest}\"\n  }\n  print(said)\n}\n\
         for n in [0, 3, 12] {\n  print(match n { 0 => \"zero\", 1..10 => \"small\", _ => \"big\" })\n}\n\
         if Int.parse(\"4\") is Some(k) and k > 2 { print(k) }",
    );
    same(
        "func parse(s: String) -> Result<Int, String> { Err(\"bad {s}\") }\nparse(\"x\").orPanic(\"needed\")",
    );
    same(
        "func parse(s: String) -> Result<Int, String> { Err(\"bad {s}\") }\nprint(\"before\")\nlet n = try parse(\"x\")\nprint(n)",
    );
}

#[test]
fn memory_stays_bounded_with_enums_and_results() {
    stays_bounded(
        "enum Tree {\n  Leaf\n  Node(Tree, String, Tree)\n}\n\
         func parse(s: String) -> Result<Int, String> {\n  match Int.parse(s) { Some(n) => Ok(n), None => Err(\"bad {s}\") }\n}\n\
         var total = 0\nfor i in 0..50000 {\n  let t = Tree.Node(Tree.Leaf, \"n{i}\", Tree.Node(Tree.Leaf, \"m\", Tree.Leaf))\n\
           match t {\n    Node(_, name, Node(_, _, _)) => total += name.split().length()\n    _ => total += 0\n  }\n\
           total += parse(\"{i}\") ?? 0\n  total += parse(\"x{i}\") ?? 0\n\
           match [\"a{i}\", \"b\", \"c\"] {\n    [first, ...rest] => total += rest.length()\n    _ => total += 0\n  }\n}\nprint(total)",
    );
}

#[test]
fn lambdas_and_function_values_behave_the_same() {
    same(
        "func apply(f: func(Int) -> Int, x: Int) -> Int { f(x) }\nfunc double(n: Int) -> Int { n * 2 }\n\
         var n = 1\nlet k = func() => n\nn = 2\nprint(k())\nlet label = \"x\"\n\
         let show = func(v: Int) -> String { \"{label}={v + n}\" }\nprint(show(1))\nprint(apply(double, 4))\n\
         print(apply(func(v) => v - n, 4))\nprint(show)\nprint([1, 2, 3].map(func(v) => v * 10))\n\
         print([1, 2, 3, 4].filter(func(v) => v mod 2 == 0))\nprint([1, 2, 3].find(func(v) => v > 1))\n\
         print([1, 2, 3].all(func(v) => v > 0))\nprint([\"a\", \"b\"].join(\", \"))\n\
         for (i, w) in [\"p\", \"q\"].enumerate() { print(\"{i} {w}\") }\nlet (a, b) = (1, \"two\")\nprint(\"{a} {b}\")",
    );
}

#[test]
fn memory_stays_bounded_with_lambdas() {
    stays_bounded(
        "var total = 0\nfor i in 0..50000 {\n  let label = \"n{i}\"\n  let f = func(x: Int) -> Int { x + label.split().length() }\n\
           let g = f\n  total += g(1)\n  let words = [label, \"b\"].map(func(w) => \"{w}!\").filter(func(w) => w != \"b!\")\n\
           total += words.length()\n  for (j, w) in words.enumerate() { total += j }\n}\nprint(total)",
    );
}

#[test]
fn interfaces_printable_and_comparable_behave_the_same() {
    same(
        "interface Named {\n  let name: String\n  func greet() -> String { \"hi {this.name}\" }\n}\n\
         class Player: Named { let name: String }\nclass Pet(name: String, age: Int)\n\
         implement Named for Pet { func greet() -> String { \"woof {this.name}\" } }\n\
         implement Printable for Pet { func toString() -> String { \"Pet {this.name}\" } }\n\
         implement Comparable for Pet { func compare(other: Pet) -> Ordering { this.age.compare(other.age) } }\n\
         let all: Named[] = [Player(\"ana\"), Pet(\"rex\", 3)]\nfor n in all { print(\"{n.name}: {n.greet()}\") }\n\
         let pets = [Pet(\"a\", 5), Pet(\"b\", 1), Pet(\"c\", 3)]\nprint(pets.sorted())\nprint(pets.min())\n\
         print(pets.max())\nprint(Pet(\"x\", 1) < Pet(\"y\", 2))\nprint(Pet(\"x\", 1) >= Pet(\"y\", 2))\nprint(all)",
    );
}

#[test]
fn memory_stays_bounded_with_interfaces() {
    stays_bounded(
        "interface Named {\n  let name: String\n  func greet() -> String { \"hi {this.name}\" }\n}\n\
         class Player: Named { let name: String }\nclass Pet(name: String, age: Int)\n\
         implement Named for Pet {}\n\
         implement Comparable for Pet { func compare(other: Pet) -> Ordering { this.age.compare(other.age) } }\n\
         var total = 0\nfor i in 0..20000 {\n  let all: Named[] = [Player(\"p{i}\"), Pet(\"q{i}\", i)]\n\
           for n in all { total += n.greet().split().length() }\n  let pets = [Pet(\"a\", i mod 7), Pet(\"b\", 3)].sorted()\n\
           for p in pets { total += p.age }\n  if Pet(\"x\", i) < Pet(\"y\", 5) { total += 1 }\n}\nprint(total)",
    );
}

#[test]
fn maps_and_sets_behave_the_same() {
    same(
        "var ages = [\"ana\" = 31, \"bo\" = 27]\nprint(ages[\"cy\"])\nages[\"ana\"] = 32\nlet bo = \"bo\"\n\
         if ages.contains(bo) { ages[bo] += 1 }\nprint(ages.remove(\"ana\"))\nprint(ages.remove(\"zz\"))\nages[\"ana\"] = 1\n\
         print(ages.keys())\nprint(ages.values())\nprint(\"{ages.length()} {ages.isEmpty()}\")\nlet copy = ages\n\
         ages[\"cy\"] = 40\nprint(copy)\nprint(ages)\nfor (name, age) in ages { print(\"{name} {age}\") }\n\
         var tags = Set([\"red\", \"blue\", \"red\"])\ntags.add(\"green\")\ntags.add(\"red\")\nprint(tags)\n\
         print(tags.remove(\"blue\"))\nprint(tags.remove(\"blue\"))\nprint(\"{tags.contains(\"red\")} {tags.length()}\")\n\
         enum Dir { Up, Down }\nclass P(x: Int, d: Dir?)\nvar points = [P(1, None) = [1], P(2, Some(Dir.Up)) = [2]]\n\
         points[P(2, Some(Dir.Up))].push(3)\nprint(points)\nprint(Set([(1, \"x\"), (1, \"x\"), (2, \"y\")]))\n\
         let none: Map<String, Int> = [=]\nprint(none)\nprint(Set([0]) == Set([0]))",
    );
}

#[test]
fn map_equality_ignores_order_and_follows_float_rules() {
    same(
        "let nan = 0.0 / 0.0\nlet m = [\"a\" = nan]\nprint(m == m)\nprint(m == [\"a\" = nan])\n\
         print([\"z\" = -0.0] == [\"z\" = 0.0])\nprint([\"a\" = 1, \"b\" = 2] == [\"b\" = 2, \"a\" = 1])\n\
         print([\"a\" = 1] == [\"a\" = 1, \"b\" = 2])\nprint(Set([1, 2]) == Set([2, 1]))\nprint(Set([1]) == Set([2]))",
    );
}

#[test]
fn a_missing_key_panics_the_same() {
    same(
        "var m = [\"a\" = [1]]\nlet k = \"a\"\nif m.contains(k) {\n  m.remove(\"a\")\n  print(m[\"a\"])\n}\nm[\"b\"].push(2)",
    );
}

#[test]
fn memory_stays_bounded_with_maps_and_sets() {
    stays_bounded(
        "var total = 0\nfor i in 0..20000 {\n  var m = [\"k{i}\" = [i], \"b\" = [1]]\n  let copy = m\n  m[\"b\"].push(2)\n\
           m[\"c\"] = [3]\n  m[\"k{i}\"] = [4]\n  total += m.keys().length() + copy.values().length()\n  m.remove(\"b\")\n\
           var s = Set([\"x{i}\", \"y\"])\n  s.add(\"y\")\n  s.remove(\"x{i}\")\n  if s.contains(\"y\") { total += 1 }\n\
           for (k, v) in m { total += v.length() }\n  if m == copy { total += 1 }\n}\nprint(total)",
    );
}

#[test]
fn consts_behave_the_same() {
    same(
        "class Game {\n  const max = 10\n  const half = max div 2\n  const names = [\"a\", \"b\"]\n}\n\
         enum E {\n  A\n  const first = Game.max + 1\n}\nprint(\"{Game.half} {E.first} {Game.names}\")",
    );
    same("enum E {\n  A\n  const big = 9223372036854775807 + 1\n}\nprint(\"start\")");
}

#[test]
fn json_data_and_dyn_behave_the_same() {
    same(
        "let d = Json.parse(r\"\"\"{\"n\": 1, \"x\": 1.5, \"items\": [1, null, \"a\", true], \"n\": 2, \"user\": {\"name\": \"Ana\"}}\"\"\").orPanic()\n\
         print(d)\nprint(d.items?[2])\nprint(d.user?.name)\nprint(d.nobody?.name)\nprint(d.hasKey(\"x\"))\n\
         print(Json.parse(r\"\"\"{\"a\": }\"\"\"))\nprint(Json.parse(\"null\"))\n\
         print(Data.parse(\"kind = Kind.Game(maxPlayers = 8)\\nmixed = [1, \\\"a\\\", None]\"))\n\
         enum Shape { Circle(radius: Float), Square }\nclass Item(name: String, size: (Int, Int), shape: Shape = Shape.Square, tag: String? = None)\n\
         let item: Dyn = Item(\"a\", (1, 2), shape = Shape.Circle(2.0))\nprint(item)\nlet xs: Int?[] = [1, None]\n\
         let l: Dyn = xs\nprint(l)\nlet first: Dyn? = xs[0]\nprint(first)\nlet m: Dyn = [\"k\" = Set([1])]\nprint(m)",
    );
}

#[test]
fn memory_stays_bounded_with_dyn() {
    stays_bounded(
        "var total = 0\nfor i in 0..5000 {\n  let d = Json.parse(\"[1, null, \\\"x{i}\\\"]\").orPanic()\n\
           if d[2] != None { total += 1 }\n  let o = Data.parse(\"a = [1, None]\\nb = \\\"x{i}\\\"\").orPanic()\n\
           if o.a?[0] != None { total += 1 }\n  let back: Dyn = [\"k\" = [i], \"j\" = [i]]\n\
           if back.k != None { total += 1 }\n  let e = Data.parse(\"x = T(1)\")\n}\nprint(total)",
    );
}

#[test]
fn as_behaves_the_same() {
    same(
        "enum Shape {\n  Square\n  Circle(radius: Float)\n}\nclass Item(name: String, size: (Int, Int), shape: Shape = Shape.Square)\n\
         class User {\n  let name: String\n  let age: Int = 0\n  let items: Item[] = []\n  var greeting = \"\"\n\
           init { this.greeting = \"Hi {this.name}\" }\n}\n\
         let d = Data.parse(\"user = (name = \\\"Ana\\\", items = [(name = \\\"a\\\", size = [1, 2], shape = Circle(radius = 2)), (name = \\\"b\\\", size = [3, 4], shape = Square)])\\nbad = (name = \\\"b\\\", items = [(name = \\\"c\\\", size = [1])])\").orPanic()\n\
         print(d.user as? User)\nprint(d.bad as? User)\nprint(d.user?.name as String ?? \"anon\")\nprint(d.nobody as Int)\n\
         print(d.user?.items?[0]?.shape as Shape)\nprint(d.user as Map<String, Dyn>)\nprint(d.user?.items as Set<String>)",
    );
}

#[test]
fn memory_stays_bounded_with_as() {
    stays_bounded(
        "class Item(name: String, size: (Int, Int), tags: Set<String> = Set([]))\nvar total = 0\nfor i in 0..3000 {\n\
           let d = Data.parse(\"items = [(name = \\\"a{i}\\\", size = [1, 2]), (name = \\\"b\\\", size = [1])]\").orPanic()\n\
           if d.items?[0] as Item != None { total += 1 }\n  if d.items as? Item[] == d.items as? Item[] { total += 1 }\n\
           let m = d as Map<String, Dyn>\n}\nprint(total)",
    );
}

#[test]
fn ranges_as_values_and_maybe_conversions_behave_the_same() {
    same(
        "print(0..=3)\nlet r = 2..5\nprint(\"{r} {r == 2..5} {r == 2..=5}\")\nvar n = 0\n\
         for i in 9223372036854775806..=9223372036854775807 { n += 1 }\nprint(n)\nlet q = 1..=3\nfor i in q { print(i) }\n\
         let a: Int? = 5\nlet f: Float? = a\nprint(f)\nlet words: String[]? = Some([\"a\"])\nprint(words?.length())\n\
         var m = [=]\nprint(m)\nfunc size(m: Map<String, List<Int>>) -> Int? { try m[\"a\"].length() }\nprint(size([=]))",
    );
}

#[test]
fn spreads_rest_parameters_and_copies_behave_the_same() {
    same(
        "class Point(x: Int, y: Int = 0)\nclass Polygon(name: String, ...points: List<Point>)\n\
         func sum(first: Int, ...more: List<Int>) -> Int { first + more.length() }\n\
         print(sum(...(1, 2, 3)))\nprint(sum(4))\nprint(Point(...(y = 2, x = 1)))\n\
         let tri = Polygon(\"tri\", (0, 0), (1, 0), (0, 1))\n\
         print(match tri { Polygon(_, first, ...rest) => \"{first.x} {rest.length()}\", Polygon(name) => name })\n\
         let p = (x = 1, y = 2)\nprint((...p, y = 5))",
    );
}

#[test]
fn ref_bindings_and_for_ref_behave_the_same() {
    same(
        "class Pos(var x: Int, var y: Int)\nclass Row(var cells: Int[])\nvar rows = [Row([0, 0]), Row([1])]\n\
         func fill(i: Int) -> Int {\n  var total = 0\n  for ref row in rows {\n    ref cell = row.cells[0]\n    cell += i\n\
         \x20   if cell > 3 { return cell }\n    total += cell\n    if total > 100 { break }\n  }\n  total\n}\n\
         print(fill(1))\nprint(fill(5))\nprint(rows)\nvar ps = [Pos(0, 0)]\nfor ref p in ps {\n  p.x = 2\n  continue\n}\nprint(ps)",
    );
}

#[test]
fn memory_stays_bounded_with_refs() {
    stays_bounded(
        "class Row(var cells: List<String>)\nvar rows = [Row([\"a\"]), Row([\"b\"])]\nfor i in 0..3000 {\n\
         \x20 for ref row in rows {\n    ref cell = row.cells[0]\n    cell = \"c{i}\"\n    if i mod 2 == 0 { break }\n  }\n}\nprint(rows)",
    );
}

#[test]
fn built_in_types_behave_the_same_as_interface_values() {
    same(
        "interface Shape {\n  func area() -> Float\n  func describe() -> String { \"area {this.area()}\" }\n}\n\
         class Square(side: Float)\nimplement Shape for Square { func area() -> Float { this.side * this.side } }\n\
         implement Shape for Int { func area() -> Float { this.toFloat() } }\n\
         implement Shape for List<T> { func area() -> Float { this.length().toFloat() } }\n\
         let shapes: Shape[] = [3, Square(2.0), [1, 2]]\nfor s in shapes { print(s.describe()) }\n\
         let xs = [4, 5]\nlet more: Shape[] = xs\nprint(more.length())\nlet one: Shape? = 6\nprint(one?.area())\nlet t: Shape = 7\nprint(t)",
    );
}

#[test]
fn memory_stays_bounded_with_boxed_interface_values() {
    stays_bounded(
        "interface Shape {\n  func area() -> Float\n}\nimplement Shape for String { func area() -> Float { 1.0 } }\n\
         var total = 0.0\nfor i in 0..3000 {\n  let names = [\"a{i}\", \"b\"]\n  let shapes: Shape[] = names\n  for s in shapes { total += s.area() }\n}\nprint(total)",
    );
}

#[test]
fn loops_with_values_and_try_on_void_functions_behave_the_same() {
    same(
        "let words = [\"a\", \"bee\", \"c\"]\nvar i = 0\nlet found = loop {\n  let w = words[i] ?? \"\"\n  if w == \"bee\" { break w }\n  i += 1\n}\n\
         let first = for w in words { if w != \"bee\" { break w } }\nlet none = for w in words { if w == \"z\" { break w } }\n\
         var n = 0\nlet big = while n < 10 {\n  n += 1\n  if n * n > 20 { break n }\n}\nprint(\"{found} {first} {none} {big}\")\n\
         func greet() {\n  let name = try input(\"name: \")\n  print(\"hi {name}\")\n}\ntry greet()\nprint(\"done\")",
    );
}

#[test]
fn review_fixes_behave_the_same() {
    same(
        "interface Shape: Printable {\n  func area() -> Float\n}\n\
         implement Shape for Int {\n  func area() -> Float { 3.0 }\n  func toString() -> String { \"I!\" }\n}\n\
         interface Named {\n  func name() -> String\n}\nimplement Named for String { func name() -> String { this } }\n\
         implement Named for ParseError { func name() -> String { \"at {this.line}\" } }\n\
         class G {\n  const s: Shape = 3\n}\nclass P(x: Float)\n\
         func t(s: String) -> String {\n  print(s)\n  s\n}\n\
         print(5)\nprint([5])\nprint(\"{5}\")\nlet n: Named = \"x\"\nprint(n)\nprint(\"{n}\")\nprint([n])\nprint(G.s.area())\n\
         let p = P(0.0 / 0.0)\nprint(p == p)\nprint([p] == [p])\n\
         print(t(\"hello\").replace(new = t(\"y\"), old = t(\"l\")))\n\
         match Json.parse(\"[\") {\n  Ok(d) => print(d)\n  Err(e) {\n    let i: Named = e\n    print(i.name())\n  }\n}\n\
         shared class Box(var items: List<Int>)\nlet b = Box([1, 2])\nfunc f(ref xs: List<Int>) {\n  print(b.items)\n  xs.push(3)\n}\n\
         func run() {\n  let local = b\n  f(local.items)\n  print(b.items)\n}\nrun()",
    );
}

#[test]
fn or_patterns_with_names_for_ref_values_and_external_function_values_behave_the_same() {
    same(
        "enum E { A(n: Int), B(n: Int), C }\nfor e in [E.A(1), E.B(2), E.C] {\n  match e {\n    A(n) | B(n) => print(n)\n    C => print(\"c\")\n  }\n}\n\
         var xs = [1, 2, 3]\nlet found = for ref x in xs {\n  x *= 10\n  if x == 20 { break x }\n}\nprint(\"{found} {xs}\")\n\
         let ask = input\nprint(ask(\"> \"))\nlet stop = panic\nfunc go() {\n  stop(\"x\")\n}\ngo()",
    );
}

#[test]
fn memory_stays_bounded_when_try_or_break_leaves_an_expression() {
    stays_bounded(
        "func parse(s: String) -> Int? { Int.parse(s) }\nfunc f(s: String) -> String? {\n  let a = \"pre{s}\" + \"{try parse(s)}\"\n  Some(a)\n}\nfunc g(xs: String[]) -> Int? {\n  var total = 0\n  for x in xs {\n    let label = \"l{x}\"\n    total += try parse(x)\n  }\n  Some(total)\n}\nfunc h(s: String) -> String? {\n  let parts = [\"a{s}\", \"{try parse(s)}\"]\n  Some(parts[0])\n}\nclass P(name: String, n: Int)\nfunc k(s: String) -> P? {\n  Some(P(\"n{s}\", try parse(s)))\n}\nfunc w(s: String) -> String {\n  var out = \"\"\n  while true {\n    let tmp = \"t{s}\"\n    out = out + tmp + (if s == \"x\" { break } else { \"y\" })\n  }\n  out\n}\nfor i in 0..100000 {\n  let a = f(\"zz\")\n  let b = g([\"1\", \"q\", \"3\"])\n  let c = h(\"nope\")\n  let d = k(\"bad\")\n  let e = w(\"x\")\n}\nprint(\"ok\")\n",
    );
}

#[test]
fn memory_stays_bounded_when_try_leaves_a_function_value_call_or_an_index() {
    stays_bounded(
        "func parse(s: String) -> Int? { Int.parse(s) }\nfunc two(a: String, b: Int) -> String { a }\nfunc f(s: String) -> String? {\n  let g = two\n  let a = g(\"pre{s}\", try parse(s))\n  Some(a)\n}\nfunc h(s: String) -> String? {\n  let a = [\"pre{s}\", \"x\"][try parse(s)]\n  a\n}\nfor i in 0..100000 {\n  let a = f(\"zz\")\n  let b = h(\"zz\")\n}\nprint(\"ok\")\n",
    );
}

#[test]
fn memory_stays_bounded_when_decoding_fails_partway() {
    stays_bounded(
        "enum Shape {\n  Square\n  Circle(radius: Float)\n}\nclass Item(name: String, size: Int, shape: Shape = Shape.Square)\nfor i in 0..40000 {\n  let d = Json.parse(\"\\{\\\"a\\\": 1, \\\"b\\\": \\\"x\\\", \\\"c\\\": [1, \\\"y\\\"]}\").orPanic()\n  let a = d as? Map<String, Int>\n  let b = d as? (a: Int, b: Int)\n  let c = d.c as? Int[]\n  let e = d.c as? (Int, Int)\n  let f = d.c as? Set<Int>\n  let g = Json.parse(\"\\{\\\"name\\\": \\\"n\\\", \\\"size\\\": \\\"big\\\"}\").orPanic() as? Item\n  let h = Json.parse(\"\\{\\\"type\\\": \\\"Circle\\\", \\\"radius\\\": \\\"r\\\"}\").orPanic() as? Shape\n}\nprint(\"ok\")\n",
    );
}

#[test]
fn memory_stays_bounded_with_iterators() {
    stays_bounded(
        "class Names(var left: Int, var last: String = \"\")
implement Iterator<String> for Names {
  func next() -> String? {
    if this.left == 0 { return None }
    this.left -= 1
    this.last = \"name {this.left}\"
    Some(this.last)
  }
}
shared class Shouting(var inner: Iterator<String>)
implement Iterator<String> for Shouting {
  func next() -> String? { Some((try this.inner.next()).upper()) }
}
class Shelf(books: String[])
implement Iterable<String> for Shelf {
  func iterator() -> Iterator<String> { this.books.iterator() }
}
func longest<I: Iterable<String>>(names: I) -> String {
  var best = \"\"
  for name in names { if name.length() > best.length() { best = name } }
  best
}
var held: Iterator<String> = Names(1000000)
func round(n: Int) {
  for name in Names(3) { if name == \"name 1\" { continue } }
  for name in Shouting(Names(3)) { if name == \"NAME 1\" { break } }
  for (key, value) in longest(Shelf([\"a{n}\", \"b\"])).chars().enumerate() { let both = \"{key}{value}\" }
  let shelf: Iterable<String> = Shelf([\"x{n}\", \"y{n}\"])
  for book in shelf { if book == \"y3\" { return } }
  let words = shelf.toList()
  longest(Set([\"s{n}\"]))
  let ages: Iterable<(String, Int)> = [\"k{n}\" = n]
  for (name, _) in ages { let copy = name }
  for i in (0..3).iterator() { let text = \"{i}\" }
  let first = held.next()
}
for n in 0..3000 { round(n) }
print(held)",
    );
}

#[test]
fn memory_stays_bounded_through_defaults_and_boxes_in_interface_calls() {
    stays_bounded(
        "interface Shape { func area() -> Int }
implement Shape for String { func area() -> Int { this.length() } }
interface Source {
  func one(tag: String = \"one {1 + 1}\") -> Shape
  func maybe(...tags: String[] = [\"a\", \"b\"]) -> Shape?
  func many(tags: String[] = []) -> Shape[]
}
class Words(word: String)
implement Source for Words {
  func one(tag: String) -> String { \"{this.word} {tag}\" }
  func maybe(...tags: String[]) -> String? { Some(\"{this.word} {tags}\") }
  func many(tags: String[] = [\"x{1}\", \"y{2}\"]) -> String[] { tags.map(func(t) => \"{t} {this.word}\") }
}
func total<S: Source>(source: S) -> Int {
  var sum = source.one().area()
  if source.maybe() is Some(shape) { sum += shape.area() }
  for shape in source.many() { sum += shape.area() }
  sum
}
var held: Source = Words(\"held\")
var sum = 0
for n in 0..3000 {
  let source: Source = Words(\"word {n}\")
  sum += total(source) + total(Words(\"own {n}\")) + source.many([\"{n}\"]).length()
  sum += source.maybe(\"{n}\", \"b\").orPanic().area()
}
print(sum)",
    );
}
