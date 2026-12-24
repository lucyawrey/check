use std::collections::{BTreeMap, HashMap};

use check_core::ast::{BinOp, UnOp};
use check_core::checker::{MAP, SET, SHARED};
use check_core::diag::{Code, Diagnostic, Span};
use check_core::ir::{
    Arg, BOXED, CELL, Enum, Expr, ExprKind, Func, ListOp, Place, Program, Root, Step,
};
use check_core::types::{Show, Ty};
use check_runtime::Panic;
use wasm_encoder::{BlockType, InstructionSink, MemArg, MemArgTarget, ValType};

use crate::Module;

type Compiled<T> = Result<T, Diagnostic>;

const STRING_HEADER: i32 = 8;
const BLOCK_HEADER: u32 = 8;
const LIST_HEADER: u32 = 16;
const BOX_SIZE: i32 = 16;
const CLOSURE_HEADER: u32 = 16;

enum Label {
    Plain,
    Break(usize),
    Continue(usize),
}

struct Literal {
    global: u32,
    segment: u32,
}

#[derive(Clone)]
enum Helper {
    Release(Ty),
    Unique(Ty),
    Text(Ty),
    Eq(Ty),
    Drop(usize),
    Hash(Ty),
    KeyEq(Ty),
}

#[derive(Clone, Copy)]
enum Slot {
    Local(u32),
    Global(u32),
    Mem(u32, u32),
}

struct Gen<'p> {
    m: Module,
    program: &'p Program,
    base: u32,
    globals: Vec<u32>,
    literals: BTreeMap<String, Literal>,
    constants: BTreeMap<(String, usize), u32>,
    type_ids: HashMap<String, usize>,
    helpers: HashMap<String, u32>,
    queue: Vec<Helper>,
    body: Vec<u8>,
    locals: Vec<ValType>,
    local_types: &'p [Ty],
    free: Vec<u32>,
    owned_params: Vec<(u32, Ty)>,
    refs: Vec<u32>,
    scopes: Vec<Vec<(u32, Ty)>>,
    labels: Vec<Label>,
}

pub fn compile(program: &Program, runtime: &[u8]) -> Compiled<Vec<u8>> {
    let mut m = Module::new(runtime);
    let base = m.next_func();
    let globals = program
        .globals
        .iter()
        .map(|ty| m.global(slot(ty)))
        .collect();
    let mut g = Gen {
        m,
        program,
        base,
        globals,
        literals: BTreeMap::new(),
        constants: BTreeMap::new(),
        type_ids: (program.types.iter().enumerate())
            .map(|(i, ty)| (Show(ty).to_string(), i + 1))
            .collect(),
        helpers: HashMap::new(),
        queue: Vec::new(),
        body: Vec::new(),
        locals: Vec::new(),
        local_types: &[],
        free: Vec::new(),
        owned_params: Vec::new(),
        refs: Vec::new(),
        scopes: Vec::new(),
        labels: Vec::new(),
    };
    for func in &program.funcs {
        g.func(func)?;
    }
    let mut next = 0;
    while next < g.queue.len() {
        let helper = g.queue[next].clone();
        g.helper(&helper);
        next += 1;
    }
    g.start("_start", base + program.main as u32);
    for (i, &test) in program.tests.iter().enumerate() {
        g.start(&format!("check_test_{i}"), base + test as u32);
    }
    let new_string = g.rt("check_new_string");
    g.m.export_func("check_new_string", new_string);
    let seed_random = g.rt("check_seed_random");
    g.m.export_func("check_seed_random", seed_random);
    Ok(g.m.finish())
}

fn unsupported<T>(span: Span) -> Compiled<T> {
    Err(Diagnostic::error(Code::wasm_unsupported, span))
}

fn is_ptr(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Str
            | Ty::Maybe(_)
            | Ty::List(_)
            | Ty::Record(..)
            | Ty::Named(..)
            | Ty::Range
            | Ty::Func(..)
    )
}

fn boxed(inner: &Ty) -> bool {
    !is_ptr(inner) || matches!(inner, Ty::Maybe(_))
}

fn val(ty: &Ty) -> Option<ValType> {
    match ty {
        Ty::Int => Some(ValType::I64),
        Ty::Float => Some(ValType::F64),
        Ty::Bool | Ty::Char => Some(ValType::I32),
        ty if is_ptr(ty) => Some(ValType::I32),
        _ => None,
    }
}

fn slot(ty: &Ty) -> ValType {
    match ty {
        Ty::Never => ValType::I32,
        _ => val(ty).expect("a variable holds a value"),
    }
}

fn block_type(ty: &Ty) -> BlockType {
    val(ty).map_or(BlockType::Empty, BlockType::Result)
}

fn stride(ty: &Ty) -> u32 {
    match slot(ty) {
        ValType::I32 => 4,
        _ => 8,
    }
}

fn field_offset(i: usize) -> u32 {
    BLOCK_HEADER + 8 * i as u32
}

fn mem(ty: &Ty, offset: u32) -> MemArg {
    MemArg {
        offset: offset.into(),
        align: stride(ty).trailing_zeros(),
        target: MemArgTarget::Memory(0),
        ordering: None,
    }
}

fn capture_offset(i: usize) -> u32 {
    CLOSURE_HEADER + 8 * i as u32
}

fn word(offset: u32) -> MemArg {
    mem(&Ty::Bool, offset)
}

fn entry_of(ty: &Ty) -> Option<Ty> {
    match ty {
        Ty::Named(name, args) if name == MAP => Some(Ty::Record(Vec::new(), args.clone())),
        Ty::Named(name, args) if name == SET => Some(args[0].clone()),
        _ => None,
    }
}

fn as_list(ty: &Ty) -> Option<Ty> {
    entry_of(ty).map(|entry| Ty::List(Box::new(entry)))
}

fn key_of(ty: &Ty) -> Ty {
    match ty {
        Ty::Named(_, args) => args[0].clone(),
        _ => unreachable!("a map or set"),
    }
}

fn elem(ty: &Ty) -> &Ty {
    match ty {
        Ty::List(elem) | Ty::Maybe(elem) => elem,
        _ => unreachable!("a list or maybe"),
    }
}

