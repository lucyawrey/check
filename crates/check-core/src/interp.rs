use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::rc::Rc;

use crate::TEST_SEED;
use crate::ast::*;
use crate::checker::{DYN, EQ, Info, MAP, PRINTABLE, RESULT, Resolved, SET};
use crate::diag::{Code, Span};
use crate::dynamic;
use crate::host::{self, Io, Runner};
use indexmap::{IndexMap, IndexSet};

use crate::types::{Shape, Show, Ty};
use crate::value::{Callable, Record, Value, write_items, write_map};

pub struct Panic {
    pub code: Code,
    pub span: Span,
    pub reason: Option<String>,
    pub stack: Vec<Span>,
}

pub enum Flow {
    Break(Value),
    Continue,
    Return(Value),
    /// A top-level `try` found `None`, or an `Err` with this text.
    Stop(Span, Option<String>),
    Panic(Panic),
}

type Eval = Result<Value, Flow>;

type ArgValue = (Option<Rc<str>>, Value, Option<Place>);

type Place = (Root, Vec<Step>);

type Bound = (Vec<Value>, Vec<Option<Place>>);
/// Live `ref` bindings: name, place, and the statement of its last use.
type Bindings<'s> = Vec<(&'s String, Place, usize)>;

type Writer<'f> = &'f mut dyn FnMut(&mut Value) -> Result<(), Flow>;

type Descent<'s> = Result<Option<(Holder, &'s [Step])>, Flow>;

enum Holder {
    Record(Rc<RefCell<Record>>),
    Value(Rc<RefCell<Value>>),
}

/// Where a write path starts: a variable, or a value computed once, such as a call's result,
/// which a write can only change through something shared in it.
enum Root {
    Var(String),
    Value(Value),
}

enum Step {
    Field(String),
    /// A list index or a map key.
    Index(Value, Span),
}

#[derive(Default)]
struct Frame {
    scopes: Vec<HashMap<String, Value>>,
    /// A lambda call's captured variables, read after the frame's own scopes and never written.
    captured: Option<Rc<HashMap<String, Value>>>,
}

pub struct Interpreter<'a> {
    info: &'a Info,
    funcs: HashMap<String, Rc<FuncDecl>>,
    classes: HashMap<String, Rc<ClassDecl>>,
    enums: HashMap<String, Rc<EnumDecl>>,
    consts: HashMap<String, ConstDecl>,
    const_values: HashMap<String, Value>,
    failed_const: Option<String>,
    failed_consts: HashSet<String>,
    building: HashSet<String>,
    globals: HashMap<String, Value>,
    frames: Vec<Frame>,
    depth: usize,
    /// The `shared class` objects being printed, by address, to stop at a cycle.
    printing: Vec<usize>,
    unwrapped: HashMap<NodeId, Value>,
    /// Steps left before evaluation stops with `out_of_steps`; `None` is no limit.
    budget: Option<u64>,
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
    random: check_runtime::Random,
    runner: Option<&'a mut Runner<'a>>,
    run_error: Option<String>,
    /// How many frames deep a failed `try` stops the run: 1 for top-level code, 2 for a test.
    stop_depth: usize,
}

const MAX_DEPTH: usize = 10_000;

pub const BUILT_IN_METHODS: &[&str] = &[
    "List.length",
    "List.push",
    "List.pop",
    "List.removeAt",
    "List.insert",
    "Map.length",
    "Map.contains",
    "Map.remove",
    "Map.keys",
    "Map.values",
    "Set.length",
    "Set.contains",
    "Set.add",
    "Set.remove",
    "check.std.Maybe.orPanic",
    "check.std.Result.orPanic",
];

/// The step budget for consts and data values, so loading data can't hang a host.
pub(crate) const DATA_BUDGET: u64 = 10_000_000;
pub(crate) const EDITOR_BUDGET: u64 = 1_000_000;
pub(crate) const BYTES_PER_STEP: usize = 32;
pub(crate) const BYTES_READ_PER_STEP: usize = 1024;
pub(crate) const COMPARISONS_PER_STEP: usize = 4;
const ITEMS_PER_STEP: usize = 16;
const HOST_FUNCTIONS: &str = "check.cli.";

pub fn run(
    program: &[Stmt],
    library: &[Stmt],
    info: &Info,
    seed: u64,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
) -> Result<Option<(Span, Option<String>)>, Panic> {
    let mut interp = match start(program, library, info, seed, input, output) {
        Ok(interp) => interp,
        Err(Flow::Stop(span, err)) => return Ok(Some((span, err))),
        Err(Flow::Panic(p)) => return Err(p),
        Err(_) => unreachable!("start returns only stops and panics"),
    };
    interp.budget = None;
    let mut bound = Vec::new();
    for i in 0..program.len() {
        match interp.step(program, i, &mut bound) {
            Ok(_) => {}
            Err(Flow::Panic(p)) => return Err(p),
            Err(Flow::Stop(span, err)) => return Ok(Some((span, err))),
            Err(_) => {}
        }
    }
    Ok(None)
}

/// Runs the test function `key` with no input, after building consts and data values; top-level
/// statements don't run. `runner` runs the programs the test `run`s.
pub fn run_test(
    program: &[Stmt],
    library: &[Stmt],
    info: &Info,
    key: &str,
    output: &mut dyn Write,
    runner: &mut Runner,
) -> Result<Option<(Span, Option<String>)>, Panic> {
    let mut input = std::io::empty();
    let mut interp = match start(program, library, info, TEST_SEED, &mut input, output) {
        Ok(interp) => interp,
        Err(Flow::Stop(span, err)) => return Ok(Some((span, err))),
        Err(Flow::Panic(p)) => return Err(p),
        Err(_) => unreachable!("start returns only stops and panics"),
    };
    interp.budget = None;
    interp.runner = Some(runner);
    interp.stop_depth = 2;
    let decl = interp.funcs[key].clone();
    match interp.run_decl(&decl, Vec::new(), None, decl.span, &[]) {
        Err(Flow::Panic(mut p)) => {
            // Nothing called the test, so it has no call to show.
            p.stack.pop();
            Err(p)
        }
        Err(Flow::Stop(span, err)) => Ok(Some((span, err))),
        Ok((value, _)) if !matches!(&info.types[&decl.id], Ty::Func(_, ret) if **ret == Ty::Void) =>
        {
            // A test that uses `try` fails when it ends with `None` or `Err`, as a `try` does.
            interp.stop_depth = interp.frames.len();
            match interp.unwrap_or_return(value, decl.span) {
                Err(Flow::Stop(span, err)) => Ok(Some((span, err))),
                Err(Flow::Panic(p)) => Err(p),
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

pub struct ConstFailure {
    pub value: Span,
    pub panic: Panic,
}

pub fn const_failures(
    program: &[Stmt],
    library: &[Stmt],
    info: &Info,
    budget: u64,
) -> Vec<ConstFailure> {
    let (mut input, mut output) = (std::io::empty(), std::io::sink());
    let (mut interp, order) = declared(program, library, info, 0, &mut input, &mut output);
    interp.budget = Some(budget);
    let mut failures: Vec<ConstFailure> = Vec::new();
    let mut known = HashSet::new();
    for key in order {
        let Err(flow) = interp.resolved(&Resolved::Const(key), &[], Span::default()) else {
            continue;
        };
        let failed = interp.failed_const.take().expect("the const that failed");
        let Some(panic) = const_panic(flow) else {
            continue;
        };
        let out_of_steps = panic.code == Code::out_of_steps;
        let value = interp.consts[&failed].value.span;
        if !known.contains(&failed) {
            failures.push(ConstFailure { value, panic });
        }
        known.clone_from(&interp.failed_consts);
        if out_of_steps {
            break;
        }
    }
    failures
}

fn const_panic(flow: Flow) -> Option<Panic> {
    match flow {
        Flow::Panic(p) => Some(p),
        Flow::Stop(span, reason) => Some(Panic {
            code: Code::data_try_failed,
            span,
            reason,
            stack: Vec::new(),
        }),
        _ => None,
    }
}

/// The value of the data const whose value is node `id`.
pub fn eval_data(
    program: &[Stmt],
    library: &[Stmt],
    info: &Info,
    id: NodeId,
) -> Result<Value, Panic> {
    let (mut input, mut output) = (std::io::empty(), std::io::sink());
    let mut interp = match start(program, library, info, 0, &mut input, &mut output) {
        Ok(interp) => interp,
        Err(flow) => return Err(const_panic(flow).expect("start returns only stops and panics")),
    };
    let name = program.iter().find_map(|s| match s {
        Stmt::Data(d) if d.value.id == id => Some(&d.name),
        _ => None,
    });
    Ok(interp.const_values.remove(name.unwrap()).unwrap())
}

pub fn component_bodies(
    program: &[Stmt],
    library: &[Stmt],
    info: &Info,
) -> Result<Vec<(String, Value)>, Panic> {
    let has_body = |s: &Stmt| matches!(s, Stmt::Class(c) if c.component_body().is_some());
    if !program.iter().any(has_body) {
        return Ok(Vec::new());
    }
    let (mut input, mut output) = (std::io::empty(), std::io::sink());
    let (mut interp, _) = declared(program, library, info, 0, &mut input, &mut output);
    let mut bodies = Vec::new();
    for stmt in program {
        let Stmt::Class(class) = stmt else { continue };
        let Some(body) = class.component_body() else {
            continue;
        };
        let params = class
            .fields
            .iter()
            .map(|f| Value::Param(f.name.as_str().into()))
            .collect();
        let value = interp
            .build_object(&class.name, class, params, class.span)
            .and_then(|this| {
                interp.run_decl(
                    &Rc::new(body.clone()),
                    Vec::new(),
                    Some(this),
                    body.span,
                    &[],
                )
            })
            .map_err(|flow| const_panic(flow).expect("a component's body only stops or panics"))?;
        bodies.push((class.name.clone(), value.0));
    }
    Ok(bodies)
}

/// An interpreter with the program's declarations added and its consts and data values built.
fn start<'a>(
    program: &[Stmt],
    library: &[Stmt],
    info: &'a Info,
    seed: u64,
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
) -> Result<Interpreter<'a>, Flow> {
    let (mut interp, order) = declared(program, library, info, seed, input, output);
    for key in order {
        if let Err(e @ (Flow::Panic(_) | Flow::Stop(..))) =
            interp.resolved(&Resolved::Const(key), &[], Span::default())
        {
            return Err(e);
        }
    }
    Ok(interp)
}

fn declared<'a>(
    program: &[Stmt],
    library: &[Stmt],
    info: &'a Info,
    seed: u64,
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
) -> (Interpreter<'a>, Vec<String>) {
    let mut interp = Interpreter {
        info,
        funcs: HashMap::new(),
        classes: HashMap::new(),
        enums: HashMap::new(),
        consts: HashMap::new(),
        const_values: HashMap::new(),
        failed_const: None,
        failed_consts: HashSet::new(),
        building: HashSet::new(),
        globals: HashMap::new(),
        frames: vec![Frame::default()],
        depth: 0,
        printing: Vec::new(),
        unwrapped: HashMap::new(),
        budget: Some(DATA_BUDGET),
        input,
        output,
        random: check_runtime::Random::new(seed),
        runner: None,
        run_error: None,
        stop_depth: 1,
    };
    // Data values are built in load order, after member consts.
    let mut data = Vec::new();
    for stmt in library.iter().chain(program) {
        match stmt {
            Stmt::Func(decl) => interp.add_func(decl),
            Stmt::Implement(i) => interp.add_members(&i.target, &i.members),
            Stmt::Interface(i) => {
                for m in &i.members.methods {
                    interp.add_func(m);
                }
            }
            Stmt::Class(c) => {
                if let Some(init) = &c.init {
                    interp.add_func(init);
                }
                interp.add_members(&c.name, &c.members);
                interp.classes.insert(c.name.clone(), Rc::new(c.clone()));
            }
            Stmt::Enum(e) => {
                interp.add_members(&e.name, &e.members);
                interp.enums.insert(e.name.clone(), Rc::new(e.clone()));
            }
            Stmt::Data(d) => {
                let decl = ConstDecl {
                    name: d.name.clone(),
                    span: d.span,
                    ty: None,
                    value: d.value.clone(),
                    is_private: false,
                };
                interp.consts.insert(d.name.clone(), decl);
                data.push(d.name.clone());
            }
            _ => {}
        }
    }
    let mut consts: Vec<String> = interp.consts.keys().cloned().collect();
    consts.retain(|k| !data.contains(k));
    consts.sort();
    consts.extend(data);
    (interp, consts)
}

/// A case the checker should have ruled out, returned as an error rather than a wrong value.
pub(crate) fn internal<T>(what: &str, span: Span) -> Result<T, Flow> {
    Err(Flow::Panic(Panic {
        code: Code::internal_error,
        span,
        reason: Some(what.to_string()),
        stack: Vec::new(),
    }))
}

pub(crate) fn panic<T>(code: Code, span: Span) -> Result<T, Flow> {
    Err(Flow::Panic(Panic {
        code,
        span,
        reason: None,
        stack: Vec::new(),
    }))
}

fn coerce(info: &Info, id: NodeId, mut value: Value) -> Value {
    if let Some(c) = info.coercions.get(&id) {
        if c.list_to_record
            && let Value::List(items) = value
        {
            value = Value::Record(Rc::new(Record::unnamed(None, items.to_vec())));
        }
        if c.to_dyn {
            value = match value {
                Value::Some(v) => Value::Some(Rc::new(
                    dynamic::from_value(&v).unwrap_or_else(|| (*v).clone()),
                )),
                v => dynamic::from_value(&v).unwrap_or(v),
            };
        }
        if c.to_float
            && let Value::Int(n) = value
        {
            value = Value::Float(n as f64);
        }
        if c.maybe_to_float
            && let Value::Some(v) = &value
            && let Value::Int(n) = **v
        {
            value = Value::Some(Rc::new(Value::Float(n as f64)));
        }
        for _ in 0..c.wraps {
            value = Value::Some(Rc::new(value));
        }
        if c.ok {
            value = result_variant("Ok", value);
        }
    }
    value
}

fn pair(a: Value, b: Value) -> Value {
    Value::Record(Rc::new(Record::unnamed(None, vec![a, b])))
}

fn result_variant(name: &str, value: Value) -> Value {
    Value::Variant(Rc::new(Record {
        name: name.into(),
        ty: RESULT.into(),
        by_fields: false,
        field_names: None,
        fields: vec![value],
    }))
}

fn own<'a, T: Clone>(rc: &'a mut Rc<T>, len: usize, copied: &mut usize) -> &'a mut T {
    if Rc::strong_count(rc) > 1 {
        *copied += len;
    }
    Rc::make_mut(rc)
}

