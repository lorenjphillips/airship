use airship_protocol::{CommandId, catalog};
use serde_json::{Value, json};
use std::collections::HashSet;

#[test]
fn command_ids_match_catalog_paths_and_serde_names() -> Result<(), serde_json::Error> {
    let mut remaining: HashSet<_> = CommandId::ALL.iter().copied().collect();
    assert_eq!(remaining.len(), CommandId::ALL.len());

    for spec in catalog::COMMANDS {
        let path = spec.path.join(" ");
        assert!(remaining.remove(&spec.id), "{path}");
        assert_eq!(catalog::find(&path).map(|entry| entry.id), Some(spec.id));

        let serde_name = match spec.id {
            CommandId::InternalRuntimeHelper => "InternalRuntimeHelper",
            CommandId::InternalProviderInUse => "InternalProviderInUse",
            _ => &path,
        };
        assert_eq!(serde_json::to_value(spec.id)?, json!(serde_name));
        assert_eq!(
            serde_json::from_value::<CommandId>(json!(serde_name))?,
            spec.id
        );
        if serde_name != path {
            assert!(serde_json::from_value::<CommandId>(Value::String(path)).is_err());
        }
    }
    assert!(remaining.is_empty(), "{remaining:?}");
    Ok(())
}

#[test]
fn title_precedes_rename_in_all_with_reversed_discriminants() {
    assert!(
        CommandId::ALL
            .windows(2)
            .any(|ids| ids == [CommandId::Title, CommandId::Rename])
    );
    assert_eq!(CommandId::Rename as usize + 1, CommandId::Title as usize);
}
