use asqueel_migration::{
    database_for, migrate, migration_plan,
    readers::{base_reader::TableMap, BaseReader, MysqlReader},
    JsonStructureProducer,
};
use serde_json::{json, Map, Value};

#[test]
fn mysql_matches_only_an_explicit_index_with_the_same_ordered_key() {
    let names = ["explicit", "constraint_only", "reversed", "ordinary"];
    let key = ("app".to_owned(), "test".to_owned());
    let mut desired = json!({"root":{"schemas":{"app":{"tables":{"test":{"indexes":{}}}}}}});
    let mut constraints = TableMap::new();
    let mut indexes = TableMap::new();
    for name in names {
        if name != "constraint_only" {
            desired["root"]["schemas"]["app"]["tables"]["test"]["indexes"][name] = json!({"attributes":{"unique":name!="ordinary","index_name":name,"columns":{"a":null,"b":null}}});
        }
        let columns = if name == "reversed" {
            json!({"b":null,"a":null})
        } else {
            json!({"a":"DESC","b":null})
        };
        indexes.entry(key.clone()).or_default().insert(
            name.into(),
            json!({"unique":true,"constraint_type":"UNIQUE","columns":columns}),
        );
    }
    constraints.entry(key.clone()).or_default().insert(
        "UNIQUE".to_owned(),
        Value::Object(
            names
                .into_iter()
                .map(|n| (n.to_owned(), Value::Null))
                .collect(),
        ),
    );
    MysqlReader::new(Map::new()).match_unique_indexes(&desired, &mut constraints, &mut indexes);
    assert_eq!(indexes[&key]["explicit"]["columns"]["a"], "DESC");
    for name in names {
        assert_eq!(
            constraints[&key]["UNIQUE"].get(name).is_some(),
            name != "explicit"
        );
        assert_eq!(
            indexes[&key][name]["constraint_type"].is_null(),
            name == "explicit"
        );
    }
}

#[test]
fn sqlite_unique_indexes_converge() {
    for columns in [json!(["units"]), json!(["units", "batch"])] {
        let path = std::env::temp_dir().join(format!(
            "unique-{}-{}.db",
            std::process::id(),
            columns.as_array().unwrap().len()
        ));
        assert!(!path.exists());
        let mut db = database_for(
            "sqlite",
            json!({"dbname":path}).as_object().unwrap().clone(),
            Some(vec!["main".into()]),
            None,
            None,
            None,
        )
        .unwrap();
        let desired=JsonStructureProducer::new(json!({"db":"demo","schemas":[{"name":"main","tables":[{
            "name":"inventory","pkey":"id","columns":[{"name":"id","dtype":"I"},{"name":"units","dtype":"I"},{"name":"batch","dtype":"I"}],
            "indexes":[{"name":"uq_units","columns":columns,"unique":true}]
        }]}]})).unwrap().get_json_struct().unwrap();
        let plan = migration_plan(&mut *db, &desired, true, false, false, false, true).unwrap();
        assert!(plan["sql"]
            .as_str()
            .unwrap()
            .contains("CREATE UNIQUE INDEX"));
        let applied = migrate(&mut *db, &desired, Some(&plan), false, false, false, true).unwrap();
        assert_eq!(applied["verified"], true);
        for remove in [false, true] {
            let follow =
                migration_plan(&mut *db, &desired, true, remove, false, false, true).unwrap();
            assert_eq!(follow["empty"], true);
            assert_eq!(follow["skipped"], json!([]));
            assert_eq!(follow["sql"].as_str().unwrap().trim(), "");
        }
        db.close_connection();
        std::fs::remove_file(path).unwrap();
    }
}