impl<'p> Gen<'p> {
    fn f(&mut self) -> InstructionSink<'_> {
        InstructionSink::new(&mut self.body)
    }

    fn rt(&self, name: &str) -> u32 {
        self.m.runtime_func(name).expect("the runtime exports it")
    }

    fn call_rt(&mut self, name: &str) {
        let func = self.rt(name);
        self.f().call(func);
    }

    fn traced(&mut self, span: Span, call: impl FnOnce(&mut Self)) {
        if span == Span::default() {
            return call(self);
        }
        self.at(span);
        self.call_rt("check_call_enter");
        call(self);
        self.call_rt("check_call_leave");
    }

    fn at(&mut self, span: Span) {
        self.f().i32_const(span.start as i32);
    }

    fn temp(&mut self, ty: ValType) -> u32 {
        match self
            .free
            .iter()
            .position(|&t| self.locals[t as usize] == ty)
        {
            Some(i) => self.free.swap_remove(i),
            None => {
                self.locals.push(ty);
                (self.locals.len() - 1) as u32
            }
        }
    }

    /// Pushes a copy of list `l`'s items from the start to the end that `bounds` pushes, and releases `l`.
    fn slice(&mut self, l: u32, ty: &Ty, bounds: impl FnOnce(&mut Self)) {
        let elem = elem(ty).clone();
        self.f().local_get(l).i32_const(stride(&elem) as i32);
        bounds(self);
        self.call_rt("check_list_slice");
        let copy = self.set_temp(ty);
        if is_ptr(&elem) {
            self.each_item(copy, |g, i| {
                g.item_addr(copy, i, &elem);
                g.load(&elem, LIST_HEADER);
                g.call_rt("check_retain");
                g.f().drop();
            });
        }
        self.release_local(l, ty);
        self.f().local_get(copy);
        self.free.extend([l, copy]);
    }

    fn set_temp(&mut self, ty: &Ty) -> u32 {
        let t = self.temp(slot(ty));
        self.f().local_set(t);
        t
    }

    fn fields(&self, ty: &Ty) -> Vec<(Option<String>, Ty)> {
        match ty {
            Ty::Record(names, fields) => (fields.iter().enumerate())
                .map(|(i, f)| (names.get(i).cloned(), f.clone()))
                .collect(),
            Ty::Range => vec![(None, Ty::Int), (None, Ty::Int), (None, Ty::Bool)],
            Ty::Named(name, args) => {
                let class = &self.program.classes[name];
                let map = class.params.iter().cloned().zip(args.clone()).collect();
                (class.fields.iter())
                    .map(|(n, f)| (Some(n.clone()), f.substitute(&map)))
                    .collect()
            }
            _ => unreachable!("a record or class"),
        }
    }

    fn enum_of(&self, ty: &Ty) -> Option<&'p Enum> {
        let program = self.program;
        match ty {
            Ty::Named(name, _) => program.enums.get(name),
            _ => None,
        }
    }

    fn variant_fields(&self, ty: &Ty, tag: usize) -> Vec<Ty> {
        let (Some(e), Ty::Named(_, args)) = (self.enum_of(ty), ty) else {
            unreachable!("an enum");
        };
        let map = e.params.iter().cloned().zip(args.clone()).collect();
        (e.variants[tag].fields.iter())
            .map(|(_, f)| f.substitute(&map))
            .collect()
    }

    fn on_tag(&mut self, value: u32, tag: usize, body: impl FnOnce(&mut Self)) {
        self.f().local_get(value).i32_load(word(BLOCK_HEADER));
        self.f()
            .i32_const(tag as i32)
            .i32_eq()
            .if_(BlockType::Empty);
        body(self);
        self.f().end();
    }

    fn implementers(&self, ty: &Ty) -> Option<Vec<Ty>> {
        let Ty::Named(name, _) = ty else {
            return None;
        };
        let ids = self.program.implementers.get(name)?;
        Some(
            ids.iter()
                .map(|&id| self.program.types[id - 1].clone())
                .collect(),
        )
    }

    fn boxed_str(&self, ty: &Ty) -> Option<usize> {
        let boxed = Ty::Named(BOXED.to_string(), vec![Ty::Str]);
        let implemented = self.implementers(ty)?.contains(&boxed);
        let id = self.type_ids.get(&Show(&boxed).to_string())?;
        (implemented && self.user_text(&Ty::Str).is_none()).then_some(*id)
    }

    fn unbox(&mut self, ty: &Ty) -> Ty {
        match ty {
            Ty::Named(name, args) if name == BOXED => {
                self.load(&args[0], field_offset(0));
                args[0].clone()
            }
            ty => ty.clone(),
        }
    }

    fn on_type(&mut self, value: u32, ty: &Ty, body: impl FnOnce(&mut Self)) {
        let id = self.type_ids[&Show(ty).to_string()];
        self.f().local_get(value).i32_load(word(4));
        self.f().i32_const(id as i32).i32_eq().if_(BlockType::Empty);
        body(self);
        self.f().end();
    }

    fn type_id(&mut self, block: u32, ty: &Ty) {
        if let Some(&id) = self.type_ids.get(&Show(ty).to_string()) {
            self.f()
                .local_get(block)
                .i32_const(id as i32)
                .i32_store(word(4));
        }
    }

    fn is_shared(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Named(name, _) if self.program.classes.get(name).is_some_and(|c| c.shared))
    }

    fn helper_func(&mut self, helper: Helper) -> u32 {
        let key = match &helper {
            Helper::Release(ty) => format!("release {}", Show(ty)),
            Helper::Unique(ty) => format!("unique {}", Show(ty)),
            Helper::Text(ty) => format!("text {}", Show(ty)),
            Helper::Eq(ty) => format!("eq {}", Show(ty)),
            Helper::Drop(func) => format!("drop {func}"),
            Helper::Hash(ty) => format!("hash {}", Show(ty)),
            Helper::KeyEq(ty) => format!("key eq {}", Show(ty)),
        };
        if let Some(&func) = self.helpers.get(&key) {
            return func;
        }
        let func = self.base + (self.program.funcs.len() + self.queue.len()) as u32;
        self.helpers.insert(key, func);
        self.queue.push(helper);
        func
    }

    fn call_helper(&mut self, helper: Helper) {
        let func = self.helper_func(helper);
        self.f().call(func);
    }

    fn func(&mut self, func: &'p Func) -> Compiled<()> {
        self.locals = func.locals.iter().map(slot).collect();
        self.local_types = &func.locals;
        self.refs = func.refs.iter().map(|&r| r as u32).collect();
        let env = func.captures.is_some() as usize;
        self.owned_params = (env..func.params)
            .filter(|&i| is_ptr(&func.locals[i]) && !func.refs.contains(&i))
            .map(|i| (i as u32, func.locals[i].clone()))
            .collect();
        self.value_or_discard(&func.body, &func.ret)?;
        self.release_params();
        self.push_refs();
        let mut results: Vec<ValType> = val(&func.ret).into_iter().collect();
        results.extend(func.refs.iter().map(|&r| slot(&func.locals[r])));
        let body = std::mem::take(&mut self.body);
        let (params, locals) = self.locals.split_at(func.params);
        self.m.func(params, &results, locals, &body);
        self.free.clear();
        Ok(())
    }

    fn helper(&mut self, helper: &Helper) {
        let hashed = match helper {
            Helper::Hash(ty) => [slot(ty)],
            _ => [ValType::I32],
        };
        let (params, results): (&[ValType], &[ValType]) = match helper {
            Helper::Release(_) | Helper::Drop(_) => (&[ValType::I32], &[]),
            Helper::Unique(_) | Helper::Text(_) => (&[ValType::I32], &[ValType::I32]),
            Helper::Eq(_) => (&[ValType::I32, ValType::I32], &[ValType::I32]),
            Helper::Hash(_) => (&hashed, &[ValType::I64]),
            Helper::KeyEq(_) => (&[ValType::I64, ValType::I64], &[ValType::I32]),
        };
        self.locals = params.to_vec();
        match helper {
            Helper::Release(ty) => self.release_body(ty),
            Helper::Unique(ty) => self.unique_body(ty),
            Helper::Text(ty) => self.text_body(ty),
            Helper::Eq(ty) => self.eq_body(ty),
            Helper::Drop(func) => self.drop_body(*func),
            Helper::Hash(ty) => self.hash_body(ty),
            Helper::KeyEq(ty) => {
                for p in [0, 1] {
                    self.f().local_get(p);
                    if slot(ty) == ValType::I32 {
                        self.f().i32_wrap_i64();
                    }
                }
                self.eq_value(ty);
            }
        }
        let body = std::mem::take(&mut self.body);
        let (params, locals) = self.locals.split_at(params.len());
        self.m.func(params, results, locals, &body);
        self.free.clear();
    }

    fn each_item(&mut self, list: u32, mut body: impl FnMut(&mut Self, u32)) {
        let i = self.temp(ValType::I64);
        self.f().i64_const(0).local_set(i);
        self.f().block(BlockType::Empty).loop_(BlockType::Empty);
        self.in_range(list, i, false);
        self.f().i32_eqz().br_if(1);
        body(self, i);
        let mut f = self.f();
        f.local_get(i).i64_const(1).i64_add().local_set(i);
        f.br(0).end().end();
        self.free.push(i);
    }

    fn release_body(&mut self, ty: &Ty) {
        let mut f = self.f();
        f.local_get(0)
            .i32_eqz()
            .if_(BlockType::Empty)
            .return_()
            .end();
        f.local_get(0).i32_load(word(0)).i32_const(1).i32_gt_u();
        f.if_(BlockType::Empty);
        f.local_get(0)
            .local_get(0)
            .i32_load(word(0))
            .i32_const(1)
            .i32_sub();
        f.i32_store(word(0)).return_().end();
        let listed = as_list(ty);
        let ty = listed.as_ref().unwrap_or(ty);
        match ty {
            ty if self.implementers(ty).is_some() => {
                for c in self.implementers(ty).expect("an interface") {
                    self.on_type(0, &c, |g| {
                        g.f().local_get(0);
                        g.release(&c);
                        g.f().return_();
                    });
                }
            }
            Ty::Func(..) => {
                let drop_type = self.m.func_type(&[ValType::I32], &[]);
                let table = self.m.slot_table();
                let mut f = self.f();
                f.local_get(0).local_get(0).i32_load(word(8));
                f.call_indirect(table, drop_type);
            }
            Ty::List(elem) => {
                if is_ptr(elem) {
                    self.each_item(0, |g, i| {
                        g.item_addr(0, i, elem);
                        g.load(elem, LIST_HEADER);
                        g.release(elem);
                    });
                }
                self.f().local_get(0);
                self.call_rt("check_index_free");
                self.f().local_get(0).i32_const(stride(elem) as i32);
                self.call_rt("check_list_free");
            }
            Ty::Maybe(inner) => {
                if is_ptr(inner) {
                    self.f().local_get(0);
                    self.load(inner, BLOCK_HEADER);
                    self.release(inner);
                }
                self.f().local_get(0).i32_const(BOX_SIZE);
                self.call_rt("check_free");
            }
            ty if self.enum_of(ty).is_some() => {
                let count = self.enum_of(ty).expect("an enum").variants.len();
                for tag in 0..count {
                    let fields = self.variant_fields(ty, tag);
                    self.on_tag(0, tag, |g| {
                        for (i, field) in fields.iter().enumerate() {
                            if is_ptr(field) {
                                g.f().local_get(0);
                                g.load(field, field_offset(i + 1));
                                g.release(field);
                            }
                        }
                        g.f()
                            .local_get(0)
                            .i32_const(field_offset(fields.len() + 1) as i32);
                        g.call_rt("check_free");
                        g.f().return_();
                    });
                }
            }
            _ => {
                let fields = self.fields(ty);
                for (i, (_, field)) in fields.iter().enumerate() {
                    if is_ptr(field) {
                        self.f().local_get(0);
                        self.load(field, field_offset(i));
                        self.release(field);
                    }
                }
                self.f()
                    .local_get(0)
                    .i32_const(field_offset(fields.len()) as i32);
                self.call_rt("check_free");
            }
        }
    }

    fn drop_body(&mut self, func: usize) {
        let captures = self.program.funcs[func]
            .captures
            .clone()
            .unwrap_or_default();
        for (i, capture) in captures.iter().enumerate() {
            if is_ptr(capture) {
                self.f().local_get(0);
                self.load(capture, capture_offset(i));
                self.release(capture);
            }
        }
        self.f().local_get(0).i32_load(word(12));
        self.call_rt("check_release");
        self.f()
            .local_get(0)
            .i32_const(capture_offset(captures.len()) as i32);
        self.call_rt("check_free");
    }

    fn unique_body(&mut self, ty: &Ty) {
        let mut f = self.f();
        f.local_get(0).i32_load(word(0)).i32_const(1).i32_eq();
        f.if_(BlockType::Empty).local_get(0).return_().end();
        let copy = self.temp(ValType::I32);
        let listed = as_list(ty);
        match listed.as_ref().unwrap_or(ty) {
            Ty::List(elem) => {
                self.f().local_get(0).i32_const(stride(elem) as i32);
                self.call_rt("check_list_copy");
                self.f().local_set(copy);
                self.f().local_get(0).local_get(copy);
                self.call_rt("check_index_copy");
                if is_ptr(elem) {
                    self.each_item(copy, |g, i| {
                        g.item_addr(copy, i, elem);
                        g.load(elem, LIST_HEADER);
                        g.call_rt("check_retain");
                        g.f().drop();
                    });
                }
            }
            _ => {
                let fields = self.fields(ty);
                self.f()
                    .local_get(0)
                    .i32_const(field_offset(fields.len()) as i32);
                self.call_rt("check_copy");
                self.f().local_set(copy);
                for (i, (_, field)) in fields.iter().enumerate() {
                    if is_ptr(field) {
                        self.f().local_get(copy);
                        self.load(field, field_offset(i));
                        self.call_rt("check_retain");
                        self.f().drop();
                    }
                }
            }
        }
        self.f().local_get(copy);
    }

    fn append(&mut self, acc: u32) {
        let piece = self.set_temp(&Ty::Str);
        self.f().local_get(acc).local_get(piece);
        self.borrowing_rt("check_concat", &[Ty::Str, Ty::Str]);
        self.f().local_set(acc);
        self.free.push(piece);
    }

    fn append_text(&mut self, acc: u32, text: &str) {
        self.literal(text);
        self.append(acc);
    }

    fn text_body(&mut self, ty: &Ty) {
        let acc = self.temp(ValType::I32);
        if let Some(&func) = self.program.to_string.get(&Show(ty).to_string()) {
            self.f().local_get(0);
            self.call_rt("check_retain");
            let func = self.base + func as u32;
            self.f().call(func);
            return;
        }
        match ty {
            Ty::Named(name, args) if name == MAP || name == SET => {
                let entry = entry_of(ty).expect("a map or set");
                let open = if name == SET { "Set([" } else { "[" };
                self.literal(open);
                self.f().local_set(acc);
                self.each_item(0, |g, i| {
                    g.f().local_get(i).i64_eqz().i32_eqz().if_(BlockType::Empty);
                    g.append_text(acc, ", ");
                    g.f().end();
                    g.item_addr(0, i, &entry);
                    g.load(&entry, LIST_HEADER);
                    if name == SET {
                        g.text_code(&entry);
                        g.append(acc);
                        return;
                    }
                    let e = g.set_temp(&entry);
                    for (at, part) in args.iter().enumerate() {
                        if at == 1 {
                            g.append_text(acc, " = ");
                        }
                        g.f().local_get(e);
                        g.load(part, field_offset(at));
                        g.text_code(part);
                        g.append(acc);
                    }
                    g.free.push(e);
                });
                match name == SET {
                    true => self.append_text(acc, "])"),
                    false => {
                        self.len(0);
                        self.f().i32_eqz().if_(BlockType::Empty);
                        self.append_text(acc, "=");
                        self.f().end();
                        self.append_text(acc, "]");
                    }
                }
            }
            ty if self.implementers(ty).is_some() => {
                for c in self.implementers(ty).expect("an interface") {
                    self.on_type(0, &c, |g| {
                        g.f().local_get(0);
                        let c = g.unbox(&c);
                        g.text_code(&c);
                        g.f().return_();
                    });
                }
                self.f().unreachable();
                return;
            }
            Ty::Range => {
                self.f().local_get(0);
                self.load(&Ty::Int, field_offset(0));
                self.call_rt("check_int_text");
                self.f().local_set(acc).local_get(0);
                self.load(&Ty::Bool, field_offset(2));
                self.f().if_(BlockType::Empty);
                self.append_text(acc, "..=");
                self.f().else_();
                self.append_text(acc, "..");
                self.f().end().local_get(0);
                self.load(&Ty::Int, field_offset(1));
                self.call_rt("check_int_text");
                self.append(acc);
            }
            Ty::Func(..) => {
                self.f().local_get(0).i32_load(word(12));
                self.call_rt("check_retain");
                return;
            }
            Ty::Maybe(inner) => {
                self.f().local_get(0).i32_eqz().if_(BlockType::Empty);
                self.literal("None");
                self.f().return_().end();
                self.literal("Some(");
                self.f().local_set(acc).local_get(0);
                if boxed(inner) {
                    self.load(inner, BLOCK_HEADER);
                }
                self.text_code(inner);
                self.append(acc);
                self.append_text(acc, ")");
            }
            Ty::List(elem) => {
                self.literal("[");
                self.f().local_set(acc);
                self.each_item(0, |g, i| {
                    g.f().local_get(i).i64_eqz().i32_eqz().if_(BlockType::Empty);
                    g.append_text(acc, ", ");
                    g.f().end();
                    g.item_addr(0, i, elem);
                    g.load(elem, LIST_HEADER);
                    g.text_code(elem);
                    g.append(acc);
                });
                self.append_text(acc, "]");
            }
            Ty::Named(name, args) if name == CELL => {
                let inner = &args[0];
                self.f().local_get(0);
                self.load(inner, BLOCK_HEADER);
                self.text_code(inner);
                return;
            }
            ty if self.enum_of(ty).is_some() => {
                let e = self.enum_of(ty).expect("an enum");
                for (tag, variant) in e.variants.iter().enumerate() {
                    let fields = self.variant_fields(ty, tag);
                    self.on_tag(0, tag, |g| {
                        if fields.is_empty() {
                            g.literal(&variant.name);
                            g.f().return_();
                            return;
                        }
                        g.literal(&format!("{}(", variant.name));
                        g.f().local_set(acc);
                        for (i, field) in fields.iter().enumerate() {
                            let sep = if i > 0 { ", " } else { "" };
                            let label = match variant.fields[i].0.as_str() {
                                "" => sep.to_string(),
                                n => format!("{sep}{n} = "),
                            };
                            if !label.is_empty() {
                                g.append_text(acc, &label);
                            }
                            g.f().local_get(0);
                            g.load(field, field_offset(i + 1));
                            g.text_code(field);
                            g.append(acc);
                        }
                        g.append_text(acc, ")");
                        g.f().local_get(acc).return_();
                    });
                }
                self.f().unreachable();
                return;
            }
            _ => {
                let name = match ty {
                    Ty::Named(name, _) => name.as_str(),
                    _ => "",
                };
                let labelled = name != SHARED;
                let guarded = labelled && self.is_shared(ty);
                if guarded {
                    self.f().local_get(0);
                    self.call_rt("check_printing");
                    self.f().if_(BlockType::Empty);
                    self.literal("...");
                    self.f().return_().end();
                }
                self.literal(&format!("{name}("));
                self.f().local_set(acc);
                for (i, (field_name, field)) in self.fields(ty).iter().enumerate() {
                    let sep = if i > 0 { ", " } else { "" };
                    let label = match field_name {
                        Some(n) if labelled => format!("{sep}{n} = "),
                        _ => sep.to_string(),
                    };
                    if !label.is_empty() {
                        self.append_text(acc, &label);
                    }
                    self.f().local_get(0);
                    self.load(field, field_offset(i));
                    self.text_code(field);
                    self.append(acc);
                }
                self.append_text(acc, ")");
                if guarded {
                    self.call_rt("check_printed");
                }
            }
        }
        self.f().local_get(acc);
    }

    fn eq_body(&mut self, ty: &Ty) {
        let unequal = |g: &mut Self| {
            g.f()
                .i32_eqz()
                .if_(BlockType::Empty)
                .i32_const(0)
                .return_()
                .end();
        };
        let identity_equal = match ty {
            Ty::Named(name, _) => name == MAP || name == SET,
            ty => matches!(ty, Ty::List(_) | Ty::Maybe(_) | Ty::Str | Ty::Func(..)),
        };
        if identity_equal {
            let mut f = self.f();
            f.local_get(0).local_get(1).i32_eq();
            f.if_(BlockType::Empty).i32_const(1).return_().end();
        }
        match ty {
            ty if self.implementers(ty).is_some() => {
                let mut f = self.f();
                f.local_get(0)
                    .i32_load(word(4))
                    .local_get(1)
                    .i32_load(word(4));
                f.i32_ne()
                    .if_(BlockType::Empty)
                    .i32_const(0)
                    .return_()
                    .end();
                for c in self.implementers(ty).expect("an interface") {
                    self.on_type(0, &c, |g| {
                        g.f().local_get(0);
                        g.unbox(&c);
                        g.f().local_get(1);
                        let c = g.unbox(&c);
                        g.eq_value(&c);
                        g.f().return_();
                    });
                }
                self.f().unreachable();
                return;
            }
            Ty::Func(..) => {
                self.f().i32_const(0);
                return;
            }
            Ty::Named(name, args) if name == MAP || name == SET => {
                let entry = entry_of(ty).expect("a map or set");
                let key = key_of(ty);
                self.len(0);
                self.len(1);
                self.f()
                    .i32_ne()
                    .if_(BlockType::Empty)
                    .i32_const(0)
                    .return_()
                    .end();
                let at = self.temp(ValType::I32);
                self.each_item(0, |g, i| {
                    g.item_addr(0, i, &entry);
                    g.load(&entry, LIST_HEADER);
                    if name == MAP {
                        g.load(&key, field_offset(0));
                    }
                    let k = g.set_temp(&key);
                    g.key_call(1, k, &key, "check_index_find");
                    g.f().local_tee(at).i32_const(0).i32_lt_s();
                    g.f().if_(BlockType::Empty).i32_const(0).return_().end();
                    g.free.push(k);
                    if name == SET {
                        return;
                    }
                    let value = &args[1];
                    g.item_addr(0, i, &entry);
                    g.load(&entry, LIST_HEADER);
                    g.load(value, field_offset(1));
                    let j = g.temp(ValType::I64);
                    g.f().local_get(at).i64_extend_i32_u().local_set(j);
                    g.item_addr(1, j, &entry);
                    g.load(&entry, LIST_HEADER);
                    g.load(value, field_offset(1));
                    g.eq_value(value);
                    unequal(g);
                    g.free.push(j);
                });
                self.free.push(at);
            }
            Ty::Maybe(inner) => {
                let mut f = self.f();
                f.local_get(0).i32_eqz().local_get(1).i32_eqz().i32_or();
                f.if_(BlockType::Empty);
                f.local_get(0).local_get(1).i32_eq().return_().end();
                for p in [0, 1] {
                    self.f().local_get(p);
                    if boxed(inner) {
                        self.load(inner, BLOCK_HEADER);
                    }
                }
                self.eq_value(inner);
                return;
            }
            Ty::List(elem) => {
                self.len(0);
                self.len(1);
                self.f().i32_eq();
                unequal(self);
                self.each_item(0, |g, i| {
                    for p in [0, 1] {
                        g.item_addr(p, i, elem);
                        g.load(elem, LIST_HEADER);
                    }
                    g.eq_value(elem);
                    unequal(g);
                });
            }
            ty if self.enum_of(ty).is_some() => {
                let count = self.enum_of(ty).expect("an enum").variants.len();
                let mut f = self.f();
                f.local_get(0).i32_load(word(BLOCK_HEADER));
                f.local_get(1).i32_load(word(BLOCK_HEADER));
                f.i32_ne()
                    .if_(BlockType::Empty)
                    .i32_const(0)
                    .return_()
                    .end();
                for tag in 0..count {
                    let fields = self.variant_fields(ty, tag);
                    self.on_tag(0, tag, |g| {
                        for (i, field) in fields.iter().enumerate() {
                            for p in [0, 1] {
                                g.f().local_get(p);
                                g.load(field, field_offset(i + 1));
                            }
                            g.eq_value(field);
                            unequal(g);
                        }
                    });
                }
            }
            Ty::Named(name, args) if name == CELL => {
                for p in [0, 1] {
                    self.f().local_get(p);
                    self.load(&args[0], BLOCK_HEADER);
                }
                self.eq_value(&args[0]);
                return;
            }
            _ if self.is_shared(ty) => {
                let Ty::Named(name, _) = ty else {
                    unreachable!("a shared type is named");
                };
                if !self.program.classes[name].eq {
                    self.f().i32_const(0);
                    return;
                }
                self.f().local_get(0).local_get(1);
                self.call_rt("check_comparing");
                self.f().if_(BlockType::Empty).i32_const(1).return_().end();
                let same = self.temp(ValType::I32);
                self.f().i32_const(1).local_set(same);
                self.f().block(BlockType::Empty);
                for (i, (_, field)) in self.fields(ty).iter().enumerate() {
                    for p in [0, 1] {
                        self.f().local_get(p);
                        self.load(field, field_offset(i));
                    }
                    self.eq_value(field);
                    let mut f = self.f();
                    f.i32_eqz().if_(BlockType::Empty);
                    f.i32_const(0).local_set(same).br(1).end();
                }
                self.f().end();
                self.call_rt("check_compared");
                self.f().local_get(same);
                return;
            }
            _ => {
                for (i, (_, field)) in self.fields(ty).iter().enumerate() {
                    for p in [0, 1] {
                        self.f().local_get(p);
                        self.load(field, field_offset(i));
                    }
                    self.eq_value(field);
                    unequal(self);
                }
            }
        }
        self.f().i32_const(1);
    }

    fn value_of(&self, ty: &Ty) -> Ty {
        match ty {
            Ty::Named(_, args) => args[1].clone(),
            _ => unreachable!("a map"),
        }
    }

    fn opened(&mut self, target: Slot, ty: &Ty) -> u32 {
        self.load_slot(target, ty);
        self.call_helper(Helper::Unique(ty.clone()));
        let l = self.temp(ValType::I32);
        self.f().local_tee(l);
        self.store_raw_from_stack(target, ty);
        l
    }

    fn insert(&mut self, target: Slot, ty: &Ty, key: u32, value: Option<u32>) -> Compiled<()> {
        let (entry, key_ty) = (entry_of(ty).expect("a map or set"), key_of(ty));
        let l = self.opened(target, ty);
        let item = match value {
            Some(v) => {
                let r = self.temp(ValType::I32);
                self.f().i32_const(field_offset(2) as i32);
                self.call_rt("check_alloc");
                self.f().local_tee(r).local_get(key);
                self.store(&key_ty, field_offset(0));
                self.f().local_get(r).local_get(v);
                self.store(&self.value_of(ty), field_offset(1));
                r
            }
            None => key,
        };
        self.key_call(l, key, &key_ty, "check_index_add");
        let at = self.temp(ValType::I32);
        self.f().local_tee(at).i32_const(0).i32_ge_s();
        let i = self.temp(ValType::I64);
        self.branch(
            BlockType::Empty,
            |g| {
                g.f().local_get(at).i64_extend_i32_u().local_set(i);
                let a = g.temp(ValType::I32);
                g.item_addr(l, i, &entry);
                g.f().local_tee(a);
                g.load(&entry, LIST_HEADER);
                g.f().local_get(a).local_get(item);
                g.store(&entry, LIST_HEADER);
                g.release(&entry);
                g.free.push(a);
                Ok(())
            },
            |g| {
                g.len(l);
                g.f().i64_extend_i32_u().local_set(i);
                g.f().local_get(l).i32_const(stride(&entry) as i32);
                g.len(l);
                g.call_rt("check_list_open");
                g.f().local_tee(l);
                g.store_raw_from_stack(target, ty);
                g.item_addr(l, i, &entry);
                g.f().local_get(item);
                g.store(&entry, LIST_HEADER);
                Ok(())
            },
        )?;
        if item != key {
            self.free.push(item);
        }
        self.free.extend([l, at, i]);
        Ok(())
    }

    fn collection_op(
        &mut self,
        op: ListOp,
        place: &Place,
        args: &[Expr],
        e: &Expr,
    ) -> Compiled<()> {
        let ty = place.ty().clone();
        let (entry, key_ty) = (entry_of(&ty).expect("a map or set"), key_of(&ty));
        let mut values = Vec::new();
        for arg in args {
            self.expr(arg)?;
            values.push(self.set_temp(&arg.ty));
        }
        let indices = self.indices(place)?;
        let target = self.walk(place, &indices);
        match op {
            ListOp::Put => self.insert(target, &ty, values[0], Some(values[1]))?,
            ListOp::Add => self.insert(target, &ty, values[0], None)?,
            _ => {
                let l = self.opened(target, &ty);
                self.key_call(l, values[0], &key_ty, "check_index_remove");
                let at = self.temp(ValType::I32);
                self.f().local_tee(at).i32_const(0).i32_ge_s();
                let map = entry != key_ty;
                self.branch(
                    block_type(&e.ty),
                    |g| {
                        let i = g.temp(ValType::I64);
                        g.f().local_get(at).i64_extend_i32_u().local_set(i);
                        g.item_addr(l, i, &entry);
                        g.load(&entry, LIST_HEADER);
                        let old = g.set_temp(&entry);
                        g.f()
                            .local_get(l)
                            .i32_const(stride(&entry) as i32)
                            .local_get(at);
                        g.call_rt("check_list_close");
                        if map {
                            let value = g.value_of(&ty);
                            g.f().local_get(old);
                            g.load(&value, field_offset(1));
                            g.retain(&value);
                            g.release_local(old, &entry);
                            g.some(&value);
                        } else {
                            g.release_local(old, &entry);
                            g.f().i32_const(1);
                        }
                        g.free.extend([i, old]);
                        Ok(())
                    },
                    |g| {
                        g.f().i32_const(0);
                        Ok(())
                    },
                )?;
                self.release_local(values[0], &key_ty);
                self.free.extend([l, at]);
            }
        }
        self.free_slot(target);
        self.free.extend(values);
        self.free.extend(indices);
        Ok(())
    }

    fn hash_body(&mut self, ty: &Ty) {
        let fold = |g: &mut Self, fields: Vec<(Ty, u32)>| {
            g.f().i64_const(0);
            for (field, offset) in fields {
                g.f().i64_const(31).i64_mul().local_get(0);
                g.load(&field, offset);
                g.hash(&field);
                g.f().i64_add();
            }
        };
        match ty {
            Ty::Int => _ = self.f().local_get(0),
            Ty::Bool | Ty::Char => _ = self.f().local_get(0).i64_extend_i32_u(),
            Ty::Str => {
                self.f().local_get(0);
                self.call_rt("check_str_hash");
            }
            Ty::Maybe(inner) => {
                let mut f = self.f();
                f.local_get(0).i32_eqz().if_(BlockType::Empty);
                f.i64_const(0).return_().end();
                self.f().local_get(0);
                if boxed(inner) {
                    self.load(inner, BLOCK_HEADER);
                }
                self.hash(inner);
                self.f().i64_const(1).i64_add();
            }
            ty if self.enum_of(ty).is_some() => {
                self.f()
                    .local_get(0)
                    .i32_load(word(BLOCK_HEADER))
                    .i64_extend_i32_u();
            }
            Ty::Record(..) => {
                let fields = self.fields(ty).into_iter();
                let fields = fields.enumerate().map(|(i, (_, f))| (f, field_offset(i)));
                fold(self, fields.collect());
            }
            Ty::Named(name, _)
                if self.program.classes.contains_key(name) && !self.is_shared(ty) =>
            {
                let fields = self.fields(ty).into_iter();
                let fields = fields.enumerate().map(|(i, (_, f))| (f, field_offset(i)));
                fold(self, fields.collect());
            }
            _ => _ = self.f().i64_const(0),
        }
    }

    fn hash(&mut self, ty: &Ty) {
        self.call_helper(Helper::Hash(ty.clone()));
    }

    fn key_call(&mut self, coll: u32, key: u32, ty: &Ty, name: &str) {
        self.f().local_get(coll).local_get(key);
        if slot(ty) == ValType::I32 {
            self.f().i64_extend_i32_u();
        }
        self.f().local_get(key);
        self.hash(ty);
        let eq = self.helper_func(Helper::KeyEq(ty.clone()));
        let eq = self.m.slot(eq);
        self.f().i32_const(eq as i32);
        self.call_rt(name);
    }

    /// Exports `name`: builds the string literals and constants, then calls `main`.
    fn start(&mut self, name: &str, main: u32) {
        let new_string = self.rt("check_new_string");
        let mut body = Vec::new();
        let mut f = InstructionSink::new(&mut body);
        for (text, l) in &self.literals {
            let len = text.len() as i32;
            f.i32_const(len).call(new_string).global_set(l.global);
            f.global_get(l.global).i32_const(STRING_HEADER).i32_add();
            f.i32_const(0).i32_const(len).memory_init(0, l.segment);
        }
        let alloc = self.rt("check_alloc");
        for ((ty, tag), &global) in &self.constants {
            f.i32_const(field_offset(1) as i32)
                .call(alloc)
                .global_set(global);
            f.global_get(global)
                .i32_const(*tag as i32)
                .i32_store(word(BLOCK_HEADER));
            if let Some(&id) = self.type_ids.get(ty) {
                f.global_get(global).i32_const(id as i32).i32_store(word(4));
            }
        }
        f.call(main);
        let start = self.m.func(&[], &[], &[], &body);
        self.m.export_func(name, start);
    }

    fn literal(&mut self, text: &str) {
        let global = match self.literals.get(text) {
            Some(l) => l.global,
            None => {
                let global = self.m.global(ValType::I32);
                let segment = self.m.passive_data(text.as_bytes());
                self.literals
                    .insert(text.to_string(), Literal { global, segment });
                global
            }
        };
        self.f().global_get(global);
        self.call_rt("check_retain");
    }

    fn retain(&mut self, ty: &Ty) {
        if is_ptr(ty) {
            self.call_rt("check_retain");
        }
    }

    fn release(&mut self, ty: &Ty) {
        match ty {
            Ty::Str => self.call_rt("check_release"),
            Ty::Maybe(inner) if !boxed(inner) => self.release(inner),
            ty if is_ptr(ty) => self.call_helper(Helper::Release(ty.clone())),
            _ => _ = self.f().drop(),
        }
    }

    fn release_local(&mut self, local: u32, ty: &Ty) {
        if is_ptr(ty) {
            self.f().local_get(local);
            self.release(ty);
        }
    }

    fn leave_scopes(&mut self, from: usize) {
        let held: Vec<(u32, Ty)> = self.scopes[from..].iter().flatten().cloned().collect();
        for (l, ty) in held.iter().filter(|(_, ty)| is_ptr(ty)) {
            self.release_local(*l, ty);
            self.f().i32_const(0).local_set(*l);
        }
    }

    fn release_params(&mut self) {
        for (p, ty) in self.owned_params.clone() {
            self.release_local(p, &ty);
        }
    }

    fn push_refs(&mut self) {
        for r in self.refs.clone() {
            self.f().local_get(r);
        }
    }

    fn borrowing(&mut self, func: u32, args: &[Ty]) {
        if !args.iter().any(is_ptr) {
            self.f().call(func);
            return;
        }
        let temps: Vec<u32> = args.iter().map(|ty| self.temp(slot(ty))).collect();
        for &t in temps.iter().rev() {
            self.f().local_set(t);
        }
        for &t in &temps {
            self.f().local_get(t);
        }
        self.f().call(func);
        for (t, ty) in temps.into_iter().zip(args) {
            self.release_local(t, ty);
            self.free.push(t);
        }
    }

    fn borrowing_rt(&mut self, name: &str, args: &[Ty]) {
        let func = self.rt(name);
        self.borrowing(func, args);
    }

    fn load(&mut self, ty: &Ty, offset: u32) {
        let arg = mem(ty, offset);
        match slot(ty) {
            ValType::I64 => self.f().i64_load(arg),
            ValType::F64 => self.f().f64_load(arg),
            _ => self.f().i32_load(arg),
        };
    }

    fn store(&mut self, ty: &Ty, offset: u32) {
        let arg = mem(ty, offset);
        match slot(ty) {
            ValType::I64 => self.f().i64_store(arg),
            ValType::F64 => self.f().f64_store(arg),
            _ => self.f().i32_store(arg),
        };
    }

    fn panic(&mut self, p: Panic, span: Span) {
        self.f().i32_const(p as i32);
        self.at(span);
        self.f().i32_const(0);
        self.call_rt("check_panic");
        self.f().unreachable();
    }

    fn some(&mut self, inner: &Ty) {
        if !boxed(inner) {
            return;
        }
        if *inner == Ty::Void {
            self.f().i32_const(BOX_SIZE);
            self.call_rt("check_alloc");
            return;
        }
        let value = self.set_temp(inner);
        let b = self.temp(ValType::I32);
        self.f().i32_const(BOX_SIZE);
        self.call_rt("check_alloc");
        self.f().local_tee(b).local_get(value);
        self.store(inner, BLOCK_HEADER);
        self.f().local_get(b);
        self.free.extend([value, b]);
    }

    fn unwrap(&mut self, inner: &Ty) {
        if !boxed(inner) {
            return;
        }
        if *inner == Ty::Void {
            self.call_helper(Helper::Release(Ty::maybe(Ty::Void)));
            return;
        }
        let b = self.set_temp(&Ty::Bool);
        self.f().local_get(b);
        self.load(inner, BLOCK_HEADER);
        self.retain(inner);
        self.f().local_get(b);
        self.call_helper(Helper::Release(Ty::maybe(inner.clone())));
        self.free.push(b);
    }

    fn item_addr(&mut self, list: u32, index: u32, elem: &Ty) {
        self.f().local_get(list).local_get(index);
        let mut f = self.f();
        f.i32_wrap_i64()
            .i32_const(stride(elem) as i32)
            .i32_mul()
            .i32_add();
    }

    fn len(&mut self, list: u32) {
        self.f().local_get(list).i32_load(word(4));
    }

    fn in_range(&mut self, list: u32, index: u32, inclusive: bool) {
        self.f().local_get(index);
        self.len(list);
        self.f().i64_extend_i32_u();
        if inclusive {
            self.f().i64_le_u();
        } else {
            self.f().i64_lt_u();
        }
    }

    fn expr(&mut self, e: &Expr) -> Compiled<()> {
        self.kind(e)?;
        if e.ty == Ty::Never {
            self.f().unreachable();
        }
        Ok(())
    }

    fn discard(&mut self, e: &Expr) -> Compiled<()> {
        self.expr(e)?;
        if !matches!(e.ty, Ty::Void | Ty::Never) {
            self.release(&e.ty);
        }
        Ok(())
    }

    fn value_or_discard(&mut self, e: &Expr, ty: &Ty) -> Compiled<()> {
        if *ty == Ty::Void {
            self.discard(e)
        } else {
            self.expr(e)
        }
    }

    fn user_text(&self, ty: &Ty) -> Option<u32> {
        let func = self.program.to_string.get(&Show(ty).to_string())?;
        Some(self.base + *func as u32)
    }

    fn text_code(&mut self, ty: &Ty) {
        if let Some(func) = self.user_text(ty) {
            self.retain(ty);
            self.f().call(func);
            return;
        }
        match ty {
            Ty::Int => self.call_rt("check_int_text"),
            Ty::Float => self.call_rt("check_float_text"),
            Ty::Bool => self.call_rt("check_bool_text"),
            Ty::Char => self.call_rt("check_char_quote"),
            Ty::Str => self.call_rt("check_str_quote"),
            _ => self.call_helper(Helper::Text(ty.clone())),
        }
    }

    fn eq_value(&mut self, ty: &Ty) {
        match ty {
            Ty::Int => _ = self.f().i64_eq(),
            Ty::Float => _ = self.f().f64_eq(),
            Ty::Bool | Ty::Char => _ = self.f().i32_eq(),
            Ty::Str => self.call_rt("check_str_eq"),
            _ => self.call_helper(Helper::Eq(ty.clone())),
        }
    }

    fn kind(&mut self, e: &Expr) -> Compiled<()> {
        match &e.kind {
            ExprKind::Int(n) => {
                self.f().i64_const(*n);
            }
            ExprKind::Float(x) => {
                self.f().f64_const((*x).into());
            }
            ExprKind::Bool(b) => {
                self.f().i32_const(*b as i32);
            }
            ExprKind::Char(c) => {
                self.f().i32_const(*c as i32);
            }
            ExprKind::Str(text) => self.literal(text),
            ExprKind::Local(i) => {
                self.f().local_get(*i as u32);
                self.retain(&e.ty);
            }
            ExprKind::Global(i) => {
                let global = self.globals[*i];
                self.f().global_get(global);
                self.retain(&e.ty);
            }
            ExprKind::Let(i, value) => {
                self.expr(value)?;
                self.f().local_set(*i as u32);
                if is_ptr(&value.ty) {
                    let scope = self.scopes.last_mut().expect("a let is in a block");
                    scope.push((*i as u32, value.ty.clone()));
                }
            }
            ExprKind::SetLocal(i, value) => {
                self.expr(value)?;
                self.store_slot(Slot::Local(*i as u32), &value.ty);
            }
            ExprKind::SetGlobal(i, value) => {
                self.expr(value)?;
                self.store_slot(Slot::Global(self.globals[*i]), &value.ty);
            }
            ExprKind::ToFloat(x) => {
                self.expr(x)?;
                self.f().f64_convert_i64_s();
            }
            ExprKind::Text(x) => {
                self.expr(x)?;
                match &x.ty {
                    ty if self.user_text(ty).is_some() => {
                        let func = self.user_text(ty).expect("a toString");
                        self.f().call(func);
                    }
                    ty if self.boxed_str(ty).is_some() => {
                        let id = self.boxed_str(ty).expect("a boxed String");
                        let v = self.set_temp(ty);
                        self.f()
                            .local_get(v)
                            .i32_load(word(4))
                            .i32_const(id as i32)
                            .i32_eq();
                        self.f().if_(BlockType::Result(ValType::I32));
                        self.f().local_get(v);
                        self.load(&Ty::Str, field_offset(0));
                        self.retain(&Ty::Str);
                        self.f().else_();
                        self.f().local_get(v);
                        self.text_code(ty);
                        self.f().end();
                        self.release_local(v, ty);
                        self.free.push(v);
                    }
                    Ty::Int => self.call_rt("check_int_text"),
                    Ty::Float => self.call_rt("check_float_text"),
                    Ty::Bool => self.call_rt("check_bool_text"),
                    Ty::Char => self.call_rt("check_char_text"),
                    ty if is_ptr(ty) => {
                        let func = self.helper_func(Helper::Text(ty.clone()));
                        self.borrowing(func, std::slice::from_ref(ty));
                    }
                    _ => return unsupported(x.span),
                }
            }
            ExprKind::Concat(parts) => {
                for (i, part) in parts.iter().enumerate() {
                    self.expr(part)?;
                    if i > 0 {
                        self.borrowing_rt("check_concat", &[Ty::Str, Ty::Str]);
                    }
                }
            }
            ExprKind::Unary(op, x) => {
                self.expr(x)?;
                match (op, &x.ty) {
                    (UnOp::Neg, Ty::Int) => {
                        self.at(e.span);
                        self.call_rt("check_int_neg");
                    }
                    (UnOp::Neg, Ty::Float) => {
                        self.f().f64_neg();
                    }
                    (UnOp::BitNot, Ty::Int) => {
                        self.f().i64_const(-1).i64_xor();
                    }
                    (UnOp::Not, Ty::Bool) => {
                        self.f().i32_eqz();
                    }
                    _ => return unsupported(e.span),
                }
            }
            ExprKind::Binary(BinOp::And, l, r) => {
                self.expr(l)?;
                self.branch(
                    BlockType::Result(ValType::I32),
                    |g| g.expr(r),
                    |g| {
                        g.f().i32_const(0);
                        Ok(())
                    },
                )?;
            }
            ExprKind::Binary(BinOp::Or, l, r) => {
                self.expr(l)?;
                self.branch(
                    BlockType::Result(ValType::I32),
                    |g| {
                        g.f().i32_const(1);
                        Ok(())
                    },
                    |g| g.expr(r),
                )?;
            }
            ExprKind::Binary(op, l, r) => {
                self.expr(l)?;
                self.expr(r)?;
                self.binary(*op, &l.ty, e.span)?;
            }
            ExprKind::Call(id, args) => self.call(*id, args, e.span)?,
            ExprKind::External(name, args) => {
                let Some(func) = self.m.runtime_func(&format!("check_{name}")) else {
                    return unsupported(e.span);
                };
                for arg in args {
                    self.expr(arg)?;
                }
                let mut tys: Vec<Ty> = args.iter().map(|a| a.ty.clone()).collect();
                if let ("json_parse" | "data_parse", Ty::Named(_, parts)) = (name.as_str(), &e.ty) {
                    for ty in [&e.ty, &parts[0], &parts[1]] {
                        let id = self
                            .type_ids
                            .get(&Show(ty).to_string())
                            .copied()
                            .unwrap_or(0);
                        self.f().i32_const(id as i32);
                        tys.push(Ty::Bool);
                    }
                }
                self.at(e.span);
                tys.push(Ty::Bool);
                self.borrowing(func, &tys);
            }
            ExprKind::Print(x) => {
                self.expr(x)?;
                self.borrowing_rt("check_print", &[Ty::Str]);
            }
            ExprKind::Block(items) => {
                self.scopes.push(Vec::new());
                for (i, item) in items.iter().enumerate() {
                    if i + 1 == items.len() {
                        self.value_or_discard(item, &e.ty)?;
                    } else {
                        self.discard(item)?;
                    }
                }
                self.leave_scopes(self.scopes.len() - 1);
                self.scopes.pop();
            }
            ExprKind::If(cond, then, otherwise) => {
                self.expr(cond)?;
                let ty = &e.ty;
                match otherwise {
                    Some(o) => self.branch(
                        block_type(ty),
                        |g| g.value_or_discard(then, ty),
                        |g| g.value_or_discard(o, ty),
                    )?,
                    None => {
                        self.f().if_(BlockType::Empty);
                        self.labels.push(Label::Plain);
                        self.discard(then)?;
                        self.labels.pop();
                        self.f().end();
                    }
                }
            }
            ExprKind::While(cond, body) => {
                let depth = self.scopes.len();
                self.f().block(BlockType::Empty).loop_(BlockType::Empty);
                self.labels.push(Label::Break(depth));
                self.labels.push(Label::Continue(depth));
                self.expr(cond)?;
                self.f().i32_eqz().br_if(1);
                self.discard(body)?;
                self.f().br(0).end().end();
                self.labels.truncate(self.labels.len() - 2);
            }
            ExprKind::ForRange {
                var,
                start,
                end,
                inclusive,
                body,
            } => {
                let (i, n) = (self.temp(ValType::I64), self.temp(ValType::I64));
                self.expr(start)?;
                self.f().local_set(i);
                self.expr(end)?;
                self.f().local_set(n);
                self.expr(inclusive)?;
                let inclusive = self.set_temp(&Ty::Bool);
                let depth = self.scopes.len();
                let mut f = self.f();
                f.block(BlockType::Empty).loop_(BlockType::Empty);
                f.local_get(i).local_get(n).i64_gt_s();
                f.local_get(i).local_get(n).i64_ge_s();
                f.local_get(inclusive).select();
                f.br_if(1).local_get(i).local_set(*var as u32);
                f.block(BlockType::Empty);
                self.labels.push(Label::Break(depth));
                self.labels.push(Label::Plain);
                self.labels.push(Label::Continue(depth));
                self.discard(body)?;
                let mut f = self.f();
                f.end();
                f.local_get(i)
                    .local_get(n)
                    .i64_eq()
                    .local_get(inclusive)
                    .i32_and()
                    .br_if(1);
                f.local_get(i).i64_const(1).i64_add().local_set(i);
                f.br(0).end().end();
                self.labels.truncate(self.labels.len() - 3);
                self.free.extend([i, n, inclusive]);
            }
            ExprKind::ForList { var, list, body } => {
                let elem = elem(&list.ty).clone();
                self.expr(list)?;
                let l = self.temp(ValType::I32);
                self.f().local_set(l);
                self.scopes.push(vec![(l, list.ty.clone())]);
                let i = self.temp(ValType::I64);
                self.f().i64_const(0).local_set(i);
                let var = *var as u32;
                let depth = self.scopes.len();
                self.f().block(BlockType::Empty).loop_(BlockType::Empty);
                self.in_range(l, i, false);
                self.f().i32_eqz().br_if(1);
                self.item_addr(l, i, &elem);
                self.load(&elem, LIST_HEADER);
                self.retain(&elem);
                self.f().local_set(var);
                self.scopes.push(vec![(var, elem.clone())]);
                self.f().block(BlockType::Empty);
                self.labels.push(Label::Break(depth));
                self.labels.push(Label::Plain);
                self.labels.push(Label::Continue(depth));
                self.discard(body)?;
                self.f().end();
                self.leave_scopes(depth);
                self.scopes.pop();
                let mut f = self.f();
                f.local_get(i).i64_const(1).i64_add().local_set(i);
                f.br(0).end().end();
                self.labels.truncate(self.labels.len() - 3);
                self.leave_scopes(depth - 1);
                self.scopes.pop();
                self.free.push(i);
            }
            ExprKind::Break => self.jump(true),
            ExprKind::Continue => self.jump(false),
            ExprKind::Return(value) => {
                if let Some(v) = value {
                    self.expr(v)?;
                }
                self.leave_scopes(0);
                self.release_params();
                self.push_refs();
                self.f().return_();
            }
            ExprKind::Some(x) => {
                self.expr(x)?;
                self.some(&x.ty);
            }
            ExprKind::None => {
                self.f().i32_const(0);
            }
            ExprKind::Coalesce(l, r) => {
                self.expr(l)?;
                let t = self.set_temp(&l.ty);
                let keep = e.ty == l.ty;
                let inner = elem(&l.ty).clone();
                self.f().local_get(t);
                self.branch(
                    block_type(&e.ty),
                    |g| {
                        g.f().local_get(t);
                        if !keep {
                            g.unwrap(&inner);
                        }
                        Ok(())
                    },
                    |g| g.value_or_discard(r, &e.ty),
                )?;
                self.free.push(t);
            }
            ExprKind::Panic(code, reason) => {
                self.f().i32_const(*code as i32);
                self.at(e.span);
                self.expr(reason)?;
                self.call_rt("check_panic");
            }
            ExprKind::Stop(reason) => {
                self.at(e.span);
                match reason {
                    Some(reason) => self.expr(reason)?,
                    None => _ = self.f().i32_const(0),
                }
                self.call_rt("check_stop");
            }
            ExprKind::Variant(tag, fields) if fields.is_empty() => {
                let key = (Show(&e.ty).to_string(), *tag);
                let global = match self.constants.get(&key) {
                    Some(&g) => g,
                    None => {
                        let g = self.m.global(ValType::I32);
                        self.constants.insert(key, g);
                        g
                    }
                };
                self.f().global_get(global);
                self.call_rt("check_retain");
            }
            ExprKind::Variant(tag, fields) => {
                let v = self.temp(ValType::I32);
                self.f().i32_const(field_offset(fields.len() + 1) as i32);
                self.call_rt("check_alloc");
                self.f()
                    .local_tee(v)
                    .i32_const(*tag as i32)
                    .i32_store(word(BLOCK_HEADER));
                self.type_id(v, &e.ty);
                for (i, field) in fields.iter().enumerate() {
                    self.f().local_get(v);
                    self.expr(field)?;
                    self.store(&field.ty, field_offset(i + 1));
                }
                self.f().local_get(v);
                self.free.push(v);
            }
            ExprKind::IsVariant(x, tag) => {
                self.expr(x)?;
                let v = self.set_temp(&x.ty);
                self.f().local_get(v).i32_load(word(BLOCK_HEADER));
                self.f().i32_const(*tag as i32).i32_eq();
                self.release_local(v, &x.ty);
                self.free.push(v);
            }
            ExprKind::VariantField(x, _, i) => {
                self.expr(x)?;
                let v = self.set_temp(&x.ty);
                self.f().local_get(v);
                self.load(&e.ty, field_offset(i + 1));
                self.retain(&e.ty);
                self.release_local(v, &x.ty);
                self.free.push(v);
            }
            ExprKind::IsSome(x) => {
                self.expr(x)?;
                let v = self.set_temp(&x.ty);
                self.f().local_get(v).i32_const(0).i32_ne();
                self.release_local(v, &x.ty);
                self.free.push(v);
            }
            ExprKind::Unwrap(x) => {
                self.expr(x)?;
                self.unwrap(elem(&x.ty));
            }
            ExprKind::Bind(local, value) => {
                self.expr(value)?;
                let local = *local as u32;
                self.store_slot(Slot::Local(local), &value.ty);
                let held = self.scopes.iter().flatten().any(|(l, _)| *l == local);
                if is_ptr(&value.ty) && !held {
                    let scope = self.scopes.last_mut().expect("a bind is in a block");
                    scope.push((local, value.ty.clone()));
                }
            }
            ExprKind::Declare(local) => {
                let local = *local as u32;
                let ty = &self.local_types[local as usize];
                if is_ptr(ty) {
                    let ty = ty.clone();
                    self.f().i32_const(0).local_set(local);
                    self.scopes
                        .last_mut()
                        .expect("a declaration is in a block")
                        .push((local, ty));
                }
            }
            ExprKind::Seq(items) => {
                for (i, item) in items.iter().enumerate() {
                    if i + 1 == items.len() {
                        self.value_or_discard(item, &e.ty)?;
                    } else {
                        self.discard(item)?;
                    }
                }
            }
            ExprKind::Slice(list, before, after) => {
                self.expr(list)?;
                let l = self.set_temp(&list.ty);
                self.slice(l, &list.ty, |g| {
                    let mut f = g.f();
                    f.i32_const(*before as i32);
                    f.local_get(l)
                        .i32_load(word(4))
                        .i32_const(*after as i32)
                        .i32_sub();
                });
            }
            ExprKind::SliceRange(list, range) => {
                self.expr(list)?;
                let l = self.set_temp(&list.ty);
                self.expr(range)?;
                let r = self.set_temp(&range.ty);
                self.slice(l, &list.ty, |g| {
                    for bound in ["check_range_clamp_start", "check_range_clamp_end"] {
                        g.f().local_get(r).local_get(l).i32_load(word(4));
                        g.call_rt(bound);
                    }
                });
                self.release_local(r, &range.ty);
                self.free.push(r);
            }
            ExprKind::Unreachable => {
                self.f().unreachable();
            }
            ExprKind::IsType(x, id) => {
                self.expr(x)?;
                let v = self.set_temp(&x.ty);
                self.f().local_get(v).i32_load(word(4));
                self.f().i32_const(*id as i32).i32_eq();
                self.release_local(v, &x.ty);
                self.free.push(v);
            }
            ExprKind::Capture(i) => {
                self.f().local_get(0);
                self.load(&e.ty, capture_offset(*i));
                self.retain(&e.ty);
            }
            ExprKind::Lambda {
                func,
                captures,
                sig,
            } => {
                let call = self.m.slot(self.base + *func as u32);
                let drop = self.helper_func(Helper::Drop(*func));
                let drop = self.m.slot(drop);
                let c = self.temp(ValType::I32);
                self.f().i32_const(capture_offset(captures.len()) as i32);
                self.call_rt("check_alloc");
                let mut f = self.f();
                f.local_tee(c).i32_const(call as i32).i32_store(word(4));
                f.local_get(c).i32_const(drop as i32).i32_store(word(8));
                self.f().local_get(c);
                self.literal(sig);
                self.f().i32_store(word(12));
                for (i, capture) in captures.iter().enumerate() {
                    self.f().local_get(c);
                    self.expr(capture)?;
                    self.store(&capture.ty, capture_offset(i));
                }
                self.f().local_get(c);
                self.free.push(c);
            }
            ExprKind::CallValue(callee, args) => {
                self.expr(callee)?;
                let c = self.set_temp(&callee.ty);
                self.f().local_get(c);
                let mut params = vec![ValType::I32];
                for arg in args {
                    self.expr(arg)?;
                    params.push(slot(&arg.ty));
                }
                let results: Vec<ValType> = val(&e.ty).into_iter().collect();
                let ty = self.m.func_type(&params, &results);
                let table = self.m.slot_table();
                self.f().local_get(c).i32_load(word(4));
                self.traced(e.span, |g| _ = g.f().call_indirect(table, ty));
                self.release_local(c, &callee.ty);
                self.free.push(c);
            }
            ExprKind::Same(a, b) => {
                self.expr(a)?;
                self.expr(b)?;
                let func = self.rt("check_same");
                self.borrowing(func, &[a.ty.clone(), b.ty.clone()]);
            }
            ExprKind::OrPanic(x, reason) => {
                self.expr(x)?;
                let t = self.set_temp(&x.ty);
                self.expr(reason)?;
                let r = self.set_temp(&reason.ty);
                self.f().local_get(t).i32_eqz().if_(BlockType::Empty);
                self.f().i32_const(Panic::OrPanicOnNone as i32);
                self.at(e.span);
                self.f().local_get(r);
                self.call_rt("check_panic");
                self.f().unreachable().end();
                self.release_local(r, &reason.ty);
                self.f().local_get(t);
                self.unwrap(elem(&x.ty));
                self.free.extend([t, r]);
            }
            ExprKind::Record(fields) => {
                let r = self.temp(ValType::I32);
                self.f().i32_const(field_offset(fields.len()) as i32);
                self.call_rt("check_alloc");
                self.f().local_set(r);
                self.type_id(r, &e.ty);
                for (i, field) in fields.iter().enumerate() {
                    self.f().local_get(r);
                    self.expr(field)?;
                    self.store(&field.ty, field_offset(i));
                }
                self.f().local_get(r);
                self.free.push(r);
            }
            ExprKind::Field(base, i) => {
                self.expr(base)?;
                let b = self.set_temp(&base.ty);
                self.f().local_get(b);
                self.load(&e.ty, field_offset(*i));
                self.retain(&e.ty);
                self.release_local(b, &base.ty);
                self.free.push(b);
            }
            ExprKind::List(items) => {
                let elem = elem(&e.ty).clone();
                let l = self.temp(ValType::I32);
                self.f().i32_const(stride(&elem) as i32);
                self.f().i32_const(items.len() as i32);
                self.call_rt("check_list_new");
                self.f().local_set(l);
                for (i, item) in items.iter().enumerate() {
                    self.f().local_get(l);
                    self.expr(item)?;
                    self.store(&elem, LIST_HEADER + stride(&elem) * i as u32);
                }
                self.f().local_get(l);
                self.free.push(l);
            }
            ExprKind::Index(map, key) if entry_of(&map.ty).is_some() => {
                let entry = entry_of(&map.ty).expect("a map");
                let (key_ty, value) = (key_of(&map.ty), self.value_of(&map.ty));
                self.expr(map)?;
                let m = self.set_temp(&map.ty);
                self.expr(key)?;
                let k = self.set_temp(&key_ty);
                self.key_call(m, k, &key_ty, "check_index_find");
                let at = self.temp(ValType::I32);
                self.f().local_tee(at).i32_const(0).i32_ge_s();
                let wrap = e.ty != value;
                self.branch(
                    block_type(&e.ty),
                    |g| {
                        let i = g.temp(ValType::I64);
                        g.f().local_get(at).i64_extend_i32_u().local_set(i);
                        g.item_addr(m, i, &entry);
                        g.load(&entry, LIST_HEADER);
                        g.load(&value, field_offset(1));
                        g.retain(&value);
                        if wrap {
                            g.some(&value);
                        }
                        g.free.push(i);
                        Ok(())
                    },
                    |g| {
                        match wrap {
                            true => _ = g.f().i32_const(0),
                            false => g.panic(Panic::MissingKey, e.span),
                        }
                        Ok(())
                    },
                )?;
                self.release_local(m, &map.ty);
                self.release_local(k, &key_ty);
                self.free.extend([m, k, at]);
            }
            ExprKind::Contains(coll, key) => {
                let key_ty = key_of(&coll.ty);
                self.expr(coll)?;
                let c = self.set_temp(&coll.ty);
                self.expr(key)?;
                let k = self.set_temp(&key_ty);
                self.key_call(c, k, &key_ty, "check_index_find");
                self.f().i32_const(0).i32_ge_s();
                self.release_local(c, &coll.ty);
                self.release_local(k, &key_ty);
                self.free.extend([c, k]);
            }
            ExprKind::Empty => {
                let listed = as_list(&e.ty);
                let elem = elem(listed.as_ref().unwrap_or(&e.ty));
                self.f().i32_const(stride(elem) as i32).i32_const(0);
                self.call_rt("check_list_new");
            }
            ExprKind::Index(list, index) => {
                let elem = elem(&list.ty).clone();
                self.expr(list)?;
                let l = self.set_temp(&list.ty);
                self.expr(index)?;
                let i = self.set_temp(&Ty::Int);
                self.in_range(l, i, false);
                let wrap = e.ty != elem;
                self.branch(
                    block_type(&e.ty),
                    |g| {
                        g.item_addr(l, i, &elem);
                        g.load(&elem, LIST_HEADER);
                        g.retain(&elem);
                        if wrap {
                            g.some(&elem);
                        }
                        Ok(())
                    },
                    |g| {
                        match wrap {
                            true => _ = g.f().i32_const(0),
                            false => g.panic(Panic::IndexOutOfRange, e.span),
                        }
                        Ok(())
                    },
                )?;
                self.release_local(l, &list.ty);
                self.free.extend([l, i]);
            }
            ExprKind::Length(list) => {
                self.expr(list)?;
                let l = self.set_temp(&list.ty);
                self.len(l);
                self.f().i64_extend_i32_u();
                self.release_local(l, &list.ty);
                self.free.push(l);
            }
            ExprKind::Write(place, value)
                if matches!(place.steps.last(), Some((Step::Key(_), _))) =>
            {
                let mut map = place.clone();
                map.steps.pop();
                self.expr(value)?;
                let v = self.set_temp(&value.ty);
                let mut indices = self.indices(place)?;
                let k = indices.pop().expect("a key");
                let target = self.walk(&map, &indices);
                self.insert(target, map.ty(), k, Some(v))?;
                self.free_slot(target);
                self.free.extend(indices);
                self.free.extend([k, v]);
            }
            ExprKind::Write(place, value) => {
                self.expr(value)?;
                let v = self.set_temp(&value.ty);
                let indices = self.indices(place)?;
                let target = self.walk(place, &indices);
                self.f().local_get(v);
                self.store_slot(target, place.ty());
                self.free_slot(target);
                self.free.push(v);
                self.free.extend(indices);
            }
            ExprKind::ListOp(op, place, args) => self.list_op(*op, place, args, e)?,
        }
        Ok(())
    }

    fn call(&mut self, id: usize, args: &[Arg], span: Span) -> Compiled<()> {
        let mut evaluated = Vec::new();
        for arg in args {
            evaluated.push(match arg {
                Arg::Value(value) => {
                    self.expr(value)?;
                    vec![self.set_temp(&value.ty)]
                }
                Arg::Ref(place) => self.indices(place)?,
            });
        }
        let mut written = Vec::new();
        for (arg, temps) in args.iter().zip(evaluated) {
            match arg {
                Arg::Value(_) => {
                    self.f().local_get(temps[0]);
                    self.free.extend(temps);
                }
                Arg::Ref(place) => {
                    let target = self.walk(place, &temps);
                    self.load_slot(target, place.ty());
                    let reachable =
                        matches!(place.root, Root::Global(_)) || self.through_shared(place);
                    if reachable {
                        self.retain(place.ty());
                    } else if is_ptr(place.ty()) {
                        self.f().i32_const(0);
                        self.store_raw_from_stack(target, place.ty());
                    }
                    let before = reachable.then(|| {
                        self.retain(place.ty());
                        let t = self.temp(slot(place.ty()));
                        self.f().local_tee(t);
                        t
                    });
                    self.free_slot(target);
                    written.push((place, temps, before));
                }
            }
        }
        let func = self.base + id as u32;
        self.traced(span, |g| _ = g.f().call(func));
        let mut saved = Vec::new();
        for (place, ..) in written.iter().rev() {
            saved.push(self.set_temp(place.ty()));
        }
        saved.reverse();
        for ((place, indices, before), t) in written.into_iter().zip(saved) {
            let target = self.walk(place, &indices);
            if let Some(before) = before {
                self.untouched(target, before, place.ty());
                self.f().i32_eqz().if_(BlockType::Empty);
                self.panic(Panic::RefChangedElsewhere, span);
                self.f().end();
                self.release_local(before, place.ty());
                self.free.push(before);
            }
            self.f().local_get(t);
            self.store_slot(target, place.ty());
            self.free_slot(target);
            self.free.push(t);
            self.free.extend(indices);
        }
        Ok(())
    }

    fn through_shared(&self, place: &Place) -> bool {
        let containers =
            std::iter::once(&place.root_ty).chain(place.steps.iter().map(|(_, ty)| ty));
        containers
            .take(place.steps.len())
            .any(|ty| self.is_shared(ty))
    }

    fn untouched(&mut self, target: Slot, before: u32, ty: &Ty) {
        self.load_slot(target, ty);
        match ty {
            Ty::Float => {
                self.f()
                    .i64_reinterpret_f64()
                    .local_get(before)
                    .i64_reinterpret_f64()
                    .i64_eq();
            }
            _ if is_ptr(ty) => {
                let now = self.set_temp(ty);
                self.f().local_get(now).local_get(before).i32_eq();
                self.f().if_(BlockType::Result(ValType::I32)).i32_const(1);
                self.f().else_().local_get(now).local_get(before);
                self.eq_value(ty);
                self.f().end();
                self.free.push(now);
            }
            _ => {
                self.f().local_get(before);
                self.eq_value(ty);
            }
        }
    }

    fn indices(&mut self, place: &Place) -> Compiled<Vec<u32>> {
        let mut temps = Vec::new();
        for (step, _) in &place.steps {
            if let Step::Index(index) | Step::Key(index) = step {
                self.expr(index)?;
                temps.push(self.set_temp(&index.ty));
            }
        }
        Ok(temps)
    }

    fn walk(&mut self, place: &Place, indices: &[u32]) -> Slot {
        let mut target = match place.root {
            Root::Local(i) => Slot::Local(i as u32),
            Root::Global(i) => Slot::Global(self.globals[i]),
        };
        let mut container = place.root_ty.clone();
        let mut indices = indices.iter();
        for (step, ty) in &place.steps {
            self.load_slot(target, &container);
            if !self.is_shared(&container) {
                self.call_helper(Helper::Unique(container.clone()));
            }
            let c = self.temp(ValType::I32);
            self.f().local_tee(c);
            self.store_raw_from_stack(target, &container);
            self.free_slot(target);
            target = match step {
                Step::Field(i) => Slot::Mem(c, field_offset(*i)),
                Step::Index(index) => {
                    let i = *indices.next().expect("an evaluated index");
                    self.in_range(c, i, false);
                    self.f().i32_eqz().if_(BlockType::Empty);
                    self.panic(Panic::IndexOutOfRange, index.span);
                    self.f().end();
                    let a = self.temp(ValType::I32);
                    self.item_addr(c, i, ty);
                    self.f().local_set(a);
                    self.free.push(c);
                    Slot::Mem(a, LIST_HEADER)
                }
                Step::Key(key) => {
                    let k = *indices.next().expect("an evaluated key");
                    let entry = entry_of(&container).expect("a map");
                    self.key_call(c, k, &key_of(&container), "check_index_find");
                    let i = self.temp(ValType::I32);
                    self.f().local_tee(i).i32_const(0).i32_lt_s();
                    self.f().if_(BlockType::Empty);
                    self.panic(Panic::MissingKey, key.span);
                    self.f().end();
                    let at = self.temp(ValType::I64);
                    self.f().local_get(i).i64_extend_i32_u().local_set(at);
                    let a = self.temp(ValType::I32);
                    self.item_addr(c, at, &entry);
                    self.f().local_tee(a).local_get(a);
                    self.load(&entry, LIST_HEADER);
                    self.call_helper(Helper::Unique(entry.clone()));
                    let r = self.temp(ValType::I32);
                    self.f().local_tee(r);
                    self.store(&entry, LIST_HEADER);
                    self.free.extend([c, i, at, a]);
                    Slot::Mem(r, field_offset(1))
                }
            };
            container = ty.clone();
        }
        target
    }

    fn free_slot(&mut self, target: Slot) {
        if let Slot::Mem(a, _) = target {
            self.free.push(a);
        }
    }

    fn load_slot(&mut self, target: Slot, ty: &Ty) {
        match target {
            Slot::Local(l) => _ = self.f().local_get(l),
            Slot::Global(g) => _ = self.f().global_get(g),
            Slot::Mem(a, offset) => {
                self.f().local_get(a);
                self.load(ty, offset);
            }
        }
    }

    fn store_raw_from_stack(&mut self, target: Slot, ty: &Ty) {
        match target {
            Slot::Local(l) => _ = self.f().local_set(l),
            Slot::Global(g) => _ = self.f().global_set(g),
            Slot::Mem(a, offset) => {
                let v = self.set_temp(ty);
                self.f().local_get(a).local_get(v);
                self.store(ty, offset);
                self.free.push(v);
            }
        }
    }

    fn store_slot(&mut self, target: Slot, ty: &Ty) {
        if is_ptr(ty) {
            self.load_slot(target, ty);
            self.release(ty);
        }
        self.store_raw_from_stack(target, ty);
    }

    fn list_op(&mut self, op: ListOp, place: &Place, args: &[Expr], e: &Expr) -> Compiled<()> {
        if matches!(op, ListOp::Put | ListOp::Add | ListOp::Remove) {
            return self.collection_op(op, place, args, e);
        }
        let elem = elem(place.ty()).clone();
        let mut values = Vec::new();
        for arg in args {
            self.expr(arg)?;
            values.push(self.set_temp(&arg.ty));
        }
        let indices = self.indices(place)?;
        let target = self.walk(place, &indices);
        self.load_slot(target, place.ty());
        self.call_helper(Helper::Unique(place.ty().clone()));
        let l = self.set_temp(place.ty());
        let s = stride(&elem) as i32;
        let i = self.temp(ValType::I64);
        match op {
            ListOp::Push | ListOp::Insert => {
                let (index, item) = match op {
                    ListOp::Push => {
                        self.len(l);
                        self.f().i64_extend_i32_u().local_set(i);
                        (i, values[0])
                    }
                    _ => {
                        self.f().local_get(values[0]).local_set(i);
                        self.in_range(l, i, true);
                        self.f().i32_eqz().if_(BlockType::Empty);
                        self.panic(Panic::IndexOutOfRange, e.span);
                        self.f().end();
                        (i, values[1])
                    }
                };
                self.f()
                    .local_get(l)
                    .i32_const(s)
                    .local_get(index)
                    .i32_wrap_i64();
                self.call_rt("check_list_open");
                self.f().local_tee(l);
                self.store_raw_from_stack(target, place.ty());
                self.item_addr(l, index, &elem);
                self.f().local_get(item);
                self.store(&elem, LIST_HEADER);
            }
            _ => {
                self.f().local_get(l);
                self.store_raw_from_stack(target, place.ty());
                match op {
                    ListOp::Pop => {
                        self.len(l);
                        self.f()
                            .i64_extend_i32_u()
                            .i64_const(1)
                            .i64_sub()
                            .local_set(i);
                    }
                    _ => _ = self.f().local_get(values[0]).local_set(i),
                }
                self.in_range(l, i, false);
                self.branch(
                    block_type(&e.ty),
                    |g| {
                        g.item_addr(l, i, &elem);
                        g.load(&elem, LIST_HEADER);
                        g.f().local_get(l).i32_const(s).local_get(i).i32_wrap_i64();
                        g.call_rt("check_list_close");
                        g.some(&elem);
                        Ok(())
                    },
                    |g| {
                        g.f().i32_const(0);
                        Ok(())
                    },
                )?;
            }
        }
        self.free_slot(target);
        self.free.extend([l, i]);
        self.free.extend(values);
        self.free.extend(indices);
        Ok(())
    }

    fn branch(
        &mut self,
        ty: BlockType,
        then: impl FnOnce(&mut Self) -> Compiled<()>,
        otherwise: impl FnOnce(&mut Self) -> Compiled<()>,
    ) -> Compiled<()> {
        self.f().if_(ty);
        self.labels.push(Label::Plain);
        then(self)?;
        self.f().else_();
        otherwise(self)?;
        self.labels.pop();
        self.f().end();
        Ok(())
    }

    fn jump(&mut self, to_break: bool) {
        let (pos, depth) = (self.labels.iter().enumerate().rev())
            .find_map(|(i, label)| match (label, to_break) {
                (Label::Break(d), true) | (Label::Continue(d), false) => Some((i, *d)),
                _ => None,
            })
            .expect("break and continue are in a loop");
        self.leave_scopes(depth);
        let relative = (self.labels.len() - 1 - pos) as u32;
        self.f().br(relative);
    }

    fn binary(&mut self, op: BinOp, ty: &Ty, span: Span) -> Compiled<()> {
        use BinOp::*;
        let int_op = match op {
            Add => Some("check_int_add"),
            Sub => Some("check_int_sub"),
            Mul => Some("check_int_mul"),
            Div => Some("check_int_div"),
            IntDiv => Some("check_int_floor_div"),
            Mod => Some("check_int_mod"),
            Pow => Some("check_int_pow"),
            Shl => Some("check_int_shl"),
            Shr => Some("check_int_shr"),
            _ => None,
        };
        if let (Ty::Int, Some(name)) = (ty, int_op) {
            self.at(span);
            self.call_rt(name);
            return Ok(());
        }
        match (ty, op) {
            (Ty::Int, BitAnd) => _ = self.f().i64_and(),
            (Ty::Int, BitOr) => _ = self.f().i64_or(),
            (Ty::Int, BitXor) => _ = self.f().i64_xor(),
            (Ty::Int, Eq) => _ = self.f().i64_eq(),
            (Ty::Int, Ne) => _ = self.f().i64_ne(),
            (Ty::Int, Lt) => _ = self.f().i64_lt_s(),
            (Ty::Int, Gt) => _ = self.f().i64_gt_s(),
            (Ty::Int, Le) => _ = self.f().i64_le_s(),
            (Ty::Int, Ge) => _ = self.f().i64_ge_s(),
            (Ty::Float, Add) => _ = self.f().f64_add(),
            (Ty::Float, Sub) => _ = self.f().f64_sub(),
            (Ty::Float, Mul) => _ = self.f().f64_mul(),
            (Ty::Float, Div) => _ = self.f().f64_div(),
            (Ty::Float, Pow) => self.call_rt("check_float_pow"),
            (Ty::Float, Eq) => _ = self.f().f64_eq(),
            (Ty::Float, Ne) => _ = self.f().f64_ne(),
            (Ty::Float, Lt) => _ = self.f().f64_lt(),
            (Ty::Float, Gt) => _ = self.f().f64_gt(),
            (Ty::Float, Le) => _ = self.f().f64_le(),
            (Ty::Float, Ge) => _ = self.f().f64_ge(),
            (Ty::Bool | Ty::Char, Eq) => _ = self.f().i32_eq(),
            (Ty::Bool | Ty::Char, Ne) => _ = self.f().i32_ne(),
            (Ty::Char, Lt) => _ = self.f().i32_lt_u(),
            (Ty::Char, Gt) => _ = self.f().i32_gt_u(),
            (Ty::Char, Le) => _ = self.f().i32_le_u(),
            (Ty::Char, Ge) => _ = self.f().i32_ge_u(),
            (Ty::Str, Add) => self.borrowing_rt("check_concat", &[Ty::Str, Ty::Str]),
            (Ty::Str, Lt | Gt | Le | Ge) => {
                self.borrowing_rt("check_str_cmp", &[Ty::Str, Ty::Str]);
                let mut f = self.f();
                f.i32_const(0);
                match op {
                    Lt => f.i32_lt_s(),
                    Gt => f.i32_gt_s(),
                    Le => f.i32_le_s(),
                    _ => f.i32_ge_s(),
                };
            }
            (ty, Eq | Ne) if is_ptr(ty) => {
                let func = match ty {
                    Ty::Str => self.rt("check_str_eq"),
                    _ => self.helper_func(Helper::Eq(ty.clone())),
                };
                self.borrowing(func, &[ty.clone(), ty.clone()]);
                if op == Ne {
                    self.f().i32_eqz();
                }
            }
            _ => return unsupported(span),
        }
        Ok(())
    }
}
