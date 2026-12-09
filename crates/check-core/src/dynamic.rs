use std::rc::Rc;

use indexmap::IndexMap;

use check_runtime::dynamic::Dyn;

use crate::checker::{DYN, PARSE_ERROR, RESULT, SHAPE_ERROR};
use crate::value::{Record, Value};

type Parsed = Result<Value, (usize, usize)>;

pub fn parse_json(text: &str) -> Value {
    result(check_runtime::dynamic::parse_json(text).map(to_value))
}

pub fn parse_data(text: &str) -> Value {
    result(check_runtime::dynamic::parse_data(text).map(to_value))
}

fn to_value(d: Dyn) -> Value {
    match d {
        Dyn::Bool(b) => variant("Bool", Value::Bool(b)),
        Dyn::Int(n) => variant("Int", Value::Int(n)),
        Dyn::Float(x) => variant("Float", Value::Float(x)),
        Dyn::String(s) => string(&s),
        Dyn::List(items) => list(items.into_iter().map(|i| i.map(to_value))),
        Dyn::Object(fields) => object(fields.into_iter().map(|(k, v)| (k, v.map(to_value)))),
    }
}

fn result(parsed: Parsed) -> Value {
    match parsed {
        Ok(value) => ok(value),
        Err((line, column)) => err(object_of(
            PARSE_ERROR,
            &["line", "column"],
            vec![Value::Int(line as i64), Value::Int(column as i64)],
        )),
    }
}

pub fn ok(value: Value) -> Value {
    result_variant("Ok", value)
}

pub fn err(value: Value) -> Value {
    result_variant("Err", value)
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

pub fn shape_error(path: String, expected: String) -> Value {
    object_of(
        SHAPE_ERROR,
        &["path", "expected"],
        vec![Value::Str(path.into()), Value::Str(expected.into())],
    )
}

fn object_of(class: &str, names: &[&str], fields: Vec<Value>) -> Value {
    Value::Object(Rc::new(Record {
        name: class.into(),
        ty: class.into(),
        by_fields: false,
        field_names: Some(names.iter().map(|&n| n.into()).collect()),
        fields,
    }))
}

pub fn entry<'v>(fields: &'v IndexMap<Value, Value>, key: &str) -> Option<&'v Value> {
    fields.get(&Value::Str(key.into())).and_then(present)
}

pub fn present(item: &Value) -> Option<&Value> {
    match item {
        Value::Some(v) => Some(v),
        _ => None,
    }
}

fn maybe(v: Option<Value>) -> Value {
    v.map_or(Value::None, |v| Value::Some(Rc::new(v)))
}

pub fn get(dyn_value: &Value, key: &Value) -> Value {
    let Value::Variant(r) = dyn_value else {
        return Value::None;
    };
    match (&r.fields[0], key) {
        (Value::List(items), Value::Int(i)) => {
            (usize::try_from(*i).ok().and_then(|i| items.get(i).cloned())).unwrap_or(Value::None)
        }
        (Value::Map(fields), key) => fields.get(key).cloned().unwrap_or(Value::None),
        _ => Value::None,
    }
}

pub fn variant(name: &str, value: Value) -> Value {
    Value::Variant(Rc::new(Record {
        name: name.into(),
        ty: DYN.into(),
        by_fields: false,
        field_names: None,
        fields: vec![value],
    }))
}

fn string(s: &str) -> Value {
    variant("String", Value::Str(s.into()))
}

fn list(items: impl Iterator<Item = Option<Value>>) -> Value {
    variant("List", Value::List(Rc::new(items.map(maybe).collect())))
}

fn object(fields: impl Iterator<Item = (String, Option<Value>)>) -> Value {
    let entries: IndexMap<Value, Value> = fields
        .map(|(k, v)| (Value::Str(k.into()), maybe(v)))
        .collect();
    variant("Object", Value::Map(Rc::new(entries)))
}

pub fn from_value(value: &Value) -> Option<Value> {
    Some(match value {
        Value::Int(n) => variant("Int", Value::Int(*n)),
        Value::Float(x) => variant("Float", Value::Float(*x)),
        Value::Bool(b) => variant("Bool", Value::Bool(*b)),
        Value::Str(s) => string(s),
        Value::List(items) => list(items.iter().map(from_value)),
        Value::Set(items) => list(items.iter().map(from_value)),
        Value::Map(entries) => object(entries.iter().map(|(k, v)| (k.display(), from_value(v)))),
        Value::Some(v) => return from_value(v),
        Value::Cell(v) | Value::SharedBox(v) => return from_value(&v.borrow()),
        Value::Variant(r) if &*r.ty == DYN => value.clone(),
        Value::Variant(r) if r.fields.is_empty() => string(&r.name),
        Value::Variant(r) => {
            let mut fields = present_fields(r);
            fields.insert(0, ("type".to_string(), Some(string(&r.name))));
            object(fields.into_iter())
        }
        Value::Object(r) | Value::Record(r) if r.field_names.is_some() => {
            object(present_fields(r).into_iter())
        }
        Value::Record(r) => list(r.fields.iter().map(from_value)),
        _ => return None,
    })
}

fn present_fields(r: &Record) -> Vec<(String, Option<Value>)> {
    (r.fields.iter().enumerate())
        .filter_map(|(i, v)| {
            let name = match &r.field_names {
                Some(names) => names[i].to_string(),
                None => i.to_string(),
            };
            Some((name, Some(from_value(v)?)))
        })
        .collect()
}
