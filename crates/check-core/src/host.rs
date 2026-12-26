use std::cmp::Ordering;
use std::io::{BufRead, Write};
use std::rc::Rc;

use crate::checker::ORDERING;
use crate::diag::{Code, Span};
use crate::dynamic;
use crate::interp::{BYTES_PER_STEP, BYTES_READ_PER_STEP, Flow, Panic, panic};
use crate::value::{Record, Value};

pub struct Io<'a> {
    pub input: &'a mut dyn BufRead,
    pub output: &'a mut dyn Write,
    pub random: &'a mut check_runtime::Random,
    /// Runs a program for a test's `run`; `None` outside tests.
    pub runner: Option<&'a mut Runner<'a>>,
    /// The error code the last `run` stopped with.
    pub run_error: &'a mut Option<String>,
}

/// From a program's path and input, what it printed, without its final line break, and the
/// error code it stopped with.
pub type Runner<'a> = dyn FnMut(&str, &str) -> (String, Option<String>) + 'a;

pub type HostFn = fn(&mut Io, Vec<Value>, Span) -> Result<Value, Flow>;

pub const FUNCTIONS: &[(&str, HostFn)] = &[
    ("check.std.panic", |_, a, span| {
        stop(Code::panic_called, &a[0], span)
    }),
    ("check.std.assertFailed", |_, a, span| {
        stop(Code::assert_failed, &a[0], span)
    }),
    ("check.std.expectFailed", |_, a, span| {
        stop(Code::expect_failed, &a[0], span)
    }),
    ("check.cli.input", input),
    ("check.cli.random", |io, a, span| match a[0] {
        Value::Range(lo, hi, inclusive) => match io.random.int(lo, hi, inclusive) {
            Ok(n) => Ok(Value::Int(n)),
            Err(p) => panic(crate::interp::panic_code(p), span),
        },
        _ => Ok(Value::Void),
    }),
    ("check.cli.randomFloat", |io, _, _| {
        Ok(Value::Float(io.random.float()))
    }),
    ("check.cli.runProgram", |io, a, _| {
        let runner = io
            .runner
            .as_mut()
            .expect("the checker only allows `run` in tests");
        let (output, error) = runner(text(&a[0]), text(&a[1]));
        *io.run_error = error;
        Ok(Value::Str(output.into()))
    }),
    ("check.cli.runError", |io, _, _| {
        let error = io.run_error.take();
        Ok(maybe(error.map(|e| Value::Str(e.into()))))
    }),
    ("String.upper", |_, a, _| {
        Ok(Value::Str(text(&a[0]).to_uppercase().into()))
    }),
    ("String.lower", |_, a, _| {
        Ok(Value::Str(text(&a[0]).to_lowercase().into()))
    }),
    ("String.trim", |_, a, _| {
        Ok(Value::Str(text(&a[0]).trim().into()))
    }),
    ("String.isEmpty", |_, a, _| {
        Ok(Value::Bool(text(&a[0]).is_empty()))
    }),
    ("String.isBlank", |_, a, _| {
        Ok(Value::Bool(text(&a[0]).trim().is_empty()))
    }),
    ("String.contains", |_, a, _| {
        Ok(Value::Bool(text(&a[0]).contains(text(&a[1]))))
    }),
    ("String.split", split),
    ("String.length", |_, a, _| {
        Ok(Value::Int(check_runtime::char_count(text(&a[0]))))
    }),
    ("String.chars", |_, a, _| {
        let chars = text(&a[0]).chars().map(Value::Char).collect();
        Ok(Value::List(Rc::new(chars)))
    }),
    ("String.startsWith", |_, a, _| {
        Ok(Value::Bool(text(&a[0]).starts_with(text(&a[1]))))
    }),
    ("String.endsWith", |_, a, _| {
        Ok(Value::Bool(text(&a[0]).ends_with(text(&a[1]))))
    }),
    ("String.indexOf", |_, a, _| {
        let found = check_runtime::index_of(text(&a[0]), text(&a[1]));
        Ok(maybe(found.map(Value::Int)))
    }),
    ("String.lines", |_, a, _| {
        let lines = text(&a[0]).lines().map(|l| Value::Str(l.into())).collect();
        Ok(Value::List(Rc::new(lines)))
    }),
    ("Char.isDigit", |_, a, _| {
        Ok(Value::Bool(char(&a[0]).is_ascii_digit()))
    }),
    ("Char.isLetter", |_, a, _| {
        Ok(Value::Bool(char(&a[0]).is_alphabetic()))
    }),
    ("Char.isWhitespace", |_, a, _| {
        Ok(Value::Bool(char(&a[0]).is_whitespace()))
    }),
    ("Char.upper", |_, a, _| {
        Ok(Value::Char(check_runtime::char_upper(char(&a[0]))))
    }),
    ("Char.lower", |_, a, _| {
        Ok(Value::Char(check_runtime::char_lower(char(&a[0]))))
    }),
    ("Char.code", |_, a, _| Ok(Value::Int(char(&a[0]) as i64))),
    ("Char.toString", |_, a, _| {
        Ok(Value::Str(char(&a[0]).to_string().into()))
    }),
    ("Char.compare", compare),
    ("Int.toString", |_, a, _| Ok(Value::Str(a[0].code().into()))),
    ("Float.toString", |_, a, _| {
        Ok(Value::Str(a[0].code().into()))
    }),
    ("Float.sqrt", |_, a, _| {
        Ok(Value::Float(float(&a[0]).sqrt()))
    }),
    ("Float.fixed", |_, a, span| {
        let Value::Int(digits) = a[1] else {
            return Ok(Value::Void);
        };
        match check_runtime::fixed(float(&a[0]), digits) {
            Ok(text) => Ok(Value::Str(text.into())),
            Err(p) => panic(crate::interp::panic_code(p), span),
        }
    }),
    ("Range.step", |_, a, span| match (&a[0], &a[1]) {
        (Value::Range(start, end, inclusive), Value::Int(by)) => ints(
            check_runtime::range_step(*start, *end, *inclusive, *by),
            span,
        ),
        _ => Ok(Value::Void),
    }),
    ("Range.reversed", |_, a, span| match a[0] {
        Value::Range(start, end, inclusive) => {
            ints(check_runtime::range_reversed(start, end, inclusive), span)
        }
        _ => Ok(Value::Void),
    }),
    ("Range.bounds", |_, a, _| match a[0] {
        Value::Range(start, end, inclusive) => Ok(Value::Record(Rc::new(Record::unnamed(
            None,
            vec![Value::Int(start), Value::Int(end), Value::Bool(inclusive)],
        )))),
        _ => Ok(Value::Void),
    }),
    ("Int.compare", compare),
    ("Float.compare", compare),
    ("String.compare", compare),
    ("String.replace", replace),
    ("Int.toFloat", |_, a, _| match a[0] {
        Value::Int(n) => Ok(Value::Float(n as f64)),
        _ => Ok(Value::Void),
    }),
    ("Int.parse", |_, a, _| {
        Ok(maybe(
            text(&a[0]).trim().parse::<i64>().ok().map(Value::Int),
        ))
    }),
    ("Float.parse", |_, a, _| {
        Ok(maybe(
            text(&a[0]).trim().parse::<f64>().ok().map(Value::Float),
        ))
    }),
    ("check.std.Json.parse", |_, a, _| {
        Ok(dynamic::parse_json(text(&a[0])))
    }),
    ("check.std.Data.parse", |_, a, _| {
        Ok(dynamic::parse_data(text(&a[0])))
    }),
    ("Float.round", |_, a, span| to_int(&a[0], f64::round, span)),
    ("Float.floor", |_, a, span| to_int(&a[0], f64::floor, span)),
    ("Float.ceil", |_, a, span| to_int(&a[0], f64::ceil, span)),
    ("Float.truncate", |_, a, span| {
        to_int(&a[0], f64::trunc, span)
    }),
];

