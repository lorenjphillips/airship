use airship_protocol::schema;
use serde_json::Value;
use std::path::Path;

#[test]
fn schema_bytes_match_reference() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(schema::SCHEMAS.len(), 49);
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    for (name, source) in schema::SCHEMAS {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/reference-schemas/{name}.json"));
        if !additions["schemas"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v == name)
        {
            if additions["schema_fields"].get(*name).is_some() {
                let mut native: Value = serde_json::from_str(source)?;
                let reference: Value = serde_json::from_slice(&std::fs::read(path)?)?;
                remove_schema_fields(name, &mut native, &reference)?;
                assert_eq!(native, reference, "{name}");
            } else {
                assert_eq!(source.as_bytes(), std::fs::read(path)?, "{name}");
            }
        } else {
            assert!(
                !path.exists(),
                "native schema already present in reference: {name}"
            );
        }
        let _: Value = serde_json::from_str(source)?;
    }
    Ok(())
}
fn remove_schema_fields(
    name: &str,
    native: &mut Value,
    reference: &Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    if let Some(replacements) = additions["schema_replacements"][name].as_object() {
        for (pointer, change) in replacements {
            assert_eq!(reference.pointer(pointer), Some(&change["before"]));
            let value = native.pointer_mut(pointer).ok_or("missing changed field")?;
            assert_eq!(*value, change["after"]);
            *value = change["before"].clone();
        }
    }
    for (pointer, expected) in additions["schema_fields"][name]
        .as_object()
        .ok_or("missing schema additions")?
    {
        if let Some(additions) = expected.as_array() {
            let values = native
                .pointer_mut(pointer)
                .and_then(Value::as_array_mut)
                .ok_or("missing extended values")?;
            let prior = reference
                .pointer(pointer)
                .and_then(Value::as_array)
                .ok_or("missing reference values")?;
            for value in additions {
                assert_eq!(values.iter().filter(|saved| *saved == value).count(), 1);
                assert!(!prior.contains(value));
            }
            values.retain(|value| !additions.contains(value));
            assert_eq!(values, prior);
        } else if let Some(field) = expected.as_str() {
            let values = native
                .pointer_mut(pointer)
                .and_then(Value::as_array_mut)
                .ok_or("missing required fields")?;
            assert_eq!(values.iter().filter(|value| *value == field).count(), 1);
            assert!(
                !reference
                    .pointer(pointer)
                    .and_then(Value::as_array)
                    .ok_or("missing reference required")?
                    .contains(expected)
            );
            values.retain(|value| value != field);
        } else {
            assert_eq!(native.pointer(pointer), Some(expected));
            assert!(reference.pointer(pointer).is_none());
            let (parent, field) = pointer.rsplit_once('/').ok_or("bad pointer")?;
            native
                .pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .ok_or("missing parent")?
                .remove(&field.replace("~1", "/").replace("~0", "~"));
        }
    }
    Ok(())
}
