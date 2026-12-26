use std::collections::{HashMap, HashSet};

use crate::ast::{
    self, BinOp, ClassDecl, ExprKind as Ast, FuncDecl, InterfaceDecl, NodeId, Param, PatternKind,
    Stmt, StrSeg,
};
use crate::checker::{
    DYN, EQ, ITERATOR, Info, IteratorLoop, MAP, MAYBE, ORDERING, PRINTABLE, RESULT, Resolved, SET,
    SHAPE_ERROR, SHARED,
};
use crate::diag::{Code, Diagnostic, Span};
use crate::ir::{
    Arg, BOXED, CELL, Class, Enum, Expr, ExprKind, Func, FuncId, GlobalId, ListOp, LocalId, Panic,
    Place, Program, Root, Step, Variant,
};
use crate::types::{Show, Ty};

type Lowered<T> = Result<T, Diagnostic>;

struct Instance<'a> {
    id: FuncId,
    name: String,
    decl: &'a FuncDecl,
    type_args: HashMap<String, Ty>,
    this: Option<Ty>,
}

#[derive(Clone)]
struct Declared<'a> {
    decl: &'a FuncDecl,
    type_args: HashMap<String, Ty>,
}

#[derive(Clone)]
struct Dispatcher<'a> {
    id: FuncId,
    interface: Ty,
    method: String,
    declared: Option<Declared<'a>>,
    params: Vec<Option<Ty>>,
    ret: Ty,
    advances_iterator: bool,
    implementers_built: usize,
}

struct Lowerer<'a> {
    info: &'a Info,
    decls: HashMap<&'a str, &'a FuncDecl>,
    class_decls: HashMap<&'a str, &'a ClassDecl>,
    classes: HashMap<String, Class>,
    enums: HashMap<String, Enum>,
    ret: Ty,
    ids: HashMap<String, FuncId>,
    pending: Vec<Instance<'a>>,
    type_args: HashMap<String, Ty>,
    globals: Vec<Ty>,
    scopes: Vec<HashMap<&'a str, Root>>,
    locals: Vec<Ty>,
    this: Option<LocalId>,
    in_main: bool,
    /// The test functions; a failed `try` in one stops it, as in top-level code.
    tests: HashSet<&'a str>,
    place_lets: Vec<Expr>,
    is_binds: Vec<(&'a str, Root)>,
    lambdas: Vec<(FuncId, Func)>,
    interfaces: HashMap<&'a str, &'a InterfaceDecl>,
    concrete: Vec<Ty>,
    type_ids: HashMap<String, usize>,
    dispatchers: Vec<Dispatcher<'a>>,
    to_string: HashMap<String, FuncId>,
    printed: Vec<Ty>,
    consts: HashMap<String, &'a ast::Expr>,
    getters: HashMap<String, (FuncId, GlobalId)>,
    const_queue: Vec<String>,
    unwrapped: HashMap<NodeId, Expr>,
    decode_queue: Vec<(FuncId, Ty)>,
    live_refs: Vec<Expr>,
    loop_refs: usize,
    loop_out: Option<(LocalId, bool)>,
}

pub fn lower(program: &[Stmt], library: &[Stmt], info: &Info) -> Lowered<Program> {
    lower_roots(program, library, info, None)
}

/// The program for running the test functions `tests`: `main` builds consts and data values,
/// without top-level statements, and `Program::tests` runs `main` then each test.
pub fn lower_tests(
    program: &[Stmt],
    library: &[Stmt],
    info: &Info,
    tests: &[String],
) -> Lowered<Program> {
    lower_roots(program, library, info, Some(tests))
}

fn lower_roots<'a>(
    program: &'a [Stmt],
    library: &'a [Stmt],
    info: &'a Info,
    tests: Option<&'a [String]>,
) -> Lowered<Program> {
    let mut decls = HashMap::new();
    let mut class_decls = HashMap::new();
    let mut interfaces = HashMap::new();
    let (mut consts, mut data) = (Vec::new(), Vec::new());
    let mut library_consts = HashSet::new();
    for (i, stmt) in library.iter().chain(program).enumerate() {
        let in_library = i < library.len();
        let (owner, members) = match stmt {
            Stmt::Func(decl) => {
                decls.insert(decl.name.as_str(), decl);
                continue;
            }
            Stmt::Class(c) => {
                class_decls.insert(c.name.as_str(), c);
                decls.extend(c.init.iter().map(|d| (d.name.as_str(), d)));
                (&c.name, &c.members)
            }
            Stmt::Enum(e) => (&e.name, &e.members),
            Stmt::Implement(i) => (&i.target, &i.members),
            Stmt::Interface(i) => {
                interfaces.insert(i.name.as_str(), i);
                (&i.name, &i.members)
            }
            Stmt::Data(d) => {
                data.push((d.name.clone(), &d.value));
                continue;
            }
            _ => continue,
        };
        for c in &members.consts {
            let key = format!("{owner}.{}", c.name);
            if in_library {
                library_consts.insert(key.clone());
            }
            consts.push((key, &c.value));
        }
        for decl in members.methods.iter().chain(&members.statics) {
            decls.insert(decl.name.as_str(), decl);
        }
    }
    let mut lowerer = Lowerer {
        info,
        decls,
        class_decls,
        classes: HashMap::new(),
        enums: HashMap::new(),
        ret: Ty::Void,
        ids: HashMap::new(),
        pending: Vec::new(),
        type_args: HashMap::new(),
        globals: Vec::new(),
        scopes: vec![HashMap::new()],
        locals: Vec::new(),
        this: None,
        in_main: true,
        tests: tests.into_iter().flatten().map(String::as_str).collect(),
        place_lets: Vec::new(),
        is_binds: Vec::new(),
        lambdas: Vec::new(),
        interfaces,
        concrete: Vec::new(),
        type_ids: HashMap::new(),
        dispatchers: Vec::new(),
        to_string: HashMap::new(),
        printed: Vec::new(),
        consts: HashMap::new(),
        getters: HashMap::new(),
        const_queue: Vec::new(),
        unwrapped: HashMap::new(),
        decode_queue: Vec::new(),
        live_refs: Vec::new(),
        loop_refs: 0,
        loop_out: None,
    };
    consts.sort_by(|a, b| a.0.cmp(&b.0));
    let order: Vec<String> = (consts.iter().chain(&data))
        .map(|(k, _)| k.clone())
        .filter(|k| !library_consts.contains(k))
        .collect();
    lowerer.consts = consts.into_iter().chain(data).collect();
    let mut body = Vec::new();
    for key in &order {
        let read = lowerer.const_read(key, Span::default())?;
        body.push(expr(Ty::Void, Span::default(), ExprKind::Seq(vec![read])));
    }
    if tests.is_none() {
        body.extend(lowerer.stmts(program, true)?);
    }
    let main = Func {
        name: "main".to_string(),
        params: 0,
        refs: Vec::new(),
        locals: std::mem::take(&mut lowerer.locals),
        ret: Ty::Void,
        body: expr(Ty::Void, Span::default(), ExprKind::Block(body)),
        captures: None,
    };
    lowerer.in_main = false;
    let globals = lowerer.scopes.pop().expect("the top-level scope");
    let mut funcs = vec![Some(main)];
    let mut test_ids = Vec::new();
    for key in tests.into_iter().flatten() {
        let decl = lowerer.decls[key.as_str()];
        let (id, _) = lowerer.func_id(decl, decl.id, None, decl.span)?;
        let Ty::Func(_, ret) = lowerer.ty(decl.id) else {
            unreachable!("a function's type is a function type");
        };
        // Untraced calls, so a failure's calls start inside the test.
        let at = Span::default();
        let call = |id, ty| {
            expr(
                Ty::Void,
                at,
                ExprKind::Seq(vec![expr(ty, at, ExprKind::Call(id, Vec::new()))]),
            )
        };
        let ran = match *ret {
            Ty::Void => call(id, Ty::Void),
            ret => {
                // A test that uses `try` fails when it ends with `None` or `Err`, as a `try` does.
                lowerer.in_main = true;
                let ret = lowerer.supported(&ret, decl.span)?;
                let value = expr(ret, at, ExprKind::Call(id, Vec::new()));
                let checked = lowerer.unwrap_or_return(value, decl.span)?;
                lowerer.in_main = false;
                expr(Ty::Void, at, ExprKind::Seq(vec![checked]))
            }
        };
        let body = vec![call(0, Ty::Void), ran];
        let locals = std::mem::take(&mut lowerer.locals);
        test_ids.push(lowerer.new_func(Func {
            name: format!("test {key}"),
            params: 0,
            refs: Vec::new(),
            locals,
            ret: Ty::Void,
            body: expr(Ty::Void, at, ExprKind::Block(body)),
            captures: None,
        }));
    }
    loop {
        funcs.resize_with(lowerer.ids.len() + 1, || None);
        for (id, func) in lowerer.lambdas.drain(..) {
            funcs[id] = Some(func);
        }
        if let Some((id, ty)) = lowerer.decode_queue.pop() {
            lowerer.scopes = vec![globals.clone()];
            let func = lowerer.decoder(&ty)?;
            funcs.resize_with(lowerer.ids.len() + 1, || None);
            funcs[id] = Some(func);
            continue;
        }
        if let Some(key) = lowerer.const_queue.pop() {
            lowerer.scopes = vec![globals.clone()];
            let (id, func) = lowerer.const_getter(&key)?;
            funcs.resize_with(lowerer.ids.len() + 1, || None);
            funcs[id] = Some(func);
            continue;
        }
        lowerer.scopes = vec![globals.clone()];
        let Some(instance) = lowerer.pending.pop() else {
            if lowerer.finish_interfaces()? {
                continue;
            }
            break;
        };
        let id = instance.id;
        funcs[id] = Some(lowerer.func(instance)?);
    }
    let implementers = lowerer.implementers();
    Ok(Program {
        funcs: funcs
            .into_iter()
            .map(|f| f.expect("each reached function"))
            .collect(),
        globals: lowerer.globals,
        main: 0,
        tests: test_ids,
        implementers,
        classes: lowerer.classes,
        enums: lowerer.enums,
        types: lowerer.concrete,
        to_string: lowerer.to_string,
    })
}

fn is_declaration(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Func(_)
            | Stmt::Class(_)
            | Stmt::Enum(_)
            | Stmt::Implement(_)
            | Stmt::Interface(_)
            | Stmt::Data(_)
    )
}

fn unsupported<T>(span: Span) -> Lowered<T> {
    Err(Diagnostic::error(Code::wasm_unsupported, span))
}

fn expr(ty: Ty, span: Span, kind: ExprKind) -> Expr {
    Expr { ty, span, kind }
}

fn to_float(e: Expr) -> Expr {
    expr(Ty::Float, e.span, ExprKind::ToFloat(Box::new(e)))
}

fn some(e: Expr) -> Expr {
    expr(Ty::maybe(e.ty.clone()), e.span, ExprKind::Some(Box::new(e)))
}

fn binary(op: BinOp, l: Expr, r: Expr) -> ExprKind {
    let (l, r) = match (&l.ty, &r.ty) {
        (Ty::Int, Ty::Float) => (to_float(l), r),
        (Ty::Float, Ty::Int) => (l, to_float(r)),
        _ => (l, r),
    };
    ExprKind::Binary(op, Box::new(l), Box::new(r))
}

fn sequenced(prelude: Vec<Expr>, last: Expr) -> ExprKind {
    if prelude.is_empty() {
        return last.kind;
    }
    let mut items = prelude;
    items.push(last);
    ExprKind::Block(items)
}

fn shared_inner(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::Named(name, args) if name == SHARED => args.first(),
        _ => None,
    }
}

fn is_result(ty: &Ty) -> bool {
    matches!(ty, Ty::Named(name, _) if name == RESULT)
}

fn elem_of_maybe(ty: &Ty) -> Ty {
    match ty {
        Ty::Maybe(inner) => (**inner).clone(),
        _ => unreachable!("a maybe"),
    }
}

fn all(conds: Vec<Expr>, span: Span) -> Expr {
    let mut conds = conds.into_iter();
    let first = conds
        .next()
        .unwrap_or(expr(Ty::Bool, span, ExprKind::Bool(true)));
    conds.fold(first, |acc, c| {
        expr(
            Ty::Bool,
            span,
            ExprKind::Binary(BinOp::And, Box::new(acc), Box::new(c)),
        )
    })
}

fn str_expr(text: &str, span: Span) -> Expr {
    expr(Ty::Str, span, ExprKind::Str(text.to_string()))
}

fn concat(parts: Vec<Expr>, span: Span) -> Expr {
    expr(Ty::Str, span, ExprKind::Concat(parts))
}

fn cell(ty: Ty) -> Ty {
    Ty::Named(CELL.to_string(), vec![ty])
}

fn cell_inner(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::Named(name, args) if name == CELL => args.first(),
        _ => None,
    }
}

fn uncell(e: Expr) -> Expr {
    match cell_inner(&e.ty).cloned() {
        Some(inner) => {
            let span = e.span;
            expr(inner, span, ExprKind::Field(Box::new(e), 0))
        }
        None => e,
    }
}

fn uncell_place(mut place: Place) -> Place {
    if let Some(inner) = cell_inner(place.ty()).cloned() {
        place.steps.push((Step::Field(0), inner));
    }
    place
}

fn elem_of_box(ty: &Ty) -> Ty {
    shared_inner(ty).cloned().expect("a Shared type")
}

fn retyped(mut e: Expr, ty: Ty) -> Expr {
    e.ty = ty;
    e
}

fn deref(e: Expr) -> Expr {
    match shared_inner(&e.ty).cloned() {
        Some(inner) => {
            let span = e.span;
            expr(inner, span, ExprKind::Field(Box::new(e), 0))
        }
        None => e,
    }
}

fn deref_place(mut place: Place) -> Place {
    if let Some(inner) = shared_inner(place.ty()).cloned() {
        place.steps.push((Step::Field(0), inner));
    }
    place
}

fn entry_of(ty: &Ty) -> Option<Ty> {
    match ty {
        Ty::Named(name, args) if name == MAP => Some(Ty::Record(Vec::new(), args.clone())),
        Ty::Named(name, args) if name == SET => Some(args[0].clone()),
        _ => None,
    }
}

fn entries(e: Expr) -> Option<Expr> {
    let entry = entry_of(&e.ty)?;
    Some(retyped(e, Ty::List(Box::new(entry))))
}

fn settled(ty: Ty) -> Ty {
    let all = |tys: Vec<Ty>| tys.into_iter().map(settled).collect();
    match ty {
        Ty::Var(_) => Ty::Int,
        Ty::List(elem) => Ty::List(Box::new(settled(*elem))),
        Ty::Maybe(inner) => Ty::Maybe(Box::new(settled(*inner))),
        Ty::Func(params, ret) => Ty::Func(all(params), Box::new(settled(*ret))),
        Ty::Named(name, args) => Ty::Named(name, all(args)),
        Ty::Record(names, fields) => Ty::Record(names, all(fields)),
        ty => ty,
    }
}

enum Given<'a> {
    Ast(&'a ast::Expr),
    Value(Expr),
}

/// The std functions that panic, and the panic each one raises.
fn panic_of(decl: &FuncDecl) -> Option<Panic> {
    match decl.name.as_str() {
        "check.std.panic" => Some(Panic::PanicCalled),
        "check.std.assertFailed" => Some(Panic::AssertFailed),
        "check.std.expectFailed" => Some(Panic::ExpectFailed),
        _ => None,
    }
}

fn external_name(decl: &FuncDecl) -> String {
    (decl.name.strip_prefix("check.std."))
        .or_else(|| decl.name.strip_prefix("check.cli."))
        .unwrap_or(&decl.name)
        .replace('.', "_")
        .to_lowercase()
}

fn type_name(ty: &Ty) -> &str {
    match ty {
        Ty::Int => "Int",
        Ty::Float => "Float",
        Ty::Bool => "Bool",
        Ty::Char => "Char",
        Ty::Str => "String",
        Ty::Range => "Range",
        Ty::List(_) => "List",
        Ty::Maybe(_) => MAYBE,
        Ty::Named(name, _) => name,
        _ => "",
    }
}

fn unboxed(ty: &Ty) -> &Ty {
    match ty {
        Ty::Named(name, args) if name == BOXED => &args[0],
        ty => ty,
    }
}

fn is_dyn(ty: &Ty) -> bool {
    matches!(ty, Ty::Named(n, _) if n == DYN)
}

fn list_elem(ty: &Ty) -> Option<&Ty> {
    match ty {
        Ty::List(elem) => Some(elem),
        _ => None,
    }
}

fn list_op(name: &str) -> Option<ListOp> {
    match name {
        "push" => Some(ListOp::Push),
        "pop" => Some(ListOp::Pop),
        "insert" => Some(ListOp::Insert),
        "removeAt" => Some(ListOp::RemoveAt),
        _ => None,
    }
}

fn type_map(params: &[String], args: &[Ty]) -> HashMap<String, Ty> {
    params.iter().cloned().zip(args.iter().cloned()).collect()
}

impl<'a> Lowerer<'a> {
    fn func(&mut self, instance: Instance<'a>) -> Lowered<Func> {
        let decl = instance.decl;
        self.in_main = self.tests.contains(decl.name.as_str());
        self.type_args = instance.type_args;
        let Ty::Func(params, ret) = self.ty(decl.id) else {
            unreachable!("a function's type is a function type");
        };
        let ret = self.supported(&ret, decl.span)?;
        self.ret = ret.clone();
        let changes_this = self.info.changes_this.contains(&decl.name) || self.is_init(decl);
        let mut refs = Vec::new();
        self.this = None;
        if let Some(this) = instance.this {
            self.this = Some(self.local(this));
            if changes_this {
                refs.push(0);
            }
        }
        let mut scope = HashMap::new();
        for (param, ty) in decl.params.iter().zip(&params) {
            let ty = match param.is_rest {
                true => &Ty::list(ty.clone()),
                false => ty,
            };
            let ty = self.supported(ty, param.span)?;
            let ty = match param.is_shared {
                true => self.supported(&cell(ty), param.span)?,
                false => ty,
            };
            let local = self.local(ty);
            if param.is_ref {
                refs.push(local);
            }
            scope.insert(param.name.as_str(), Root::Local(local));
        }
        self.scopes.push(scope);
        let body = self.expr(decl.body.as_ref().expect("a function with a body"))?;
        Ok(Func {
            name: instance.name,
            params: self.this.iter().count() + params.len(),
            refs,
            locals: std::mem::take(&mut self.locals),
            ret,
            body,
            captures: None,
        })
    }

    fn is_init(&self, decl: &FuncDecl) -> bool {
        (self.class_decls.values()).any(|c| c.init.as_ref().is_some_and(|i| i.name == decl.name))
    }

    fn ty(&self, id: NodeId) -> Ty {
        settled(self.info.types[&id].substitute(&self.type_args))
    }

    fn supported(&mut self, ty: &Ty, span: Span) -> Lowered<Ty> {
        match ty {
            Ty::Void | Ty::Never => Ok(ty.clone()),
            _ if self.stored(ty, &mut HashSet::new()) => Ok(ty.clone()),
            _ => unsupported(span),
        }
    }

    fn stored(&mut self, ty: &Ty, seen: &mut HashSet<String>) -> bool {
        match ty {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Char | Ty::Str | Ty::Range => true,
            Ty::Maybe(inner) if **inner == Ty::Void => true,
            Ty::Maybe(inner) | Ty::List(inner) => self.stored(inner, seen),
            Ty::Record(_, fields) => fields.iter().all(|f| self.stored(f, seen)),
            Ty::Func(params, ret) => {
                params.iter().all(|p| self.stored(p, seen))
                    && (matches!(**ret, Ty::Void | Ty::Never) || self.stored(ret, seen))
            }
            Ty::Named(name, args) => {
                args.iter().all(|a| self.stored(a, seen)) && self.class(name, args, seen)
            }
            _ => false,
        }
    }

