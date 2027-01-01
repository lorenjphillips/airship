use super::*;
#[test]
fn rename_remaps_nested_launch_paths() {
    let mut value = json!({"argv":["/fixture/units/old/launch/runner"],"env":{"AIRSHIP_UNIT_DIR":"/fixture/units/old/launch"},"other":4});
    remap(&mut value, "/fixture/units/old", "/fixture/units/new");
    assert_eq!(value["argv"][0], "/fixture/units/new/launch/runner");
    assert_eq!(
        value["env"]["AIRSHIP_UNIT_DIR"],
        "/fixture/units/new/launch"
    );
    assert_eq!(value["other"], 4);
}

#[tokio::test]
async fn resume_uses_the_archived_launch_spec_after_close() -> units::start_tests::TestResult {
    use units::{
        completion_tests::{begin, transition},
        start_tests::{Fixture, failure, request_key, service},
    };

    let fixture = Fixture::new()?;
    let service = service(&fixture.0).await?;
    let unit = begin(&service, "archived", None, |spec| {
        spec["launch"]["session_id"] = json!("saved-session");
    })
    .await?;
    transition(&service, &unit, "closed").await?;
    rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?.execute(
        "UPDATE unit_launch_specs SET spec=json_set(spec,'$.tags.version','original') WHERE launch=?1",
        [&unit.launch_id],
    )?;
    let history = units::history(&service, Some(&unit.launch_id))
        .await
        .map_err(failure)?;
    let row = history.first().ok_or("missing archive")?;
    let request = Invocation {
        command: CommandId::HistoryResume,
        arguments: serde_json::Map::from_iter([
            ("id".into(), row.record["id"].clone()),
            ("as_".into(), json!("resumed")),
        ]),
        options: Default::default(),
    };
    let mut caller = service_caller(&service).map_err(failure)?;
    resume(&service, &mut caller, &request, Some(request_key()?))
        .await
        .map_err(failure)?;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let resumed = saved
        .units
        .iter()
        .find(|unit| unit.name == "resumed")
        .ok_or("missing resume")?;
    assert_eq!(
        resumed.spec.tags.get("version").map(String::as_str),
        Some("original")
    );
    assert_eq!(
        resumed.spec.launch.resume_id.as_deref(),
        Some("saved-session")
    );
    Ok(())
}

#[tokio::test]
async fn alias_retirement_keeps_unrelated_links_after_the_owner_closes()
-> units::start_tests::TestResult {
    use units::{
        completion_tests::{launch_with, transition},
        start_tests::{Fixture, failure, service},
    };

    let fixture = Fixture::new()?;
    let service = service(&fixture.0).await?;
    let unit = launch_with(&service, "renamed", None, std::process::id(), |_| {}).await?;
    let dir = service.home.join("units");
    std::fs::create_dir_all(dir.join(&unit.name))?;
    let mut state = session_ops::State::default();
    for (alias, target) in [("former", "renamed"), ("reused", "other")] {
        state.aliases.push(alias.into());
        state
            .alias_launches
            .insert(alias.into(), unit.launch_id.clone());
        std::os::unix::fs::symlink(dir.join(target), dir.join(alias))?;
    }
    rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?.execute(
        "INSERT INTO unit_session_state VALUES(?1,?2)",
        rusqlite::params![unit.id, serde_json::to_string(&state)?],
    )?;
    transition(&service, &unit, "closed").await?;
    retire_aliases(&service).await.map_err(failure)?;
    assert!(!dir.join("former").is_symlink());
    assert_eq!(std::fs::read_link(dir.join("reused"))?, dir.join("other"));
    Ok(())
}
