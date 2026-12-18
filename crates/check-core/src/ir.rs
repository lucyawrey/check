use std::collections::HashMap;

pub use check_runtime::Panic;

use crate::ast::{BinOp, UnOp};
use crate::diag::Span;
use crate::types::Ty;

pub const CELL: &str = "shared cell";
pub const BOXED: &str = "boxed";

pub type FuncId = usize;
pub type LocalId = usize;
pub type GlobalId = usize;

pub struct Program {
    pub funcs: Vec<Func>,
    pub globals: Vec<Ty>,
    pub main: FuncId,
    /// Under `check test`, a function for each test that runs `main`, then the test.
    pub tests: Vec<FuncId>,
    pub classes: HashMap<String, Class>,
    pub enums: HashMap<String, Enum>,
    pub types: Vec<Ty>,
    pub implementers: HashMap<String, Vec<usize>>,
    pub to_string: HashMap<String, FuncId>,
}

pub struct Enum {
    pub params: Vec<String>,
    pub variants: Vec<Variant>,
}

pub struct Variant {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
}

pub struct Class {
    pub params: Vec<String>,
    pub fields: Vec<(String, Ty)>,
    pub shared: bool,
    pub eq: bool,
}

pub struct Func {
    pub name: String,
    pub params: usize,
    pub refs: Vec<LocalId>,
    pub locals: Vec<Ty>,
    pub ret: Ty,
    pub body: Expr,
    pub captures: Option<Vec<Ty>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Root {
    Local(LocalId),
    Global(GlobalId),
}

#[derive(Debug, Clone)]
pub enum Step {
    Field(usize),
    Index(Expr),
    Key(Expr),
}

#[derive(Debug, Clone)]
pub struct Place {
    pub root: Root,
    pub root_ty: Ty,
    pub steps: Vec<(Step, Ty)>,
}

impl Place {
    pub fn ty(&self) -> &Ty {
        self.steps.last().map_or(&self.root_ty, |(_, ty)| ty)
    }
}

#[derive(Debug, Clone)]
pub enum Arg {
    Value(Expr),
    Ref(Place),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ListOp {
    Push,
    Pop,
    Insert,
    RemoveAt,
    Put,
    Add,
    Remove,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub ty: Ty,
    pub span: Span,
    pub kind: ExprKind,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(String),
    Local(LocalId),
    Global(GlobalId),
    Let(LocalId, Box<Expr>),
    SetLocal(LocalId, Box<Expr>),
    SetGlobal(GlobalId, Box<Expr>),
    ToFloat(Box<Expr>),
    Text(Box<Expr>),
    Concat(Vec<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call(FuncId, Vec<Arg>),
    External(String, Vec<Expr>),
    Print(Box<Expr>),
    Block(Vec<Expr>),
    If(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
    While(Box<Expr>, Box<Expr>),
    ForRange {
        var: LocalId,
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: Box<Expr>,
        body: Box<Expr>,
    },
    Break,
    Continue,
    Return(Option<Box<Expr>>),
    Some(Box<Expr>),
    None,
    Coalesce(Box<Expr>, Box<Expr>),
    OrPanic(Box<Expr>, Box<Expr>),
    Panic(Panic, Box<Expr>),
    Stop(Option<Box<Expr>>),
    Same(Box<Expr>, Box<Expr>),
    Variant(usize, Vec<Expr>),
    IsVariant(Box<Expr>, usize),
    VariantField(Box<Expr>, usize, usize),
    IsSome(Box<Expr>),
    Unwrap(Box<Expr>),
    Bind(LocalId, Box<Expr>),
    Declare(LocalId),
    Seq(Vec<Expr>),
    Slice(Box<Expr>, usize, usize),
    /// A list sliced by a `Range` value, clamped to the list.
    SliceRange(Box<Expr>, Box<Expr>),
    Unreachable,
    Lambda {
        func: FuncId,
        captures: Vec<Expr>,
        sig: String,
    },
    CallValue(Box<Expr>, Vec<Expr>),
    Capture(usize),
    IsType(Box<Expr>, usize),
    Record(Vec<Expr>),
    Field(Box<Expr>, usize),
    List(Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Empty,
    Contains(Box<Expr>, Box<Expr>),
    Length(Box<Expr>),
    Write(Place, Box<Expr>),
    ListOp(ListOp, Place, Vec<Expr>),
    ForList {
        var: LocalId,
        list: Box<Expr>,
        body: Box<Expr>,
    },
}

impl Expr {
    pub fn may_exit(&self) -> bool {
        let place = |p: &Place| {
            (p.steps.iter())
                .any(|(step, _)| matches!(step, Step::Index(e) | Step::Key(e) if e.may_exit()))
        };
        let args = |args: &[Arg]| {
            args.iter().any(|a| match a {
                Arg::Value(e) => e.may_exit(),
                Arg::Ref(p) => place(p),
            })
        };
        let any = |items: &[Expr]| items.iter().any(Expr::may_exit);
        match &self.kind {
            ExprKind::Break | ExprKind::Continue | ExprKind::Return(_) => true,
            ExprKind::Let(_, e)
            | ExprKind::SetLocal(_, e)
            | ExprKind::SetGlobal(_, e)
            | ExprKind::ToFloat(e)
            | ExprKind::Text(e)
            | ExprKind::Unary(_, e)
            | ExprKind::Print(e)
            | ExprKind::Some(e)
            | ExprKind::Panic(_, e)
            | ExprKind::IsVariant(e, _)
            | ExprKind::VariantField(e, ..)
            | ExprKind::IsSome(e)
            | ExprKind::Unwrap(e)
            | ExprKind::Bind(_, e)
            | ExprKind::Slice(e, ..)
            | ExprKind::IsType(e, _)
            | ExprKind::Field(e, _)
            | ExprKind::Length(e) => e.may_exit(),
            ExprKind::Binary(_, a, b)
            | ExprKind::Coalesce(a, b)
            | ExprKind::OrPanic(a, b)
            | ExprKind::Same(a, b)
            | ExprKind::Index(a, b)
            | ExprKind::SliceRange(a, b)
            | ExprKind::Contains(a, b)
            | ExprKind::While(a, b) => a.may_exit() || b.may_exit(),
            ExprKind::If(a, b, c) => {
                a.may_exit() || b.may_exit() || c.as_ref().is_some_and(|c| c.may_exit())
            }
            ExprKind::ForRange {
                start,
                end,
                inclusive,
                body,
                ..
            } => start.may_exit() || end.may_exit() || inclusive.may_exit() || body.may_exit(),
            ExprKind::ForList { list, body, .. } => list.may_exit() || body.may_exit(),
            ExprKind::Stop(e) => e.as_ref().is_some_and(|e| e.may_exit()),
            ExprKind::Concat(items)
            | ExprKind::External(_, items)
            | ExprKind::Block(items)
            | ExprKind::Seq(items)
            | ExprKind::Variant(_, items)
            | ExprKind::Record(items)
            | ExprKind::List(items)
            | ExprKind::Lambda {
                captures: items, ..
            } => any(items),
            ExprKind::CallValue(f, items) => f.may_exit() || any(items),
            ExprKind::Call(_, a) => args(a),
            ExprKind::Write(p, e) => place(p) || e.may_exit(),
            ExprKind::ListOp(_, p, items) => place(p) || any(items),
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Local(_)
            | ExprKind::Global(_)
            | ExprKind::None
            | ExprKind::Declare(_)
            | ExprKind::Unreachable
            | ExprKind::Capture(_)
            | ExprKind::Empty => false,
        }
    }
}
