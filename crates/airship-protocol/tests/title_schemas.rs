use serde_json::Value;

#[test]
fn title_metadata_is_on_units_not_decision_actors() -> Result<(), Box<dyn std::error::Error>> {
    for schema in [
        include_str!("../data/schemas/unit.json"),
        include_str!("../data/schemas/status.json"),
    ] {
        let schema: Value = serde_json::from_str(schema)?;
        for field in ["title", "title_source", "title_edit_supported"] {
            assert!(schema["$defs"]["unit"]["properties"].get(field).is_some());
            assert!(
                schema["$defs"]["decision"]["properties"]["answered_by"]["anyOf"][0]["properties"]
                    .get(field)
                    .is_none()
            );
        }
        for field in ["id", "name", "host"] {
            assert!(
                schema["$defs"]["unit"]["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|value| value == field))
            );
        }
    }
    Ok(())
}
