//! Python `dictdiffer.diff` (dictdiffer 0.9.0), the part the migrator uses.
//!
//! The migrator calls `dictdiffer.diff(first, second)` with the default
//! arguments: no `ignore`, no `path_limit`, no `expand`, the default float
//! `tolerance`. The structures hold dicts, lists and scalars, never sets.
//! The Python generator is eager here: it returns the full list of events.
//! The path is always a list; Python gives a dotted string when no key holds
//! a dot, and `DiffMixin.dictDifferChanges` splits it back into the list.

use crate::python::python_eq;
use serde_json::Value;

/// One key of a diff path: a dict key or a list index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathKey {
    Key(String),
    Index(usize),
}

impl PathKey {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            PathKey::Key(key) => Some(key),
            PathKey::Index(_) => None,
        }
    }
}

/// The payload of one event: the `(key, value)` pairs of `add` and
/// `remove`, or the `(old, new)` values of `change`.
#[derive(Clone, Debug)]
pub enum Changes {
    Pairs(Vec<(PathKey, Value)>),
    Values(Value, Value),
}

/// One diff event: `add`, `remove` or `change`, its path and its payload.
pub type DiffEvent = (&'static str, Vec<PathKey>, Changes);

pub const ADD: &str = "add";
pub const REMOVE: &str = "remove";
pub const CHANGE: &str = "change";

/// Python `sys.float_info.epsilon`, the default `tolerance`.
const EPSILON: f64 = f64::EPSILON;

/// Compare two dicts or lists and return the differences.
pub fn diff(first: &Value, second: &Value) -> Vec<DiffEvent> {
    let mut events = Vec::new();
    diff_recursive(first, second, &[], &mut events);
    events
}

fn diff_recursive(first: &Value, second: &Value, node: &[PathKey], events: &mut Vec<DiffEvent>) {
    let (intersection, addition, deletion): (Vec<PathKey>, Vec<PathKey>, Vec<PathKey>) =
        match (first, second) {
            (Value::Object(a), Value::Object(b)) => (
                a.keys()
                    .filter(|key| b.contains_key(*key))
                    .map(|key| PathKey::Key(key.clone()))
                    .collect(),
                b.keys()
                    .filter(|key| !a.contains_key(*key))
                    .map(|key| PathKey::Key(key.clone()))
                    .collect(),
                a.keys()
                    .filter(|key| !b.contains_key(*key))
                    .map(|key| PathKey::Key(key.clone()))
                    .collect(),
            ),
            (Value::Array(a), Value::Array(b)) => {
                let shortest = a.len().min(b.len());
                (
                    (0..shortest).map(PathKey::Index).collect(),
                    (shortest..b.len()).map(PathKey::Index).collect(),
                    (shortest..a.len()).rev().map(PathKey::Index).collect(),
                )
            }
            _ => {
                if are_different(first, second, EPSILON) {
                    events.push((
                        CHANGE,
                        node.to_vec(),
                        Changes::Values(first.clone(), second.clone()),
                    ));
                }
                return;
            }
        };
    for key in &intersection {
        let mut child = node.to_vec();
        child.push(key.clone());
        diff_recursive(lookup(first, key), lookup(second, key), &child, events);
    }
    if !addition.is_empty() {
        let pairs = addition
            .iter()
            .map(|key| (key.clone(), lookup(second, key).clone()))
            .collect();
        events.push((ADD, node.to_vec(), Changes::Pairs(pairs)));
    }
    if !deletion.is_empty() {
        let pairs = deletion
            .iter()
            .map(|key| (key.clone(), lookup(first, key).clone()))
            .collect();
        events.push((REMOVE, node.to_vec(), Changes::Pairs(pairs)));
    }
}

fn lookup<'a>(value: &'a Value, key: &PathKey) -> &'a Value {
    match key {
        PathKey::Key(name) => &value[name.as_str()],
        PathKey::Index(index) => &value[*index],
    }
}

/// Python `dictdiffer.utils.are_different`.
fn are_different(first: &Value, second: &Value, tolerance: f64) -> bool {
    if python_eq(first, second) {
        return false;
    }
    let number = |value: &Value| match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    };
    if let (Some(a), Some(b)) = (number(first), number(second)) {
        if a.is_nan() || b.is_nan() {
            return !(a.is_nan() && b.is_nan());
        }
        // Python math.isclose(a, b, rel_tol=tolerance, abs_tol=0).
        let close = a == b || (a - b).abs() <= tolerance * a.abs().max(b.abs());
        return !close;
    }
    true
}
