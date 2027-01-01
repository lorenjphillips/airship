use super::*;

#[test]
fn moving_units_explain_waits_and_keep_json_unchanged() -> Result<(), serde_json::Error> {
    let envelope = Envelope::success(
        "ls",
        "fixture-host",
        serde_json::json!({"units":[{"id":"fixture-host:worker","activity":"working","move":{"state":"active","to":"destination","wait_reason":"workspace operation"}}]}),
    );
    assert_eq!(
        render(&envelope, false, false),
        "fixture-host:worker  moving → destination (waiting: workspace operation)"
    );
    let mut lanes = envelope.clone();
    lanes.command = "lane ls".into();
    assert_eq!(
        render(&lanes, false, false),
        render(&envelope, false, false)
    );
    let json: Value = serde_json::from_str(&render(&envelope, true, false))?;
    assert_eq!(
        json["data"]["units"][0]["move"]["wait_reason"],
        "workspace operation"
    );
    Ok(())
}

#[test]
fn queue_and_history_rows_stay_on_one_line_with_what_a_reader_acts_on() {
    let long = format!("First line\nsecond line {}", "word ".repeat(100));
    let queue = Envelope::success(
        "queue ls",
        "fixture-host",
        json!({"unit":"worker","revision":7,"waiting":{"code":"busy","text":"The agent is working on a turn."},"messages":[
            {"id":"m-1","status":"delivery_unknown","text":"Check\tnotes","error":{"message":"No receipt\nwas found"}},
            {"id":"m-2","status":"pending","text":long,"operation":"internal"}]}),
    );
    let text = render(&queue, false, false);
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].contains("revision 7") && lines[0].contains("working on a turn"));
    assert_eq!(
        lines[1],
        "m-1  delivery_unknown  Check notes (No receipt was found)"
    );
    assert!(lines[2].starts_with("m-2  pending  First line second line"));
    assert!(lines[2].ends_with('…') && lines[2].chars().count() < 200);
    let json = render(&queue, true, false);
    assert_eq!(json, serde_json::to_string(&queue).unwrap_or_default());

    let history = Envelope::success(
        "history ls",
        "fixture-host",
        json!({"records":[
            {"id":"h-1","host":"fixture-host","name":"build","title":"Build notes","role":"lane","resumable":true,"reason":"unmerged work",
                "result":{"status":"blocked","summary":"Needs\na choice","blocked":[{"question":"Which one?","recommend":"The first"}]}},
            {"id":"h-2","name":"check","role":"lane","exit":3,"result":null,"delivery_unsettled":true}]}),
    );
    assert_eq!(
        render(&history, false, false),
        "h-1  Build notes  [fixture-host:build]  lane  blocked: Needs a choice (resumable; question: Which one?; recommend: The first; workspace kept: unmerged work)\nh-2  check  lane  exit 3 (delivery unsettled)"
    );
}

#[test]
fn a_refused_argument_has_one_error_prefix() -> Result<(), &'static str> {
    let refused = validate_invocation(&airship_protocol::ipc::Invocation {
        command: CommandId::QueueLs,
        arguments: Default::default(),
        options: Default::default(),
    })
    .err()
    .ok_or("missing target accepted")?;
    let text = render(
        &Envelope::failure("queue ls", "fixture-host", refused),
        false,
        false,
    );
    assert!(text.starts_with("error: "), "{text}");
    assert_eq!(text.matches("error:").count(), 1, "{text}");
    Ok(())
}

#[test]
fn lane_launch_text_identifies_the_task_and_preserves_json() {
    let envelope = Envelope::success(
        "lane",
        "fixture-host",
        json!({
        "unit":{"host":"worker-host","name":"lane-1234abcd","role":"lane","tags":{"role":"review"}},
        "attach":"airship attach worker-host:lane-1234abcd","resolved":{}}),
    );
    for (args, expected) in [
        (
            vec!["lane", "review", "12", "--strict", "--host", "worker-host"],
            "worker-host:lane-1234abcd  review 12",
        ),
        (
            vec!["--host", "worker-host", "lane", "review", "--labels", "a,b"],
            "worker-host:lane-1234abcd  review",
        ),
    ] {
        let args = args.into_iter().map(String::from).collect::<Vec<_>>();
        assert_eq!(render_with_args(&envelope, false, false, &args), expected);
        assert_eq!(
            render_with_args(&envelope, true, false, &args),
            serde_json::to_string(&envelope).unwrap_or_default()
        );
    }
}

#[test]
fn status_uses_verified_host_framework_warnings_and_falls_back_on_errors() {
    let mut envelope = Envelope::success(
        "status",
        "fixture-host",
        json!({"hosts":[{"id":"fixture-host","framework":{"identity":"synthetic@1","errors":[],"warnings":[{"code":"framework_changed","message":"Synthetic change","hint":null}]}}]}),
    );
    let warnings =
        status_framework_choices(&envelope, "fixture-host").map(|choices| choices.warnings);
    assert_eq!(warnings.as_ref().map(Vec::len), Some(1));
    assert_eq!(
        warnings.as_ref().map(|rows| rows[0].code.as_str()),
        Some("framework_changed")
    );
    assert!(status_framework_choices(&envelope, "other-host").is_none());
    envelope.data["hosts"][0]["framework"]["errors"] = json!([{"message":"unavailable"}]);
    assert!(status_framework_choices(&envelope, "fixture-host").is_none());
    envelope.data["hosts"][0]["framework"]["errors"] = json!([]);
    envelope.ok = false;
    assert!(status_framework_choices(&envelope, "fixture-host").is_none());
}