fn descend<'s>(v: &mut Value, steps: &'s [Step], f: Writer, copied: &mut usize) -> Descent<'s> {
    if let Value::Cell(rc) = v {
        return Ok(Some((Holder::Value(rc.clone()), steps)));
    }
    let Some((step, rest)) = steps.split_first() else {
        f(v)?;
        return Ok(None);
    };
    match (v, step) {
        (Value::Shared(rc), _) => Ok(Some((Holder::Record(rc.clone()), steps))),
        (Value::SharedBox(rc), Step::Field(name)) if name == "value" => {
            Ok(Some((Holder::Value(rc.clone()), rest)))
        }
        (Value::SharedBox(rc), _) => Ok(Some((Holder::Value(rc.clone()), steps))),
        (Value::Object(rc), _) => descend_record(Rc::make_mut(rc), steps, f, copied),
        (Value::List(items), Step::Index(i, span)) => {
            let len = items.len();
            let items = own(items, len, copied);
            let i = match i {
                Value::Int(i) => usize::try_from(*i).ok().filter(|i| *i < items.len()),
                _ => None,
            };
            match i {
                Some(i) => descend(&mut items[i], rest, f, copied),
                None => panic(Code::index_out_of_range, *span),
            }
        }
        (Value::Map(entries), Step::Index(key, span)) => {
            let len = entries.len();
            match own(entries, len, copied).get_mut(key) {
                Some(v) => descend(v, rest, f, copied),
                None => panic(Code::missing_key, *span),
            }
        }
        _ => Ok(None),
    }
}

fn loop_end(result: Eval, wraps: bool) -> Result<Option<Value>, Flow> {
    match result {
        Ok(_) | Err(Flow::Continue) => Ok(None),
        Err(Flow::Break(v)) => Ok(Some(if wraps {
            Value::Some(Rc::new(v))
        } else {
            Value::Void
        })),
        Err(other) => Err(other),
    }
}

/// Runs `f` with room on the stack, growing it if needed, so deep programs and values reach the
/// call limit instead of overflowing the host thread's stack.
pub(crate) fn grow<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
}

fn through_ref<R>(slot: &mut Value, f: impl FnOnce(&mut Value) -> R) -> R {
    match slot {
        Value::SharedBox(v) => f(&mut v.borrow_mut()),
        slot => f(slot),
    }
}

fn uncell(v: Value) -> Value {
    match v {
        Value::Cell(v) => v.borrow().clone(),
        v => v,
    }
}

fn untouched(before: &Value, now: &Value) -> bool {
    match (before, now) {
        (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
        (Value::List(a), Value::List(b)) if Rc::ptr_eq(a, b) => true,
        (Value::Map(a), Value::Map(b)) if Rc::ptr_eq(a, b) => true,
        (Value::Object(a), Value::Object(b))
        | (Value::Variant(a), Value::Variant(b))
        | (Value::Record(a), Value::Record(b))
            if Rc::ptr_eq(a, b) =>
        {
            true
        }
        _ => before == now,
    }
}

fn share_new(v: Value) -> Value {
    Value::Cell(Rc::new(RefCell::new(v)))
}

/// A box for a `shared` parameter or field: the one a `Shared` value holds, else a new one.
fn share(v: Value) -> Value {
    match v {
        Value::SharedBox(rc) => Value::Cell(rc),
        v => share_new(v),
    }
}

fn deref(v: Value) -> Value {
    match v {
        Value::SharedBox(v) => v.borrow().clone(),
        v => v,
    }
}

/// A field's value, read through the box of a `shared` field.
type Decoded = Result<Value, Mismatch>;

enum Mismatch {
    Shape(String, Ty),
    Flow(Flow),
}

impl From<Flow> for Mismatch {
    fn from(flow: Flow) -> Mismatch {
        Mismatch::Flow(flow)
    }
}

fn child(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}.{name}")
    }
}

fn field(v: &Value, name: &str, span: Span) -> Eval {
    raw_field(v, name, span).map(uncell)
}

fn raw_field(v: &Value, name: &str, span: Span) -> Eval {
    let found = match v {
        Value::Object(r) | Value::Record(r) => r.index(name).map(|i| r.fields[i].clone()),
        Value::Shared(r) => {
            let r = r.borrow();
            r.index(name).map(|i| r.fields[i].clone())
        }
        _ => None,
    };
    match found {
        Some(v) => Ok(v),
        None => internal(&format!("no field `{name}`"), span),
    }
}

fn descend_record<'s>(
    r: &mut Record,
    steps: &'s [Step],
    f: Writer,
    copied: &mut usize,
) -> Descent<'s> {
    let Some((Step::Field(name), rest)) = steps.split_first() else {
        return Ok(None);
    };
    let Some(i) = r.index(name) else {
        return internal(&format!("no field `{name}` to write"), Span::default());
    };
    descend(&mut r.fields[i], rest, f, copied)
}

