//! Python value semantics that the reference code relies on.
//!
//! The reference works on Python dicts and lists. The port keeps them as
//! `serde_json::Value`. These functions give the Python meaning of the
//! built-in operations the reference uses: `bool(value)`, `a == b`,
//! `defaultdict.__getitem__` and `json.dumps(value, sort_keys=True)`.

use serde_json::{Map, Value};

/// Python `bool(value)`.
pub fn python_bool(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `bool(dict.get(key))` on an optional value.
pub fn python_bool_opt(value: Option<&Value>) -> bool {
    value.is_some_and(python_bool)
}

/// Python numeric value of a bool or a number, for `True == 1`.
fn numeric(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

/// Python `first == second`.
pub fn python_eq(first: &Value, second: &Value) -> bool {
    match (first, second) {
        (Value::Null, Value::Null) => true,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| python_eq(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, x)| b.get(key).is_some_and(|y| python_eq(x, y)))
        }
        (Value::Number(a), Value::Number(b)) => match (a.as_i64(), b.as_i64()) {
            (Some(x), Some(y)) => x == y,
            _ => numeric(first) == numeric(second),
        },
        _ => match (numeric(first), numeric(second)) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
    }
}

/// Python `defaultdict.__getitem__` on a `nested_defaultdict`: return the
/// child `key` of `node`, created as an empty dict when it is missing.
pub fn getitem<'a>(node: &'a mut Value, key: &str) -> &'a mut Value {
    if node.is_null() {
        *node = Value::Object(Map::new());
    }
    let Value::Object(map) = node else {
        panic!("getitem on a value that is not a dict");
    };
    map.entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()))
}

/// Python `getitem` along a path of keys.
pub fn getpath<'a>(node: &'a mut Value, path: &[&str]) -> &'a mut Value {
    path.iter().fold(node, |current, key| getitem(current, key))
}

/// Python `dict.setdefault(key, [])`.
pub fn setdefault_list<'a>(node: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    let child = getitem_or(node, key, Value::Array(Vec::new()));
    match child {
        Value::Array(items) => items,
        _ => panic!("setdefault on a value that is not a list"),
    }
}

/// Python `dict.setdefault(key, default)`.
pub fn getitem_or<'a>(node: &'a mut Value, key: &str, default: Value) -> &'a mut Value {
    if node.is_null() {
        *node = Value::Object(Map::new());
    }
    let Value::Object(map) = node else {
        panic!("setdefault on a value that is not a dict");
    };
    map.entry(key.to_string()).or_insert(default)
}

/// Python `json.dumps(value, sort_keys=True)` with the default separators
/// `', '` and `': '` and `ensure_ascii=True`.
pub fn json_dumps(value: &Value) -> String {
    let mut out = String::new();
    dump(value, &mut out);
    out
}

fn dump(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&float_repr(number)),
        Value::String(text) => dump_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (position, item) in items.iter().enumerate() {
                if position > 0 {
                    out.push_str(", ");
                }
                dump(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (position, key) in keys.iter().enumerate() {
                if position > 0 {
                    out.push_str(", ");
                }
                dump_string(key, out);
                out.push_str(": ");
                dump(&map[key.as_str()], out);
            }
            out.push('}');
        }
    }
}

/// Python `repr` of an int or a float.
fn float_repr(number: &serde_json::Number) -> String {
    if number.is_i64() || number.is_u64() {
        return number.to_string();
    }
    let float = number.as_f64().unwrap_or(0.0);
    if float.fract() == 0.0 && float.abs() < 1e16 {
        return format!("{float:.1}");
    }
    let text = format!("{float:?}");
    match text.split_once('e') {
        Some((mantissa, exponent)) if !exponent.starts_with('-') => {
            format!("{mantissa}e+{exponent:0>2}")
        }
        Some((mantissa, exponent)) => {
            format!("{mantissa}e-{:0>2}", &exponent[1..])
        }
        None => text,
    }
}

fn dump_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(character),
            _ => {
                let mut units = [0u16; 2];
                for unit in character.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Python `template.format(**arguments)` for named fields and the `{{` and
/// `}}` escapes.
pub fn str_format(template: &str, arguments: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(position) = rest.find(['{', '}']) {
        out.push_str(&rest[..position]);
        let tail = &rest[position..];
        if let Some(after) = tail.strip_prefix("{{") {
            out.push('{');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("}}") {
            out.push('}');
            rest = after;
        } else if let Some(stripped) = tail.strip_prefix('{') {
            let end = stripped.find('}').expect("closed format field");
            let name = &stripped[..end];
            let value = arguments
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value)
                .expect("format argument");
            out.push_str(value);
            rest = &stripped[end + 1..];
        } else {
            panic!("single '}}' in format string");
        }
    }
    out.push_str(rest);
    out
}

/// Python `str(value)` inside an f-string.
pub fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => other.to_string(),
    }
}

/// Python `d.get(key)` for a value that is a string or None.
pub fn get_str<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// Python `bool(d.get(key))`.
pub fn get_bool(value: &Value, key: &str) -> bool {
    python_bool_opt(value.get(key))
}

/// Python `d[key]` for a value that is a string.
pub fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// Python `repr(text)` of a string.
pub fn python_repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for character in text.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python `repr(value)`.
pub fn python_repr(value: &Value) -> String {
    match value {
        Value::String(text) => python_repr_str(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, item)| format!("{}: {}", python_repr_str(key), python_repr(item)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => python_str(other),
    }
}