fn compare(_: &mut Io, a: Vec<Value>, _: Span) -> Result<Value, Flow> {
    let order = match (&a[0], &a[1]) {
        (Value::Float(x), Value::Float(y)) => x
            .partial_cmp(y)
            .unwrap_or_else(|| x.is_nan().cmp(&y.is_nan())),
        (x, y) => x
            .compare(y)
            .expect("compare is declared on Int, Float and String"),
    };
    let name = match order {
        Ordering::Less => "Less",
        Ordering::Equal => "Equal",
        Ordering::Greater => "Greater",
    };
    Ok(Value::Variant(Rc::new(Record {
        name: name.into(),
        ty: ORDERING.into(),
        by_fields: false,
        field_names: None,
        fields: Vec::new(),
    })))
}

pub fn find(name: &str) -> Option<HostFn> {
    FUNCTIONS.iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
}

fn text(v: &Value) -> &str {
    match v {
        Value::Str(s) => s,
        _ => "",
    }
}

fn float(v: &Value) -> f64 {
    match v {
        Value::Float(f) => *f,
        _ => 0.0,
    }
}

fn char(v: &Value) -> char {
    match v {
        Value::Char(c) => *c,
        _ => '\0',
    }
}

fn maybe(v: Option<Value>) -> Value {
    v.map_or(Value::None, |v| Value::Some(Rc::new(v)))
}

