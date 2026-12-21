mod support;

use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use support::Fixture;

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

const RUNTIME: &str = r#"#!/bin/sh
root="$(dirname "$0")/.."
version="$(cat "$root/version")"
case "$*" in
  update)
    test ! -e "$root/broken" || { echo "synthetic update refused" >&2; exit 3; }
    echo 1.10.0 > "$root/version" ;;
  *--version*) echo "$version (Synthetic)" ;;
  *--help*) echo "  --effort <level>  (low, high)" ;;
  *stream-json*)
    printf '{"type":"control_response","response":{"subtype":"success","response":{"models":[{"value":"latest","resolvedModel":"synthetic-%s","displayName":"Latest"}]}}}\n' "$version" ;;
  *) echo '{"loggedIn":true}' ;;
esac
"#;

fn row(reply: &Value) -> &Value {
    &reply["data"]["updates"][0]
}

#[test]
fn update_reports_versions_and_refreshes_the_launch_catalog() -> Outcome {
    let fixture = Fixture::start_with("upd", "60000", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        std::fs::write(root.join("version"), "1.9.0\n")?;
        let shim = root.join("bin/claude");
        std::fs::write(&shim, RUNTIME)?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            (
                "PATH".into(),
                format!("{}:{path}", root.join("bin").display()),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let ensured = fixture.run(&["server", "ensure"]).ok_or("server")?;
    assert_eq!(ensured["ok"], true, "{ensured}");
    let update = ["runtimes", "update", "claude", "--host", "all"];
    let mut preview = update.to_vec();
    preview.push("--dry-run");
    let planned = fixture.run(&preview).ok_or("preview")?;
    assert_eq!(row(&planned)["state"], "would_update", "{planned}");
    assert_eq!(row(&planned)["version"], "1.9.0");

    let updated = fixture.run(&update).ok_or("update")?;
    assert_eq!(updated["ok"], true, "{updated}");
    assert_eq!(row(&updated)["host"], "local");
    assert_eq!(row(&updated)["state"], "updated");
    assert_eq!(row(&updated)["previous"], "1.9.0");
    assert_eq!(row(&updated)["version"], "1.10.0");

    let options = fixture.run(&["launch-options"]).ok_or("options")?;
    let agent = options["data"]["hosts"][0]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|agent| agent["runtime"] == "claude")
        .ok_or("agent")?;
    assert_eq!(agent["version"], "1.10.0");
    assert_eq!(agent["models"][0]["id"], "latest");
    assert_eq!(agent["models"][0]["label"], "Latest");
    assert_eq!(agent["models"][1]["id"], "synthetic-1.10.0");

    let current = fixture.run(&update).ok_or("repeat")?;
    assert_eq!(row(&current)["state"], "current", "{current}");

    std::fs::write(fixture.root.join("broken"), "")?;
    let failed = fixture.run(&update[..3]).ok_or("failure")?;
    assert_eq!(failed["ok"], false, "{failed}");
    assert_eq!(failed["error"]["code"], "partial");
    assert_eq!(row(&failed)["state"], "failed");
    assert_eq!(row(&failed)["version"], "1.10.0");
    assert_eq!(row(&failed)["error"], "synthetic update refused");
    Ok(())
}

#[test]
fn update_refuses_an_unknown_runtime_without_running_an_updater() -> Outcome {
    let fixture = Fixture::start("upx", "60000")?;
    let refused = fixture
        .run(&["runtimes", "update", "missing", "--dry-run"])
        .ok_or("reply")?;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"]["code"], "runtime_not_installed");
    Ok(())
}