    fn class(&mut self, name: &str, args: &[Ty], seen: &mut HashSet<String>) -> bool {
        if !seen.insert(Show(&Ty::Named(name.to_string(), args.to_vec())).to_string()) {
            return true;
        }
        if name == MAP || name == SET {
            return true;
        }
        if name == SHARED || name == CELL {
            (self.classes)
                .entry(name.to_string())
                .or_insert_with(|| Class {
                    params: vec!["T".to_string()],
                    fields: vec![("value".to_string(), Ty::Param("T".to_string()))],
                    shared: true,
                    eq: false,
                });
            return true;
        }
        if name == BOXED {
            (self.classes)
                .entry(name.to_string())
                .or_insert_with(|| Class {
                    params: vec!["T".to_string()],
                    fields: vec![("value".to_string(), Ty::Param("T".to_string()))],
                    shared: false,
                    eq: false,
                });
            self.concrete_type(Ty::Named(name.to_string(), args.to_vec()));
            return true;
        }
        if self.interfaces.contains_key(name) {
            return true;
        }
        let Some(shape) = self.info.shapes.get(name) else {
            return false;
        };
        let map = type_map(&shape.params, args);
        if shape.is_enum {
            let variants: Vec<Variant> = (shape.variants.iter())
                .map(|(name, fields)| Variant {
                    name: name.clone(),
                    fields: (fields.iter())
                        .map(|f| (f.name.clone(), f.ty.clone()))
                        .collect(),
                })
                .collect();
            let all_stored = (variants.iter())
                .flat_map(|v| &v.fields)
                .all(|(_, ty)| self.stored(&ty.substitute(&map), seen));
            if all_stored {
                (self.enums)
                    .entry(name.to_string())
                    .or_insert_with(|| Enum {
                        params: shape.params.clone(),
                        variants,
                    });
                self.concrete_type(Ty::Named(name.to_string(), args.to_vec()));
            }
            return all_stored;
        }
        let Some(&decl) = self.class_decls.get(name) else {
            return false;
        };
        let fields: Vec<(String, Ty)> = (shape.variants[0].1.iter())
            .zip(&decl.fields)
            .map(|(f, d)| {
                let ty = match d.is_rest {
                    true => Ty::list(f.ty.clone()),
                    false => f.ty.clone(),
                };
                match d.is_shared {
                    true => (f.name.clone(), cell(ty)),
                    false => (f.name.clone(), ty),
                }
            })
            .collect();
        if !fields
            .iter()
            .all(|(_, ty)| self.stored(&ty.substitute(&map), seen))
        {
            return false;
        }
        (self.classes)
            .entry(name.to_string())
            .or_insert_with(|| Class {
                params: shape.params.clone(),
                fields,
                shared: decl.is_shared,
                eq: (self.info.implements.get(name)).is_some_and(|i| i.contains_key(EQ)),
            });
        self.concrete_type(Ty::Named(name.to_string(), args.to_vec()));
        true
    }

    fn text(&mut self, e: Expr) -> Lowered<Expr> {
        if e.ty == Ty::Never {
            return Ok(e);
        }
        self.printable(&e.ty, e.span, &mut HashSet::new())?;
        if e.ty == Ty::Str && !self.to_string.contains_key(&Show(&e.ty).to_string()) {
            return Ok(e);
        }
        Ok(expr(Ty::Str, e.span, ExprKind::Text(Box::new(e))))
    }

    fn printable(&mut self, ty: &Ty, span: Span, seen: &mut HashSet<String>) -> Lowered<()> {
        let shown = Show(ty).to_string();
        let built_in = !matches!(ty, Ty::Named(..));
        if built_in
            && (self.info.implements.get(type_name(ty))).is_some_and(|i| i.contains_key(PRINTABLE))
        {
            if !self.to_string.contains_key(&shown) {
                let id = self.method_instance(ty, "toString", span)?;
                self.to_string.insert(shown, id);
            }
            return Ok(());
        }
        let fields: Vec<Ty> = match ty {
            Ty::Range => Vec::new(),
            Ty::Maybe(inner) | Ty::List(inner) => vec![(**inner).clone()],
            Ty::Record(_, fields) => fields.clone(),
            Ty::Named(name, args) => {
                let shown = Show(ty).to_string();
                if !seen.insert(shown.clone()) || self.to_string.contains_key(&shown) {
                    return Ok(());
                }
                let printable =
                    (self.info.implements.get(name)).is_some_and(|i| i.contains_key(PRINTABLE));
                if self.interfaces.contains_key(name.as_str()) {
                    if printable || name == PRINTABLE {
                        let id = self.dispatcher(ty, "toString", None, Vec::new(), Ty::Str, false);
                        self.to_string.insert(shown, id);
                        return Ok(());
                    }
                    self.printed.push(ty.clone());
                    self.implementers_of(name)
                } else if printable {
                    let id = self.method_instance(ty, "toString", span)?;
                    self.to_string.insert(shown, id);
                    return Ok(());
                } else if name == MAP || name == SET {
                    args.clone()
                } else if let Some(e) = self.enums.get(name) {
                    let map = type_map(&e.params, args);
                    (e.variants.iter().flat_map(|v| &v.fields))
                        .map(|(_, f)| f.substitute(&map))
                        .collect()
                } else {
                    let class = &self.classes[name];
                    let map = type_map(&class.params, args);
                    class
                        .fields
                        .iter()
                        .map(|(_, f)| f.substitute(&map))
                        .collect()
                }
            }
            _ => Vec::new(),
        };
        for f in fields {
            self.printable(&f, span, seen)?;
        }
        Ok(())
    }

    fn concrete_type(&mut self, ty: Ty) {
        let shown = Show(&ty).to_string();
        if !self.type_ids.contains_key(&shown) {
            self.concrete.push(ty);
            self.type_ids.insert(shown, self.concrete.len());
        }
    }

    fn implementers_of(&self, interface: &str) -> Vec<Ty> {
        (self.concrete.iter())
            .filter(|ty| {
                (self.info.implements.get(type_name(unboxed(ty))))
                    .is_some_and(|i| i.contains_key(interface))
            })
            .cloned()
            .collect()
    }

    fn implementers(&self) -> HashMap<String, Vec<usize>> {
        (self.interfaces.keys())
            .map(|&i| {
                let ids = (self.implementers_of(i).iter())
                    .map(|ty| self.type_ids[&Show(ty).to_string()])
                    .collect();
                (i.to_string(), ids)
            })
            .collect()
    }