fn stop(code: Code, reason: &Value, span: Span) -> Result<Value, Flow> {
    let reason = match reason {
        Value::Some(r) => Some(r.display()),
        Value::Str(r) => Some(r.to_string()),
        _ => None,
    };
    Err(Flow::Panic(Panic {
        code,
        span,
        reason,
        stack: Vec::new(),
    }))
}

fn input(io: &mut Io, args: Vec<Value>, _: Span) -> Result<Value, Flow> {
    let prompt = text(&args[0]);
    if !prompt.is_empty() {
        write!(io.output, "{prompt}").ok();
        io.output.flush().ok();
    }
    let mut line = String::new();
    Ok(match io.input.read_line(&mut line) {
        Ok(0) | Err(_) => Value::None,
        Ok(_) => {
            let trimmed = line.strip_suffix('\n').unwrap_or(&line);
            let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
            Value::Some(Rc::new(Value::Str(trimmed.into())))
        }
    })
}

pub fn steps(name: &str, args: &[Value]) -> u64 {
    let text_len = |v: &Value| match v {
        Value::Str(s) => s.len(),
        _ => 0,
    };
    let len: usize = args.iter().map(text_len).sum();
    match name {
        "Range.step" | "Range.reversed" => {
            let (Value::Range(start, end, inclusive), by) = (&args[0], args.get(1)) else {
                return 0;
            };
            let by = match by {
                Some(Value::Int(by)) => *by,
                _ => 1,
            };
            match by <= 0 || *inclusive && *end == i64::MAX {
                true => 0,
                false => (end.saturating_sub(*start).max(0) / by) as u64,
            }
        }
        "String.replace" => {
            let count = match &args[3] {
                Value::Some(n) => match **n {
                    Value::Int(n) => usize::try_from(n).unwrap_or(0),
                    _ => 0,
                },
                _ => usize::MAX,
            };
            let found = text(&args[0]).matches(text(&args[1])).take(count).count();
            ((len + found.saturating_mul(text_len(&args[2]))) / BYTES_PER_STEP) as u64
        }
        "String.chars"
        | "String.split"
        | "String.lines"
        | "check.std.Json.parse"
        | "check.std.Data.parse" => len as u64,
        _ => (len / BYTES_READ_PER_STEP) as u64,
    }
}

fn split(_: &mut Io, args: Vec<Value>, _: Span) -> Result<Value, Flow> {
    let s = text(&args[0]);
    let parts: Vec<Value> = match &args[1] {
        Value::Some(sep) => s.split(text(sep)).map(|p| Value::Str(p.into())).collect(),
        _ => s.split_whitespace().map(|p| Value::Str(p.into())).collect(),
    };
    Ok(Value::List(Rc::new(parts)))
}

/// A negative `count` replaces nothing.
fn replace(_: &mut Io, args: Vec<Value>, _: Span) -> Result<Value, Flow> {
    let (s, old, new) = (text(&args[0]), text(&args[1]), text(&args[2]));
    Ok(Value::Str(
        match &args[3] {
            Value::Some(n) => match **n {
                Value::Int(n) => s.replacen(old, new, usize::try_from(n).unwrap_or(0)),
                _ => s.to_string(),
            },
            _ => s.replace(old, new),
        }
        .into(),
    ))
}

fn to_int(v: &Value, round: fn(f64) -> f64, span: Span) -> Result<Value, Flow> {
    let Value::Float(f) = v else {
        return Ok(Value::Void);
    };
    match check_runtime::round_to_int(round(*f)) {
        Ok(n) => Ok(Value::Int(n)),
        Err(_) => panic(Code::round_out_of_range, span),
    }
}

fn ints(items: Result<Vec<i64>, check_runtime::Panic>, span: Span) -> Result<Value, Flow> {
    match items {
        Ok(items) => Ok(Value::List(Rc::new(
            items.into_iter().map(Value::Int).collect(),
        ))),
        Err(p) => panic(crate::interp::panic_code(p), span),
    }
}
