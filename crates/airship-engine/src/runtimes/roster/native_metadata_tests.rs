use super::*;
#[test]
fn native_metadata_uses_explicit_model_fields_and_version_scoped_cache()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        toml_model(b"model = \"synthetic-model\" # retained\n[projects]\nmodel = \"other\""),
        Some("synthetic-model".into())
    );
    assert_eq!(
        toml_model(b"model = 'synthetic-model'\n"),
        Some("synthetic-model".into())
    );
    assert_eq!(
        native_version(b"synthetic-runtime 1.2.3\n", b""),
        Some("1.2.3".into())
    );
    assert!(native_version(b"unknown native output", b"").is_none());
    for help in [
        "Usage of agy:\n  --ratio  Sampling ratio (default 0.5)\n",
        "--ratio VALUE (default 0.5)\n",
    ] {
        assert!(native_version(help.as_bytes(), b"").is_none());
        assert!(native_version(b"", help.as_bytes()).is_none());
    }
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch(CACHE_SCHEMA)?;
    cache(
        &connection,
        CacheRequest::Put {
            key: "models:synthetic".into(),
            version: "1.2.3".into(),
            data: json!({"models":[]}),
        },
        100,
    )?;
    assert!(
        cache(
            &connection,
            CacheRequest::Get {
                key: "models:synthetic".into(),
                version: Some("1.2.4".into()),
                max_age: 600
            },
            101
        )?
        .is_none()
    );
    assert!(
        cache(
            &connection,
            CacheRequest::Get {
                key: "models:synthetic".into(),
                version: None,
                max_age: 600
            },
            701
        )?
        .is_none()
    );
    assert!(
        cache(
            &connection,
            CacheRequest::Get {
                key: "models:synthetic".into(),
                version: Some("1.2.3".into()),
                max_age: 600
            },
            101
        )?
        .is_some()
    );
    Ok(())
}
#[test]
fn help_metadata_reads_effort_levels_from_wrapped_help() {
    let wrapped = b"  --debug-file <path>   Write debug logs\n  --effort <level>      Effort level for the current session\n                        (low, medium, high, xhigh, max)\n  --environment <id>    Create a session with a high priority\n";
    assert_eq!(
        help_metadata(wrapped)["efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    let single = b"  --effort <level>  One of low, medium or high\n  --model <model>   Model with max context\n";
    assert_eq!(
        help_metadata(single)["efforts"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(help_metadata(b"  --model <model>\n")["efforts"], json!([]));
}
