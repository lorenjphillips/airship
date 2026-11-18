use super::*;

#[test]
fn title_modes_validate_host_scopes_and_resolve_overrides() -> Result<(), Box<dyn std::error::Error>>
{
    for (global, local, expected) in [
        ("generated", "off", "off"),
        ("off", "generated", "generated"),
    ] {
        let raw = json!({"self":"box-a","titles":{"mode":global},"hosts":{"box-a":{"titles":{"mode":local}}}});
        document::validate(&raw).map_err(|e| std::io::Error::other(e.message))?;
        let doc = document::Document {
            raw,
            path: PathBuf::from("/fixture/config.json"),
            controller: true,
            warnings: vec![],
        };
        let resolved = doc
            .resolved(Some("box-a"), "", Path::new("/fixture"))
            .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(resolved["titles"]["mode"], expected);
        assert!(
            doc.changed("hosts.box-a.titles.mode", Some(json!("invalid")), None)
                .is_err()
        );
        assert!(
            doc.changed("titles.mode", Some(json!("invalid")), Some("box-a"))
                .is_err()
        );
    }
    Ok(())
}
