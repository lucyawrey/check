use check_syntax::ast::{Arg, Expr, ExprKind, StrSeg, UnOp};
use check_syntax::diag::{Severity, Sources, Span};
use check_syntax::{lexer, parser};

pub enum Dyn {
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<Option<Dyn>>),
    Object(Vec<(String, Option<Dyn>)>),
}

pub type Parsed = Result<Dyn, (usize, usize)>;

pub fn parse_json(text: &str) -> Parsed {
    match serde_json::from_str(text) {
        Ok(json) => from_json(json).ok_or((1, 1)),
        Err(e) => Err((e.line().max(1), e.column().max(1))),
    }
}

pub fn parse_data(text: &str) -> Parsed {
    let mut sources = Sources::default();
    let base = sources.add("", text);
    let mut diags = Vec::new();
    let tokens = lexer::lex(text, base, true, &mut diags);
    let file = parser::parse_data(tokens, text, base, &mut 0, &mut diags);
    let parsed = match diags.iter().find(|d| d.severity == Severity::Error) {
        Some(d) => Err(d.span),
        None => from_data(&file.value).and_then(|v| v.ok_or(file.value.span)),
    };
    parsed.map_err(|span| {
        let (_, line, column, _) = sources.locate(span.start);
        (line, column)
    })
}

fn from_json(json: serde_json::Value) -> Option<Dyn> {
    use serde_json::Value as Json;
    Some(match json {
        Json::Null => return None,
        Json::Bool(b) => Dyn::Bool(b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Dyn::Int(i),
            None => Dyn::Float(n.as_f64()?),
        },
        Json::String(s) => Dyn::String(s),
        Json::Array(items) => Dyn::List(items.into_iter().map(from_json).collect()),
        Json::Object(fields) => {
            Dyn::Object(fields.into_iter().map(|(k, v)| (k, from_json(v))).collect())
        }
    })
}

fn from_data(e: &Expr) -> Result<Option<Dyn>, Span> {
    let value = match &e.kind {
        ExprKind::Int(n) => Dyn::Int(*n),
        ExprKind::Float(x) => Dyn::Float(*x),
        ExprKind::Bool(b) => Dyn::Bool(*b),
        ExprKind::Unary(UnOp::Neg, x) => match x.kind {
            ExprKind::Int(n) => Dyn::Int(-n),
            ExprKind::Float(f) => Dyn::Float(-f),
            _ => return Err(e.span),
        },
        ExprKind::Str(segs) => match &segs[..] {
            [] => Dyn::String(String::new()),
            [StrSeg::Text(s)] => Dyn::String(s.clone()),
            _ => return Err(e.span),
        },
        ExprKind::Name(n) if n == "None" => return Ok(None),
        ExprKind::Name(n) => Dyn::String(n.clone()),
        ExprKind::Field(base, name) if written_name(base).is_some() => Dyn::String(name.clone()),
        ExprKind::List(items) => Dyn::List(items.iter().map(from_data).collect::<Result<_, _>>()?),
        ExprKind::Map(entries) => {
            let mut fields = Vec::new();
            for (k, v) in entries {
                let ExprKind::Str(segs) = &k.kind else {
                    return Err(k.span);
                };
                let key = match &segs[..] {
                    [] => String::new(),
                    [StrSeg::Text(s)] => s.clone(),
                    _ => return Err(k.span),
                };
                fields.push((key, from_data(v)?));
            }
            Dyn::Object(fields)
        }
        ExprKind::Record(args) if args.iter().all(|a| a.name.is_none()) => {
            Dyn::List((args.iter().map(|a| from_data(&a.value))).collect::<Result<_, _>>()?)
        }
        ExprKind::Record(args) => Dyn::Object(fields(args, e.span)?),
        ExprKind::Call(callee, args) => {
            let name = written_name(callee).ok_or(e.span)?;
            if name == "Some" {
                let [arg] = &args[..] else {
                    return Err(e.span);
                };
                return from_data(&arg.value);
            }
            tagged(name, args, e.span)?
        }
        ExprKind::Method(base, method, args) => {
            let base = written_name(base).ok_or(e.span)?;
            tagged(format!("{base}.{method}"), args, e.span)?
        }
        _ => return Err(e.span),
    };
    Ok(Some(value))
}

fn tagged(name: String, args: &[Arg], span: Span) -> Result<Dyn, Span> {
    let mut fields = fields(args, span)?;
    fields.insert(0, ("type".to_string(), Some(Dyn::String(name))));
    Ok(Dyn::Object(fields))
}

fn fields(args: &[Arg], span: Span) -> Result<Vec<(String, Option<Dyn>)>, Span> {
    let named = args.iter().all(|a| a.name.is_some());
    if !named && args.iter().any(|a| a.name.is_some()) {
        return Err(span);
    }
    let mut fields = Vec::new();
    for (i, a) in args.iter().enumerate() {
        let key = a.name.clone().unwrap_or_else(|| i.to_string());
        if key == "type" {
            return Err(a.value.span);
        }
        fields.push((key, from_data(&a.value)?));
    }
    Ok(fields)
}

fn written_name(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Name(n) => Some(n.clone()),
        ExprKind::Field(base, name) => Some(format!("{}.{name}", written_name(base)?)),
        _ => None,
    }
}
