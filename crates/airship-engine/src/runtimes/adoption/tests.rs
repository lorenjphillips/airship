use super::*;
use std::fs;

#[test]
fn explicit_home_is_owned_and_adapter_specific() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-adopt-home-{}",
        crate::units::new_launch_id()?
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let uid = root.metadata()?.uid();
    let environment = BTreeMap::from([
        ("HOME".into(), root.join("configured").display().to_string()),
        (
            "CLAUDE_CONFIG_DIR".into(),
            "/fixture/configured-claude".into(),
        ),
        ("CODEX_HOME".into(), "/fixture/configured-codex".into()),
    ]);
    for (adapter, variable, other) in [
        (ReadAdapter::Claude, "CLAUDE_CONFIG_DIR", "CODEX_HOME"),
        (ReadAdapter::Codex, "CODEX_HOME", "CLAUDE_CONFIG_DIR"),
    ] {
        let selected = adapter.adoption_environment(&environment, Some(&root), uid)?;
        assert_eq!(adapter.config_home(&selected), root);
        assert_eq!(selected[other], environment[other]);
        assert_eq!(selected["HOME"], environment["HOME"]);
        assert_ne!(selected[variable], environment[variable]);
        assert_eq!(
            adapter.adoption_environment(&environment, None, uid)?,
            environment
        );
        for path in [Path::new("relative"), &root.join("missing")] {
            assert!(
                adapter
                    .adoption_environment(&environment, Some(path), uid)
                    .is_err()
            );
        }
        assert!(
            adapter
                .adoption_environment(&environment, Some(&root), uid + 1)
                .is_err()
        );
        let file = root.join(variable);
        fs::write(&file, b"fixture")?;
        assert!(
            adapter
                .adoption_environment(&environment, Some(&file), uid)
                .is_err()
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