impl Interpreter<'_> {
    fn add_func(&mut self, decl: &FuncDecl) {
        self.funcs.insert(decl.name.clone(), Rc::new(decl.clone()));
    }

    fn add_members(&mut self, owner: &str, members: &Members) {
        for decl in members.methods.iter().chain(&members.statics) {
            self.add_func(decl);
        }
        for c in &members.consts {
            self.consts.insert(format!("{owner}.{}", c.name), c.clone());
        }
    }

    fn scoped(&mut self, f: impl FnOnce(&mut Self) -> Eval) -> Eval {
        self.frame().scopes.push(HashMap::new());
        let result = f(self);
        self.frame().scopes.pop();
        result
    }

    fn path(&mut self, e: &Expr, steps: &mut Vec<Step>) -> Result<Root, Flow> {
        if let Some(r @ Resolved::Const(_)) = self.info.resolved.get(&e.id) {
            return Ok(Root::Value(self.resolved(r, &[], e.span)?));
        }
        match &e.kind {
            ExprKind::Field(base, name) => {
                let root = self.path(base, steps)?;
                steps.push(Step::Field(name.clone()));
                Ok(root)
            }
            ExprKind::Index(base, index) => {
                let root = self.path(base, steps)?;
                let key = self.expr(index)?;
                steps.push(Step::Index(key, e.span));
                Ok(root)
            }
            ExprKind::Name(name) => Ok(self.root(name)),
            ExprKind::This => Ok(self.root("this")),
            _ => Ok(Root::Value(self.expr(e)?)),
        }
    }

    /// A write path's variable. A lambda's captured variable is a copy that writes can only reach
    /// through (the checker allows only paths into a `Shared` or `shared class`), so it starts there.
    fn root(&self, name: &str) -> Root {
        let frame = self.frames.last().expect("frame");
        let own = frame.scopes.iter().any(|s| s.contains_key(name));
        match frame.captured.as_ref().and_then(|c| c.get(name)) {
            Some(v) if !own => Root::Value(v.clone()),
            _ => Root::Var(name.to_string()),
        }
    }

    fn write_steps(&mut self, root: &mut Root, steps: &[Step], f: Writer) -> Result<(), Flow> {
        let mut copied = 0;
        let slot = match root {
            Root::Var(name) => match self.slot(name) {
                Some(slot) => slot,
                None => return self.no_variable(name, Span::default()),
            },
            Root::Value(v) => v,
        };
        let mut next = descend(slot, steps, f, &mut copied)?;
        while let Some((holder, rest)) = next {
            next = match holder {
                Holder::Record(r) => descend_record(&mut r.borrow_mut(), rest, f, &mut copied)?,
                Holder::Value(v) => descend(&mut v.borrow_mut(), rest, f, &mut copied)?,
            };
        }
        self.spend_on_items(copied, Span::default())
    }

    fn read_steps(&mut self, root: &mut Root, steps: &[Step]) -> Eval {
        let mut out = Value::Void;
        self.write_steps(root, steps, &mut |v| {
            out = v.clone();
            Ok(())
        })?;
        Ok(out)
    }

    fn resolved(&mut self, r: &Resolved, args: &[Arg], span: Span) -> Eval {
        match r {
            Resolved::Const(key) => {
                if let Some(v) = self.const_values.get(key) {
                    return Ok(v.clone());
                }
                if self.failed_consts.contains(key) {
                    self.failed_const = Some(key.clone());
                    return panic(Code::const_cycle, span);
                }
                // A const can reach itself through a call the checker doesn't follow.
                if !self.building.insert(key.clone()) {
                    return panic(Code::const_cycle, span);
                }
                let value = self.consts[key].value.clone();
                self.frames.push(Frame {
                    scopes: vec![HashMap::new()],
                    captured: None,
                });
                let stop_depth = std::mem::replace(&mut self.stop_depth, self.frames.len());
                let v = self.expr(&value);
                self.stop_depth = stop_depth;
                self.frames.pop();
                self.building.remove(key);
                match v {
                    Ok(v) => {
                        self.const_values.insert(key.clone(), v.clone());
                        Ok(v)
                    }
                    Err(flow) => {
                        self.failed_const.get_or_insert_with(|| key.clone());
                        self.failed_consts.insert(key.clone());
                        Err(flow)
                    }
                }
            }
            Resolved::Variant(enum_name, name) => {
                let decl = self.enums[enum_name].clone();
                let variant = decl.variants.iter().find(|v| &v.name == name);
                let names = variant.and_then(|v| v.field_names.clone());
                let mut fields = vec![Value::Void; variant.map_or(0, |v| v.fields.len())];
                for (k, arg) in args.iter().enumerate() {
                    let i = match &arg.name {
                        Some(n) => {
                            match names.as_ref().and_then(|ns| ns.iter().position(|f| f == n)) {
                                Some(i) => i,
                                None => continue,
                            }
                        }
                        None => k,
                    };
                    fields[i] = self.expr(&arg.value)?;
                }
                Ok(Value::Variant(Rc::new(Record {
                    name: name.as_str().into(),
                    ty: enum_name.as_str().into(),
                    by_fields: false,
                    field_names: names.map(|n| n.iter().map(|f| f.as_str().into()).collect()),
                    fields,
                })))
            }
            Resolved::Construct(class_name) => {
                if self.depth >= MAX_DEPTH {
                    return panic(Code::stack_overflow, span);
                }
                self.depth += 1;
                let mut result = self.construct(class_name, args, span);
                self.depth -= 1;
                if let Err(Flow::Panic(p)) = &mut result
                    && !self.building.is_empty()
                {
                    p.stack.push(span);
                }
                result
            }
            Resolved::Dynamic { .. } => unreachable!("only method calls dispatch at run time"),
            Resolved::Static(key) | Resolved::Method(key) => {
                let decl = self.funcs[key].clone();
                self.call_named(&decl, &decl.params, args, span, None)
            }
        }
    }

    fn implements(&self, tag: &str, iface: &str) -> bool {
        self.info
            .implements
            .get(tag)
            .is_some_and(|i| i.contains_key(iface))
    }

    fn compare_by_method(&mut self, op: BinOp, l: Value, r: Value, span: Span) -> Eval {
        let decl = self.find_method(&l, "compare");
        let names: Vec<String> = decl.params.iter().map(|p| p.name.clone()).collect();
        let (order, _) = self.run_decl(&decl, vec![r], Some(l), span, &names)?;
        let name = match &order {
            Value::Variant(v) => v.name.clone(),
            _ => unreachable!("compare returns an Ordering"),
        };
        Ok(Value::Bool(match op {
            BinOp::Lt => &*name == "Less",
            BinOp::Gt => &*name == "Greater",
            BinOp::Le => &*name != "Greater",
            _ => &*name != "Less",
        }))
    }

    /// The method `name` of `this`'s type, its own or an interface default.
    fn find_method(&self, this: &Value, name: &str) -> Rc<FuncDecl> {
        let key = format!("{}.{name}", this.tag());
        let key = self.info.aliases.get(&key).unwrap_or(&key);
        self.funcs[key].clone()
    }

    /// How `print` and interpolation show a value, through `toString()` where it's `Printable`.
    fn text(&mut self, v: &Value, quoted: bool, span: Span) -> Result<String, Flow> {
        let mut out = String::new();
        self.write_text(v, quoted, span, &mut out)?;
        Ok(out)
    }

    /// Writes [`Interpreter::text`] into `out`, so nested values share one buffer.
    fn write_text(
        &mut self,
        v: &Value,
        quoted: bool,
        span: Span,
        out: &mut String,
    ) -> Result<(), Flow> {
        grow(|| self.write_text_inner(v, quoted, span, out))
    }

    fn write_text_inner(
        &mut self,
        v: &Value,
        quoted: bool,
        span: Span,
        out: &mut String,
    ) -> Result<(), Flow> {
        self.spend(1, span)?;
        self.spend_on_text(v, span)?;
        if self.implements(&v.tag(), PRINTABLE) {
            let decl = self.find_method(v, "toString");
            let text = self
                .run_decl(&decl, Vec::new(), Some(v.clone()), span, &[])?
                .0;
            self.spend_on_text(&text, span)?;
            out.push_str(&text.display());
            return Ok(());
        }
        let field = |f: &Value, out: &mut String| self.write_text(f, true, span, out);
        match v {
            Value::List(items) => write_items(out, "[", items.iter(), "]", field),
            Value::Set(items) => write_items(out, "Set([", items.iter(), "])", field),
            Value::Map(entries) => write_map(out, entries.iter(), field),
            Value::Some(inner) if !matches!(**inner, Value::Void) => {
                write_items(out, "Some(", [&**inner].into_iter(), ")", field)
            }
            Value::Object(r) | Value::Record(r) => r.write_with(true, out, field),
            Value::Variant(r) => r.write_with(false, out, field),
            Value::Shared(r) => {
                let address = Rc::as_ptr(r) as usize;
                if self.printing.contains(&address) {
                    out.push_str("...");
                    return Ok(());
                }
                // A copy, so `toString()` on a field can change this object while it's printed.
                let record = r.borrow().clone();
                self.printing.push(address);
                let done =
                    record.write_with(true, out, |f, out| self.write_text(f, true, span, out));
                self.printing.pop();
                done
            }
            Value::SharedBox(r) => {
                // A copy, as for `Shared`: printing can run code that changes it.
                let inner = r.borrow().clone();
                write_items(out, "Shared(", [&inner].into_iter(), ")", field)
            }
            Value::Cell(r) => {
                let inner = r.borrow().clone();
                self.write_text(&inner, quoted, span, out)
            }
            Value::Str(_) | Value::Char(_) if !quoted => {
                out.push_str(&v.display());
                Ok(())
            }
            _ => {
                v.write_code(out);
                Ok(())
            }
        }
    }

    fn construct(&mut self, class_name: &str, args: &[Arg], span: Span) -> Eval {
        let class = self.classes[class_name].clone();
        let (fields, _) = self.bind_args(&class.fields, &class.fields, args)?;
        self.build_object(class_name, &class, fields, span)
    }

    fn decode(&mut self, given: Option<&Value>, ty: &Ty, path: &str, span: Span) -> Decoded {
        let mismatch = || Mismatch::Shape(path.to_string(), ty.clone());
        if let Ty::Maybe(inner) = ty {
            return match given {
                Some(v) => Ok(Value::Some(Rc::new(self.decode(
                    Some(v),
                    inner,
                    path,
                    span,
                )?))),
                None => Ok(Value::None),
            };
        }
        let Some(Value::Variant(d)) = given else {
            return Err(mismatch());
        };
        let inner = &d.fields[0];
        Ok(match (ty, &*d.name, inner) {
            (Ty::Named(n, _), ..) if n == DYN => Value::Variant(d.clone()),
            (Ty::Int, "Int", _) | (Ty::Float, "Float", _) | (Ty::Bool, "Bool", _) => inner.clone(),
            (Ty::Str, "String", _) => inner.clone(),
            (Ty::Float, "Int", Value::Int(n)) => Value::Float(*n as f64),
            (Ty::List(elem), "List", Value::List(items)) => {
                Value::List(Rc::new(self.decode_items(items, |_| elem, path, span)?))
            }
            (Ty::Record(names, fields), "List", Value::List(items))
                if names.is_empty() && items.len() == fields.len() =>
            {
                let values = self.decode_items(items, |i| &fields[i], path, span)?;
                Value::Record(Rc::new(Record::unnamed(None, values)))
            }
            (Ty::Record(names, fields), "Object", Value::Map(m)) if !names.is_empty() => {
                let mut values = Vec::with_capacity(names.len());
                for (name, field) in names.iter().zip(fields) {
                    let given = dynamic::entry(m, name);
                    values.push(self.decode(given, field, &child(path, name), span)?);
                }
                let names = names.iter().map(|n| n.as_str().into()).collect();
                Value::Record(Rc::new(Record::unnamed(Some(names), values)))
            }
            (Ty::Named(n, args), "Object", Value::Map(m)) if n == MAP && args[0] == Ty::Str => {
                let mut entries = IndexMap::with_capacity(m.len());
                for (k, v) in m.iter() {
                    let Value::Str(key) = k else {
                        return Err(mismatch());
                    };
                    let given = match v {
                        Value::Some(v) => Some(&**v),
                        _ => None,
                    };
                    let value = self.decode(given, &args[1], &child(path, key), span)?;
                    entries.insert(k.clone(), value);
                }
                Value::Map(Rc::new(entries))
            }
            (Ty::Named(n, args), "List", Value::List(items)) if n == SET => {
                let values = self.decode_items(items, |_| &args[0], path, span)?;
                Value::Set(Rc::new(values.into_iter().collect()))
            }
            (Ty::Named(n, args), ..) => match self.info.shapes.get(n) {
                Some(shape) if shape.is_enum => {
                    self.decode_variant(n, shape, args, d, path, span)?
                }
                Some(shape) => {
                    let Value::Map(m) = inner else {
                        return Err(mismatch());
                    };
                    let map: HashMap<String, Ty> = shape
                        .params
                        .iter()
                        .cloned()
                        .zip(args.iter().cloned())
                        .collect();
                    let mut given = HashMap::new();
                    for (i, f) in shape.variants[0].1.iter().enumerate() {
                        let value = dynamic::entry(m, &i.to_string())
                            .or_else(|| dynamic::entry(m, &f.name));
                        if value.is_none() && f.has_default {
                            continue;
                        }
                        let ty = f.ty.substitute(&map);
                        given.insert(
                            f.name.clone(),
                            self.decode(value, &ty, &child(path, &f.name), span)?,
                        );
                    }
                    self.construct_from(n, given, span)?
                }
                None => return Err(mismatch()),
            },
            _ => return Err(mismatch()),
        })
    }

    fn decode_items<'t>(
        &mut self,
        items: &[Value],
        ty: impl Fn(usize) -> &'t Ty,
        path: &str,
        span: Span,
    ) -> Result<Vec<Value>, Mismatch> {
        let mut values = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let item = dynamic::present(item);
            values.push(self.decode(item, ty(i), &format!("{path}[{i}]"), span)?);
        }
        Ok(values)
    }

    fn decode_variant(
        &mut self,
        enum_name: &str,
        shape: &Shape,
        args: &[Ty],
        d: &Record,
        path: &str,
        span: Span,
    ) -> Decoded {
        let mismatch = || {
            Mismatch::Shape(
                path.to_string(),
                Ty::Named(enum_name.to_string(), args.to_vec()),
            )
        };
        let (tag, fields) = match (&*d.name, &d.fields[0]) {
            ("String", Value::Str(tag)) => (tag.clone(), None),
            ("Object", Value::Map(m)) => match dynamic::entry(m, "type") {
                Some(Value::Variant(t)) if &*t.name == "String" => match &t.fields[0] {
                    Value::Str(tag) => (tag.clone(), Some(m)),
                    _ => return Err(mismatch()),
                },
                _ => return Err(mismatch()),
            },
            _ => return Err(mismatch()),
        };
        let (qualifier, name) = match tag.rsplit_once('.') {
            Some((q, n)) => (Some(q), n),
            None => (None, &tag[..]),
        };
        let short = |n: &str| n.rsplit('.').next().unwrap_or(n).to_string();
        if qualifier.is_some_and(|q| short(q) != short(enum_name)) {
            return Err(mismatch());
        }
        let Some((name, variant)) = shape.variants.iter().find(|(v, _)| v == name) else {
            return Err(mismatch());
        };
        if fields.is_none() && !variant.is_empty() {
            return Err(mismatch());
        }
        let map: HashMap<String, Ty> = shape
            .params
            .iter()
            .cloned()
            .zip(args.iter().cloned())
            .collect();
        let named = variant.first().is_some_and(|f| !f.name.is_empty());
        let mut values = Vec::with_capacity(variant.len());
        for (i, f) in variant.iter().enumerate() {
            let key = if named { f.name.clone() } else { i.to_string() };
            let given = fields.and_then(|m| dynamic::entry(m, &key));
            values.push(self.decode(given, &f.ty.substitute(&map), &child(path, &key), span)?);
        }
        Ok(Value::Variant(Rc::new(Record {
            name: name.as_str().into(),
            ty: enum_name.into(),
            by_fields: false,
            field_names: named.then(|| variant.iter().map(|f| f.name.as_str().into()).collect()),
            fields: values,
        })))
    }

    fn construct_from(
        &mut self,
        class_name: &str,
        mut given: HashMap<String, Value>,
        span: Span,
    ) -> Eval {
        let class = self.classes[class_name].clone();
        let mut fields = Vec::with_capacity(class.fields.len());
        for f in &class.fields {
            fields.push(match given.remove(&f.name) {
                Some(v) => v,
                None => self.default_value(f.default.as_ref())?,
            });
        }
        self.build_object(class_name, &class, fields, span)
    }

    fn build_object(
        &mut self,
        class_name: &str,
        class: &ClassDecl,
        mut fields: Vec<Value>,
        span: Span,
    ) -> Eval {
        for (value, f) in fields.iter_mut().zip(&class.fields) {
            if f.is_shared {
                *value = share(std::mem::replace(value, Value::Void));
            }
        }
        let record = Record {
            name: class_name.into(),
            ty: class_name.into(),
            by_fields: self.implements(class_name, EQ),
            field_names: Some(
                class
                    .fields
                    .iter()
                    .map(|f| f.name.as_str().into())
                    .collect(),
            ),
            fields,
        };
        let value = if class.is_shared {
            Value::Shared(Rc::new(RefCell::new(record)))
        } else {
            Value::Object(Rc::new(record))
        };
        match &class.init {
            Some(init) => self.run_init(init, value, span),
            None => Ok(value),
        }
    }

    fn copy_with_changes(&mut self, original: &Expr, changes: &[Arg], span: Span) -> Eval {
        let mut copy = self.expr(original)?;
        let mut record = match &copy {
            Value::Object(r) | Value::Record(r) => (**r).clone(),
            Value::Shared(r) => r.borrow().clone(),
            _ => return Ok(copy),
        };
        for change in changes {
            let value = self.expr(&change.value)?;
            let name = change.name.as_deref().unwrap_or_default();
            let Some(i) = record.index(name) else {
                return internal(
                    &format!("no field `{name}` to copy with"),
                    change.value.span,
                );
            };
            let class = self.classes.get(&*record.name);
            record.fields[i] = match class.is_some_and(|c| c.fields[i].is_shared) {
                true => share(value),
                false => value,
            };
        }
        let class = self.classes.get(&*record.name).cloned();
        copy = match &copy {
            Value::Shared(_) => Value::Shared(Rc::new(RefCell::new(record))),
            Value::Object(_) => Value::Object(Rc::new(record)),
            _ => Value::Record(Rc::new(record)),
        };
        match class.as_ref().and_then(|c| c.init.as_ref()) {
            Some(init) => self.run_init(init, copy, span),
            None => Ok(copy),
        }
    }

    fn run_init(&mut self, init: &FuncDecl, this: Value, span: Span) -> Eval {
        let scope = HashMap::from([("this".to_string(), this)]);
        self.frames.push(Frame {
            scopes: vec![scope],
            captured: None,
        });
        let result = self.expr(init.body.as_ref().expect("init has a body"));
        let mut frame = self.frames.pop().expect("frame");
        match result {
            Ok(_) | Err(Flow::Return(_)) => {}
            Err(Flow::Panic(mut p)) => {
                p.stack.push(span);
                return Err(Flow::Panic(p));
            }
            Err(other) => return Err(other),
        }
        Ok(frame.scopes[0].remove("this").unwrap_or(Value::Void))
    }

    fn matches(
        &mut self,
        pat: &Pattern,
        v: &Value,
        binds: &mut Vec<(String, Value)>,
    ) -> Result<bool, Flow> {
        Ok(match &pat.kind {
            PatternKind::Wildcard => true,
            PatternKind::Name(name) if self.info.variant_patterns.contains(&pat.id) => match v {
                Value::None => name == "None",
                Value::Variant(r) => &*r.name == name,
                _ => false,
            },
            PatternKind::Name(name) => {
                binds.push((name.clone(), v.clone()));
                true
            }
            PatternKind::Literal(lit) => self.expr(lit)? == *v,
            PatternKind::Range(lo, hi, inclusive) => {
                let (lo, hi) = (self.expr(lo)?, self.expr(hi)?);
                v.compare(&lo).is_some_and(Ordering::is_ge)
                    && v.compare(&hi)
                        .is_some_and(|o| o.is_lt() || (*inclusive && o.is_eq()))
            }
            PatternKind::Variant(_, name, args) => match v {
                Value::Some(inner) if name == "Some" => self.matches(&args[0], inner, binds)?,
                Value::Variant(r) if &*r.name == name => self.match_all(args, &r.fields, binds)?,
                Value::Object(_) | Value::Shared(_) => {
                    let (class, fields) = object_fields(v);
                    *class == **name && self.match_class(name, args, &fields, binds)?
                }
                _ => false,
            },
            PatternKind::Record(items) => match v {
                Value::Record(r) => self.match_all(items, &r.fields, binds)?,
                Value::Object(_) | Value::Shared(_) => {
                    self.match_all(items, &object_fields(v).1, binds)?
                }
                _ => false,
            },
            PatternKind::List(items) => match v {
                Value::List(values) => self.match_list(items, values, binds)?,
                _ => false,
            },
            PatternKind::Rest(_) => false,
            PatternKind::Or(alternatives) => {
                for alt in alternatives {
                    let mut alt_binds = Vec::new();
                    if self.matches(alt, v, &mut alt_binds)? {
                        binds.extend(alt_binds);
                        return Ok(true);
                    }
                }
                false
            }
        })
    }

    fn match_all(
        &mut self,
        items: &[Pattern],
        values: &[Value],
        binds: &mut Vec<(String, Value)>,
    ) -> Result<bool, Flow> {
        for (item, value) in items.iter().zip(values) {
            if !self.matches(item, value, binds)? {
                return Ok(false);
            }
        }
        Ok(items.len() == values.len())
    }

    fn match_class(
        &mut self,
        class: &str,
        items: &[Pattern],
        fields: &[Value],
        binds: &mut Vec<(String, Value)>,
    ) -> Result<bool, Flow> {
        let rest = self.classes[class].fields.iter().position(|f| f.is_rest);
        let Some(r) = rest else {
            return self.match_all(items, fields, binds);
        };
        let Value::List(tail) = &fields[r] else {
            return Ok(false);
        };
        Ok(self.match_all(&items[..r], &fields[..r], binds)?
            && self.match_list(&items[r..], tail, binds)?)
    }

    fn match_list(
        &mut self,
        items: &[Pattern],
        values: &[Value],
        binds: &mut Vec<(String, Value)>,
    ) -> Result<bool, Flow> {
        let Some(k) = items
            .iter()
            .position(|p| matches!(p.kind, PatternKind::Rest(_)))
        else {
            return self.match_all(items, values, binds);
        };
        let after = items.len() - k - 1;
        if values.len() < k + after {
            return Ok(false);
        }
        let end = values.len() - after;
        if !self.match_all(&items[..k], &values[..k], binds)?
            || !self.match_all(&items[k + 1..], &values[end..], binds)?
        {
            return Ok(false);
        }
        if let PatternKind::Rest(name) = &items[k].kind
            && name != "_"
        {
            binds.push((name.clone(), Value::List(Rc::new(values[k..end].to_vec()))));
        }
        Ok(true)
    }

    fn spend_on_text(&mut self, value: &Value, span: Span) -> Result<(), Flow> {
        match value {
            Value::Str(text) => self.spend((text.len() / BYTES_PER_STEP) as u64, span),
            _ => Ok(()),
        }
    }

    fn spend_on_items(&mut self, items: usize, span: Span) -> Result<(), Flow> {
        self.spend((items / ITEMS_PER_STEP) as u64, span)
    }

    fn no_variable<T>(&self, name: &str, span: Span) -> Result<T, Flow> {
        if self.building.is_empty() {
            return internal(&format!("no variable `{name}`"), span);
        }
        panic(Code::const_uses_top_level, span)
    }

    fn no_io_in_consts(&self, name: &str, span: Span) -> Result<(), Flow> {
        if self.building.is_empty() {
            return Ok(());
        }
        Err(Flow::Panic(Panic {
            code: Code::const_not_constant,
            span,
            reason: Some(name.to_string()),
            stack: Vec::new(),
        }))
    }

    fn spend(&mut self, steps: u64, span: Span) -> Result<(), Flow> {
        if let Some(left) = &mut self.budget {
            if *left < steps {
                return panic(Code::out_of_steps, span);
            }
            *left -= steps;
        }
        Ok(())
    }

    fn frame(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("frame")
    }

    fn define(&mut self, name: &str, value: Value) {
        match self.frame().scopes.last_mut() {
            Some(scope) => {
                scope.insert(name.to_string(), value);
            }
            None => {
                self.globals.insert(name.to_string(), value);
            }
        }
    }

    fn slot(&mut self, name: &str) -> Option<&mut Value> {
        let frame = self.frames.last_mut().expect("frame");
        if let Some(scope) = frame.scopes.iter_mut().rev().find(|s| s.contains_key(name)) {
            return scope.get_mut(name);
        }
        self.globals.get_mut(name)
    }

    /// A variable's value: the frame's own scopes, then a lambda's captures, then globals.
    fn variable(&self, name: &str) -> Option<&Value> {
        let frame = self.frames.last().expect("frame");
        frame
            .scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .or_else(|| frame.captured.as_ref().and_then(|c| c.get(name)))
            .or_else(|| self.globals.get(name))
    }

    fn lookup(&mut self, name: &str) -> Option<Value> {
        if let Some(v) = self.variable(name) {
            return Some(v.clone());
        }
        if let Some(decl) = self.funcs.get(name) {
            let sig = self
                .info
                .signatures
                .get(&decl.id)
                .cloned()
                .unwrap_or_default();
            return Some(Value::Func(Rc::new(Callable::Named(decl.clone(), sig))));
        }
        match name {
            "None" => Some(Value::None),
            _ => None,
        }
    }

    fn coerce(&self, id: NodeId, value: Value) -> Value {
        coerce(self.info, id, value)
    }

    fn stmt(&mut self, stmt: &Stmt) -> Eval {
        match stmt {
            Stmt::Let {
                name,
                value,
                is_shared,
                ..
            } => {
                let (v, from_box) = match value {
                    Some(value) => (
                        self.scoped(|i| i.expr(value))?,
                        self.info.shared_from_box.contains(&value.id),
                    ),
                    None => (Value::Void, false),
                };
                let v = match (is_shared, from_box) {
                    (true, true) => share(v),
                    (true, false) => share_new(v),
                    _ => v,
                };
                self.define(name, v);
                Ok(Value::Void)
            }
            Stmt::Assign {
                target,
                op,
                value,
                span,
            } => {
                let info = self.info;
                let mut steps = Vec::new();
                let mut root = self.path(target, &mut steps)?;
                let rhs = self.scoped(|i| i.expr(value))?;
                // `m[k] = v` can add a key, so it writes to the map rather than the entry.
                if op.is_none()
                    && let Some((last @ Step::Index(key, _), init)) = steps.split_last()
                {
                    let mut copied = 0;
                    self.write_steps(&mut root, init, &mut |slot| {
                        through_ref(slot, |slot| match slot {
                            Value::Map(entries) => {
                                let len = entries.len();
                                own(entries, len, &mut copied).insert(key.clone(), rhs.clone());
                                Ok(())
                            }
                            _ => {
                                let mut write = |v: &mut Value| {
                                    *v = rhs.clone();
                                    Ok(())
                                };
                                let last = std::slice::from_ref(last);
                                descend(slot, last, &mut write, &mut copied).map(|_| ())
                            }
                        })
                    })?;
                    self.spend_on_items(copied, *span)?;
                    return Ok(Value::Void);
                }
                let mut built = Value::Void;
                self.write_steps(&mut root, &steps, &mut |slot| {
                    *slot = match op {
                        None => rhs.clone(),
                        Some(op) => {
                            let current = coerce(info, target.id, slot.clone());
                            built = arith(*op, current, rhs.clone(), *span)?;
                            built.clone()
                        }
                    };
                    Ok(())
                })?;
                self.spend_on_text(&built, *span)?;
                Ok(Value::Void)
            }
            Stmt::LetPattern {
                pattern,
                value,
                otherwise,
                ..
            } => {
                let v = self.expr(value)?;
                let mut binds = Vec::new();
                let matched = self.matches(pattern, &v, &mut binds)?;
                match otherwise {
                    Some(otherwise) if !matched => self.expr(otherwise),
                    _ => {
                        for (name, v) in binds {
                            self.define(&name, v);
                        }
                        Ok(Value::Void)
                    }
                }
            }
            Stmt::Func(_)
            | Stmt::Class(_)
            | Stmt::Enum(_)
            | Stmt::Implement(_)
            | Stmt::Interface(_)
            | Stmt::Data(_) => Ok(Value::Void),
            Stmt::RefLet { .. } => unreachable!("blocks and the program bind refs themselves"),
            Stmt::Expr(e) => self.scoped(|i| i.expr(e)),
        }
    }

    fn block(&mut self, stmts: &[Stmt]) -> Eval {
        self.frame().scopes.push(HashMap::new());
        let mut bound = Vec::new();
        let mut last = Ok(Value::Void);
        for i in 0..stmts.len() {
            last = self.step(stmts, i, &mut bound);
            if last.is_err() {
                break;
            }
        }
        if matches!(
            stmts.last(),
            Some(Stmt::Let { .. } | Stmt::Assign { .. } | Stmt::RefLet { .. })
        ) {
            last = last.map(|_| Value::Void);
        }
        // Leaving early writes back the bindings still live, unless a panic ends the program.
        if !matches!(last, Err(Flow::Panic(_)))
            && let Err(flow) = self.write_refs(&mut bound, usize::MAX)
        {
            last = Err(flow);
        }
        self.frame().scopes.pop();
        last
    }

    /// Runs `stmts[i]`, then writes back the `ref` bindings whose last use it is.
    fn step<'s>(&mut self, stmts: &'s [Stmt], i: usize, bound: &mut Bindings<'s>) -> Eval {
        let value = match &stmts[i] {
            Stmt::RefLet { name, target, .. } => {
                let place = self.bind_ref(name, target)?;
                bound.push((name, place, i + self.info.ref_ends[&target.id]));
                Value::Void
            }
            stmt => self.stmt(stmt)?,
        };
        self.write_refs(bound, i)?;
        Ok(value)
    }

    /// Writes back the `ref` bindings that end by statement `i`, innermost first.
    fn write_refs(&mut self, bound: &mut Bindings, i: usize) -> Result<(), Flow> {
        for k in (0..bound.len()).rev() {
            if bound[k].2 > i {
                continue;
            }
            let (name, (mut root, steps), _) = bound.remove(k);
            let value = self.lookup(name).unwrap_or(Value::Void);
            self.write_steps(&mut root, &steps, &mut |slot| {
                *slot = value.clone();
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Copies the place `target` names into `name`, resolving it once, and returns the place.
    fn bind_ref(&mut self, name: &str, target: &Expr) -> Result<Place, Flow> {
        let mut steps = Vec::new();
        let mut root = self.path(target, &mut steps)?;
        let value = self.read_steps(&mut root, &steps)?;
        self.define(name, value);
        Ok((root, steps))
    }

    fn expr(&mut self, expr: &Expr) -> Eval {
        if let Some(value) = self.unwrapped.remove(&expr.id) {
            return Ok(value);
        }
        let mut value = grow(|| self.raw(expr))?;
        if self.info.try_unwraps.contains_key(&expr.id) {
            value = self.unwrap_or_return(value, expr.span)?;
        }
        Ok(self.coerce(expr.id, value))
    }

    fn unwrap_or_return(&mut self, value: Value, span: Span) -> Eval {
        match value {
            Value::Some(v) => Ok((*v).clone()),
            Value::Variant(r) if &*r.name == "Ok" => Ok(r.fields[0].clone()),
            Value::Variant(r) if self.frames.len() == self.stop_depth => {
                let text = self.text(&r.fields[0], false, span)?;
                Err(Flow::Stop(span, Some(text)))
            }
            v @ Value::Variant(_) => Err(Flow::Return(v)),
            _ if self.frames.len() == self.stop_depth => Err(Flow::Stop(span, None)),
            _ => Err(Flow::Return(Value::None)),
        }
    }

    fn raw(&mut self, expr: &Expr) -> Eval {
        let info = self.info;
        if let Some(r) = info.resolved.get(&expr.id) {
            match &expr.kind {
                ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Str(_) => {
                    return self.resolved(r, &[], expr.span);
                }
                ExprKind::Call(_, args) | ExprKind::Record(args) => {
                    return self.resolved(r, args, expr.span);
                }
                _ => {}
            }
        }
        match &expr.kind {
            ExprKind::Int(n) => Ok(Value::Int(*n)),
            ExprKind::Float(f) => Ok(Value::Float(*f)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Char(c) => Ok(Value::Char(*c)),
            ExprKind::Str(segs) => {
                let mut out = String::new();
                for seg in segs {
                    match seg {
                        StrSeg::Text(t) => out.push_str(t),
                        StrSeg::Expr(e) => {
                            let v = self.expr(e)?;
                            out.push_str(&self.text(&v, false, e.span)?);
                        }
                    }
                }
                Ok(Value::Str(out.into()))
            }
            ExprKind::Name(name) => match self.lookup(name) {
                Some(v) => Ok(uncell(v)),
                None => self.no_variable(name, expr.span),
            },
            ExprKind::SharedOf(x) => self.shared_of(x),
            ExprKind::As(value, _, is_result) => {
                let given = match self.expr(value)? {
                    Value::Some(d) => Some((*d).clone()),
                    Value::None => None,
                    d => Some(d),
                };
                let target = &self.info.casts[&expr.id];
                Ok(
                    match (
                        self.decode(given.as_ref(), target, "", expr.span),
                        is_result,
                    ) {
                        (Ok(v), false) => Value::Some(Rc::new(v)),
                        (Ok(v), true) => dynamic::ok(v),
                        (Err(Mismatch::Shape(_, _)), false) => Value::None,
                        (Err(Mismatch::Shape(path, ty)), true) => {
                            dynamic::err(dynamic::shape_error(path, Show(&ty).to_string()))
                        }
                        (Err(Mismatch::Flow(flow)), _) => return Err(flow),
                    },
                )
            }
            ExprKind::Opt(access) => {
                let (ExprKind::Field(base, _)
                | ExprKind::Method(base, ..)
                | ExprKind::Index(base, _)) = &access.kind
                else {
                    unreachable!("the parser wraps only a field, method or index access")
                };
                let Value::Some(inner) = self.expr(base)? else {
                    return Ok(Value::None);
                };
                self.unwrapped.insert(base.id, (*inner).clone());
                let value = self.expr(access)?;
                Ok(if self.info.optional_wraps.contains(&expr.id) {
                    Value::Some(Rc::new(value))
                } else {
                    value
                })
            }
            ExprKind::This => match self.lookup("this") {
                Some(v) => Ok(v),
                None => internal("no `this`", expr.span),
            },
            ExprKind::Field(base, name) => match self.expr(base)? {
                v @ Value::Variant(_) if v.is_dyn() => {
                    Ok(dynamic::get(&v, &Value::Str(name.as_str().into())))
                }
                Value::SharedBox(v) if name == "value" => Ok(v.borrow().clone()),
                Value::SharedBox(v) => field(&v.borrow(), name, expr.span),
                v => field(&v, name, expr.span),
            },
            ExprKind::Is(lhs, pattern) => {
                let v = self.expr(lhs)?;
                let mut binds = Vec::new();
                let matched = self.matches(pattern, &v, &mut binds)?;
                if matched {
                    for (name, v) in binds {
                        self.define(&name, v);
                    }
                }
                Ok(Value::Bool(matched))
            }
            ExprKind::Match(scrutinee, arms) => {
                let v = self.expr(scrutinee)?;
                for arm in arms {
                    let mut binds = Vec::new();
                    if !self.matches(&arm.pattern, &v, &mut binds)? {
                        continue;
                    }
                    self.frame().scopes.push(binds.into_iter().collect());
                    let result = match &arm.guard {
                        Some(g) => match self.expr(g) {
                            Ok(g) if g.truthy() => Some(self.expr(&arm.body)),
                            Ok(_) => None,
                            Err(e) => Some(Err(e)),
                        },
                        None => Some(self.expr(&arm.body)),
                    };
                    self.frame().scopes.pop();
                    if let Some(result) = result {
                        return result;
                    }
                }
                Ok(Value::Void)
            }
            ExprKind::Record(args) if self.info.json_maps.contains(&expr.id) => {
                let mut entries = IndexMap::with_capacity(args.len());
                for arg in args {
                    let key = arg.name.as_deref().expect("a JSON key");
                    entries.insert(Value::Str(key.into()), self.expr(&arg.value)?);
                }
                Ok(Value::Map(Rc::new(entries)))
            }
            ExprKind::Record(args) => match args.first().map(|a| &a.value.kind) {
                Some(ExprKind::Spread(original)) => {
                    self.copy_with_changes(original, &args[1..], expr.span)
                }
                _ => {
                    let names: Option<Rc<[Rc<str>]>> = args
                        .iter()
                        .map(|a| a.name.as_deref().map(Rc::from))
                        .collect();
                    let fields = self.args(args)?;
                    Ok(Value::Record(Rc::new(Record::unnamed(names, fields))))
                }
            },
            ExprKind::Spread(inner) => self.expr(inner),
            ExprKind::FieldTag(items) if self.info.single_field_tags.contains(&expr.id) => {
                self.expr(&items[0])
            }
            ExprKind::List(items) | ExprKind::FieldTag(items) => {
                let mut values = Vec::with_capacity(items.len());
                for item in items {
                    match (&item.kind, self.expr(item)?) {
                        (ExprKind::Spread(_), Value::List(inner)) => {
                            values.extend(inner.iter().cloned());
                        }
                        (_, value) => values.push(value),
                    }
                }
                Ok(Value::List(Rc::new(values)))
            }
            ExprKind::Map(items) => {
                let mut entries = IndexMap::with_capacity(items.len());
                for (k, v) in items {
                    let k = self.expr(k)?;
                    let v = self.expr(v)?;
                    entries.insert(k, v);
                }
                Ok(Value::Map(Rc::new(entries)))
            }
            ExprKind::Unary(op, operand) => {
                let v = self.expr(operand)?;
                match (op, v) {
                    (UnOp::Neg, Value::Int(n)) => int(check_runtime::neg(n), expr.span),
                    (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(-f)),
                    (UnOp::BitNot, Value::Int(n)) => Ok(Value::Int(!n)),
                    (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    (UnOp::Try, v) if self.info.plain_tries.contains(&expr.id) => Ok(v),
                    (UnOp::Try, v) => self.unwrap_or_return(v, expr.span),
                    (_, v) => Ok(v),
                }
            }
            ExprKind::Binary(op, lhs, rhs) => self.binary(*op, lhs, rhs, expr.span),
            ExprKind::Call(callee, args) => self.call(callee, args, expr.span),
            ExprKind::Method(recv, name, args) => self.method(expr.id, recv, name, args, expr.span),
            ExprKind::Index(list, index) => {
                let l = deref(self.expr(list)?);
                let i = self.expr(index)?;
                if l.is_dyn() {
                    return Ok(dynamic::get(&l, &i));
                }
                if let Value::Str(text) = &l {
                    self.spend((text.len() / BYTES_READ_PER_STEP) as u64, expr.span)?;
                    let found = string_index(text, i);
                    self.spend_on_text(&found, expr.span)?;
                    return Ok(found);
                }
                if let (Value::List(items), Value::Range(start, end, inclusive)) = (&l, &i) {
                    let (a, b) = check_runtime::clamp(*start, *end, *inclusive, items.len());
                    self.spend_on_items(b - a, expr.span)?;
                    return Ok(Value::List(Rc::new(items[a..b].to_vec())));
                }
                let is_map = matches!(l, Value::Map(_));
                let found = match (l, i) {
                    (Value::List(items), Value::Int(i)) => {
                        usize::try_from(i).ok().and_then(|i| items.get(i).cloned())
                    }
                    (Value::Map(entries), key) => entries.get(&key).cloned(),
                    _ => None,
                };
                let unwrapped = self.info.unwrapped_index.contains(&expr.id);
                match found {
                    Some(v) if unwrapped => Ok(v),
                    Some(v) => Ok(Value::Some(Rc::new(v))),
                    // Narrowing can miss a function that changes the collection.
                    None if unwrapped && is_map => panic(Code::missing_key, expr.span),
                    None if unwrapped => panic(Code::index_out_of_range, expr.span),
                    None => Ok(Value::None),
                }
            }
            ExprKind::Lambda(params, _, body) => {
                let captured = info
                    .captures
                    .get(&expr.id)
                    .map_or_else(HashMap::new, |names| {
                        names
                            .iter()
                            .filter_map(|n| Some((n.clone(), self.lookup(n)?)))
                            .collect()
                    });
                let sig = self
                    .info
                    .signatures
                    .get(&expr.id)
                    .cloned()
                    .unwrap_or_default();
                Ok(Value::Func(Rc::new(Callable::Lambda {
                    params: params.clone(),
                    body: body.clone(),
                    captured: Rc::new(captured),
                    sig,
                })))
            }
            ExprKind::Block(stmts) => self.block(stmts),
            ExprKind::If(cond, then, otherwise) => {
                let wraps = self.info.wrapping.contains(&expr.id);
                self.frame().scopes.push(HashMap::new());
                let taken = match self.expr(cond) {
                    Ok(c) if c.truthy() => Some(self.expr(then)),
                    Ok(_) => None,
                    Err(e) => Some(Err(e)),
                };
                self.frame().scopes.pop();
                match taken {
                    Some(v) => {
                        let v = v?;
                        Ok(if wraps {
                            Value::Some(Rc::new(v))
                        } else if otherwise.is_some() {
                            v
                        } else {
                            Value::Void
                        })
                    }
                    None => match otherwise {
                        Some(other) => self.expr(other),
                        None => Ok(if wraps { Value::None } else { Value::Void }),
                    },
                }
            }
            ExprKind::While(cond, body) => {
                let wraps = self.info.wrapping.contains(&expr.id);
                loop {
                    self.spend(1, expr.span)?;
                    self.frame().scopes.push(HashMap::new());
                    let step = match self.expr(cond) {
                        Ok(c) if c.truthy() => Some(self.expr(body)),
                        Ok(_) => None,
                        Err(e) => Some(Err(e)),
                    };
                    self.frame().scopes.pop();
                    let Some(step) = step else {
                        break;
                    };
                    match step {
                        Ok(_) | Err(Flow::Continue) => {}
                        Err(Flow::Break(v)) => {
                            return Ok(if wraps {
                                Value::Some(Rc::new(v))
                            } else {
                                Value::Void
                            });
                        }
                        Err(other) => return Err(other),
                    }
                }
                Ok(if wraps { Value::None } else { Value::Void })
            }
            ExprKind::Loop(body) => loop {
                self.spend(1, expr.span)?;
                match self.expr(body) {
                    Ok(_) | Err(Flow::Continue) => {}
                    Err(Flow::Break(v)) => return Ok(v),
                    Err(other) => return Err(other),
                }
            },
            ExprKind::For(pattern, iter, body, true) => {
                let wraps = self.info.wrapping.contains(&expr.id);
                let PatternKind::Name(name) = &pattern.kind else {
                    return Ok(Value::Void);
                };
                let mut steps = Vec::new();
                let mut root = self.path(iter, &mut steps)?;
                let mut i = 0;
                loop {
                    self.spend(1, expr.span)?;
                    let item = match deref(self.read_steps(&mut root, &steps)?) {
                        Value::List(items) => items.get(i).cloned(),
                        _ => None,
                    };
                    let Some(item) = item else {
                        return Ok(if wraps { Value::None } else { Value::Void });
                    };
                    self.frame()
                        .scopes
                        .push(HashMap::from([(name.clone(), item)]));
                    let result = self.expr(body);
                    let mut scope = self.frame().scopes.pop().expect("loop scope");
                    if let Err(Flow::Panic(p)) = result {
                        return Err(Flow::Panic(p));
                    }
                    let item = scope.remove(name).unwrap_or(Value::Void);
                    let mut gone = true;
                    self.write_steps(&mut root, &steps, &mut |list| {
                        through_ref(list, |list| {
                            if let Value::List(items) = list
                                && let Some(slot) = Rc::make_mut(items).get_mut(i)
                            {
                                *slot = item.clone();
                                gone = false;
                            }
                        });
                        Ok(())
                    })?;
                    if gone {
                        return panic(Code::for_ref_element_gone, iter.span);
                    }
                    if let Some(v) = loop_end(result, wraps)? {
                        return Ok(v);
                    }
                    i += 1;
                }
            }
            ExprKind::For(pattern, iter, body, false) => {
                let wraps = self.info.wrapping.contains(&expr.id);
                if let Some(looped) = self.info.iterator_loops.get(&expr.id) {
                    let source = deref(self.expr(iter)?);
                    let mut iterator = match looped.over_iterable {
                        true => self.call_on(source, "iterator", iter.span)?.0,
                        false => source,
                    };
                    loop {
                        self.spend(1, expr.span)?;
                        let (item, advanced) = self.call_on(iterator, "next", iter.span)?;
                        iterator = advanced;
                        let Value::Some(item) = item else {
                            return Ok(if wraps { Value::None } else { Value::Void });
                        };
                        let result = self.for_body(pattern, &item, body)?;
                        if let Some(v) = loop_end(result, wraps)? {
                            return Ok(v);
                        }
                    }
                }
                // Each holds its collection's `Rc`, so the loop walks the collection as it was
                // when the loop started, without copying it.
                let items: Box<dyn Iterator<Item = Value>> = match self.expr(iter)? {
                    Value::Range(lo, hi, false) => Box::new((lo..hi).map(Value::Int)),
                    Value::Range(lo, hi, true) => Box::new((lo..=hi).map(Value::Int)),
                    Value::List(items) => Box::new((0..items.len()).map(move |i| items[i].clone())),
                    Value::Set(items) => Box::new((0..items.len()).map(move |i| items[i].clone())),
                    Value::Map(entries) => Box::new((0..entries.len()).map(move |i| {
                        let (k, v) = entries.get_index(i).expect("in range");
                        pair(k.clone(), v.clone())
                    })),
                    v => return internal(&format!("`for` over {}", v.code()), iter.span),
                };
                for item in items {
                    self.spend(1, expr.span)?;
                    let result = self.for_body(pattern, &item, body)?;
                    if let Some(v) = loop_end(result, wraps)? {
                        return Ok(v);
                    }
                }
                Ok(if wraps { Value::None } else { Value::Void })
            }
            ExprKind::Break(value) => {
                let v = match value {
                    Some(v) => self.expr(v)?,
                    None => Value::Void,
                };
                Err(Flow::Break(v))
            }
            ExprKind::Continue => Err(Flow::Continue),
            ExprKind::Return(value) => {
                let v = match value {
                    Some(v) => self.expr(v)?,
                    None => self.coerce(expr.id, Value::Void),
                };
                Err(Flow::Return(v))
            }
        }
    }

    fn for_body(&mut self, pattern: &Pattern, item: &Value, body: &Expr) -> Result<Eval, Flow> {
        let mut binds = Vec::new();
        self.matches(pattern, item, &mut binds)?;
        self.frame().scopes.push(binds.into_iter().collect());
        let result = self.expr(body);
        self.frame().scopes.pop();
        Ok(result)
    }

    fn call_on(&mut self, this: Value, name: &str, span: Span) -> Result<(Value, Value), Flow> {
        let decl = self.find_method(&this, name);
        let keep_this = ["this".to_string()];
        let (result, mut kept) = self.run_decl(&decl, Vec::new(), Some(this), span, &keep_this)?;
        Ok((result, kept.pop().expect("this is kept")))
    }

    fn binary(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr, span: Span) -> Eval {
        match op {
            BinOp::And => {
                let l = self.expr(lhs)?;
                if !l.truthy() {
                    return Ok(Value::Bool(false));
                }
                self.expr(rhs)
            }
            BinOp::Or => {
                let l = self.expr(lhs)?;
                if l.truthy() {
                    return Ok(Value::Bool(true));
                }
                self.expr(rhs)
            }
            BinOp::Coalesce => match self.expr(lhs)? {
                v @ Value::Some(_) if self.info.coalesce_to_maybe.contains(&lhs.id) => Ok(v),
                Value::Some(v) => Ok((*v).clone()),
                Value::Variant(r) if &*r.name == "Ok" => Ok(r.fields[0].clone()),
                _ => self.expr(rhs),
            },
            _ => {
                let l = self.expr(lhs)?;
                let r = self.expr(rhs)?;
                if matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge)
                    && !matches!(
                        l,
                        Value::Int(_) | Value::Float(_) | Value::Str(_) | Value::Char(_)
                    )
                {
                    return self.compare_by_method(op, l, r, span);
                }
                if let (BinOp::Eq | BinOp::Ne, Some(left)) = (op, self.budget) {
                    let most = (left + 1) * COMPARISONS_PER_STEP as u64;
                    let Some((same, compared)) = l.eq_within(&r, most) else {
                        return panic(Code::out_of_steps, span);
                    };
                    self.spend(compared / COMPARISONS_PER_STEP as u64, span)?;
                    return Ok(Value::Bool(same == (op == BinOp::Eq)));
                }
                let value = arith(op, l, r, span)?;
                self.spend_on_text(&value, span)?;
                Ok(value)
            }
        }
    }

    fn args(&mut self, args: &[Arg]) -> Result<Vec<Value>, Flow> {
        Ok(self
            .spread_args(args)?
            .into_iter()
            .map(|(_, v, _)| v)
            .collect())
    }

    fn shared_of(&mut self, x: &Expr) -> Eval {
        let cell = match &x.kind {
            ExprKind::Field(base, name) => raw_field(&self.expr(base)?, name, x.span)?,
            ExprKind::Name(name) => self.lookup(name).unwrap_or(Value::Void),
            _ => Value::Void,
        };
        match cell {
            Value::Cell(rc) => Ok(Value::SharedBox(rc)),
            _ => internal("`shared` of something without a box", x.span),
        }
    }

    fn spread_args(&mut self, args: &[Arg]) -> Result<Vec<ArgValue>, Flow> {
        let mut out = Vec::new();
        for arg in args {
            let name = arg.name.as_deref().map(Rc::from);
            if self.info.ref_args.contains_key(&arg.value.id) {
                let mut steps = Vec::new();
                let mut root = self.path(&arg.value, &mut steps)?;
                let value = self.read_steps(&mut root, &steps)?;
                out.push((name, value, Some((root, steps))));
                continue;
            }
            if self.info.shared_args.contains_key(&arg.value.id) {
                out.push((name, self.shared_of(&arg.value)?, None));
                continue;
            }
            let ExprKind::Spread(inner) = &arg.value.kind else {
                out.push((name, self.expr(&arg.value)?, None));
                continue;
            };
            let Value::Record(r) = self.expr(inner)? else {
                continue;
            };
            for (i, v) in r.fields.iter().enumerate() {
                let name = r.field_names.as_ref().map(|names| names[i].clone());
                out.push((name, v.clone(), None));
            }
        }
        Ok(out)
    }

    fn call(&mut self, callee: &Expr, args: &[Arg], span: Span) -> Eval {
        if let ExprKind::Name(name) = &callee.kind
            && self.variable(name).is_none()
        {
            if let Some(decl) = self.funcs.get(name).cloned() {
                return self.call_named(&decl, &decl.params, args, span, None);
            }
            match name.as_str() {
                "print" => {
                    self.no_io_in_consts(name, span)?;
                    let v = self.expr(&args[0].value)?;
                    let text = self.text(&v, false, span)?;
                    writeln!(self.output, "{text}").ok();
                    return Ok(Value::Void);
                }
                "Some" => {
                    let v = self.expr(&args[0].value)?;
                    return Ok(Value::Some(Rc::new(v)));
                }
                SET => {
                    let Value::List(items) = self.expr(&args[0].value)? else {
                        return Ok(Value::Void);
                    };
                    self.spend(items.len() as u64, span)?;
                    let set: IndexSet<Value> = items.iter().cloned().collect();
                    return Ok(Value::Set(Rc::new(set)));
                }
                "Shared" => {
                    let value = self.args(args)?.remove(0);
                    return Ok(Value::SharedBox(Rc::new(RefCell::new(value))));
                }
                "same" => {
                    let values = self.args(args)?;
                    return Ok(Value::Bool(
                        matches!(
                            (&values[0], &values[1]),
                            (Value::Shared(a), Value::Shared(b)) if Rc::ptr_eq(a, b)
                        ) || matches!(
                            (&values[0], &values[1]),
                            (Value::SharedBox(a), Value::SharedBox(b)) if Rc::ptr_eq(a, b)
                        ),
                    ));
                }
                _ => {}
            }
        }
        let f = self.expr(callee)?;
        let values = self.args(args)?;
        self.call_value(&f, values, span)
    }

    fn call_named(
        &mut self,
        decl: &Rc<FuncDecl>,
        params: &[Param],
        args: &[Arg],
        span: Span,
        this: Option<Value>,
    ) -> Eval {
        let (values, places) = self.bind_args(params, &decl.params, args)?;
        let names: Vec<String> = decl.params.iter().map(|p| p.name.clone()).collect();
        let passed = values.clone();
        let (result, kept) = self.run_decl(decl, values, this, span, &names)?;
        self.write_back(places, passed, kept, span)?;
        Ok(result)
    }

    /// Calls a method that changes `this`, writing it back to the receiver like a `ref` argument.
    fn call_changing(
        &mut self,
        decl: &Rc<FuncDecl>,
        params: &[Param],
        args: &[Arg],
        span: Span,
        this: Value,
        (mut root, steps): Place,
    ) -> Eval {
        let (values, places) = self.bind_args(params, &decl.params, args)?;
        let mut names: Vec<String> = decl.params.iter().map(|p| p.name.clone()).collect();
        names.push("this".to_string());
        let passed = values.clone();
        let passed_this = this.clone();
        let (result, mut kept) = self.run_decl(decl, values, Some(this), span, &names)?;
        let this = kept.pop().expect("this is kept last");
        self.write_back(places, passed, kept, span)?;
        self.write_steps(&mut root, &steps, &mut |slot| {
            through_ref(slot, |slot| {
                if !untouched(&passed_this, slot) {
                    return panic(Code::ref_changed_elsewhere, span);
                }
                *slot = this.clone();
                Ok(())
            })
        })?;
        Ok(result)
    }

    fn write_back(
        &mut self,
        places: Vec<Option<Place>>,
        passed: Vec<Value>,
        kept: Vec<Value>,
        span: Span,
    ) -> Result<(), Flow> {
        for ((place, before), value) in places.into_iter().zip(passed).zip(kept) {
            if let Some((mut root, steps)) = place {
                self.write_steps(&mut root, &steps, &mut |slot| {
                    if !untouched(&before, slot) {
                        return panic(Code::ref_changed_elsewhere, span);
                    }
                    *slot = value.clone();
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    fn run_decl(
        &mut self,
        decl: &FuncDecl,
        mut values: Vec<Value>,
        this: Option<Value>,
        span: Span,
        keep: &[String],
    ) -> Result<(Value, Vec<Value>), Flow> {
        let Some(body) = &decl.body else {
            let Some(f) = host::find(&decl.name) else {
                let this = this.expect("an external without a host body is a built-in method");
                let name = decl.name.rsplit('.').next().unwrap_or(&decl.name);
                return Ok((self.builtin_method(this, name, values, span)?, Vec::new()));
            };
            if decl.name.starts_with(HOST_FUNCTIONS) {
                self.no_io_in_consts(&decl.name[HOST_FUNCTIONS.len()..], span)?;
            }
            if let Some(this) = this {
                values.insert(0, this);
            }
            if self.budget.is_some() {
                self.spend(host::steps(&decl.name, &values), span)?;
            }
            let mut io = Io {
                input: &mut *self.input,
                output: &mut *self.output,
                random: &mut self.random,
                runner: self.runner.as_mut().map(|r| &mut **r as &mut Runner),
                run_error: &mut self.run_error,
            };
            let value = f(&mut io, values, span)?;
            self.spend_on_text(&value, span)?;
            return Ok((value, Vec::new()));
        };
        let mut scope: HashMap<String, Value> = decl
            .params
            .iter()
            .zip(values)
            .map(|(p, v)| (p.name.clone(), if p.is_shared { share(v) } else { v }))
            .collect();
        if let Some(this) = this {
            scope.insert("this".to_string(), this);
        }
        let frame = Frame {
            scopes: vec![scope],
            captured: None,
        };
        self.enter_keeping(frame, body, span, keep)
    }

    fn default_value(&mut self, default: Option<&Expr>) -> Eval {
        let Some(d) = default else {
            return Ok(Value::Void);
        };
        // A default sees the names where it's declared, not the caller's locals.
        self.frames.push(Frame::default());
        let v = self.expr(d);
        self.frames.pop();
        v
    }

    fn bind_args(
        &mut self,
        params: &[Param],
        own_params: &[Param],
        args: &[Arg],
    ) -> Result<Bound, Flow> {
        let mut slots: Vec<Option<Value>> = vec![None; params.len()];
        let mut places: Vec<Option<Place>> = params.iter().map(|_| None).collect();
        let mut rest = Vec::new();
        let fixed: Vec<usize> = params
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.is_rest && !p.is_private)
            .map(|(i, _)| i)
            .collect();
        let mut k = 0;
        for (name, v, place) in self.spread_args(args)? {
            let i = match name {
                Some(name) => params.iter().position(|p| *p.name == *name),
                None => {
                    k += 1;
                    fixed.get(k - 1).copied()
                }
            };
            match i {
                Some(i) => {
                    slots[i] = Some(v);
                    places[i] = place;
                }
                None => rest.push(v),
            }
        }
        let mut values = Vec::with_capacity(params.len());
        for (i, (p, own)) in params.iter().zip(own_params).enumerate() {
            let default = own.default.as_ref().or(p.default.as_ref());
            let v = if p.is_rest && (!rest.is_empty() || default.is_none()) {
                Value::List(Rc::new(std::mem::take(&mut rest)))
            } else {
                match slots[i].take() {
                    Some(v) => v,
                    None => self.default_value(default)?,
                }
            };
            values.push(v);
        }
        Ok((values, places))
    }

    fn call_value(&mut self, f: &Value, values: Vec<Value>, span: Span) -> Eval {
        let Value::Func(callable) = f else {
            return internal("calling a value that isn't a function", span);
        };
        match &**callable {
            Callable::Named(decl, _) => Ok(self.run_decl(decl, values, None, span, &[])?.0),
            Callable::Lambda {
                params,
                body,
                captured,
                ..
            } => {
                let frame = Frame {
                    scopes: vec![params.iter().map(|p| p.name.clone()).zip(values).collect()],
                    captured: Some(captured.clone()),
                };
                let body = body.clone();
                Ok(self.enter_keeping(frame, &body, span, &[])?.0)
            }
        }
    }

    fn enter_keeping(
        &mut self,
        frame: Frame,
        body: &Expr,
        span: Span,
        keep: &[String],
    ) -> Result<(Value, Vec<Value>), Flow> {
        if self.depth >= MAX_DEPTH {
            return panic(Code::stack_overflow, span);
        }
        self.spend(1, span)?;
        self.depth += 1;
        self.frames.push(frame);
        let result = self.expr(body);
        let mut frame = self.frames.pop().expect("frame");
        let kept = keep
            .iter()
            .map(|n| frame.scopes[0].remove(n).unwrap_or(Value::Void))
            .collect();
        self.depth -= 1;
        match result {
            Ok(v) | Err(Flow::Return(v)) => Ok((v, kept)),
            Err(Flow::Panic(mut p)) => {
                p.stack.push(span);
                Err(Flow::Panic(p))
            }
            Err(other) => Err(other),
        }
    }

    fn method(&mut self, id: NodeId, recv: &Expr, name: &str, args: &[Arg], span: Span) -> Eval {
        let info = self.info;
        match info.resolved.get(&id) {
            Some(Resolved::Method(key)) => {
                let decl = self.funcs[key].clone();
                if !info.changes_this.contains(key) {
                    let this = deref(self.expr(recv)?);
                    return self.call_named(&decl, &decl.params, args, span, Some(this));
                }
                let mut steps = Vec::new();
                let mut root = self.path(recv, &mut steps)?;
                let this = deref(self.read_steps(&mut root, &steps)?);
                return self.call_changing(&decl, &decl.params, args, span, this, (root, steps));
            }
            Some(Resolved::Dynamic {
                interface_method,
                advances_iterator: true,
                ..
            }) => {
                let mut steps = Vec::new();
                let mut root = self.path(recv, &mut steps)?;
                let this = deref(self.read_steps(&mut root, &steps)?);
                let decl = self.find_method(&this, name);
                let params = &self.funcs[interface_method].clone().params;
                return self.call_changing(&decl, params, args, span, this, (root, steps));
            }
            Some(Resolved::Dynamic {
                interface_method, ..
            }) => {
                let this = deref(self.expr(recv)?);
                let decl = self.find_method(&this, name);
                let params = &self.funcs[interface_method].clone().params;
                return self.call_named(&decl, params, args, span, Some(this));
            }
            Some(r) => return self.resolved(r, args, span),
            None => {}
        }
        if matches!(
            name,
            "push" | "pop" | "removeAt" | "insert" | "add" | "remove"
        ) {
            let mut steps = Vec::new();
            let mut root = self.path(recv, &mut steps)?;
            let mut values = self.args(args)?.into_iter();
            let mut arg = values.next();
            let mut item = values.next();
            let mut out = Value::Void;
            let mut copied = 0;
            self.write_steps(&mut root, &steps, &mut |slot| {
                through_ref(slot, |slot| {
                    let items = match (slot, arg.take()) {
                        (Value::List(list), a) => {
                            arg = a;
                            let len = list.len();
                            own(list, len, &mut copied)
                        }
                        (Value::Map(entries), Some(key)) => {
                            let len = entries.len();
                            let removed = own(entries, len, &mut copied).shift_remove_full(&key);
                            out = match removed {
                                Some((i, _, v)) => {
                                    copied += len - i;
                                    Value::Some(Rc::new(v))
                                }
                                None => Value::None,
                            };
                            return Ok(());
                        }
                        (Value::Set(set), Some(item)) => {
                            let len = set.len();
                            let set = own(set, len, &mut copied);
                            out = if name == "add" {
                                set.insert(item);
                                Value::Void
                            } else {
                                let removed = set.shift_remove_full(&item);
                                copied += removed.as_ref().map_or(0, |(i, _)| len - i);
                                Value::Bool(removed.is_some())
                            };
                            return Ok(());
                        }
                        _ => {
                            return internal(
                                &format!("`{name}` on a value that isn't a collection"),
                                span,
                            );
                        }
                    };
                    out = match (name, arg.take()) {
                        ("push", Some(v)) => {
                            items.push(v);
                            Value::Void
                        }
                        ("pop", _) => items.pop().map_or(Value::None, |v| Value::Some(Rc::new(v))),
                        ("removeAt", Some(Value::Int(i))) => match usize::try_from(i) {
                            Ok(i) if i < items.len() => {
                                copied += items.len() - i;
                                Value::Some(Rc::new(items.remove(i)))
                            }
                            _ => Value::None,
                        },
                        ("insert", Some(Value::Int(i))) => {
                            match (usize::try_from(i), item.take()) {
                                (Ok(i), Some(v)) if i <= items.len() => {
                                    copied += items.len() - i;
                                    items.insert(i, v);
                                    Value::Void
                                }
                                _ => return panic(Code::index_out_of_range, span),
                            }
                        }
                        _ => return internal(&format!("`{name}` with the wrong argument"), span),
                    };
                    Ok(())
                })
            })?;
            self.spend_on_items(copied, span)?;
            return Ok(out);
        }
        let r = deref(self.expr(recv)?);
        let values = self.args(args)?;
        self.builtin_method(r, name, values, span)
    }

    fn builtin_method(&mut self, recv: Value, name: &str, args: Vec<Value>, span: Span) -> Eval {
        let scanned = match &recv {
            Value::Map(entries) if matches!(name, "keys" | "values") => entries.len(),
            _ => 1,
        };
        self.spend(scanned as u64, span)?;
        let reason = match args.first() {
            Some(Value::Some(r)) => Some(r.display()),
            _ => None,
        };
        Ok(match (recv, name) {
            (Value::List(items), "length") => Value::Int(items.len() as i64),
            (Value::Map(entries), "length") => Value::Int(entries.len() as i64),
            (Value::Map(entries), "contains") => {
                Value::Bool(args.first().is_some_and(|k| entries.contains_key(k)))
            }
            (Value::Map(entries), "keys") => {
                Value::List(Rc::new(entries.iter().map(|(k, _)| k.clone()).collect()))
            }
            (Value::Map(entries), "values") => {
                Value::List(Rc::new(entries.iter().map(|(_, v)| v.clone()).collect()))
            }
            (Value::Set(items), "length") => Value::Int(items.len() as i64),
            (Value::Set(items), "contains") => {
                Value::Bool(args.first().is_some_and(|a| items.contains(a)))
            }
            (Value::Some(v), "orPanic") => (*v).clone(),
            (Value::None, "orPanic") => {
                return Err(Flow::Panic(Panic {
                    code: Code::or_panic_on_none,
                    span,
                    reason,
                    stack: Vec::new(),
                }));
            }
            (Value::Variant(r), "orPanic") if &*r.name == "Ok" => r.fields[0].clone(),
            (Value::Variant(r), "orPanic") => {
                let err = self.text(&r.fields[0], false, span)?;
                let reason = match reason {
                    Some(reason) => format!("{reason}: {err}"),
                    None => err,
                };
                return Err(Flow::Panic(Panic {
                    code: Code::or_panic_on_err,
                    span,
                    reason: Some(reason),
                    stack: Vec::new(),
                }));
            }
            (recv, name) => {
                return internal(&format!("no method `{name}` on {}", recv.code()), span);
            }
        })
    }
}

fn object_fields(v: &Value) -> (Rc<str>, Vec<Value>) {
    match v {
        Value::Shared(r) => {
            let r = r.borrow();
            (r.name.clone(), r.fields.clone())
        }
        Value::Object(r) | Value::Variant(r) | Value::Record(r) => {
            (r.name.clone(), r.fields.clone())
        }
        _ => ("".into(), Vec::new()),
    }
}

fn string_index(text: &str, index: Value) -> Value {
    match index {
        Value::Range(start, end, inclusive) => {
            Value::Str(check_runtime::slice(text, start, end, inclusive).into())
        }
        Value::Int(i) => match check_runtime::char_at(text, i) {
            Some(c) => Value::Some(Rc::new(Value::Char(c))),
            None => Value::None,
        },
        _ => Value::None,
    }
}

pub fn panic_code(p: check_runtime::Panic) -> Code {
    match p {
        check_runtime::Panic::IntegerOverflow => Code::integer_overflow,
        check_runtime::Panic::DivisionByZero => Code::division_by_zero,
        check_runtime::Panic::NegativeExponent => Code::negative_exponent,
        check_runtime::Panic::ShiftOutOfRange => Code::shift_out_of_range,
        check_runtime::Panic::IndexOutOfRange => Code::index_out_of_range,
        check_runtime::Panic::OrPanicOnNone => Code::or_panic_on_none,
        check_runtime::Panic::PanicCalled => Code::panic_called,
        check_runtime::Panic::RoundOutOfRange => Code::round_out_of_range,
        check_runtime::Panic::OrPanicOnErr => Code::or_panic_on_err,
        check_runtime::Panic::MissingKey => Code::missing_key,
        check_runtime::Panic::ConstCycle => Code::const_cycle,
        check_runtime::Panic::ForRefElementGone => Code::for_ref_element_gone,
        check_runtime::Panic::RefChangedElsewhere => Code::ref_changed_elsewhere,
        check_runtime::Panic::EmptyRandomRange => Code::empty_random_range,
        check_runtime::Panic::DigitsOutOfRange => Code::digits_out_of_range,
        check_runtime::Panic::StepNotPositive => Code::step_not_positive,
        check_runtime::Panic::OpenRangeWithoutEnd => Code::open_range_without_end,
        check_runtime::Panic::AssertFailed => Code::assert_failed,
        check_runtime::Panic::ExpectFailed => Code::expect_failed,
    }
}

fn int(r: Result<i64, check_runtime::Panic>, span: Span) -> Eval {
    r.map(Value::Int).or_else(|p| panic(panic_code(p), span))
}

fn arith(op: BinOp, l: Value, r: Value, span: Span) -> Eval {
    use Value::{Float as F, Int as I};
    let (l, r) = match (l, r) {
        (I(a), F(b)) => (F(a as f64), F(b)),
        (F(a), I(b)) => (F(a), F(b as f64)),
        pair => pair,
    };
    Ok(match (op, l, r) {
        (BinOp::Add, I(a), I(b)) => return int(check_runtime::add(a, b), span),
        (BinOp::Sub, I(a), I(b)) => return int(check_runtime::sub(a, b), span),
        (BinOp::Mul, I(a), I(b)) => return int(check_runtime::mul(a, b), span),
        (BinOp::Div, I(a), I(b)) => {
            return (check_runtime::div(a, b).map(F)).or_else(|p| panic(panic_code(p), span));
        }
        (BinOp::IntDiv, I(a), I(b)) => return int(check_runtime::floor_div(a, b), span),
        (BinOp::Mod, I(a), I(b)) => return int(check_runtime::modulo(a, b), span),
        (BinOp::Pow, I(a), I(b)) => return int(check_runtime::pow(a, b), span),
        (BinOp::Add, F(a), F(b)) => F(a + b),
        (BinOp::Sub, F(a), F(b)) => F(a - b),
        (BinOp::Mul, F(a), F(b)) => F(a * b),
        (BinOp::Div, F(a), F(b)) => F(a / b),
        (BinOp::Pow, F(a), F(b)) => F(a.powf(b)),
        (BinOp::BitAnd, I(a), I(b)) => I(a & b),
        (BinOp::BitOr, I(a), I(b)) => I(a | b),
        (BinOp::BitXor, I(a), I(b)) => I(a ^ b),
        (BinOp::Shl, I(a), I(b)) => return int(check_runtime::shl(a, b), span),
        (BinOp::Shr, I(a), I(b)) => return int(check_runtime::shr(a, b), span),
        (BinOp::Range, I(a), I(b)) => Value::Range(a, b, false),
        (BinOp::RangeIncl, I(a), I(b)) => Value::Range(a, b, true),
        (BinOp::Add, Value::Str(a), Value::Str(b)) => Value::Str(format!("{a}{b}").into()),
        (BinOp::Eq, a, b) => Value::Bool(a == b),
        (BinOp::Ne, a, b) => Value::Bool(a != b),
        (BinOp::Lt, a, b) => Value::Bool(a.compare(&b).is_some_and(Ordering::is_lt)),
        (BinOp::Gt, a, b) => Value::Bool(a.compare(&b).is_some_and(Ordering::is_gt)),
        (BinOp::Le, a, b) => Value::Bool(a.compare(&b).is_some_and(Ordering::is_le)),
        (BinOp::Ge, a, b) => Value::Bool(a.compare(&b).is_some_and(Ordering::is_ge)),
        (op, l, r) => {
            return internal(&format!("{op:?} on {} and {}", l.code(), r.code()), span);
        }
    })
}