    fn method_decl(&self, ty: &Ty, name: &str) -> Option<&'a FuncDecl> {
        let key = format!("{}.{name}", type_name(unboxed(ty)));
        let key = self.info.aliases.get(&key).unwrap_or(&key);
        self.decls.get(key.as_str()).copied()
    }

    fn method_instance(&mut self, ty: &Ty, name: &str, span: Span) -> Lowered<FuncId> {
        let Some(decl) = self.method_decl(ty, name).filter(|d| d.body.is_some()) else {
            return unsupported(span);
        };
        Ok(self.func_id(decl, decl.id, Some(ty.clone()), span)?.0)
    }

    fn returned_ty(
        &mut self,
        decl: &FuncDecl,
        type_args: &HashMap<String, Ty>,
        span: Span,
    ) -> Lowered<Ty> {
        let Some(Ty::Func(_, ret)) = self.info.types.get(&decl.id) else {
            unreachable!("a function's type is a function type");
        };
        self.supported(&settled(ret.substitute(type_args)), span)
    }

    fn method_call(
        &mut self,
        ty: &Ty,
        name: &str,
        args: Vec<Arg>,
        ret: &Ty,
        span: Span,
    ) -> Lowered<Expr> {
        let Some(decl) = self.method_decl(ty, name).filter(|d| d.body.is_some()) else {
            return unsupported(span);
        };
        let (id, type_args) = self.func_id(decl, decl.id, Some(ty.clone()), span)?;
        let own_ret = self.returned_ty(decl, &type_args, span)?;
        self.as_declared(expr(own_ret, span, ExprKind::Call(id, args)), ret)
    }

    fn as_declared(&mut self, value: Expr, declared: &Ty) -> Lowered<Expr> {
        match self.boxes(&value.ty, declared) {
            true => self.boxed_as(value, declared),
            false => Ok(retyped(value, declared.clone())),
        }
    }

    fn boxes(&self, ty: &Ty, declared: &Ty) -> bool {
        match (ty, declared) {
            (Ty::List(a), Ty::List(b)) | (Ty::Maybe(a), Ty::Maybe(b)) => self.boxes(a, b),
            (Ty::Void | Ty::Never, _) => false,
            (Ty::Named(name, _), _) if name != MAP && name != SET => false,
            (_, Ty::Named(name, _)) => self.interfaces.contains_key(name.as_str()),
            _ => false,
        }
    }

    fn with_own_defaults(
        &mut self,
        given: Vec<Option<Arg>>,
        declared: &Declared<'a>,
        ty: &Ty,
        name: &str,
        span: Span,
    ) -> Lowered<Vec<Arg>> {
        let Some(decl) = self.method_decl(ty, name) else {
            return unsupported(span);
        };
        let (_, type_args) = self.func_id(decl, decl.id, Some(ty.clone()), span)?;
        let (own_params, tys) = self.params_of(decl, &type_args);
        let versions = [
            (own_params, &type_args),
            (&declared.decl.params[..], &declared.type_args),
        ];
        self.with_defaults(given, &versions, &tys, span)
    }

    fn with_defaults(
        &mut self,
        given: Vec<Option<Arg>>,
        versions: &[(&'a [Param], &HashMap<String, Ty>)],
        tys: &[Ty],
        span: Span,
    ) -> Lowered<Vec<Arg>> {
        let mut args = Vec::new();
        for (i, arg) in given.into_iter().enumerate() {
            if let Some(arg) = arg {
                args.push(arg);
                continue;
            }
            let param = &versions[0].0[i];
            let default = (versions.iter())
                .find_map(|(params, type_args)| Some((params[i].default.as_ref()?, *type_args)));
            let value = match default {
                Some((default, type_args)) => self.default(default, type_args)?,
                None if param.is_rest => expr(tys[i].clone(), span, ExprKind::List(Vec::new())),
                None => return unsupported(span),
            };
            args.push(Arg::Value(match param.is_shared {
                true => self.boxed_cell(value),
                false => value,
            }));
        }
        Ok(args)
    }

    fn dispatcher(
        &mut self,
        interface: &Ty,
        name: &str,
        declared: Option<Declared<'a>>,
        params: Vec<Option<Ty>>,
        ret: Ty,
        advances_iterator: bool,
    ) -> FuncId {
        let given: String = (params.iter())
            .map(|p| if p.is_some() { '+' } else { '-' })
            .collect();
        let key = format!("dispatch {}.{name} {given}", Show(interface));
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let id = self.ids.len() + 1;
        self.ids.insert(key, id);
        self.dispatchers.push(Dispatcher {
            id,
            interface: interface.clone(),
            method: name.to_string(),
            declared,
            params,
            ret,
            advances_iterator,
            implementers_built: usize::MAX,
        });
        id
    }

    fn finish_interfaces(&mut self) -> Lowered<bool> {
        let before = (self.to_string.len(), self.pending.len());
        for ty in self.printed.clone() {
            let Ty::Named(name, _) = &ty else { continue };
            for c in self.implementers_of(name) {
                self.printable(&c, Span::default(), &mut HashSet::new())?;
            }
        }
        let mut changed = before != (self.to_string.len(), self.pending.len());
        for i in 0..self.dispatchers.len() {
            let dispatcher = self.dispatchers[i].clone();
            let Ty::Named(iface_name, _) = &dispatcher.interface else {
                continue;
            };
            let count = self.implementers_of(iface_name).len();
            if count == dispatcher.implementers_built {
                continue;
            }
            let id = dispatcher.id;
            let func = self.build_dispatcher(dispatcher)?;
            self.lambdas.push((id, func));
            self.dispatchers[i].implementers_built = count;
            changed = true;
        }
        Ok(changed)
    }

    fn build_dispatcher(&mut self, dispatcher: Dispatcher<'a>) -> Lowered<Func> {
        let Dispatcher {
            interface,
            method: name,
            declared,
            params,
            ret,
            advances_iterator,
            ..
        } = dispatcher;
        let name = name.as_str();
        let span = Span::default();
        let Ty::Named(iface_name, iface_args) = &interface else {
            unreachable!("an interface is named");
        };
        self.locals = vec![interface.clone()];
        self.locals.extend(params.iter().flatten().cloned());
        let param_count = self.locals.len();
        let mut chain = expr(Ty::Never, span, ExprKind::Unreachable);
        for c in self.implementers_of(iface_name) {
            if self.interface_args(&c, iface_name).as_ref() != Some(iface_args) {
                continue;
            }
            let this = expr(interface.clone(), span, ExprKind::Local(0));
            let default = format!("{}.{name}", type_name(unboxed(&c)));
            let inner = match self.info.aliases.contains_key(&default) {
                true => c.clone(),
                false => unboxed(&c).clone(),
            };
            let value = match inner == c {
                true => retyped(this.clone(), c.clone()),
                false => expr(
                    inner.clone(),
                    span,
                    ExprKind::Field(Box::new(retyped(this.clone(), c.clone())), 0),
                ),
            };
            let call = match self.field_index(&c, name) {
                Some((i, ty)) if self.method_decl(&c, name).is_none() => {
                    let kind = ExprKind::Field(Box::new(value), i);
                    uncell(expr(ty, span, kind))
                }
                _ if advances_iterator && self.changes_this(&inner, name) => {
                    let (held, item) = (self.local(c.clone()), self.local(ret.clone()));
                    let mut place = Place {
                        root: Root::Local(held),
                        root_ty: c.clone(),
                        steps: Vec::new(),
                    };
                    if inner != c {
                        place.steps.push((Step::Field(0), inner.clone()));
                    }
                    let before = Box::new(retyped(this.clone(), c.clone()));
                    let next = self.method_call(&inner, name, vec![Arg::Ref(place)], &ret, span)?;
                    let after = Box::new(expr(interface.clone(), span, ExprKind::Local(held)));
                    let steps = vec![
                        expr(Ty::Void, span, ExprKind::Let(held, before)),
                        expr(Ty::Void, span, ExprKind::Let(item, Box::new(next))),
                        expr(Ty::Void, span, ExprKind::SetLocal(0, after)),
                        expr(ret.clone(), span, ExprKind::Local(item)),
                    ];
                    expr(ret.clone(), span, ExprKind::Block(steps))
                }
                _ => {
                    let mut locals = 1..param_count;
                    let given = (params.iter())
                        .map(|ty| {
                            let ty = ty.clone()?;
                            let local = ExprKind::Local(locals.next()?);
                            Some(Arg::Value(expr(ty, span, local)))
                        })
                        .collect();
                    let mut call_args = vec![Arg::Value(value)];
                    call_args.extend(match &declared {
                        Some(declared) => {
                            self.with_own_defaults(given, declared, &inner, name, span)?
                        }
                        None => given.into_iter().flatten().collect(),
                    });
                    self.method_call(&inner, name, call_args, &ret, span)?
                }
            };
            let type_id = self.type_ids[&Show(&c).to_string()];
            let test = expr(Ty::Bool, span, ExprKind::IsType(Box::new(this), type_id));
            let kind = ExprKind::If(Box::new(test), Box::new(call), Some(Box::new(chain)));
            chain = expr(ret.clone(), span, kind);
        }
        Ok(Func {
            name: format!("dispatch {}.{name}", Show(&interface)),
            params: param_count,
            refs: advances_iterator.then_some(0).into_iter().collect(),
            locals: std::mem::take(&mut self.locals),
            body: expr(ret.clone(), span, ExprKind::Block(vec![chain])),
            ret,
            captures: None,
        })
    }

    fn field_index(&self, ty: &Ty, name: &str) -> Option<(usize, Ty)> {
        match ty {
            Ty::Record(names, fields) => {
                let i = match name.parse::<usize>() {
                    Ok(i) if names.is_empty() => i,
                    _ => names.iter().position(|n| n == name)?,
                };
                Some((i, fields.get(i)?.clone()))
            }
            Ty::Named(n, args) => {
                let class = self.classes.get(n)?;
                let i = class.fields.iter().position(|(f, _)| f == name)?;
                let map = type_map(&class.params, args);
                Some((i, class.fields[i].1.substitute(&map)))
            }
            _ => None,
        }
    }

    fn declaring_interface(&self, decl: &FuncDecl) -> Option<&'a InterfaceDecl> {
        let (owner, _) = decl.name.rsplit_once('.')?;
        self.interfaces.get(owner).copied()
    }

    fn changes_this(&self, ty: &Ty, name: &str) -> bool {
        (self.method_decl(ty, name)).is_some_and(|d| self.info.changes_this.contains(&d.name))
    }

    fn interface_args(&self, ty: &Ty, interface: &str) -> Option<Vec<Ty>> {
        let ty = unboxed(ty);
        let args = self.info.implements.get(type_name(ty))?.get(interface)?;
        let own = self.own_type_args(ty);
        Some((args.iter().map(|a| settled(a.substitute(&own)))).collect())
    }

    fn own_type_args(&self, ty: &Ty) -> HashMap<String, Ty> {
        match ty {
            Ty::List(elem) | Ty::Maybe(elem) => {
                HashMap::from([("T".to_string(), (**elem).clone())])
            }
            Ty::Named(name, args) if name == MAP => {
                type_map(&["K".to_string(), "V".to_string()], args)
            }
            Ty::Named(name, args) if name == SET => type_map(&["T".to_string()], args),
            Ty::Named(name, args) => match self.enums.get(name) {
                Some(e) => type_map(&e.params, args),
                None => type_map(&self.classes[name].params, args),
            },
            _ => HashMap::new(),
        }
    }

    fn func_id(
        &mut self,
        decl: &'a FuncDecl,
        call: NodeId,
        this: Option<Ty>,
        span: Span,
    ) -> Lowered<(FuncId, HashMap<String, Ty>)> {
        let mut type_args = match (&this, self.declaring_interface(decl)) {
            (Some(this), Some(interface)) => {
                let params: Vec<String> =
                    (interface.type_params.iter().map(|p| p.name.clone())).collect();
                let args = self.interface_args(this, &interface.name);
                type_map(&params, &args.unwrap_or_default())
            }
            (Some(this), None) => self.own_type_args(this),
            (None, _) => HashMap::new(),
        };
        for (param, ty) in self.info.type_args.get(&call).into_iter().flatten() {
            let ty = self.supported(&ty.substitute(&self.type_args), span)?;
            type_args.insert(param.clone(), ty);
        }
        if (decl.type_params.iter()).any(|p| !type_args.contains_key(&p.name)) {
            return unsupported(span);
        }
        let mut shown: Vec<String> = (type_args.iter())
            .map(|(p, ty)| format!("{p} = {}", Show(ty)))
            .collect();
        shown.sort();
        if let Some(this) = &this {
            shown.push(format!("this = {}", Show(this)));
        }
        let name = match shown.is_empty() {
            true => decl.name.clone(),
            false => format!("{}<{}>", decl.name, shown.join(", ")),
        };
        if let Some(&id) = self.ids.get(&name) {
            return Ok((id, type_args));
        }
        let id = self.ids.len() + 1;
        self.ids.insert(name.clone(), id);
        self.pending.push(Instance {
            id,
            name,
            decl,
            type_args: type_args.clone(),
            this,
        });
        Ok((id, type_args))
    }

    fn lookup(&self, name: &str) -> Option<Root> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn declare(&mut self, name: &'a str, ty: Ty) -> Root {
        let root = if self.in_main && self.scopes.len() == 1 {
            self.globals.push(ty);
            Root::Global(self.globals.len() - 1)
        } else {
            Root::Local(self.local(ty))
        };
        self.scopes.last_mut().expect("a scope").insert(name, root);
        root
    }

    fn local(&mut self, ty: Ty) -> LocalId {
        self.locals.push(ty);
        self.locals.len() - 1
    }

    fn root_ty(&self, root: Root) -> Ty {
        match root {
            Root::Local(i) => self.locals[i].clone(),
            Root::Global(i) => self.globals[i].clone(),
        }
    }

    fn read(&self, root: Root, span: Span) -> Expr {
        let kind = match root {
            _ if self.root_ty(root) == Ty::Never => ExprKind::Unreachable,
            Root::Local(i) => ExprKind::Local(i),
            Root::Global(i) => ExprKind::Global(i),
        };
        expr(self.root_ty(root), span, kind)
    }

    fn write(root: Root, value: Expr, span: Span) -> Expr {
        let value = Box::new(value);
        let kind = match root {
            Root::Local(i) => ExprKind::SetLocal(i, value),
            Root::Global(i) => ExprKind::SetGlobal(i, value),
        };
        expr(Ty::Void, span, kind)
    }

    fn block(&mut self, stmts: &'a [Stmt]) -> Lowered<Vec<Expr>> {
        self.scopes.push(HashMap::new());
        let lowered = self.stmts(stmts, false);
        self.scopes.pop();
        lowered
    }

    fn stmts(&mut self, stmts: &'a [Stmt], top: bool) -> Lowered<Vec<Expr>> {
        let base = self.live_refs.len();
        let mut ends = Vec::new();
        let mut lowered = Vec::new();
        for (i, stmt) in stmts.iter().enumerate() {
            match stmt {
                Stmt::RefLet { name, target, .. } => {
                    lowered.extend(self.ref_let(name, target)?);
                    ends.push(i + self.info.ref_ends[&target.id]);
                }
                stmt if top && is_declaration(stmt) => {}
                stmt => lowered.push(self.stmt(stmt)?),
            }
            let last = i + 1 == stmts.len();
            let ended: Vec<usize> = (0..ends.len())
                .rev()
                .filter(|&k| last || ends[k] <= i)
                .collect();
            if ended.is_empty() {
                continue;
            }
            let value = lowered.pop().expect("a lowered statement");
            let kept = match last && !matches!(value.ty, Ty::Void | Ty::Never) {
                true => {
                    let (bind, read) = self.subject(value);
                    lowered.push(bind);
                    Some(read)
                }
                false => {
                    lowered.push(value);
                    None
                }
            };
            for k in ended {
                ends.remove(k);
                lowered.push(self.live_refs.remove(base + k));
            }
            lowered.extend(kept);
        }
        Ok(lowered)
    }

    fn ref_let(&mut self, name: &'a str, target: &'a ast::Expr) -> Lowered<Vec<Expr>> {
        let (mut lowered, place) = self.hoisted_place(target)?;
        let span = target.span;
        let value = self.read_place(place.clone(), span);
        let at = self.local(value.ty.clone());
        let read = expr(value.ty.clone(), span, ExprKind::Local(at));
        lowered.push(expr(Ty::Void, span, ExprKind::Let(at, Box::new(value))));
        (self.scopes.last_mut().expect("a scope")).insert(name, Root::Local(at));
        self.live_refs.push(match place.steps.is_empty() {
            true => Self::write(place.root, read, span),
            false => expr(Ty::Void, span, ExprKind::Write(place, Box::new(read))),
        });
        Ok(lowered)
    }

    fn written_back(&self, from: usize, exit: ExprKind, span: Span) -> ExprKind {
        let mut items: Vec<Expr> = self.live_refs[from..].iter().rev().cloned().collect();
        if items.is_empty() {
            return exit;
        }
        items.push(expr(Ty::Never, span, exit));
        ExprKind::Block(items)
    }

    fn looped<T>(
        &mut self,
        out: Option<(LocalId, bool)>,
        lower: impl FnOnce(&mut Self) -> Lowered<T>,
    ) -> Lowered<T> {
        let outer = std::mem::replace(&mut self.loop_refs, self.live_refs.len());
        let outer_out = std::mem::replace(&mut self.loop_out, out);
        let lowered = lower(self);
        self.loop_refs = outer;
        self.loop_out = outer_out;
        lowered
    }

    fn valued(
        &mut self,
        ty: &Ty,
        wraps: bool,
        span: Span,
        lower: impl FnOnce(&mut Self, Option<(LocalId, bool)>) -> Lowered<ExprKind>,
    ) -> Lowered<ExprKind> {
        if matches!(ty, Ty::Void | Ty::Never) {
            return lower(self, None);
        }
        let out = self.local(ty.clone());
        let start = match wraps {
            true => ExprKind::Let(out, Box::new(expr(ty.clone(), span, ExprKind::None))),
            false => ExprKind::Declare(out),
        };
        let walk = lower(self, Some((out, wraps)))?;
        Ok(ExprKind::Block(vec![
            expr(Ty::Void, span, start),
            expr(Ty::Void, span, walk),
            expr(ty.clone(), span, ExprKind::Local(out)),
        ]))
    }

    fn with_is_binds<T>(
        &mut self,
        mark: usize,
        lower: impl FnOnce(&mut Self) -> Lowered<T>,
    ) -> Lowered<T> {
        let scope = self.is_binds[mark..].iter().copied().collect();
        self.scopes.push(scope);
        let lowered = lower(self);
        self.scopes.pop();
        lowered
    }

    fn stmt(&mut self, stmt: &'a Stmt) -> Lowered<Expr> {
        let mark = self.is_binds.len();
        let lowered = self.stmt_kind(stmt);
        self.is_binds.truncate(mark);
        lowered
    }

    fn stmt_kind(&mut self, stmt: &'a Stmt) -> Lowered<Expr> {
        match stmt {
            Stmt::Let {
                name,
                span,
                is_shared: false,
                value: Some(value),
                ..
            } => {
                let value = self.expr(value)?;
                if value.ty == Ty::Never {
                    self.declare(name, Ty::Never);
                }
                if matches!(value.ty, Ty::Void | Ty::Never) {
                    return Ok(value);
                }
                let kind = match self.declare(name, value.ty.clone()) {
                    Root::Local(i) => ExprKind::Let(i, Box::new(value)),
                    Root::Global(i) => ExprKind::SetGlobal(i, Box::new(value)),
                };
                Ok(expr(Ty::Void, *span, kind))
            }
            Stmt::Let {
                name,
                span,
                is_shared: true,
                value: Some(value),
                ..
            } => {
                let value = self.cell_value(value)?;
                let kind = match self.declare(name, value.ty.clone()) {
                    Root::Local(i) => ExprKind::Let(i, Box::new(value)),
                    Root::Global(i) => ExprKind::SetGlobal(i, Box::new(value)),
                };
                Ok(expr(Ty::Void, *span, kind))
            }
            Stmt::Let {
                id,
                name,
                span,
                is_shared: false,
                value: None,
                ..
            } => {
                let ty = self.ty(*id);
                let ty = self.supported(&ty, *span)?;
                Ok(match self.declare(name, ty) {
                    Root::Local(i) => expr(Ty::Void, *span, ExprKind::Declare(i)),
                    Root::Global(_) => expr(Ty::Void, *span, ExprKind::Block(Vec::new())),
                })
            }
            Stmt::Assign {
                target,
                op,
                value,
                span,
            } => {
                let (prelude, place) = self.hoisted_place(target)?;
                let mut value = self.expr(value)?;
                if let Some(op) = op {
                    let current = self.read_place(place.clone(), target.span);
                    value = expr(current.ty.clone(), *span, binary(*op, current, value));
                }
                if place.steps.is_empty() {
                    return Ok(Self::write(place.root, value, *span));
                }
                let write = expr(Ty::Void, *span, ExprKind::Write(place, Box::new(value)));
                Ok(expr(Ty::Void, *span, sequenced(prelude, write)))
            }
            Stmt::Expr(e) => self.expr(e),
            Stmt::LetPattern {
                pattern,
                value,
                otherwise,
                span,
                ..
            } => {
                let value = self.expr(value)?;
                let (bind, read) = self.subject(value);
                let mut conds = vec![bind];
                self.pattern(pattern, read, &mut conds)?;
                let matched = all(conds, *span);
                let kind = match otherwise {
                    Some(otherwise) => {
                        let otherwise = self.expr(otherwise)?;
                        let failed = expr(
                            Ty::Bool,
                            *span,
                            ExprKind::Unary(ast::UnOp::Not, Box::new(matched)),
                        );
                        ExprKind::If(Box::new(failed), Box::new(otherwise), None)
                    }
                    None => ExprKind::Seq(vec![matched]),
                };
                Ok(expr(Ty::Void, *span, kind))
            }
            Stmt::Let { span, .. } | Stmt::RefLet { span, .. } => unsupported(*span),
            Stmt::Func(ast::FuncDecl { span, .. }) => unsupported(*span),
            Stmt::Class(ast::ClassDecl { span, .. })
            | Stmt::Enum(ast::EnumDecl { span, .. })
            | Stmt::Implement(ast::ImplementDecl { span, .. })
            | Stmt::Interface(ast::InterfaceDecl { span, .. })
            | Stmt::Data(ast::DataDecl { span, .. }) => unsupported(*span),
        }
    }

    fn root_place(&self, root: Root) -> Place {
        Place {
            root,
            root_ty: self.root_ty(root),
            steps: Vec::new(),
        }
    }

    fn read_place(&self, place: Place, span: Span) -> Expr {
        let mut read = self.read(place.root, span);
        for (step, ty) in place.steps {
            let kind = match step {
                Step::Field(i) => ExprKind::Field(Box::new(read), i),
                Step::Index(index) | Step::Key(index) => {
                    ExprKind::Index(Box::new(read), Box::new(index))
                }
            };
            read = expr(ty, span, kind);
        }
        read
    }

    fn hoisted_place(&mut self, e: &'a ast::Expr) -> Lowered<(Vec<Expr>, Place)> {
        let mut place = self.place(e)?;
        let mut prelude = std::mem::take(&mut self.place_lets);
        for (step, _) in &mut place.steps {
            if let Step::Index(index) | Step::Key(index) = step {
                let at = self.local(index.ty.clone());
                let read = expr(index.ty.clone(), index.span, ExprKind::Local(at));
                let index = std::mem::replace(index, read);
                prelude.push(expr(
                    Ty::Void,
                    index.span,
                    ExprKind::Let(at, Box::new(index)),
                ));
            }
        }
        Ok((prelude, place))
    }

    fn place(&mut self, e: &'a ast::Expr) -> Lowered<Place> {
        if let Some(Resolved::Const(key)) = self.info.resolved.get(&e.id) {
            let value = self.const_read(key, e.span)?;
            return self.temp_place(value);
        }
        match &e.kind {
            Ast::Name(name) => match self.lookup(name) {
                Some(root) => Ok(uncell_place(self.root_place(root))),
                None => unsupported(e.span),
            },
            Ast::This => match self.this {
                Some(this) => Ok(self.root_place(Root::Local(this))),
                None => unsupported(e.span),
            },
            Ast::Field(base, name) => {
                let mut place = self.place(base)?;
                if shared_inner(place.ty()).is_some() && name == "value" {
                    return Ok(deref_place(place));
                }
                place = deref_place(place);
                let Some((i, ty)) = self.field_index(place.ty(), name) else {
                    return unsupported(e.span);
                };
                place.steps.push((Step::Field(i), ty));
                Ok(uncell_place(place))
            }
            Ast::Index(base, index) => {
                let mut place = deref_place(self.place(base)?);
                let lets = std::mem::take(&mut self.place_lets);
                let mut index = self.expr(index)?;
                self.place_lets = lets;
                index.span = e.span;
                let step = match (place.ty(), list_elem(place.ty())) {
                    (_, Some(elem)) => (Step::Index(index), elem.clone()),
                    (Ty::Named(name, args), _) if name == MAP => {
                        (Step::Key(index), args[1].clone())
                    }
                    _ => return unsupported(e.span),
                };
                place.steps.push(step);
                Ok(place)
            }
            _ => {
                let value = self.expr(e)?;
                self.temp_place(value)
            }
        }
    }

    fn temp_place(&mut self, value: Expr) -> Lowered<Place> {
        if !self.is_shared(&value.ty) {
            return unsupported(value.span);
        }
        let at = self.local(value.ty.clone());
        let span = value.span;
        (self.place_lets).push(expr(Ty::Void, span, ExprKind::Let(at, Box::new(value))));
        Ok(self.root_place(Root::Local(at)))
    }

    fn is_shared(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Named(name, _) if self.classes.get(name).is_some_and(|c| c.shared))
    }

    fn expr(&mut self, e: &'a ast::Expr) -> Lowered<Expr> {
        if let Some(unwrapped) = self.unwrapped.get(&e.id) {
            return Ok(unwrapped.clone());
        }
        let ty = self.ty(e.id);
        let ty = self.supported(&ty, e.span)?;
        let kind = self.kind(e, &ty)?;
        let mut lowered = self.spilled(expr(ty, e.span, kind));
        if let Some(&span) = self.info.try_unwraps.get(&e.id) {
            lowered = self.unwrap_or_return(lowered, span)?;
        }
        if let Some(c) = self.info.coercions.get(&e.id) {
            if c.list_to_record {
                return unsupported(e.span);
            }
            if c.maybe_to_float {
                let span = lowered.span;
                let (bind, read) = self.subject(lowered);
                let value = expr(Ty::Int, span, ExprKind::Unwrap(Box::new(read.clone())));
                let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(read)));
                let test = expr(Ty::Bool, span, ExprKind::Seq(vec![bind, is_some]));
                let none = expr(Ty::maybe(Ty::Float), span, ExprKind::None);
                let kind = ExprKind::If(
                    Box::new(test),
                    Box::new(some(to_float(value))),
                    Some(Box::new(none)),
                );
                lowered = expr(Ty::maybe(Ty::Float), span, kind);
            }
            if c.to_dyn {
                let dyn_ty = Ty::Named(DYN.to_string(), Vec::new());
                lowered = match lowered.ty {
                    Ty::Maybe(_) => self.dyn_maybe(lowered, &dyn_ty)?,
                    _ => self.dyn_value(lowered, &dyn_ty)?,
                };
            }
            if c.to_float {
                lowered = to_float(lowered);
            }
            if let Some(target) = &c.to_interface {
                lowered = self.boxed_as(lowered, &settled(target.substitute(&self.type_args)))?;
            }
            for _ in 0..c.wraps {
                lowered = some(lowered);
            }
            if c.ok {
                let Ty::Named(_, args) = &self.ret else {
                    return unsupported(e.span);
                };
                let ty = Ty::Named(
                    RESULT.to_string(),
                    vec![lowered.ty.clone(), args[1].clone()],
                );
                let ty = self.supported(&ty, e.span)?;
                lowered = expr(ty, e.span, ExprKind::Variant(0, vec![lowered]));
            }
        }
        Ok(lowered)
    }

    fn spilled(&mut self, mut e: Expr) -> Expr {
        let mut operands: Vec<&mut Expr> = match &mut e.kind {
            ExprKind::Concat(items)
            | ExprKind::External(_, items)
            | ExprKind::Variant(_, items)
            | ExprKind::Record(items)
            | ExprKind::List(items)
            | ExprKind::ListOp(_, _, items) => items.iter_mut().collect(),
            ExprKind::Binary(BinOp::And | BinOp::Or, ..) => return e,
            ExprKind::Binary(_, a, b) | ExprKind::Index(a, b) => vec![&mut **a, &mut **b],
            ExprKind::CallValue(f, items) => {
                std::iter::once(&mut **f).chain(items.iter_mut()).collect()
            }
            ExprKind::Call(_, args) => (args.iter_mut())
                .flat_map(|a| match a {
                    Arg::Value(v) => vec![v],
                    Arg::Ref(place) => (place.steps.iter_mut())
                        .filter_map(|(step, _)| match step {
                            Step::Index(i) | Step::Key(i) => Some(i),
                            Step::Field(_) => None,
                        })
                        .collect(),
                })
                .collect(),
            _ => return e,
        };
        let Some(last) = operands.iter().rposition(|o| o.may_exit()) else {
            return e;
        };
        let mut items = Vec::new();
        for operand in &mut operands[..=last] {
            if matches!(operand.ty, Ty::Void | Ty::Never) {
                continue;
            }
            let (ty, span) = (operand.ty.clone(), operand.span);
            let at = self.local(ty.clone());
            let value = std::mem::replace(*operand, expr(ty, span, ExprKind::Local(at)));
            items.push(expr(Ty::Void, span, ExprKind::Let(at, Box::new(value))));
        }
        let (ty, span) = (e.ty.clone(), e.span);
        items.push(e);
        expr(ty, span, ExprKind::Block(items))
    }

    fn values(&mut self, args: &'a [ast::Arg], span: Span) -> Lowered<Vec<Expr>> {
        let mut lowered = Vec::new();
        for arg in args {
            if arg.name.is_some() {
                return unsupported(span);
            }
            lowered.push(self.expr(&arg.value)?);
        }
        Ok(lowered)
    }

    fn kind(&mut self, e: &'a ast::Expr, ty: &Ty) -> Lowered<ExprKind> {
        Ok(match &e.kind {
            Ast::Int(n) => ExprKind::Int(*n),
            Ast::Float(x) => ExprKind::Float(*x),
            Ast::Bool(b) => ExprKind::Bool(*b),
            Ast::Char(c) => ExprKind::Char(*c),
            Ast::Str(_) | Ast::Field(..)
                if matches!(self.info.resolved.get(&e.id), Some(Resolved::Variant(..))) =>
            {
                let Some(Resolved::Variant(_, variant)) = self.info.resolved.get(&e.id) else {
                    unreachable!("a variant");
                };
                self.variant(ty, variant, &[], e.span)?
            }
            Ast::Str(segs) => match &segs[..] {
                [] => ExprKind::Str(String::new()),
                [StrSeg::Text(s)] => ExprKind::Str(s.clone()),
                _ => {
                    let mut parts = Vec::new();
                    for seg in segs {
                        parts.push(match seg {
                            StrSeg::Text(s) => expr(Ty::Str, e.span, ExprKind::Str(s.clone())),
                            StrSeg::Expr(x) => {
                                let x = self.expr(x)?;
                                self.text(x)?
                            }
                        });
                    }
                    ExprKind::Concat(parts)
                }
            },
            Ast::Name(_) | Ast::Field(..)
                if matches!(self.info.resolved.get(&e.id), Some(Resolved::Const(_))) =>
            {
                let Some(Resolved::Const(key)) = self.info.resolved.get(&e.id) else {
                    unreachable!("a const");
                };
                self.const_read(key, e.span)?.kind
            }
            Ast::Name(name) => match self.lookup(name) {
                Some(root) => uncell(self.read(root, e.span)).kind,
                None if name == "None" && matches!(ty, Ty::Maybe(_)) => ExprKind::None,
                None => match self.info.resolved.get(&e.id) {
                    Some(Resolved::Variant(_, variant)) => {
                        self.variant(ty, variant, &[], e.span)?
                    }
                    None if matches!(ty, Ty::Func(..))
                        && self.decls.contains_key(name.as_str()) =>
                    {
                        self.named_value(e, name, ty)?
                    }
                    _ => return unsupported(e.span),
                },
            },
            Ast::This => match self.this {
                Some(this) => ExprKind::Local(this),
                None => return unsupported(e.span),
            },
            Ast::Map(items) => {
                let mut pairs = Vec::new();
                for (k, v) in items {
                    pairs.push(vec![self.expr(k)?, self.expr(v)?]);
                }
                self.filled(ty, e.span, |place| {
                    (pairs.into_iter())
                        .map(|pair| {
                            let put = ExprKind::ListOp(ListOp::Put, place.clone(), pair);
                            expr(Ty::Void, e.span, put)
                        })
                        .collect()
                })
            }
            Ast::List(items) => ExprKind::List(
                (items.iter())
                    .map(|item| self.expr(item))
                    .collect::<Lowered<_>>()?,
            ),
            Ast::As(value, _, is_result) => {
                let target = self.info.casts[&e.id].substitute(&self.type_args);
                let target = self.supported(&target, e.span)?;
                let mut given = self.expr(value)?;
                if !matches!(given.ty, Ty::Maybe(_)) {
                    given = some(given);
                }
                let decoded = self.decode_call(&target, given, str_expr("", e.span))?;
                if *is_result {
                    return Ok(decoded.kind);
                }
                let (bind, read) = self.subject(decoded);
                let ok = expr(
                    Ty::Bool,
                    e.span,
                    ExprKind::IsVariant(Box::new(read.clone()), 0),
                );
                let test = expr(Ty::Bool, e.span, ExprKind::Seq(vec![bind, ok]));
                let value = expr(target, e.span, ExprKind::VariantField(Box::new(read), 0, 0));
                let none = expr(ty.clone(), e.span, ExprKind::None);
                ExprKind::If(Box::new(test), Box::new(some(value)), Some(Box::new(none)))
            }
            Ast::Opt(access) => {
                let (Ast::Field(base, _) | Ast::Method(base, ..) | Ast::Index(base, _)) =
                    &access.kind
                else {
                    unreachable!("the parser wraps only a field, method or index access");
                };
                let value = self.expr(base)?;
                let inner = elem_of_maybe(&value.ty);
                let (bind, read) = self.subject(value);
                let unwrap = expr(inner, e.span, ExprKind::Unwrap(Box::new(read.clone())));
                self.unwrapped.insert(base.id, unwrap);
                let got = self.expr(access);
                self.unwrapped.remove(&base.id);
                let mut got = got?;
                if self.info.optional_wraps.contains(&e.id) {
                    got = some(got);
                }
                let is_some = expr(Ty::Bool, e.span, ExprKind::IsSome(Box::new(read)));
                let test = expr(Ty::Bool, e.span, ExprKind::Seq(vec![bind, is_some]));
                let none = expr(ty.clone(), e.span, ExprKind::None);
                ExprKind::If(Box::new(test), Box::new(got), Some(Box::new(none)))
            }
            Ast::Record(args) if matches!(args.first(), Some(a) if matches!(a.value.kind, Ast::Spread(_))) => {
                self.record_copy(args, ty, e.span)?
            }
            Ast::Record(args) => {
                let names = match ty {
                    Ty::Record(names, _) => names,
                    Ty::Named(class, _)
                        if self.class_decls.contains_key(class.as_str())
                            && !args.iter().any(|a| matches!(a.value.kind, Ast::Spread(_))) =>
                    {
                        return self.construct(e, class, args);
                    }
                    _ => return unsupported(e.span),
                };
                let mut fields = Vec::new();
                for (i, arg) in args.iter().enumerate() {
                    let at = match &arg.name {
                        Some(name) => names.iter().position(|n| n == name),
                        None if names.is_empty() => Some(i),
                        None => None,
                    };
                    match at {
                        Some(at) => fields.push((at, self.expr(&arg.value)?)),
                        None => return unsupported(e.span),
                    }
                }
                fields.sort_by_key(|(at, _)| *at);
                ExprKind::Record(fields.into_iter().map(|(_, f)| f).collect())
            }
            Ast::Field(base, name) => {
                let base = self.expr(base)?;
                if shared_inner(&base.ty).is_some() && name == "value" {
                    return Ok(ExprKind::Field(Box::new(base), 0));
                }
                let base = deref(base);
                if is_dyn(&base.ty) {
                    return Ok(self.dyn_get(base, str_expr(name, e.span), ty));
                }
                if let Ty::Named(iface, _) = &base.ty
                    && self.interfaces.contains_key(iface.as_str())
                {
                    let id =
                        self.dispatcher(&base.ty, name, None, Vec::new(), self.ty(e.id), false);
                    return Ok(ExprKind::Call(id, vec![Arg::Value(base)]));
                }
                match self.field_index(&base.ty, name) {
                    Some((i, ty)) => {
                        uncell(expr(ty, e.span, ExprKind::Field(Box::new(base), i))).kind
                    }
                    None => return unsupported(e.span),
                }
            }
            Ast::Index(base, index) => {
                let base = deref(self.expr(base)?);
                if is_dyn(&base.ty) {
                    let key = self.expr(index)?;
                    return Ok(self.dyn_get(base, key, ty));
                }
                if base.ty == Ty::Str {
                    let index = self.expr(index)?;
                    let name = match index.ty {
                        Ty::Range => "string_slice",
                        _ => "string_charat",
                    };
                    return Ok(ExprKind::External(name.to_string(), vec![base, index]));
                }
                if list_elem(&base.ty).is_none() && !matches!(&base.ty, Ty::Named(n, _) if n == MAP)
                {
                    return unsupported(e.span);
                }
                let index = self.expr(index)?;
                if index.ty == Ty::Range {
                    return Ok(ExprKind::SliceRange(Box::new(base), Box::new(index)));
                }
                ExprKind::Index(Box::new(base), Box::new(index))
            }
            Ast::SharedOf(x) => self.cell_of(x)?.kind,
            Ast::Unary(ast::UnOp::Try, x) if self.info.plain_tries.contains(&e.id) => {
                self.expr(x)?.kind
            }
            Ast::Unary(ast::UnOp::Try, x) => {
                let x = self.expr(x)?;
                self.unwrap_or_return(x, e.span)?.kind
            }
            Ast::Unary(op, x) => ExprKind::Unary(*op, Box::new(self.expr(x)?)),
            Ast::Lambda(params, _, body) => self.lambda(e, params, body, ty)?,
            Ast::Match(subject, arms) => self.match_arms(subject, arms, ty, e.span)?,
            Ast::Is(subject, pattern) => {
                let subject = self.expr(subject)?;
                let (bind, read) = self.subject(subject);
                self.scopes.push(HashMap::new());
                let mut conds = vec![bind];
                let tested = self.pattern(pattern, read, &mut conds);
                let scope = self.scopes.pop().expect("the pattern's scope");
                tested?;
                self.is_binds.extend(scope);
                all(conds, e.span).kind
            }
            Ast::Binary(BinOp::Coalesce, l, r) => {
                let l = self.expr(l)?;
                if is_result(&l.ty) {
                    let (bind, read) = self.subject(l);
                    let ok = self.variant_field(read.clone(), 0, 0);
                    let test = expr(Ty::Bool, e.span, ExprKind::IsVariant(Box::new(read), 0));
                    let r = self.expr(r)?;
                    let pick = ExprKind::If(Box::new(test), Box::new(ok), Some(Box::new(r)));
                    return Ok(ExprKind::Seq(vec![bind, expr(ty.clone(), e.span, pick)]));
                }
                if !matches!(l.ty, Ty::Maybe(_)) {
                    return unsupported(e.span);
                }
                ExprKind::Coalesce(Box::new(l), Box::new(self.expr(r)?))
            }
            Ast::Binary(op @ (BinOp::Range | BinOp::RangeIncl), l, r) => {
                let inclusive = expr(Ty::Bool, e.span, ExprKind::Bool(*op == BinOp::RangeIncl));
                ExprKind::Record(vec![self.expr(l)?, self.expr(r)?, inclusive])
            }
            Ast::Binary(BinOp::And, l, r) => {
                let mark = self.is_binds.len();
                let l = self.expr(l)?;
                let r = self.with_is_binds(mark, |this| this.expr(r))?;
                binary(BinOp::And, l, r)
            }
            Ast::Binary(BinOp::Or, l, r) => {
                let mark = self.is_binds.len();
                let l = self.expr(l)?;
                self.is_binds.truncate(mark);
                let r = self.expr(r)?;
                self.is_binds.truncate(mark);
                binary(BinOp::Or, l, r)
            }
            Ast::Binary(op, l, r) => {
                let (l, r) = (self.expr(l)?, self.expr(r)?);
                let ordered = matches!(op, BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge);
                if ordered && !matches!(l.ty, Ty::Int | Ty::Float | Ty::Char | Ty::Str) {
                    return self.compare_op(*op, l, r, e.span);
                }
                binary(*op, l, r)
            }
            Ast::Call(callee, args) => self.call(e, callee, args)?,
            Ast::Method(recv, name, args) => self.method(e, recv, name, args)?,
            Ast::Block(stmts) => ExprKind::Block(self.block(stmts)?),
            Ast::If(cond, then, otherwise) => {
                let mark = self.is_binds.len();
                let cond = Box::new(self.expr(cond)?);
                let then = self.with_is_binds(mark, |this| this.expr(then))?;
                self.is_binds.truncate(mark);
                match otherwise {
                    Some(o) => ExprKind::If(cond, Box::new(then), Some(Box::new(self.expr(o)?))),
                    None if matches!(ty, Ty::Maybe(_)) => ExprKind::If(
                        cond,
                        Box::new(some(then)),
                        Some(Box::new(expr(ty.clone(), e.span, ExprKind::None))),
                    ),
                    None => ExprKind::If(cond, Box::new(then), None),
                }
            }
            Ast::While(cond, body) => {
                let wraps = self.info.wrapping.contains(&e.id);
                self.valued(ty, wraps, e.span, |this, out| {
                    let mark = this.is_binds.len();
                    let cond = this.expr(cond)?;
                    let body =
                        this.looped(out, |this| this.with_is_binds(mark, |this| this.expr(body)))?;
                    this.is_binds.truncate(mark);
                    Ok(ExprKind::While(Box::new(cond), Box::new(body)))
                })?
            }
            Ast::Loop(body) => self.valued(ty, false, e.span, |this, out| {
                let always = expr(Ty::Bool, e.span, ExprKind::Bool(true));
                let body = this.looped(out, |this| this.expr(body))?;
                Ok(ExprKind::While(Box::new(always), Box::new(body)))
            })?,
            Ast::For(pattern, iter, body, false) => {
                let wraps = self.info.wrapping.contains(&e.id);
                self.valued(ty, wraps, e.span, |this, out| {
                    this.looped(out, |this| match this.info.iterator_loops.get(&e.id) {
                        Some(looped) => this.for_iterator(pattern, iter, body, looped),
                        None => this.for_loop(pattern, iter, body),
                    })
                })?
            }
            Ast::For(pattern, iter, body, true) => match &pattern.kind {
                PatternKind::Name(name) => {
                    let wraps = self.info.wrapping.contains(&e.id);
                    self.valued(ty, wraps, e.span, |this, out| {
                        this.for_ref(name, iter, body, out)
                    })?
                }
                _ => return unsupported(e.span),
            },
            Ast::Break(None) => self.written_back(self.loop_refs, ExprKind::Break, e.span),
            Ast::Break(Some(value)) => {
                let Some((out, wraps)) = self.loop_out else {
                    return unsupported(e.span);
                };
                let mut value = self.expr(value)?;
                if wraps {
                    value = some(value);
                }
                let exit = self.written_back(self.loop_refs, ExprKind::Break, e.span);
                ExprKind::Block(vec![
                    expr(Ty::Void, e.span, ExprKind::SetLocal(out, Box::new(value))),
                    expr(Ty::Never, e.span, exit),
                ])
            }
            Ast::Continue => self.written_back(self.loop_refs, ExprKind::Continue, e.span),
            Ast::Return(value) => {
                let mut items = Vec::new();
                let value = match value {
                    Some(v) if !self.live_refs.is_empty() => {
                        let value = self.expr(v)?;
                        let (bind, read) = self.subject(value);
                        items.push(bind);
                        Some(Box::new(read))
                    }
                    Some(v) => Some(Box::new(self.expr(v)?)),
                    None => None,
                };
                let exit = self.written_back(0, ExprKind::Return(value), e.span);
                items.push(expr(Ty::Never, e.span, exit));
                ExprKind::Block(items)
            }
            _ => return unsupported(e.span),
        })
    }

    fn for_ref(
        &mut self,
        name: &'a str,
        iter: &'a ast::Expr,
        body: &'a ast::Expr,
        out: Option<(LocalId, bool)>,
    ) -> Lowered<ExprKind> {
        let span = iter.span;
        let (mut items, place) = self.hoisted_place(iter)?;
        let place = deref_place(place);
        let Some(elem) = list_elem(place.ty()).cloned() else {
            return unsupported(span);
        };
        let i = self.local(Ty::Int);
        let var = self.local(elem.clone());
        let int = |n| expr(Ty::Int, span, ExprKind::Int(n));
        let at = || expr(Ty::Int, span, ExprKind::Local(i));
        let list = self.read_place(place.clone(), span);
        let length = expr(Ty::Int, span, ExprKind::Length(Box::new(list.clone())));
        let past = expr(Ty::Bool, span, binary(BinOp::Ge, at(), length));
        let none = expr(Ty::maybe(Ty::Str), span, ExprKind::None);
        let gone = expr(
            Ty::Never,
            span,
            ExprKind::Panic(Panic::ForRefElementGone, Box::new(none)),
        );
        let mut slot = place;
        slot.steps.push((Step::Index(at()), elem.clone()));
        let read = expr(elem.clone(), span, ExprKind::Local(var));
        let write = vec![
            expr(
                Ty::Void,
                span,
                ExprKind::If(Box::new(past.clone()), Box::new(gone), None),
            ),
            expr(Ty::Void, span, ExprKind::Write(slot, Box::new(read))),
        ];
        let write = expr(Ty::Void, span, ExprKind::Block(write));
        self.scopes.push(HashMap::from([(name, Root::Local(var))]));
        let body = self.looped(out, |this| {
            this.live_refs.push(write.clone());
            let body = this.expr(body);
            this.live_refs.pop();
            body
        });
        self.scopes.pop();
        let next = binary(BinOp::Add, at(), int(1));
        let stop = expr(Ty::Never, span, ExprKind::Break);
        let item = expr(elem, span, ExprKind::Index(Box::new(list), Box::new(at())));
        let each = vec![
            expr(
                Ty::Void,
                span,
                ExprKind::SetLocal(i, Box::new(expr(Ty::Int, span, next))),
            ),
            expr(
                Ty::Void,
                span,
                ExprKind::If(Box::new(past), Box::new(stop), None),
            ),
            expr(Ty::Void, span, ExprKind::Bind(var, Box::new(item))),
            body?,
            write,
        ];
        let always = expr(Ty::Bool, span, ExprKind::Bool(true));
        let each = expr(Ty::Void, span, ExprKind::Block(each));
        items.push(expr(Ty::Void, span, ExprKind::Let(i, Box::new(int(-1)))));
        items.push(expr(
            Ty::Void,
            span,
            ExprKind::While(Box::new(always), Box::new(each)),
        ));
        Ok(ExprKind::Block(items))
    }

    fn for_loop(
        &mut self,
        pattern: &'a ast::Pattern,
        iter: &'a ast::Expr,
        body: &'a ast::Expr,
    ) -> Lowered<ExprKind> {
        let mut prelude = None;
        let (range, list) = match &iter.kind {
            Ast::Binary(op @ (BinOp::Range | BinOp::RangeIncl), start, end) => {
                let inclusive = ExprKind::Bool(*op == BinOp::RangeIncl);
                let inclusive = expr(Ty::Bool, iter.span, inclusive);
                (Some((self.expr(start)?, self.expr(end)?, inclusive)), None)
            }
            _ => match self.expr(iter)? {
                value if value.ty == Ty::Range => {
                    let (span, at) = (value.span, self.local(Ty::Range));
                    prelude = Some(expr(Ty::Void, span, ExprKind::Let(at, Box::new(value))));
                    let field = |i, ty| {
                        let read = expr(Ty::Range, span, ExprKind::Local(at));
                        expr(ty, span, ExprKind::Field(Box::new(read), i))
                    };
                    let range = (field(0, Ty::Int), field(1, Ty::Int), field(2, Ty::Bool));
                    (Some(range), None)
                }
                value if entry_of(&value.ty).is_some() => (None, entries(value)),
                value => (None, Some(value)),
            },
        };
        let var_ty = match &list {
            None => Ty::Int,
            Some(list) => match list_elem(&list.ty) {
                Some(elem) => elem.clone(),
                None => return unsupported(iter.span),
            },
        };
        self.scopes.push(HashMap::new());
        let var = self.local(var_ty.clone());
        let body = self.loop_body(pattern, var, var_ty, body);
        self.scopes.pop();
        let body = Box::new(body?);
        let kind = match (range, list) {
            (Some((start, end, inclusive)), _) => ExprKind::ForRange {
                var,
                start: Box::new(start),
                end: Box::new(end),
                inclusive: Box::new(inclusive),
                body,
            },
            (None, list) => ExprKind::ForList {
                var,
                list: Box::new(list.expect("a list to loop over")),
                body,
            },
        };
        Ok(match prelude {
            Some(prelude) => ExprKind::Block(vec![prelude, expr(Ty::Void, iter.span, kind)]),
            None => kind,
        })
    }

    fn for_iterator(
        &mut self,
        pattern: &'a ast::Pattern,
        iter: &'a ast::Expr,
        body: &'a ast::Expr,
        looped: &IteratorLoop,
    ) -> Lowered<ExprKind> {
        let span = iter.span;
        let item_ty = settled(looped.item.substitute(&self.type_args));
        let item_ty = self.supported(&item_ty, span)?;
        let source = deref(self.expr(iter)?);
        let mut items = Vec::new();
        let mut iterator = self.held(source, &mut items);
        if looped.over_iterable {
            let made = Ty::Named(ITERATOR.to_string(), vec![item_ty.clone()]);
            let made = self.call_on(iterator, "iterator", made, span)?;
            iterator = self.held(made, &mut items);
        }
        let next = self.call_on(iterator, "next", Ty::maybe(item_ty.clone()), span)?;
        let (bind, next) = self.subject(next);
        let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(next.clone())));
        let more = expr(Ty::Bool, span, ExprKind::Seq(vec![bind, is_some]));
        let item = expr(item_ty.clone(), span, ExprKind::Unwrap(Box::new(next)));
        let var = self.local(item_ty.clone());
        self.scopes.push(HashMap::new());
        let body = self.loop_body(pattern, var, item_ty, body);
        self.scopes.pop();
        let each = ExprKind::Block(vec![
            expr(Ty::Void, span, ExprKind::Let(var, Box::new(item))),
            body?,
        ]);
        let each = expr(Ty::Void, span, each);
        let walk = ExprKind::While(Box::new(more), Box::new(each));
        items.push(expr(Ty::Void, span, walk));
        Ok(ExprKind::Block(items))
    }

    fn held(&mut self, value: Expr, lets: &mut Vec<Expr>) -> Place {
        let at = self.local(value.ty.clone());
        let span = value.span;
        lets.push(expr(Ty::Void, span, ExprKind::Let(at, Box::new(value))));
        self.root_place(Root::Local(at))
    }

    fn loop_body(
        &mut self,
        pattern: &'a ast::Pattern,
        var: LocalId,
        ty: Ty,
        body: &'a ast::Expr,
    ) -> Lowered<Expr> {
        if let PatternKind::Name(name) = &pattern.kind {
            (self.scopes.last_mut().expect("a scope")).insert(name.as_str(), Root::Local(var));
            return self.expr(body);
        }
        let read = expr(ty, pattern.span, ExprKind::Local(var));
        let mut conds = Vec::new();
        self.pattern(pattern, read, &mut conds)?;
        let body = self.expr(body)?;
        let ty = body.ty.clone();
        let span = body.span;
        Ok(expr(
            ty,
            span,
            ExprKind::Block(vec![all(conds, span), body]),
        ))
    }

    fn call(
        &mut self,
        e: &'a ast::Expr,
        callee: &'a ast::Expr,
        args: &'a [ast::Arg],
    ) -> Lowered<ExprKind> {
        let Ast::Name(name) = &callee.kind else {
            return self.call_value(callee, args);
        };
        let is_const = matches!(self.info.resolved.get(&callee.id), Some(Resolved::Const(_)));
        if is_const || self.lookup(name).is_some() {
            return self.call_value(callee, args);
        }
        match self.info.resolved.get(&e.id) {
            Some(Resolved::Construct(class)) => return self.construct(e, class, args),
            Some(Resolved::Variant(_, variant)) => {
                return self.variant(&self.ty(e.id), variant, args, e.span);
            }
            Some(_) => return unsupported(callee.span),
            None => {}
        }
        let Some(&decl) = self.decls.get(name.as_str()) else {
            let mut values = self.values(args, e.span)?;
            return match (name.as_str(), values.pop()) {
                ("Some", Some(value)) if values.is_empty() => Ok(ExprKind::Some(Box::new(value))),
                (SET, Some(list)) if values.is_empty() => {
                    let (ty, span) = (self.ty(e.id), e.span);
                    let elem = entry_of(&ty).expect("a set");
                    let var = self.local(elem.clone());
                    Ok(self.filled(&ty, span, |place| {
                        let read = expr(elem, span, ExprKind::Local(var));
                        let add = ExprKind::ListOp(ListOp::Add, place, vec![read]);
                        let body = Box::new(expr(Ty::Void, span, add));
                        let list = Box::new(list);
                        vec![expr(Ty::Void, span, ExprKind::ForList { var, list, body })]
                    }))
                }
                (SHARED, Some(value)) if values.is_empty() => Ok(ExprKind::Record(vec![value])),
                ("same", Some(b)) if values.len() == 1 => {
                    let a = values.pop().expect("two values");
                    Ok(ExprKind::Same(Box::new(a), Box::new(b)))
                }
                ("print", Some(value)) if values.is_empty() => {
                    Ok(ExprKind::Print(Box::new(self.text(value)?)))
                }
                _ => unsupported(callee.span),
            };
        };
        if let Some(code) = panic_of(decl) {
            let params = self.params_of(decl, &HashMap::new());
            let (_, mut reason) = self.args(params, args, &HashMap::new(), e.span)?;
            let Some(Arg::Value(reason)) = reason.pop() else {
                return unsupported(e.span);
            };
            return Ok(ExprKind::Panic(code, Box::new(reason)));
        }
        if decl.body.is_none() {
            return self.external(e, decl, Vec::new(), args, &HashMap::new());
        }
        let (id, type_args) = self.func_id(decl, e.id, None, callee.span)?;
        let params = self.params_of(decl, &type_args);
        let (prelude, args) = self.args(params, args, &type_args, e.span)?;
        Ok(self.sequenced_call(e, prelude, id, args))
    }

    fn call_value(&mut self, callee: &'a ast::Expr, args: &'a [ast::Arg]) -> Lowered<ExprKind> {
        let callee = self.expr(callee)?;
        if !matches!(callee.ty, Ty::Func(..)) {
            return unsupported(callee.span);
        }
        let args = self.values(args, callee.span)?;
        Ok(ExprKind::CallValue(Box::new(callee), args))
    }

    fn named_value(&mut self, e: &'a ast::Expr, name: &str, ty: &Ty) -> Lowered<ExprKind> {
        let decl = self.decls[name];
        let Ty::Func(params, ret) = ty else {
            unreachable!("a function value has a function type");
        };
        let mut locals = vec![ty.clone()];
        locals.extend(params.iter().cloned());
        let mut values =
            (1..locals.len()).map(|i| expr(locals[i].clone(), Span::default(), ExprKind::Local(i)));
        let kind = match decl.body {
            _ if let Some(code) = panic_of(decl) => {
                let reason = values.next_back().expect("a reason");
                ExprKind::Panic(code, Box::new(reason))
            }
            None => ExprKind::External(external_name(decl), values.collect()),
            Some(_) => {
                let (id, _) = self.func_id(decl, e.id, None, e.span)?;
                ExprKind::Call(id, values.map(Arg::Value).collect())
            }
        };
        let body = expr((**ret).clone(), Span::default(), kind);
        let wrapper = self.new_func(Func {
            name: format!("{name} value"),
            params: locals.len(),
            refs: Vec::new(),
            locals,
            ret: (**ret).clone(),
            body,
            captures: Some(Vec::new()),
        });
        let sig = (self.info.signatures.get(&decl.id).cloned()).unwrap_or_default();
        Ok(ExprKind::Lambda {
            func: wrapper,
            captures: Vec::new(),
            sig,
        })
    }

    fn new_func(&mut self, func: Func) -> FuncId {
        let id = self.ids.len() + 1;
        self.ids.insert(format!("{} #{id}", func.name), id);
        self.lambdas.push((id, func));
        id
    }

    fn lambda(
        &mut self,
        e: &'a ast::Expr,
        params: &'a [Param],
        body: &'a ast::Expr,
        ty: &Ty,
    ) -> Lowered<ExprKind> {
        let Ty::Func(param_tys, ret) = ty else {
            unreachable!("a lambda has a function type");
        };
        let mut captures = Vec::new();
        let mut captured = Vec::new();
        for name in self.info.captures.get(&e.id).into_iter().flatten() {
            let root = match name.as_str() {
                "this" => self.this.map(Root::Local),
                _ => self.lookup(name),
            };
            let Some(root) = root else {
                return unsupported(e.span);
            };
            captures.push(self.read(root, e.span));
            captured.push(name.as_str());
        }
        let outer = vec![self.scopes[0].clone()];
        let saved = (
            std::mem::replace(&mut self.locals, vec![ty.clone()]),
            std::mem::replace(&mut self.scopes, outer),
            self.this.take(),
            std::mem::replace(&mut self.ret, (**ret).clone()),
            std::mem::replace(&mut self.in_main, false),
            std::mem::take(&mut self.is_binds),
            std::mem::take(&mut self.place_lets),
            std::mem::take(&mut self.live_refs),
            std::mem::take(&mut self.loop_refs),
            self.loop_out.take(),
        );
        let lowered = self.lambda_body(e, params, param_tys, body, &captures, &captured);
        (
            self.locals,
            self.scopes,
            self.this,
            self.ret,
            self.in_main,
            self.is_binds,
            self.place_lets,
            self.live_refs,
            self.loop_refs,
            self.loop_out,
        ) = saved;
        let id = self.new_func(lowered?);
        let sig = (self.info.signatures.get(&e.id).cloned()).unwrap_or_default();
        Ok(ExprKind::Lambda {
            func: id,
            captures,
            sig,
        })
    }

    fn lambda_body(
        &mut self,
        e: &'a ast::Expr,
        params: &'a [Param],
        param_tys: &[Ty],
        body: &'a ast::Expr,
        captures: &[Expr],
        captured: &[&'a str],
    ) -> Lowered<Func> {
        let mut scope = HashMap::new();
        for (param, ty) in params.iter().zip(param_tys) {
            if param.is_rest || param.is_ref || param.is_shared {
                return unsupported(param.span);
            }
            let ty = self.supported(ty, param.span)?;
            scope.insert(param.name.as_str(), Root::Local(self.local(ty)));
        }
        let mut prelude = Vec::new();
        for (i, (capture, name)) in captures.iter().zip(captured).enumerate() {
            let local = self.local(capture.ty.clone());
            let read = expr(capture.ty.clone(), e.span, ExprKind::Capture(i));
            prelude.push(expr(Ty::Void, e.span, ExprKind::Let(local, Box::new(read))));
            match *name {
                "this" => self.this = Some(local),
                name => _ = scope.insert(name, Root::Local(local)),
            }
        }
        self.scopes.push(scope);
        prelude.push(self.expr(body)?);
        let ret = self.ret.clone();
        Ok(Func {
            name: format!("lambda at {}", e.span.start),
            params: 1 + params.len(),
            refs: Vec::new(),
            locals: std::mem::take(&mut self.locals),
            body: expr(ret.clone(), e.span, ExprKind::Block(prelude)),
            ret,
            captures: Some(captures.iter().map(|c| c.ty.clone()).collect()),
        })
    }

    fn sequenced_call(
        &self,
        e: &ast::Expr,
        prelude: Vec<Expr>,
        id: FuncId,
        args: Vec<Arg>,
    ) -> ExprKind {
        sequenced(
            prelude,
            expr(self.ty(e.id), e.span, ExprKind::Call(id, args)),
        )
    }

    fn method(
        &mut self,
        e: &'a ast::Expr,
        recv: &'a ast::Expr,
        name: &str,
        args: &'a [ast::Arg],
    ) -> Lowered<ExprKind> {
        let key = match self.info.resolved.get(&e.id) {
            Some(Resolved::Static(key)) => {
                let decl = self.decls[key.as_str()];
                if decl.body.is_none() {
                    return self.external(e, decl, Vec::new(), args, &HashMap::new());
                }
                let (id, type_args) = self.func_id(decl, e.id, None, e.span)?;
                let params = self.params_of(decl, &type_args);
                let (prelude, args) = self.args(params, args, &type_args, e.span)?;
                return Ok(self.sequenced_call(e, prelude, id, args));
            }
            Some(Resolved::Method(key)) => Some(key),
            Some(Resolved::Variant(_, variant)) => {
                return self.variant(&self.ty(e.id), variant, args, e.span);
            }
            Some(Resolved::Dynamic { .. }) => None,
            Some(_) => return unsupported(e.span),
            None => None,
        };
        let mut decl = key.and_then(|k| self.decls.get(k.as_str()).copied());
        let recv_ty = match (self.unwrapped.get(&recv.id), self.info.types.get(&recv.id)) {
            (Some(unwrapped), _) => unwrapped.ty.clone(),
            (None, Some(ty)) => ty.substitute(&self.type_args),
            (None, None) => self.place(recv)?.ty().clone(),
        };
        let recv_ty = match (&recv_ty, self.info.try_unwraps.contains_key(&recv.id)) {
            (Ty::Maybe(inner), true) => (**inner).clone(),
            (Ty::Named(_, args), true) if is_result(&recv_ty) => args[0].clone(),
            _ => recv_ty,
        };
        let recv_ty = self.supported(&recv_ty, recv.span)?;
        let recv_ty = shared_inner(&recv_ty).cloned().unwrap_or(recv_ty);
        let (declared, advances_iterator) = match self.info.resolved.get(&e.id) {
            Some(Resolved::Dynamic {
                interface_method,
                interface_args,
                advances_iterator,
            }) => {
                let type_args = (interface_args.iter())
                    .map(|(p, ty)| (p.clone(), settled(ty.substitute(&self.type_args))))
                    .collect();
                let decl = self.decls[interface_method.as_str()];
                (Some(Declared { decl, type_args }), *advances_iterator)
            }
            _ => (None, false),
        };
        let recv_ty = match (&recv.kind, recv_ty) {
            (Ast::Index(..), Ty::Maybe(elem)) if advances_iterator => *elem,
            (_, recv_ty) => recv_ty,
        };
        if let Some(declared) = &declared {
            if let Ty::Named(iface, _) = &recv_ty
                && self.interfaces.contains_key(iface.as_str())
            {
                let declared = declared.clone();
                return self.dispatch_call(e, recv, &recv_ty, declared, advances_iterator, args);
            }
            decl = self.method_decl(&recv_ty, name);
        }
        let Some(decl) = decl.filter(|d| d.body.is_some()) else {
            return self.builtin(e, recv, &recv_ty, name, args, decl);
        };
        let (this, this_ty) = match self.info.changes_this.contains(&decl.name) {
            true => {
                let place = deref_place(self.place(recv)?);
                let ty = place.ty().clone();
                (Arg::Ref(place), ty)
            }
            false => {
                let value = match advances_iterator {
                    true => {
                        let place = self.place(recv)?;
                        self.read_place(place, recv.span)
                    }
                    false => self.recv_value(recv)?,
                };
                let value = self.default_receiver(decl, retyped(deref(value), recv_ty))?;
                let ty = value.ty.clone();
                (Arg::Value(value), ty)
            }
        };
        let lets = std::mem::take(&mut self.place_lets);
        let (id, type_args) = self.func_id(decl, e.id, Some(this_ty), e.span)?;
        let own_params = self.params_of(decl, &type_args);
        let (mut prelude, rest) = match &declared {
            Some(declared) => {
                let (params, tys) = self.params_of(declared.decl, &declared.type_args);
                let (prelude, given) = self.given_args(params, &tys, args, e.span)?;
                let versions = [(own_params.0, &type_args), (params, &declared.type_args)];
                let args = self.with_defaults(given, &versions, &tys, e.span)?;
                (prelude, args)
            }
            None => self.args(own_params, args, &type_args, e.span)?,
        };
        let this = self.after_lets(this, lets, &mut prelude);
        let mut lowered = vec![this];
        lowered.extend(rest);
        let ret = self.returned_ty(decl, &type_args, e.span)?;
        let call = expr(ret, e.span, ExprKind::Call(id, lowered));
        let call = self.as_declared(call, &self.ty(e.id))?;
        Ok(sequenced(prelude, call))
    }

    fn after_lets(&mut self, this: Arg, lets: Vec<Expr>, prelude: &mut Vec<Expr>) -> Arg {
        let this = match this {
            Arg::Value(v) => Arg::Value(self.hoisted(vec![v], prelude).remove(0)),
            this => this,
        };
        prelude.splice(0..0, lets);
        this
    }

    fn default_receiver(&mut self, decl: &FuncDecl, value: Expr) -> Lowered<Expr> {
        let is_built_in = match &value.ty {
            Ty::Named(name, _) => name == MAP || name == SET,
            _ => true,
        };
        if !is_built_in || self.declaring_interface(decl).is_none() {
            return Ok(value);
        }
        let boxed = Ty::Named(BOXED.to_string(), vec![value.ty.clone()]);
        let (boxed, span) = (self.supported(&boxed, value.span)?, value.span);
        Ok(expr(boxed, span, ExprKind::Record(vec![value])))
    }

    fn call_on(&mut self, receiver: Place, name: &str, ret: Ty, span: Span) -> Lowered<Expr> {
        let ty = receiver.ty().clone();
        let interface = match &ty {
            Ty::Named(iface, _) => self.interfaces.contains_key(iface.as_str()),
            _ => false,
        };
        let (id, this) = if interface {
            let advances_iterator = name == "next";
            let id = self.dispatcher(&ty, name, None, Vec::new(), ret.clone(), advances_iterator);
            let this = match advances_iterator {
                true => Arg::Ref(receiver),
                false => Arg::Value(self.read_place(receiver, span)),
            };
            (id, this)
        } else if self.changes_this(&ty, name) {
            return self.method_call(&ty, name, vec![Arg::Ref(receiver)], &ret, span);
        } else {
            let Some(decl) = self.method_decl(&ty, name) else {
                return unsupported(span);
            };
            let value = self.read_place(receiver, span);
            let value = self.default_receiver(decl, value)?;
            let ty = value.ty.clone();
            return self.method_call(&ty, name, vec![Arg::Value(value)], &ret, span);
        };
        Ok(expr(ret, span, ExprKind::Call(id, vec![this])))
    }

    fn dispatch_call(
        &mut self,
        e: &'a ast::Expr,
        recv: &'a ast::Expr,
        recv_ty: &Ty,
        declared: Declared<'a>,
        advances_iterator: bool,
        args: &'a [ast::Arg],
    ) -> Lowered<ExprKind> {
        let this = match advances_iterator {
            true => Arg::Ref(deref_place(self.place(recv)?)),
            false => Arg::Value(deref(self.recv_value(recv)?)),
        };
        let lets = std::mem::take(&mut self.place_lets);
        let decl = declared.decl;
        let (params, tys) = self.params_of(decl, &declared.type_args);
        let (mut prelude, rest) = self.given_args(params, &tys, args, e.span)?;
        let this = self.after_lets(this, lets, &mut prelude);
        let mut params = Vec::new();
        for arg in &rest {
            match arg {
                Some(Arg::Value(v)) => params.push(Some(v.ty.clone())),
                Some(Arg::Ref(_)) => return unsupported(e.span),
                None => params.push(None),
            }
        }
        let name = decl.name.rsplit('.').next().expect("a method's key");
        let ret = self.ty(e.id);
        let declared = Some(declared);
        let id = self.dispatcher(recv_ty, name, declared, params, ret, advances_iterator);
        let mut lowered = vec![this];
        lowered.extend(rest.into_iter().flatten());
        Ok(self.sequenced_call(e, prelude, id, lowered))
    }

    fn hoisted(&mut self, values: Vec<Expr>, prelude: &mut Vec<Expr>) -> Vec<Expr> {
        if prelude.is_empty() {
            return values;
        }
        let mut lets = Vec::new();
        let reads = (values.into_iter())
            .map(|value| {
                let (ty, span) = (value.ty.clone(), value.span);
                let at = self.local(ty.clone());
                lets.push(expr(Ty::Void, span, ExprKind::Let(at, Box::new(value))));
                expr(ty, span, ExprKind::Local(at))
            })
            .collect();
        prelude.splice(0..0, lets);
        reads
    }

    fn ordering(
        &mut self,
        e: &'a ast::Expr,
        prelude: Vec<Expr>,
        name: String,
        values: Vec<Expr>,
    ) -> ExprKind {
        let (ordering, span) = (self.ty(e.id), e.span);
        let cmp = expr(Ty::Int, span, ExprKind::External(name, values));
        let (bind, read) = self.subject(cmp);
        let pick = |tag| expr(ordering.clone(), span, ExprKind::Variant(tag, Vec::new()));
        let zero = expr(Ty::Int, span, ExprKind::Int(0));
        let is_eq = expr(
            Ty::Bool,
            span,
            binary(BinOp::Eq, read.clone(), zero.clone()),
        );
        let is_lt = expr(Ty::Bool, span, binary(BinOp::Lt, read, zero));
        let rest = ExprKind::If(Box::new(is_eq), Box::new(pick(1)), Some(Box::new(pick(2))));
        let rest = expr(ordering.clone(), span, rest);
        let chain = ExprKind::If(Box::new(is_lt), Box::new(pick(0)), Some(Box::new(rest)));
        let mut items = prelude;
        items.extend([bind, expr(ordering, span, chain)]);
        ExprKind::Seq(items)
    }

    fn compare_op(&mut self, op: BinOp, l: Expr, r: Expr, span: Span) -> Lowered<ExprKind> {
        let ordering = Ty::Named(ORDERING.to_string(), Vec::new());
        let id = match &l.ty {
            Ty::Named(n, _) if self.interfaces.contains_key(n.as_str()) => {
                let params = vec![Some(r.ty.clone())];
                self.dispatcher(&l.ty, "compare", None, params, ordering.clone(), false)
            }
            ty => self.method_instance(&ty.clone(), "compare", span)?,
        };
        let call = expr(
            ordering,
            span,
            ExprKind::Call(id, vec![Arg::Value(l), Arg::Value(r)]),
        );
        let (bind, read) = self.subject(call);
        let tag = if matches!(op, BinOp::Lt | BinOp::Ge) {
            0
        } else {
            2
        };
        let mut test = expr(Ty::Bool, span, ExprKind::IsVariant(Box::new(read), tag));
        if matches!(op, BinOp::Le | BinOp::Ge) {
            test = expr(
                Ty::Bool,
                span,
                ExprKind::Unary(ast::UnOp::Not, Box::new(test)),
            );
        }
        Ok(ExprKind::Seq(vec![bind, test]))
    }

    fn const_read(&mut self, key: &str, span: Span) -> Lowered<Expr> {
        let (id, value) = match self.getters.get(key) {
            Some(&getter) => getter,
            None => {
                let Some(&decl) = self.consts.get(key) else {
                    return unsupported(span);
                };
                let mut ty = self.info.types[&decl.id].clone();
                if let Some(c) = self.info.coercions.get(&decl.id) {
                    if c.to_float {
                        ty = Ty::Float;
                    }
                    if let Some(target) = &c.to_interface {
                        ty = target.clone();
                    }
                    for _ in 0..c.wraps {
                        ty = Ty::maybe(ty);
                    }
                }
                let ty = self.supported(&settled(ty), span)?;
                let id = self.ids.len() + 1;
                self.ids.insert(format!("const {key}"), id);
                self.globals.extend([ty, Ty::Int]);
                let getter = (id, self.globals.len() - 2);
                self.getters.insert(key.to_string(), getter);
                self.const_queue.push(key.to_string());
                getter
            }
        };
        let ty = self.globals[value].clone();
        Ok(expr(ty, span, ExprKind::Call(id, Vec::new())))
    }

    fn const_getter(&mut self, key: &str) -> Lowered<(FuncId, Func)> {
        let (id, value) = self.getters[key];
        let (ty, state) = (self.globals[value].clone(), value + 1);
        let decl = self.consts[key];
        let span = decl.span;
        (self.type_args, self.this, self.ret) = (HashMap::new(), None, ty.clone());
        self.scopes.push(HashMap::new());
        self.in_main = true;
        let computed = self.expr(decl)?;
        self.in_main = false;
        let global = |g| expr(Ty::Int, span, ExprKind::Global(g));
        let set = |g, value| expr(Ty::Void, span, ExprKind::SetGlobal(g, Box::new(value)));
        let int = |n| expr(Ty::Int, span, ExprKind::Int(n));
        let is = |n| expr(Ty::Bool, span, binary(BinOp::Eq, global(state), int(n)));
        let read = expr(ty.clone(), span, ExprKind::Global(value));
        let done = expr(
            Ty::Never,
            span,
            ExprKind::Return(Some(Box::new(read.clone()))),
        );
        let none = expr(Ty::maybe(Ty::Str), span, ExprKind::None);
        let cycle = expr(
            Ty::Never,
            span,
            ExprKind::Panic(Panic::ConstCycle, Box::new(none)),
        );
        let body = vec![
            expr(
                Ty::Void,
                span,
                ExprKind::If(Box::new(is(2)), Box::new(done), None),
            ),
            expr(
                Ty::Void,
                span,
                ExprKind::If(Box::new(is(1)), Box::new(cycle), None),
            ),
            set(state, int(1)),
            set(value, computed),
            set(state, int(2)),
            read,
        ];
        let func = Func {
            name: format!("const {key}"),
            params: 0,
            refs: Vec::new(),
            locals: std::mem::take(&mut self.locals),
            body: expr(ty.clone(), span, ExprKind::Block(body)),
            ret: ty,
            captures: None,
        };
        Ok((id, func))
    }

    fn decoded_ty(&mut self, ty: &Ty, span: Span) -> Lowered<Ty> {
        let error = Ty::Named(SHAPE_ERROR.to_string(), Vec::new());
        self.supported(
            &Ty::Named(RESULT.to_string(), vec![ty.clone(), error]),
            span,
        )
    }

    fn decode_call(&mut self, ty: &Ty, given: Expr, path: Expr) -> Lowered<Expr> {
        let span = given.span;
        let key = format!("decode {}", Show(ty));
        let id = match self.ids.get(&key) {
            Some(&id) => id,
            None => {
                let id = self.ids.len() + 1;
                self.ids.insert(key, id);
                self.decode_queue.push((id, ty.clone()));
                id
            }
        };
        let result = self.decoded_ty(ty, span)?;
        let args = vec![Arg::Value(given), Arg::Value(path)];
        Ok(expr(result, span, ExprKind::Call(id, args)))
    }

    fn decode_child(&mut self, ty: &Ty, given: Expr, path: Expr, ret: &Ty) -> Lowered<Expr> {
        let span = given.span;
        let result = self.decode_call(ty, given, path)?;
        let (bind, read) = self.subject(result);
        let failed = expr(
            Ty::Bool,
            span,
            ExprKind::IsVariant(Box::new(read.clone()), 1),
        );
        let error = Ty::Named(SHAPE_ERROR.to_string(), Vec::new());
        let error = expr(
            error,
            span,
            ExprKind::VariantField(Box::new(read.clone()), 1, 0),
        );
        let pass = expr(ret.clone(), span, ExprKind::Variant(1, vec![error]));
        let pass = expr(Ty::Never, span, ExprKind::Return(Some(Box::new(pass))));
        let check = expr(
            Ty::Void,
            span,
            ExprKind::If(Box::new(failed), Box::new(pass), None),
        );
        let value = expr(
            ty.clone(),
            span,
            ExprKind::VariantField(Box::new(read), 0, 0),
        );
        Ok(expr(
            ty.clone(),
            span,
            ExprKind::Seq(vec![bind, check, value]),
        ))
    }

    fn child_path(&self, path: &Expr, name: Expr) -> Expr {
        let span = path.span;
        let empty = expr(
            Ty::Bool,
            span,
            binary(BinOp::Eq, path.clone(), str_expr("", span)),
        );
        let joined = concat(vec![path.clone(), str_expr(".", span), name.clone()], span);
        let kind = ExprKind::If(Box::new(empty), Box::new(name), Some(Box::new(joined)));
        expr(Ty::Str, span, kind)
    }

    fn decoder(&mut self, ty: &Ty) -> Lowered<Func> {
        let span = Span::default();
        let dyn_ty = Ty::Named(DYN.to_string(), Vec::new());
        let given_ty = Ty::maybe(dyn_ty.clone());
        let ret = self.decoded_ty(ty, span)?;
        (self.type_args, self.this, self.ret) = (HashMap::new(), None, ret.clone());
        self.locals = vec![given_ty.clone(), Ty::Str];
        let given = expr(given_ty, span, ExprKind::Local(0));
        let path = expr(Ty::Str, span, ExprKind::Local(1));
        let ok = |v: Expr| expr(ret.clone(), span, ExprKind::Variant(0, vec![v]));
        let error = Ty::Named(SHAPE_ERROR.to_string(), Vec::new());
        let shape = vec![path.clone(), str_expr(&Show(ty).to_string(), span)];
        let shape = expr(error, span, ExprKind::Record(shape));
        let err = expr(ret.clone(), span, ExprKind::Variant(1, vec![shape]));
        let present = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(given.clone())));
        let d = expr(dyn_ty, span, ExprKind::Unwrap(Box::new(given)));
        let body = match ty {
            Ty::Maybe(inner) => {
                let value = self.decode_child(inner, some(d), path, &ret)?;
                let none = expr(ty.clone(), span, ExprKind::None);
                let kind = ExprKind::If(
                    Box::new(present),
                    Box::new(self.spilled(ok(some(value)))),
                    Some(Box::new(ok(none))),
                );
                expr(ret.clone(), span, kind)
            }
            _ => {
                let (tag, decoded) = self.decode_present(ty, d.clone(), &path, &ret, &err)?;
                let fits = match tag {
                    Some(tag) => {
                        let is = expr(Ty::Bool, span, ExprKind::IsVariant(Box::new(d), tag));
                        expr(Ty::Bool, span, binary(BinOp::And, present, is))
                    }
                    None => present,
                };
                let kind = ExprKind::If(Box::new(fits), Box::new(decoded), Some(Box::new(err)));
                expr(ret.clone(), span, kind)
            }
        };
        Ok(Func {
            name: format!("decode {}", Show(ty)),
            params: 2,
            refs: Vec::new(),
            locals: std::mem::take(&mut self.locals),
            body: expr(ret.clone(), span, ExprKind::Block(vec![body])),
            ret,
            captures: None,
        })
    }

    fn decode_present(
        &mut self,
        ty: &Ty,
        d: Expr,
        path: &Expr,
        ret: &Ty,
        err: &Expr,
    ) -> Lowered<(Option<usize>, Expr)> {
        let span = d.span;
        let given_ty = Ty::maybe(d.ty.clone());
        let ok = |v: Expr| expr(ret.clone(), span, ExprKind::Variant(0, vec![v]));
        let field = |tag, field_ty: Ty| {
            expr(
                field_ty,
                span,
                ExprKind::VariantField(Box::new(d.clone()), tag, 0),
            )
        };
        let items_ty = Ty::List(Box::new(given_ty.clone()));
        let object_ty = Ty::Named(MAP.to_string(), vec![Ty::Str, given_ty.clone()]);
        let fallback = |fits: Expr, value: Expr| {
            let kind = ExprKind::If(Box::new(fits), Box::new(value), Some(Box::new(err.clone())));
            expr(ret.clone(), span, kind)
        };
        Ok(match ty {
            _ if is_dyn(ty) => (None, ok(d)),
            Ty::Int => (Some(1), ok(field(1, Ty::Int))),
            Ty::Bool => (Some(0), ok(field(0, Ty::Bool))),
            Ty::Str => (Some(3), ok(field(3, Ty::Str))),
            Ty::Float => {
                let is_int = expr(Ty::Bool, span, ExprKind::IsVariant(Box::new(d.clone()), 1));
                let is_float = expr(Ty::Bool, span, ExprKind::IsVariant(Box::new(d.clone()), 2));
                let value = ExprKind::If(
                    Box::new(is_int.clone()),
                    Box::new(to_float(field(1, Ty::Int))),
                    Some(Box::new(field(2, Ty::Float))),
                );
                let value = ok(expr(Ty::Float, span, value));
                let fits = expr(Ty::Bool, span, binary(BinOp::Or, is_int, is_float));
                (None, fallback(fits, value))
            }
            Ty::List(elem) => {
                let items = field(4, items_ty);
                let list = self.decode_items(items, elem, path, ret, ListOp::Push, ty)?;
                (Some(4), self.spilled(ok(list)))
            }
            Ty::Named(n, args) if n == SET => {
                let items = field(4, items_ty);
                let set = self.decode_items(items, &args[0], path, ret, ListOp::Add, ty)?;
                (Some(4), self.spilled(ok(set)))
            }
            Ty::Record(names, fields) if names.is_empty() => {
                let (bind, items) = self.subject(field(4, items_ty));
                let mut values = Vec::new();
                for (i, f) in fields.iter().enumerate() {
                    let at = expr(Ty::Int, span, ExprKind::Int(i as i64));
                    let item = ExprKind::Index(Box::new(items.clone()), Box::new(at));
                    let item = expr(given_ty.clone(), span, item);
                    let at = concat(vec![path.clone(), str_expr(&format!("[{i}]"), span)], span);
                    values.push(self.decode_child(f, item, at, ret)?);
                }
                let length = expr(Ty::Int, span, ExprKind::Length(Box::new(items)));
                let n = expr(Ty::Int, span, ExprKind::Int(fields.len() as i64));
                let fits = expr(Ty::Bool, span, binary(BinOp::Eq, length, n));
                let record = self.spilled(expr(ty.clone(), span, ExprKind::Record(values)));
                let record = self.spilled(ok(record));
                let checked = fallback(fits, record);
                (
                    Some(4),
                    expr(ret.clone(), span, ExprKind::Seq(vec![bind, checked])),
                )
            }
            Ty::Record(names, fields) => {
                let mut values = Vec::new();
                for (name, f) in names.iter().zip(fields) {
                    let at = self.child_path(path, str_expr(name, span));
                    let given = self.dyn_get(d.clone(), str_expr(name, span), &given_ty);
                    let given = expr(given_ty.clone(), span, given);
                    values.push(self.decode_child(f, given, at, ret)?);
                }
                let record = self.spilled(expr(ty.clone(), span, ExprKind::Record(values)));
                (Some(5), self.spilled(ok(record)))
            }
            Ty::Named(n, args) if n == MAP && args[0] == Ty::Str => {
                let list = entries(field(5, object_ty)).expect("a map");
                let entry = list_elem(&list.ty).expect("a list").clone();
                let var = self.local(entry.clone());
                let read = || expr(entry.clone(), span, ExprKind::Local(var));
                let key = expr(Ty::Str, span, ExprKind::Field(Box::new(read()), 0));
                let given = expr(given_ty.clone(), span, ExprKind::Field(Box::new(read()), 1));
                let at = self.child_path(path, key.clone());
                let value = self.decode_child(&args[1], given, at, ret)?;
                let (at, place, items) = self.collection(ty, span);
                let put = ExprKind::ListOp(ListOp::Put, place, vec![key, value]);
                let body = Box::new(self.spilled(expr(Ty::Void, span, put)));
                let each = ExprKind::ForList {
                    var,
                    list: Box::new(list),
                    body,
                };
                let map = self.collection_done(at, items, vec![expr(Ty::Void, span, each)], span);
                (Some(5), self.spilled(ok(map)))
            }
            Ty::Named(n, _) if self.enums.contains_key(n) => {
                (None, self.decode_variant(ty, d, path, ret, err)?)
            }
            Ty::Named(n, args) if self.class_decls.contains_key(n.as_str()) => {
                let decl = self.class_decls[n.as_str()];
                let map = type_map(&self.classes[n].params, args);
                let mut values = Vec::new();
                for (i, param) in decl.fields.iter().enumerate() {
                    let f = self.classes[n].fields[i].1.substitute(&map);
                    let f = match param.is_shared {
                        true => elem_of_box(&f),
                        false => f,
                    };
                    let key = str_expr(&i.to_string(), span);
                    let by_index = expr(
                        given_ty.clone(),
                        span,
                        self.dyn_get(d.clone(), key, &given_ty),
                    );
                    let key = str_expr(&param.name, span);
                    let by_name = expr(
                        given_ty.clone(),
                        span,
                        self.dyn_get(d.clone(), key, &given_ty),
                    );
                    let given = ExprKind::Coalesce(Box::new(by_index), Box::new(by_name));
                    let (bind, given) = self.subject(expr(given_ty.clone(), span, given));
                    let at = self.child_path(path, str_expr(&param.name, span));
                    let decoded = self.decode_child(&f, given.clone(), at, ret)?;
                    let value = match &param.default {
                        Some(default) => {
                            let default = self.default(default, &map)?;
                            let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(given)));
                            let kind = ExprKind::If(
                                Box::new(is_some),
                                Box::new(decoded),
                                Some(Box::new(default)),
                            );
                            expr(f.clone(), span, kind)
                        }
                        None => decoded,
                    };
                    let value = expr(f.clone(), span, ExprKind::Seq(vec![bind, value]));
                    values.push(match param.is_shared {
                        true => self.boxed_cell(value),
                        false => value,
                    });
                }
                let record = self.spilled(expr(ty.clone(), span, ExprKind::Record(values)));
                let record = ok(self.initialized(record, decl, span)?);
                (Some(5), self.spilled(record))
            }
            _ => (Some(usize::MAX), err.clone()),
        })
    }

    fn decode_variant(
        &mut self,
        ty: &Ty,
        d: Expr,
        path: &Expr,
        ret: &Ty,
        err: &Expr,
    ) -> Lowered<Expr> {
        let span = d.span;
        let Ty::Named(enum_name, _) = ty else {
            unreachable!("an enum is named");
        };
        let short = enum_name
            .rsplit('.')
            .next()
            .unwrap_or(enum_name)
            .to_string();
        let given_ty = Ty::maybe(d.ty.clone());
        let fail = || {
            expr(
                Ty::Never,
                span,
                ExprKind::Return(Some(Box::new(err.clone()))),
            )
        };
        let when = |test: Expr, then: Expr| {
            expr(
                Ty::Void,
                span,
                ExprKind::If(Box::new(test), Box::new(then), None),
            )
        };
        let is = |tag| {
            expr(
                Ty::Bool,
                span,
                ExprKind::IsVariant(Box::new(d.clone()), tag),
            )
        };
        let (name, has_fields) = (self.local(Ty::Str), self.local(Ty::Bool));
        let set = |local, value| expr(Ty::Void, span, ExprKind::SetLocal(local, Box::new(value)));
        let tag_field = self.dyn_get(d.clone(), str_expr("type", span), &given_ty);
        let (tag_bind, tag_field) = self.subject(expr(given_ty.clone(), span, tag_field));
        let tag_value = expr(
            d.ty.clone(),
            span,
            ExprKind::Unwrap(Box::new(tag_field.clone())),
        );
        let tag_is_text = vec![
            tag_bind,
            expr(Ty::Bool, span, ExprKind::IsSome(Box::new(tag_field))),
        ];
        let tag_is_text = expr(Ty::Bool, span, ExprKind::Seq(tag_is_text));
        let text_tag = ExprKind::IsVariant(Box::new(tag_value.clone()), 3);
        let tag_is_text = binary(BinOp::And, tag_is_text, expr(Ty::Bool, span, text_tag));
        let from_object = vec![
            set(
                name,
                expr(
                    Ty::Str,
                    span,
                    ExprKind::VariantField(Box::new(tag_value), 3, 0),
                ),
            ),
            set(has_fields, expr(Ty::Bool, span, ExprKind::Bool(true))),
        ];
        let from_object = expr(Ty::Void, span, ExprKind::Block(from_object));
        let object = expr(
            Ty::Bool,
            span,
            binary(BinOp::And, is(5), expr(Ty::Bool, span, tag_is_text)),
        );
        let from_object = ExprKind::If(
            Box::new(object),
            Box::new(from_object),
            Some(Box::new(fail())),
        );
        let from_text = vec![
            set(
                name,
                expr(
                    Ty::Str,
                    span,
                    ExprKind::VariantField(Box::new(d.clone()), 3, 0),
                ),
            ),
            set(has_fields, expr(Ty::Bool, span, ExprKind::Bool(false))),
        ];
        let from_text = expr(Ty::Void, span, ExprKind::Block(from_text));
        let named = ExprKind::If(
            Box::new(is(3)),
            Box::new(from_text),
            Some(Box::new(expr(Ty::Void, span, from_object))),
        );
        let mut body = vec![
            expr(Ty::Void, span, ExprKind::Declare(name)),
            expr(Ty::Void, span, ExprKind::Declare(has_fields)),
            expr(Ty::Void, span, named),
        ];
        let variants: Vec<(String, Vec<String>)> = (self.enums[enum_name].variants.iter())
            .map(|v| {
                (
                    v.name.clone(),
                    v.fields.iter().map(|(n, _)| n.clone()).collect(),
                )
            })
            .collect();
        for (tag, (vname, names)) in variants.into_iter().enumerate() {
            let read_name = expr(Ty::Str, span, ExprKind::Local(name));
            let args = vec![read_name, str_expr(&short, span), str_expr(&vname, span)];
            let matched = expr(
                Ty::Bool,
                span,
                ExprKind::External("tag_is".to_string(), args),
            );
            let mut then = Vec::new();
            if !names.is_empty() {
                let read = expr(Ty::Bool, span, ExprKind::Local(has_fields));
                let missing = expr(
                    Ty::Bool,
                    span,
                    ExprKind::Unary(ast::UnOp::Not, Box::new(read)),
                );
                then.push(when(missing, fail()));
            }
            let mut values = Vec::new();
            for (i, (n, f)) in names.iter().zip(self.variant_fields(ty, tag)).enumerate() {
                let key = if n.is_empty() {
                    i.to_string()
                } else {
                    n.clone()
                };
                let given = self.dyn_get(d.clone(), str_expr(&key, span), &given_ty);
                let given = expr(given_ty.clone(), span, given);
                let at = self.child_path(path, str_expr(&key, span));
                values.push(self.decode_child(&f, given, at, ret)?);
            }
            let variant = self.spilled(expr(ty.clone(), span, ExprKind::Variant(tag, values)));
            let done = self.spilled(expr(ret.clone(), span, ExprKind::Variant(0, vec![variant])));
            then.push(expr(
                Ty::Never,
                span,
                ExprKind::Return(Some(Box::new(done))),
            ));
            body.push(when(matched, expr(Ty::Void, span, ExprKind::Block(then))));
        }
        body.push(err.clone());
        Ok(expr(ret.clone(), span, ExprKind::Block(body)))
    }

    fn decode_items(
        &mut self,
        items: Expr,
        elem: &Ty,
        path: &Expr,
        ret: &Ty,
        op: ListOp,
        ty: &Ty,
    ) -> Lowered<Expr> {
        let span = items.span;
        let given_ty = list_elem(&items.ty).expect("a list").clone();
        let (bind, items) = self.subject(items);
        let i = self.local(Ty::Int);
        let index = expr(Ty::Int, span, ExprKind::Local(i));
        let item = ExprKind::Index(Box::new(items.clone()), Box::new(index.clone()));
        let item = expr(given_ty, span, item);
        let parts = vec![
            path.clone(),
            str_expr("[", span),
            self.text(index)?,
            str_expr("]", span),
        ];
        let value = self.decode_child(elem, item, concat(parts, span), ret)?;
        let (at, place, mut out) = self.collection(ty, span);
        let add = expr(Ty::Void, span, ExprKind::ListOp(op, place, vec![value]));
        let length = expr(Ty::Int, span, ExprKind::Length(Box::new(items)));
        let each = ExprKind::ForRange {
            var: i,
            start: Box::new(expr(Ty::Int, span, ExprKind::Int(0))),
            end: Box::new(length),
            inclusive: Box::new(expr(Ty::Bool, span, ExprKind::Bool(false))),
            body: Box::new(add),
        };
        out.insert(0, bind);
        Ok(self.collection_done(at, out, vec![expr(Ty::Void, span, each)], span))
    }

    fn dyn_maybe(&mut self, v: Expr, dyn_ty: &Ty) -> Lowered<Expr> {
        let span = v.span;
        let Ty::Maybe(inner) = v.ty.clone() else {
            return Ok(some(self.dyn_value(v, dyn_ty)?));
        };
        let (bind, read) = self.subject(v);
        let value = expr(*inner, span, ExprKind::Unwrap(Box::new(read.clone())));
        let value = some(self.dyn_value(value, dyn_ty)?);
        let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(read)));
        let test = expr(Ty::Bool, span, ExprKind::Seq(vec![bind, is_some]));
        let none = expr(value.ty.clone(), span, ExprKind::None);
        let kind = ExprKind::If(Box::new(test), Box::new(value), Some(Box::new(none)));
        Ok(expr(Ty::maybe(dyn_ty.clone()), span, kind))
    }

    fn dyn_value(&mut self, v: Expr, dyn_ty: &Ty) -> Lowered<Expr> {
        let span = v.span;
        let wrap = |tag, v: Expr| expr(dyn_ty.clone(), span, ExprKind::Variant(tag, vec![v]));
        let tag = match &v.ty {
            Ty::Bool => 0,
            Ty::Int => 1,
            Ty::Float => 2,
            Ty::Str => 3,
            _ if is_dyn(&v.ty) => return Ok(v),
            Ty::List(_) => return self.dyn_list(v, dyn_ty),
            Ty::Named(n, _) if n == SET => return self.dyn_list(v, dyn_ty),
            Ty::Named(n, args) if n == MAP => {
                let key = args[0].clone();
                let list = entries(v).expect("a map");
                let entry = list_elem(&list.ty).expect("a list").clone();
                let Ty::Record(_, kv) = &entry else {
                    unreachable!("map entries are pairs");
                };
                let value_ty = kv[1].clone();
                let var = self.local(entry.clone());
                let read = || expr(entry.clone(), span, ExprKind::Local(var));
                let k = expr(key, span, ExprKind::Field(Box::new(read()), 0));
                let k = self.text(k)?;
                let value = expr(value_ty, span, ExprKind::Field(Box::new(read()), 1));
                let value = self.dyn_maybe(value, dyn_ty)?;
                let (at, place, items) = self.collection(
                    &Ty::Named(MAP.to_string(), vec![Ty::Str, value.ty.clone()]),
                    span,
                );
                let put = ExprKind::ListOp(ListOp::Put, place, vec![k, value]);
                let body = Box::new(expr(Ty::Void, span, put));
                let each = ExprKind::ForList {
                    var,
                    list: Box::new(list),
                    body,
                };
                let object =
                    self.collection_done(at, items, vec![expr(Ty::Void, span, each)], span);
                return Ok(wrap(5, object));
            }
            Ty::Record(names, fields) if names.is_empty() => {
                let fields = fields.clone();
                let (bind, read) = self.subject(v);
                let mut items = Vec::new();
                for (i, f) in fields.into_iter().enumerate() {
                    let field = expr(f, span, ExprKind::Field(Box::new(read.clone()), i));
                    items.push(self.dyn_maybe(field, dyn_ty)?);
                }
                let list = expr(
                    Ty::List(Box::new(Ty::maybe(dyn_ty.clone()))),
                    span,
                    ExprKind::List(items),
                );
                return Ok(expr(
                    dyn_ty.clone(),
                    span,
                    ExprKind::Seq(vec![bind, wrap(4, list)]),
                ));
            }
            Ty::Record(names, fields) => {
                let named: Vec<(String, Ty)> =
                    names.iter().cloned().zip(fields.iter().cloned()).collect();
                let (bind, read) = self.subject(v);
                let object = self.dyn_object(&read, named, None, dyn_ty)?;
                return Ok(expr(
                    dyn_ty.clone(),
                    span,
                    ExprKind::Seq(vec![bind, object]),
                ));
            }
            Ty::Named(name, _) if self.enums.contains_key(name) => {
                let e = &self.enums[name];
                let variants: Vec<(String, Vec<String>)> = (e.variants.iter())
                    .map(|v| {
                        (
                            v.name.clone(),
                            v.fields.iter().map(|(n, _)| n.clone()).collect(),
                        )
                    })
                    .collect();
                let ty = v.ty.clone();
                let (bind, read) = self.subject(v);
                let mut chain = expr(dyn_ty.clone(), span, ExprKind::Unreachable);
                for (tag, (vname, names)) in variants.into_iter().enumerate().rev() {
                    let built = match names.is_empty() {
                        true => wrap(3, str_expr(&vname, span)),
                        false => {
                            let field_tys = self.variant_fields(&ty, tag);
                            let mut named = Vec::new();
                            for (i, (n, f)) in names.iter().zip(field_tys).enumerate() {
                                let key = if n.is_empty() {
                                    i.to_string()
                                } else {
                                    n.clone()
                                };
                                named.push((key, f));
                            }
                            let variant = (tag, vname);
                            self.dyn_object(&read, named, Some(variant), dyn_ty)?
                        }
                    };
                    let is = expr(
                        Ty::Bool,
                        span,
                        ExprKind::IsVariant(Box::new(read.clone()), tag),
                    );
                    chain = expr(
                        dyn_ty.clone(),
                        span,
                        ExprKind::If(Box::new(is), Box::new(built), Some(Box::new(chain))),
                    );
                }
                return Ok(expr(dyn_ty.clone(), span, ExprKind::Seq(vec![bind, chain])));
            }
            Ty::Named(name, args) if self.classes.contains_key(name) => {
                let class = &self.classes[name];
                let map = type_map(&class.params, args);
                let named: Vec<(String, Ty)> = (class.fields.iter())
                    .map(|(n, f)| (n.clone(), f.substitute(&map)))
                    .collect();
                let (bind, read) = self.subject(v);
                let object = self.dyn_object(&read, named, None, dyn_ty)?;
                return Ok(expr(
                    dyn_ty.clone(),
                    span,
                    ExprKind::Seq(vec![bind, object]),
                ));
            }
            _ => return unsupported(span),
        };
        Ok(wrap(tag, v))
    }

    fn dyn_list(&mut self, v: Expr, dyn_ty: &Ty) -> Lowered<Expr> {
        let span = v.span;
        let list = match entry_of(&v.ty) {
            Some(_) => entries(v).expect("a map or set"),
            None => v,
        };
        let elem = list_elem(&list.ty).expect("a list").clone();
        let var = self.local(elem.clone());
        let item = self.dyn_maybe(expr(elem, span, ExprKind::Local(var)), dyn_ty)?;
        let (at, place, items) = self.collection(&Ty::List(Box::new(item.ty.clone())), span);
        let push = ExprKind::ListOp(ListOp::Push, place, vec![item]);
        let body = Box::new(expr(Ty::Void, span, push));
        let each = ExprKind::ForList {
            var,
            list: Box::new(list),
            body,
        };
        let list = self.collection_done(at, items, vec![expr(Ty::Void, span, each)], span);
        Ok(expr(dyn_ty.clone(), span, ExprKind::Variant(4, vec![list])))
    }

    fn dyn_object(
        &mut self,
        read: &Expr,
        fields: Vec<(String, Ty)>,
        variant: Option<(usize, String)>,
        dyn_ty: &Ty,
    ) -> Lowered<Expr> {
        let span = read.span;
        let map = Ty::Named(MAP.to_string(), vec![Ty::Str, Ty::maybe(dyn_ty.clone())]);
        let (at, place, items) = self.collection(&map, span);
        let mut puts = Vec::new();
        if let Some((_, name)) = &variant {
            let tag = expr(
                dyn_ty.clone(),
                span,
                ExprKind::Variant(3, vec![str_expr(name, span)]),
            );
            let args = vec![str_expr("type", span), some(tag)];
            puts.push(expr(
                Ty::Void,
                span,
                ExprKind::ListOp(ListOp::Put, place.clone(), args),
            ));
        }
        for (i, (name, ty)) in fields.into_iter().enumerate() {
            let kind = match &variant {
                Some((tag, _)) => ExprKind::VariantField(Box::new(read.clone()), *tag, i),
                None => ExprKind::Field(Box::new(read.clone()), i),
            };
            let field = uncell(expr(ty, span, kind));
            let maybe = matches!(field.ty, Ty::Maybe(_));
            let value = self.dyn_maybe(field, dyn_ty)?;
            let (bind, value) = self.subject(value);
            let args = vec![str_expr(&name, span), value.clone()];
            let put = expr(
                Ty::Void,
                span,
                ExprKind::ListOp(ListOp::Put, place.clone(), args),
            );
            let put = match maybe {
                true => {
                    let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(value)));
                    expr(
                        Ty::Void,
                        span,
                        ExprKind::If(Box::new(is_some), Box::new(put), None),
                    )
                }
                false => put,
            };
            puts.push(expr(Ty::Void, span, ExprKind::Seq(vec![bind, put])));
        }
        let object = self.collection_done(at, items, puts, span);
        Ok(expr(
            dyn_ty.clone(),
            span,
            ExprKind::Variant(5, vec![object]),
        ))
    }

    fn collection(&mut self, ty: &Ty, span: Span) -> (LocalId, Place, Vec<Expr>) {
        let at = self.local(ty.clone());
        let empty = expr(ty.clone(), span, ExprKind::Empty);
        let items = vec![expr(Ty::Void, span, ExprKind::Let(at, Box::new(empty)))];
        (at, self.root_place(Root::Local(at)), items)
    }

    fn collection_done(
        &self,
        at: LocalId,
        mut items: Vec<Expr>,
        fill: Vec<Expr>,
        span: Span,
    ) -> Expr {
        let ty = self.locals[at].clone();
        items.extend(fill);
        items.push(expr(ty.clone(), span, ExprKind::Local(at)));
        expr(ty, span, ExprKind::Seq(items))
    }

    fn dyn_get(&mut self, d: Expr, key: Expr, ty: &Ty) -> ExprKind {
        let span = d.span;
        let (tag, container) = match key.ty {
            Ty::Int => (4, Ty::List(Box::new(ty.clone()))),
            _ => (5, Ty::Named(MAP.to_string(), vec![Ty::Str, ty.clone()])),
        };
        let (bind, read) = self.subject(d);
        let field = ExprKind::VariantField(Box::new(read.clone()), tag, 0);
        let container = expr(container, span, field);
        let found = Ty::maybe(ty.clone());
        let found = expr(
            found,
            span,
            ExprKind::Index(Box::new(container), Box::new(key)),
        );
        let (found_bind, found) = self.subject(found);
        let none = || expr(ty.clone(), span, ExprKind::None);
        let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(found.clone())));
        let unwrap = expr(ty.clone(), span, ExprKind::Unwrap(Box::new(found)));
        let flat = ExprKind::If(Box::new(is_some), Box::new(unwrap), Some(Box::new(none())));
        let flat = vec![found_bind, expr(ty.clone(), span, flat)];
        let flat = expr(ty.clone(), span, ExprKind::Seq(flat));
        let is_tag = expr(Ty::Bool, span, ExprKind::IsVariant(Box::new(read), tag));
        let test = expr(Ty::Bool, span, ExprKind::Seq(vec![bind, is_tag]));
        ExprKind::If(Box::new(test), Box::new(flat), Some(Box::new(none())))
    }

    fn filled(&mut self, ty: &Ty, span: Span, fill: impl FnOnce(Place) -> Vec<Expr>) -> ExprKind {
        let (at, place, items) = self.collection(ty, span);
        self.collection_done(at, items, fill(place), span).kind
    }

    fn recv_value(&mut self, recv: &'a ast::Expr) -> Lowered<Expr> {
        if self.info.types.contains_key(&recv.id) {
            return self.expr(recv);
        }
        let place = self.place(recv)?;
        Ok(self.read_place(place, recv.span))
    }

    fn builtin(
        &mut self,
        e: &'a ast::Expr,
        recv: &'a ast::Expr,
        recv_ty: &Ty,
        name: &str,
        args: &'a [ast::Arg],
        decl: Option<&'a FuncDecl>,
    ) -> Lowered<ExprKind> {
        let collection = entry_of(recv_ty).is_some();
        Ok(match (recv_ty, name, list_op(name)) {
            (Ty::Range, "bounds", _) => retyped(deref(self.recv_value(recv)?), self.ty(e.id)).kind,
            (_, "length", _) if collection => {
                ExprKind::Length(Box::new(deref(self.recv_value(recv)?)))
            }
            (_, "contains", _) if collection => {
                let recv = deref(self.recv_value(recv)?);
                let key = self.values(args, e.span)?.remove(0);
                ExprKind::Contains(Box::new(recv), Box::new(key))
            }
            (_, "keys" | "values", _) if collection => {
                let span = e.span;
                let list = entries(deref(self.recv_value(recv)?)).expect("a map");
                let entry = list_elem(&list.ty).expect("a list").clone();
                let Ty::Record(_, kv) = &entry else {
                    unreachable!("map entries are pairs");
                };
                let i = (name == "values") as usize;
                let field_ty = kv[i].clone();
                let var = self.local(entry.clone());
                let read = expr(entry, span, ExprKind::Local(var));
                let field = expr(field_ty, span, ExprKind::Field(Box::new(read), i));
                let ty = self.ty(e.id);
                self.filled(&ty, span, |place| {
                    let push = ExprKind::ListOp(ListOp::Push, place, vec![field]);
                    let body = Box::new(expr(Ty::Void, span, push));
                    let list = Box::new(list);
                    vec![expr(Ty::Void, span, ExprKind::ForList { var, list, body })]
                })
            }
            (_, "remove" | "add", _) if collection => {
                let op = if name == "add" {
                    ListOp::Add
                } else {
                    ListOp::Remove
                };
                let (prelude, place) = self.hoisted_place(recv)?;
                let place = deref_place(place);
                let values = self.values(args, e.span)?;
                let ty = self.ty(e.id);
                sequenced(
                    prelude,
                    expr(ty, e.span, ExprKind::ListOp(op, place, values)),
                )
            }
            (Ty::List(_), "length", _) if args.is_empty() => {
                ExprKind::Length(Box::new(deref(self.recv_value(recv)?)))
            }
            (Ty::List(_), _, Some(op)) => {
                let (prelude, place) = self.hoisted_place(recv)?;
                let place = deref_place(place);
                let values = self.values(args, e.span)?;
                let ty = self.ty(e.id);
                sequenced(
                    prelude,
                    expr(ty, e.span, ExprKind::ListOp(op, place, values)),
                )
            }
            (ty, "orPanic", _) if is_result(ty) => {
                let Some(decl) = decl else {
                    return unsupported(e.span);
                };
                let recv = deref(self.recv_value(recv)?);
                let Some(Arg::Value(reason)) = self
                    .args(
                        self.params_of(decl, &HashMap::new()),
                        args,
                        &HashMap::new(),
                        e.span,
                    )?
                    .1
                    .pop()
                else {
                    return unsupported(e.span);
                };
                let span = e.span;
                let (bind, read) = self.subject(recv);
                let (why, why_read) = self.subject(reason);
                let err = self.variant_field(read.clone(), 1, 0);
                let err = self.text(err)?;
                let given = expr(Ty::Str, span, ExprKind::Unwrap(Box::new(why_read.clone())));
                let joined = concat(vec![given, str_expr(": ", span), err.clone()], span);
                let has_reason = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(why_read)));
                let text = expr(
                    Ty::Str,
                    span,
                    ExprKind::If(Box::new(has_reason), Box::new(joined), Some(Box::new(err))),
                );
                let stop = expr(
                    Ty::Never,
                    span,
                    ExprKind::Panic(Panic::OrPanicOnErr, Box::new(text)),
                );
                let failed = expr(
                    Ty::Bool,
                    span,
                    ExprKind::IsVariant(Box::new(read.clone()), 1),
                );
                let check = expr(
                    Ty::Void,
                    span,
                    ExprKind::If(Box::new(failed), Box::new(stop), None),
                );
                let ok = self.variant_field(read, 0, 0);
                ExprKind::Seq(vec![bind, why, check, ok])
            }
            (Ty::Maybe(inner), "orPanic", _) => {
                let Some(decl) = decl else {
                    return unsupported(e.span);
                };
                let map = HashMap::from([("T".to_string(), (**inner).clone())]);
                let recv = deref(self.recv_value(recv)?);
                let params = self.params_of(decl, &map);
                let Some(Arg::Value(reason)) = self.args(params, args, &map, e.span)?.1.pop()
                else {
                    return unsupported(e.span);
                };
                ExprKind::OrPanic(Box::new(recv), Box::new(reason))
            }
            (_, _, _) => match decl {
                Some(decl) => {
                    let map = match recv_ty {
                        Ty::List(elem) | Ty::Maybe(elem) => {
                            HashMap::from([("T".to_string(), (**elem).clone())])
                        }
                        _ => HashMap::new(),
                    };
                    let recv = deref(self.recv_value(recv)?);
                    return self.external(e, decl, vec![recv], args, &map);
                }
                None => return unsupported(e.span),
            },
        })
    }

    fn external(
        &mut self,
        e: &'a ast::Expr,
        decl: &'a FuncDecl,
        values: Vec<Expr>,
        args: &'a [ast::Arg],
        type_args: &HashMap<String, Ty>,
    ) -> Lowered<ExprKind> {
        let span = e.span;
        let params = self.params_of(decl, type_args);
        let (mut prelude, args) = self.args(params, args, type_args, span)?;
        let mut values = self.hoisted(values, &mut prelude);
        for arg in args {
            match arg {
                Arg::Value(v) => values.push(v),
                Arg::Ref(_) => return unsupported(span),
            }
        }
        let name = external_name(decl);
        if name.ends_with("_compare") {
            return Ok(self.ordering(e, prelude, name, values));
        }
        let call = expr(self.ty(e.id), span, ExprKind::External(name, values));
        Ok(sequenced(prelude, call))
    }

    fn variant(
        &mut self,
        ty: &Ty,
        name: &str,
        args: &'a [ast::Arg],
        span: Span,
    ) -> Lowered<ExprKind> {
        let Ty::Named(enum_name, _) = ty else {
            return unsupported(span);
        };
        let Some(e) = self.enums.get(enum_name) else {
            return unsupported(span);
        };
        let tag = (e.variants.iter().position(|v| v.name == name)).expect("a variant of its enum");
        let names: Vec<String> = e.variants[tag]
            .fields
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        let mut fields: Vec<Option<Expr>> = vec![None; names.len()];
        for (k, arg) in args.iter().enumerate() {
            let i = match &arg.name {
                Some(n) => names.iter().position(|f| f == n),
                None => Some(k),
            };
            match i {
                Some(i) if i < fields.len() => fields[i] = Some(self.expr(&arg.value)?),
                _ => return unsupported(span),
            }
        }
        let Some(fields) = fields.into_iter().collect::<Option<Vec<Expr>>>() else {
            return unsupported(span);
        };
        Ok(ExprKind::Variant(tag, fields))
    }

    fn variant_fields(&self, ty: &Ty, tag: usize) -> Vec<Ty> {
        let Ty::Named(name, args) = ty else {
            unreachable!("an enum is named");
        };
        let e = &self.enums[name];
        let map = type_map(&e.params, args);
        (e.variants[tag].fields.iter())
            .map(|(_, f)| f.substitute(&map))
            .collect()
    }

    fn variant_field(&self, subject: Expr, tag: usize, i: usize) -> Expr {
        let ty = self.variant_fields(&subject.ty, tag)[i].clone();
        let span = subject.span;
        expr(ty, span, ExprKind::VariantField(Box::new(subject), tag, i))
    }

    fn tag_of(&self, ty: &Ty, name: &str) -> Option<usize> {
        let Ty::Named(enum_name, _) = ty else {
            return None;
        };
        let e = self.enums.get(enum_name)?;
        e.variants.iter().position(|v| v.name == name)
    }

    fn subject(&mut self, value: Expr) -> (Expr, Expr) {
        let at = self.local(value.ty.clone());
        let (ty, span) = (value.ty.clone(), value.span);
        let bind = expr(Ty::Void, span, ExprKind::Bind(at, Box::new(value)));
        let bind = expr(
            Ty::Bool,
            span,
            ExprKind::Seq(vec![bind, expr(Ty::Bool, span, ExprKind::Bool(true))]),
        );
        (bind, expr(ty, span, ExprKind::Local(at)))
    }

    fn unwrap_or_return(&mut self, value: Expr, span: Span) -> Lowered<Expr> {
        let result = is_result(&value.ty);
        if !result && !matches!(value.ty, Ty::Maybe(_)) {
            return unsupported(span);
        }
        let (bind, read) = self.subject(value);
        let (failed, unwrapped) = match result {
            true => (
                ExprKind::IsVariant(Box::new(read.clone()), 1),
                self.variant_field(read.clone(), 0, 0),
            ),
            false => {
                let some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(read.clone())));
                let inner = elem_of_maybe(&read.ty);
                (
                    ExprKind::Unary(ast::UnOp::Not, Box::new(some)),
                    expr(inner, span, ExprKind::Unwrap(Box::new(read.clone()))),
                )
            }
        };
        let exit = match (self.in_main, result) {
            (true, true) => {
                let err = self.variant_field(read, 1, 0);
                ExprKind::Stop(Some(Box::new(self.text(err)?)))
            }
            (true, false) => ExprKind::Stop(None),
            (false, true) => {
                let err = self.variant_field(read, 1, 0);
                let passed = expr(self.ret.clone(), span, ExprKind::Variant(1, vec![err]));
                ExprKind::Return(Some(Box::new(passed)))
            }
            (false, false) => {
                let none = expr(self.ret.clone(), span, ExprKind::None);
                ExprKind::Return(Some(Box::new(none)))
            }
        };
        let exit = expr(Ty::Never, span, self.written_back(0, exit, span));
        let check = ExprKind::If(Box::new(expr(Ty::Bool, span, failed)), Box::new(exit), None);
        let ty = unwrapped.ty.clone();
        Ok(expr(
            ty,
            span,
            ExprKind::Seq(vec![bind, expr(Ty::Void, span, check), unwrapped]),
        ))
    }

    fn match_arms(
        &mut self,
        subject: &'a ast::Expr,
        arms: &'a [ast::Arm],
        ty: &Ty,
        span: Span,
    ) -> Lowered<ExprKind> {
        let subject = self.expr(subject)?;
        let (bind, read) = self.subject(subject);
        let mut chain = expr(Ty::Never, span, ExprKind::Unreachable);
        for arm in arms.iter().rev() {
            self.scopes.push(HashMap::new());
            let lowered = self.arm(arm, read.clone());
            self.scopes.pop();
            let (conds, body) = lowered?;
            chain = match conds.is_empty() {
                true => body,
                false => {
                    let test = Box::new(all(conds, span));
                    expr(
                        ty.clone(),
                        span,
                        ExprKind::If(test, Box::new(body), Some(Box::new(chain))),
                    )
                }
            };
        }
        Ok(ExprKind::Seq(vec![bind, chain]))
    }

    fn arm(&mut self, arm: &'a ast::Arm, subject: Expr) -> Lowered<(Vec<Expr>, Expr)> {
        let mut conds = Vec::new();
        self.pattern(&arm.pattern, subject, &mut conds)?;
        if let Some(guard) = &arm.guard {
            conds.push(self.expr(guard)?);
        }
        Ok((conds, self.expr(&arm.body)?))
    }

    fn pattern(
        &mut self,
        pat: &'a ast::Pattern,
        subject: Expr,
        conds: &mut Vec<Expr>,
    ) -> Lowered<()> {
        let span = pat.span;
        let test = |kind| expr(Ty::Bool, span, kind);
        match &pat.kind {
            PatternKind::Wildcard => {}
            PatternKind::Name(name) if self.info.variant_patterns.contains(&pat.id) => {
                let kind = match &subject.ty {
                    Ty::Maybe(_) => {
                        let some = test(ExprKind::IsSome(Box::new(subject)));
                        ExprKind::Unary(ast::UnOp::Not, Box::new(some))
                    }
                    ty => match self.tag_of(ty, name.as_str()) {
                        Some(tag) => ExprKind::IsVariant(Box::new(subject), tag),
                        None => return unsupported(span),
                    },
                };
                conds.push(test(kind));
            }
            PatternKind::Name(name) => {
                let bind = match self.declare(name, subject.ty.clone()) {
                    Root::Local(at) => ExprKind::Bind(at, Box::new(subject)),
                    Root::Global(at) => ExprKind::SetGlobal(at, Box::new(subject)),
                };
                let bind = expr(Ty::Void, span, bind);
                conds.push(test(ExprKind::Seq(vec![bind, test(ExprKind::Bool(true))])));
            }
            PatternKind::Literal(lit) => {
                let lit = self.expr(lit)?;
                conds.push(test(binary(BinOp::Eq, subject, lit)));
            }
            PatternKind::Range(lo, hi, inclusive) => {
                let (lo, hi) = (self.expr(lo)?, self.expr(hi)?);
                let upper = if *inclusive { BinOp::Le } else { BinOp::Lt };
                conds.push(test(binary(BinOp::Ge, subject.clone(), lo)));
                conds.push(test(binary(upper, subject, hi)));
            }
            PatternKind::Variant(_, name, args) => match subject.ty.clone() {
                Ty::Maybe(inner) if name == "Some" => {
                    conds.push(test(ExprKind::IsSome(Box::new(subject.clone()))));
                    let inner = expr(*inner, span, ExprKind::Unwrap(Box::new(subject)));
                    self.pattern(&args[0], inner, conds)?;
                }
                ty if self.tag_of(&ty, name.as_str()).is_some() => {
                    let tag = self.tag_of(&ty, name.as_str()).expect("a variant");
                    conds.push(test(ExprKind::IsVariant(Box::new(subject.clone()), tag)));
                    for (i, arg) in args.iter().enumerate() {
                        let field = self.variant_field(subject.clone(), tag, i);
                        self.pattern(arg, field, conds)?;
                    }
                }
                ty @ Ty::Named(..) if self.class_fields(&ty).is_some() => {
                    self.fields_pattern(args, subject, conds)?;
                }
                _ => return unsupported(span),
            },
            PatternKind::Record(items) => self.fields_pattern(items, subject, conds)?,
            PatternKind::List(items) => self.list_pattern(items, subject, conds)?,
            PatternKind::Or(alternatives) => {
                let mut any = Vec::new();
                let before = self.scopes.last().cloned().unwrap_or_default();
                let mut first: Option<Vec<(&'a str, LocalId)>> = None;
                for alt in alternatives {
                    let mut alt_conds = Vec::new();
                    self.pattern(alt, subject.clone(), &mut alt_conds)?;
                    let scope = self.scopes.last_mut().expect("a scope");
                    let mut bound: Vec<(&'a str, LocalId)> = (scope.iter())
                        .filter(|(name, root)| before.get(*name) != Some(root))
                        .filter_map(|(name, root)| match root {
                            Root::Local(l) => Some((*name, *l)),
                            Root::Global(_) => None,
                        })
                        .collect();
                    bound.sort();
                    match &first {
                        None => first = Some(bound),
                        Some(first) => {
                            for ((name, to), (_, from)) in first.iter().zip(&bound) {
                                let ty = self.locals[*from].clone();
                                let read = expr(ty, span, ExprKind::Local(*from));
                                let bind =
                                    expr(Ty::Void, span, ExprKind::Bind(*to, Box::new(read)));
                                alt_conds.push(test(ExprKind::Seq(vec![
                                    bind,
                                    test(ExprKind::Bool(true)),
                                ])));
                                (self.scopes.last_mut().expect("a scope"))
                                    .insert(name, Root::Local(*to));
                            }
                        }
                    }
                    any.push(all(alt_conds, span));
                }
                let first = any.remove(0);
                let either = any.into_iter().fold(first, |acc, alt| {
                    test(ExprKind::Binary(BinOp::Or, Box::new(acc), Box::new(alt)))
                });
                conds.push(either);
            }
            PatternKind::Rest(_) => return unsupported(span),
        }
        Ok(())
    }

    fn class_fields(&self, ty: &Ty) -> Option<Vec<Ty>> {
        match ty {
            Ty::Record(_, fields) => Some(fields.clone()),
            Ty::Named(name, args) => {
                let class = self.classes.get(name)?;
                let map = type_map(&class.params, args);
                Some(
                    class
                        .fields
                        .iter()
                        .map(|(_, f)| f.substitute(&map))
                        .collect(),
                )
            }
            _ => None,
        }
    }

    fn fields_pattern(
        &mut self,
        items: &'a [ast::Pattern],
        subject: Expr,
        conds: &mut Vec<Expr>,
    ) -> Lowered<()> {
        let Some(fields) = self.class_fields(&subject.ty) else {
            return unsupported(subject.span);
        };
        let rest = match &subject.ty {
            Ty::Named(name, _) => (self.class_decls.get(name.as_str()))
                .and_then(|decl| decl.fields.iter().position(|f| f.is_rest)),
            _ => None,
        };
        let fixed = rest.unwrap_or(fields.len());
        if items.len() < fixed || (rest.is_none() && items.len() != fields.len()) {
            return unsupported(subject.span);
        }
        let field = |i: usize, ty: Ty| {
            let span = subject.span;
            uncell(expr(
                ty,
                span,
                ExprKind::Field(Box::new(subject.clone()), i),
            ))
        };
        for (i, (item, ty)) in items.iter().zip(&fields).take(fixed).enumerate() {
            self.pattern(item, field(i, ty.clone()), conds)?;
        }
        if let Some(r) = rest {
            self.list_pattern(&items[r..], field(r, fields[r].clone()), conds)?;
        }
        Ok(())
    }

    fn list_pattern(
        &mut self,
        items: &'a [ast::Pattern],
        subject: Expr,
        conds: &mut Vec<Expr>,
    ) -> Lowered<()> {
        let span = subject.span;
        let Some(elem) = list_elem(&subject.ty).cloned() else {
            return unsupported(span);
        };
        let rest = items
            .iter()
            .position(|p| matches!(p.kind, PatternKind::Rest(_)));
        let before = rest.unwrap_or(items.len());
        let after = rest.map_or(0, |k| items.len() - k - 1);
        let int = |n: usize| expr(Ty::Int, span, ExprKind::Int(n as i64));
        let length = expr(Ty::Int, span, ExprKind::Length(Box::new(subject.clone())));
        let op = if rest.is_some() { BinOp::Ge } else { BinOp::Eq };
        conds.push(expr(
            Ty::Bool,
            span,
            binary(op, length.clone(), int(before + after)),
        ));
        for (i, item) in items.iter().enumerate() {
            let index = match rest {
                Some(k) if i == k => {
                    let PatternKind::Rest(name) = &item.kind else {
                        unreachable!("the rest pattern");
                    };
                    if name != "_" {
                        let slice = ExprKind::Slice(Box::new(subject.clone()), before, after);
                        let slice = expr(subject.ty.clone(), span, slice);
                        let at = self.local(subject.ty.clone());
                        (self.scopes.last_mut().expect("a scope"))
                            .insert(name.as_str(), Root::Local(at));
                        let bind = expr(Ty::Void, span, ExprKind::Bind(at, Box::new(slice)));
                        let yes = expr(Ty::Bool, span, ExprKind::Bool(true));
                        conds.push(expr(Ty::Bool, span, ExprKind::Seq(vec![bind, yes])));
                    }
                    continue;
                }
                Some(_) if i > before => expr(
                    Ty::Int,
                    span,
                    binary(BinOp::Sub, length.clone(), int(items.len() - i)),
                ),
                _ => int(i),
            };
            let item_expr = expr(
                elem.clone(),
                span,
                ExprKind::Index(Box::new(subject.clone()), Box::new(index)),
            );
            self.pattern(item, item_expr, conds)?;
        }
        Ok(())
    }

    fn construct(
        &mut self,
        e: &'a ast::Expr,
        class: &str,
        args: &'a [ast::Arg],
    ) -> Lowered<ExprKind> {
        let ty = self.ty(e.id);
        let Ty::Named(_, type_args) = &ty else {
            return unsupported(e.span);
        };
        let decl = self.class_decls[class];
        let map = type_map(&self.classes[class].params, type_args);
        let mut fields = Vec::new();
        let tys = (self.classes[class].fields.iter())
            .map(|(_, f)| f.substitute(&map))
            .collect();
        let (prelude, args) = self.args((&decl.fields, tys), args, &map, e.span)?;
        for arg in args {
            match arg {
                Arg::Value(v) => fields.push(v),
                Arg::Ref(_) => return unsupported(e.span),
            }
        }
        let record = expr(ty.clone(), e.span, ExprKind::Record(fields));
        Ok(sequenced(prelude, self.initialized(record, decl, e.span)?))
    }

    fn record_copy(&mut self, args: &'a [ast::Arg], ty: &Ty, span: Span) -> Lowered<ExprKind> {
        let Ast::Spread(original) = &args[0].value.kind else {
            unreachable!("a copy starts with a spread");
        };
        let (names, fields, decl): (Vec<String>, Vec<Ty>, _) = match ty {
            Ty::Record(names, fields) => (names.clone(), fields.clone(), None),
            Ty::Named(n, type_args) if self.class_decls.contains_key(n.as_str()) => {
                let class = &self.classes[n];
                let map = type_map(&class.params, type_args);
                let (names, fields) = (class.fields.iter())
                    .map(|(name, f)| (name.clone(), f.substitute(&map)))
                    .unzip();
                (names, fields, Some(self.class_decls[n.as_str()]))
            }
            _ => return unsupported(span),
        };
        let original = self.expr(original)?;
        let (bind, read) = self.subject(original);
        let mut items = vec![bind];
        let mut changed = HashMap::new();
        for arg in &args[1..] {
            let Some(name) = &arg.name else {
                return unsupported(span);
            };
            let i = names.iter().position(|n| n == name).expect("a known field");
            let value = match decl {
                Some(decl) => self.arg_value(&decl.fields[i], &arg.value)?,
                None => self.expr(&arg.value)?,
            };
            let (bind, value) = self.subject(value);
            items.push(bind);
            changed.insert(i, value);
        }
        let values = (fields.into_iter().enumerate())
            .map(|(i, f)| match changed.remove(&i) {
                Some(value) => value,
                None => expr(f, span, ExprKind::Field(Box::new(read.clone()), i)),
            })
            .collect();
        let record = expr(ty.clone(), span, ExprKind::Record(values));
        items.push(match decl {
            Some(decl) => self.initialized(record, decl, span)?,
            None => record,
        });
        Ok(ExprKind::Seq(items))
    }

    fn boxed_as(&mut self, value: Expr, target: &Ty) -> Lowered<Expr> {
        let span = value.span;
        match (value.ty.clone(), target) {
            (ty, _) if ty == *target => Ok(value),
            (Ty::Maybe(own), Ty::Maybe(inner)) => {
                let (bind, read) = self.subject(value);
                let is_some = expr(Ty::Bool, span, ExprKind::IsSome(Box::new(read.clone())));
                let test = expr(Ty::Bool, span, ExprKind::Seq(vec![bind, is_some]));
                let item = expr(*own, span, ExprKind::Unwrap(Box::new(read)));
                let item = some(self.boxed_as(item, inner)?);
                let none = expr(target.clone(), span, ExprKind::None);
                let kind = ExprKind::If(Box::new(test), Box::new(item), Some(Box::new(none)));
                Ok(expr(target.clone(), span, kind))
            }
            (Ty::List(elem), Ty::List(inner)) => {
                let out = self.local(target.clone());
                let var = self.local(*elem.clone());
                let item = expr(*elem, span, ExprKind::Local(var));
                let item = self.boxed_as(item, inner)?;
                let place = self.root_place(Root::Local(out));
                let push = expr(
                    Ty::Void,
                    span,
                    ExprKind::ListOp(ListOp::Push, place, vec![item]),
                );
                let walk = ExprKind::ForList {
                    var,
                    list: Box::new(value),
                    body: Box::new(push),
                };
                let items = vec![
                    expr(
                        Ty::Void,
                        span,
                        ExprKind::Let(
                            out,
                            Box::new(expr(target.clone(), span, ExprKind::List(Vec::new()))),
                        ),
                    ),
                    expr(Ty::Void, span, walk),
                    expr(target.clone(), span, ExprKind::Local(out)),
                ];
                Ok(expr(target.clone(), span, ExprKind::Block(items)))
            }
            (ty, Ty::Named(..)) => {
                let boxed = self.supported(&Ty::Named(BOXED.to_string(), vec![ty]), span)?;
                let record = expr(boxed, span, ExprKind::Record(vec![value]));
                Ok(expr(target.clone(), span, ExprKind::Block(vec![record])))
            }
            _ => unsupported(span),
        }
    }

    fn initialized(&mut self, record: Expr, decl: &'a ClassDecl, span: Span) -> Lowered<Expr> {
        let Some(init) = &decl.init else {
            return Ok(record);
        };
        if !init.params.is_empty() {
            return unsupported(init.span);
        }
        let ty = record.ty.clone();
        let (id, _) = self.func_id(init, init.id, Some(ty.clone()), span)?;
        let this = self.local(ty.clone());
        let place = self.root_place(Root::Local(this));
        let items = vec![
            expr(Ty::Void, span, ExprKind::Let(this, Box::new(record))),
            expr(Ty::Void, span, ExprKind::Call(id, vec![Arg::Ref(place)])),
            expr(ty.clone(), span, ExprKind::Local(this)),
        ];
        Ok(expr(ty, span, ExprKind::Block(items)))
    }

    fn args(
        &mut self,
        (params, tys): (&'a [Param], Vec<Ty>),
        args: &'a [ast::Arg],
        type_args: &HashMap<String, Ty>,
        span: Span,
    ) -> Lowered<(Vec<Expr>, Vec<Arg>)> {
        let (prelude, given) = self.given_args(params, &tys, args, span)?;
        let args = self.with_defaults(given, &[(params, type_args)], &tys, span)?;
        Ok((prelude, args))
    }

    fn given_args(
        &mut self,
        params: &'a [Param],
        tys: &[Ty],
        args: &'a [ast::Arg],
        span: Span,
    ) -> Lowered<(Vec<Expr>, Vec<Option<Arg>>)> {
        let mut prelude = Vec::new();
        let mut flat: Vec<(Option<String>, Given<'a>)> = Vec::new();
        for arg in args {
            let Ast::Spread(inner) = &arg.value.kind else {
                flat.push((arg.name.clone(), Given::Ast(&arg.value)));
                continue;
            };
            let value = self.expr(inner)?;
            let Ty::Record(names, fields) = value.ty.clone() else {
                return unsupported(span);
            };
            let at = self.local(value.ty.clone());
            let record = expr(value.ty.clone(), value.span, ExprKind::Local(at));
            prelude.push(expr(
                Ty::Void,
                value.span,
                ExprKind::Let(at, Box::new(value)),
            ));
            for (i, f) in fields.into_iter().enumerate() {
                let field = expr(f, record.span, ExprKind::Field(Box::new(record.clone()), i));
                flat.push((names.get(i).cloned(), Given::Value(field)));
            }
        }
        let mut given: Vec<Option<Given<'a>>> = params.iter().map(|_| None).collect();
        let mut rest = Vec::new();
        let mut order = Vec::new();
        let rest_at = params.iter().position(|p| p.is_rest);
        let mut positional =
            (0..params.len()).filter(|&i| !params[i].is_private && !params[i].is_rest);
        for (name, value) in flat {
            let i = match &name {
                Some(name) => params.iter().position(|p| p.name == *name),
                None => positional.next().or(rest_at),
            };
            match i {
                Some(i) if params[i].is_rest => rest.push(value),
                Some(i) => {
                    given[i] = Some(value);
                    order.push(i);
                }
                None => return unsupported(span),
            }
        }
        let mut early: Vec<Option<Arg>> = vec![None; params.len()];
        let in_order = order.iter().copied().eq(0..order.len());
        if !in_order {
            for i in order {
                let value = given[i].take().expect("a given argument");
                let value = match self.given_arg(&params[i], value)? {
                    Arg::Value(value) => value,
                    Arg::Ref(mut place) => {
                        prelude.append(&mut self.place_lets);
                        for (step, _) in &mut place.steps {
                            if let Step::Index(index) = step {
                                let at = self.local(Ty::Int);
                                let read = expr(Ty::Int, index.span, ExprKind::Local(at));
                                let index = std::mem::replace(index, read);
                                prelude.push(expr(
                                    Ty::Void,
                                    index.span,
                                    ExprKind::Let(at, Box::new(index)),
                                ));
                            }
                        }
                        early[i] = Some(Arg::Ref(place));
                        continue;
                    }
                };
                let at = self.local(value.ty.clone());
                let read = expr(value.ty.clone(), value.span, ExprKind::Local(at));
                early[i] = Some(Arg::Value(read));
                prelude.push(expr(
                    Ty::Void,
                    value.span,
                    ExprKind::Let(at, Box::new(value)),
                ));
            }
        }
        let mut lowered: Vec<Option<Arg>> = Vec::new();
        for ((param, value), early) in params.iter().zip(given).zip(early) {
            let arg = match (value, early) {
                (_, Some(early)) => Some(early),
                (Some(value), None) => {
                    let arg = self.given_arg(param, value)?;
                    let mut lets = std::mem::take(&mut self.place_lets);
                    if !lets.is_empty() {
                        let before: Vec<&mut Expr> = (lowered.iter_mut().flatten())
                            .filter_map(|arg| match arg {
                                Arg::Value(v) => Some(v),
                                Arg::Ref(_) => None,
                            })
                            .collect();
                        let values = before.iter().map(|v| (**v).clone()).collect();
                        let reads = self.hoisted(values, &mut lets);
                        for (value, read) in before.into_iter().zip(reads) {
                            *value = read;
                        }
                        prelude.extend(lets);
                    }
                    Some(arg)
                }
                (None, _) if param.is_rest && !rest.is_empty() => {
                    let ty = tys[lowered.len()].clone();
                    let mut values = Vec::new();
                    for value in std::mem::take(&mut rest) {
                        match self.given_arg(param, value)? {
                            Arg::Value(v) => values.push(v),
                            Arg::Ref(_) => return unsupported(span),
                        }
                    }
                    Some(Arg::Value(expr(ty, span, ExprKind::List(values))))
                }
                (None, _) => None,
            };
            lowered.push(arg);
        }
        Ok((prelude, lowered))
    }

    fn params_of(
        &self,
        decl: &'a FuncDecl,
        type_args: &HashMap<String, Ty>,
    ) -> (&'a [Param], Vec<Ty>) {
        let tys = match self.info.types.get(&decl.id) {
            Some(Ty::Func(params, _)) => (params.iter().zip(&decl.params))
                .map(|(ty, p)| match p.is_rest {
                    true => Ty::list(ty.substitute(type_args)),
                    false => ty.substitute(type_args),
                })
                .collect(),
            _ => Vec::new(),
        };
        (&decl.params, tys)
    }

    fn given_arg(&mut self, param: &Param, value: Given<'a>) -> Lowered<Arg> {
        match value {
            Given::Value(v) if param.is_shared => Ok(Arg::Value(self.boxed_cell(v))),
            Given::Value(v) => Ok(Arg::Value(v)),
            Given::Ast(value) if self.info.ref_args.contains_key(&value.id) => {
                Ok(Arg::Ref(self.place(value)?))
            }
            Given::Ast(value) => Ok(Arg::Value(self.arg_value(param, value)?)),
        }
    }

    fn arg_value(&mut self, param: &Param, value: &'a ast::Expr) -> Lowered<Expr> {
        match param.is_shared {
            true => self.cell_value(value),
            false => self.expr(value),
        }
    }

    fn cell_value(&mut self, value: &'a ast::Expr) -> Lowered<Expr> {
        if let Ast::SharedOf(x) = &value.kind {
            let shared = self.cell_of(x)?;
            let ty = cell(elem_of_box(&shared.ty));
            return Ok(retyped(shared, ty));
        }
        if let Ast::Name(name) = &value.kind
            && let Some(root) = self.lookup(name)
            && cell_inner(&self.root_ty(root)).is_some()
        {
            return Ok(self.read(root, value.span));
        }
        let value = self.expr(value)?;
        if let Some(inner) = shared_inner(&value.ty).cloned() {
            return Ok(retyped(value, cell(inner)));
        }
        Ok(self.boxed_cell(value))
    }

    fn boxed_cell(&mut self, value: Expr) -> Expr {
        let ty = cell(value.ty.clone());
        self.stored(&ty, &mut HashSet::new());
        let span = value.span;
        expr(ty, span, ExprKind::Record(vec![value]))
    }

    fn cell_of(&mut self, x: &'a ast::Expr) -> Lowered<Expr> {
        let raw = match &x.kind {
            Ast::Name(name) => match self.lookup(name) {
                Some(root) => self.read(root, x.span),
                None => return unsupported(x.span),
            },
            Ast::Field(base, name) => {
                let base = deref(self.expr(base)?);
                match self.field_index(&base.ty, name) {
                    Some((i, ty)) => expr(ty, x.span, ExprKind::Field(Box::new(base), i)),
                    None => return unsupported(x.span),
                }
            }
            _ => return unsupported(x.span),
        };
        let Some(inner) = cell_inner(&raw.ty).cloned() else {
            return unsupported(x.span);
        };
        let ty = Ty::Named(SHARED.to_string(), vec![inner]);
        self.stored(&ty, &mut HashSet::new());
        Ok(retyped(raw, ty))
    }

    fn default(&mut self, e: &'a ast::Expr, type_args: &HashMap<String, Ty>) -> Lowered<Expr> {
        let outer = vec![self.scopes[0].clone()];
        let scopes = std::mem::replace(&mut self.scopes, outer);
        let type_args = std::mem::replace(&mut self.type_args, type_args.clone());
        let lowered = self.expr(e);
        self.scopes = scopes;
        self.type_args = type_args;
        lowered
    }
}
