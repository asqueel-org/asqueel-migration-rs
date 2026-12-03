//! Python `diff_engine`: the `DiffMixin` methods of `SqlMigrator`.
//!
//! Python `dictDifferChanges` is a generator. The migrator handles each
//! yielded event before the generator reads the next one, and a handler can
//! change the live ORM item of a `changed` event. Here `dict_differ_changes`
//! calls `handle` once for each event that Python yields, at the same point.
//! A `changed` event carries the path of its live item in `item_path`: the
//! caller writes the changed item back to the ORM structure.

use crate::dictdiffer::{self, Changes, DiffEvent, PathKey, ADD, CHANGE, REMOVE};
use crate::exceptions::{Error, Result};
use crate::migrator::SqlMigrator;
use crate::python::{python_bool_opt, python_eq};
use serde_json::{Map, Value};

/// The keyword arguments of one Python handler call.
#[derive(Clone, Debug)]
pub struct Kw {
    pub item: Value,
    /// The path of `item` in the ORM structure, for the live items of the
    /// `changed` events.
    pub item_path: Option<Vec<PathKey>>,
    pub changed_attribute: Option<String>,
    pub oldvalue: Value,
    pub newvalue: Value,
    pub entity: String,
    pub entity_name: String,
}

impl SqlMigrator<'_, '_> {
    /// Compute the diff between the SQL structure and the ORM structure.
    pub fn diff(&self) -> Vec<DiffEvent> {
        let empty = serde_json::json!({"root": {}});
        let sql_structure = if crate::python::python_bool(&self.sql_structure) {
            self.sql_structure.clone()
        } else {
            empty
        };
        let mut sql_structure = sql_structure;
        let mut orm_structure = self.orm_structure().clone();
        let sql_root_named = python_bool_opt(sql_structure["root"].get("entity_name"));
        let orm_root_named = python_bool_opt(
            orm_structure
                .get("root")
                .and_then(|root| root.get("entity_name")),
        );
        if sql_root_named && orm_root_named {
            // The target database is selected by the connection. Once it
            // exists, its name is descriptive metadata.
            if let Some(root) = sql_structure["root"].as_object_mut() {
                root.shift_remove("entity_name");
            }
            if let Some(root) = orm_structure["root"].as_object_mut() {
                root.shift_remove("entity_name");
            }
        }
        dictdiffer::diff(&sql_structure, &orm_structure)
    }

    /// Normalize dictdiffer output into typed events, one `handle` call each.
    pub fn dict_differ_changes(
        &mut self,
        mut handle: impl FnMut(&mut Self, &str, Kw) -> Result<()>,
    ) -> Result<()> {
        for (diffevent, pathlist, difflist) in self.diff() {
            let attributes_index = Self::get_attributes_index_in_path(&pathlist);
            if diffevent == CHANGE && attributes_index < 0 {
                let item_path = pathlist[..pathlist.len().saturating_sub(1)].to_vec();
                let item = Self::get_item_from_pathlist(self.orm_structure(), &item_path).clone();
                if !item.is_object() || item.get("entity").is_none() {
                    continue;
                }
                let Changes::Values(oldvalue, newvalue) = difflist else {
                    continue;
                };
                let kw = Kw {
                    entity: text(&item["entity"]),
                    entity_name: text(&item["entity_name"]),
                    changed_attribute: pathlist.last().map(path_text),
                    oldvalue,
                    newvalue,
                    item,
                    item_path: Some(item_path),
                };
                handle(self, "changed", kw)?;
            } else if attributes_index > 0 {
                let index = attributes_index as usize;
                let item_path = pathlist[..index].to_vec();
                let changed_attributes: Vec<String> = match &difflist {
                    Changes::Pairs(pairs)
                        if (diffevent == ADD || diffevent == REMOVE)
                            && pathlist.last().and_then(PathKey::as_str) == Some("attributes") =>
                    {
                        pairs
                            .iter()
                            .filter(|(_, value)| !python_eq(value, &Value::from("_auto_")))
                            .map(|(key, _)| path_text(key))
                            .collect()
                    }
                    _ => vec![path_text(&pathlist[index + 1])],
                };
                for changed_attribute in changed_attributes {
                    let item =
                        Self::get_item_from_pathlist(self.orm_structure(), &item_path).clone();
                    let old_attributes =
                        &Self::get_item_from_pathlist(&self.sql_structure, &item_path)
                            ["attributes"];
                    let new_attributes = &item["attributes"];
                    let kw = Kw {
                        oldvalue: old_attributes
                            .get(&changed_attribute)
                            .cloned()
                            .unwrap_or(Value::Null),
                        newvalue: new_attributes
                            .get(&changed_attribute)
                            .cloned()
                            .unwrap_or(Value::Null),
                        entity: text(&item["entity"]),
                        entity_name: text(&item["entity_name"]),
                        changed_attribute: Some(changed_attribute),
                        item,
                        item_path: Some(item_path.clone()),
                    };
                    handle(self, "changed", kw)?;
                }
            } else {
                let Changes::Pairs(pairs) = difflist else {
                    return Err(Error::SqlMigrationError(
                        "dictionary update sequence element has length 2 but is not a pair"
                            .to_string(),
                    ));
                };
                let mut collection: Map<String, Value> = pairs
                    .into_iter()
                    .map(|(key, value)| (path_text(&key), value))
                    .collect();
                if python_bool_opt(collection.get("entity_name")) {
                    let name = text(&collection["entity_name"]);
                    let mut wrapped = Map::new();
                    wrapped.insert(name, Value::Object(collection));
                    collection = wrapped;
                }
                for item in collection.into_values() {
                    let kw = Kw {
                        entity: text(&item["entity"]),
                        entity_name: text(&item["entity_name"]),
                        item,
                        item_path: None,
                        changed_attribute: None,
                        oldvalue: Value::Null,
                        newvalue: Value::Null,
                    };
                    handle(self, if diffevent == ADD { "added" } else { "removed" }, kw)?;
                }
            }
        }
        Ok(())
    }

    /// Navigate a nested dictionary following a list of keys.
    pub fn get_item_from_pathlist<'v>(d: &'v Value, pathlist: &[PathKey]) -> &'v Value {
        pathlist.iter().fold(d, |current, key| match key {
            PathKey::Key(name) => &current[name.as_str()],
            PathKey::Index(index) => &current[*index],
        })
    }

    /// `get_item_from_pathlist` for the write back of a changed item.
    pub fn get_item_from_pathlist_mut<'v>(d: &'v mut Value, pathlist: &[PathKey]) -> &'v mut Value {
        pathlist.iter().fold(d, |current, key| match key {
            PathKey::Key(name) => &mut current[name.as_str()],
            PathKey::Index(index) => &mut current[*index],
        })
    }

    /// Find the position of 'attributes' in the dictdiffer path, or -1.
    pub fn get_attributes_index_in_path(pathlist: &[PathKey]) -> isize {
        pathlist
            .iter()
            .position(|key| key.as_str() == Some("attributes"))
            .map_or(-1, |position| position as isize)
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// Python `str` of a path key: a dict key, or a list index.
fn path_text(key: &PathKey) -> String {
    match key {
        PathKey::Key(name) => name.clone(),
        PathKey::Index(index) => index.to_string(),
    }
}
