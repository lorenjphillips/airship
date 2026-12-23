use super::*;

#[test]
fn folder_trust_frame_preserves_native_bytes_and_reverse_video_selection() -> Result<()> {
    use airship_engine::runtimes::codex::screen;
    let fixture = include_str!("fixtures/codex-folder-trust.txt").replace("<E>", "\x1b");
    let path = format!("/fixture/moves/{}/workspace", "m".repeat(56));
    assert_eq!(tui::folder_trust_frame(&path, 1), fixture);
    let dialog = screen::detect(&fixture, 0).ok_or_else(|| io::Error::other("trust menu"))?;
    assert_eq!(dialog.kind, "trust");
    assert_eq!(
        dialog.options,
        ["Trust and continue", "Back to Agent Command Center"]
    );
    assert_eq!(screen::dialog_key(&fixture, 1), Some("Enter"));
    assert_eq!(screen::dialog_key(&fixture, 2), Some("Down"));
    Ok(())
}

#[test]
fn folder_trust_move_reads_heading_padding_and_embedded_spaces() -> Result<()> {
    use airship_engine::runtimes::codex::screen;
    let root = std::env::temp_dir().join(format!("tf-{}", std::process::id()));
    fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    let padding = 75usize
        .checked_sub(root.as_os_str().len() + 1)
        .ok_or_else(|| {
            io::Error::other("fixture path cannot place a space at the wrap boundary")
        })?;
    for path in [
        root.join("workspace with spaces"),
        root.join(format!("{} next part", "a".repeat(padding))),
        root.join(format!("{} next part", "b".repeat(padding + 1))),
        root.join(format!("{}  next part", "c".repeat(padding))),
    ] {
        fs::create_dir_all(&path)?;
        let path = path.canonicalize()?;
        let raw = path
            .to_str()
            .ok_or_else(|| io::Error::other("path encoding"))?;
        let frame = tui::folder_trust_frame(raw, 1);
        assert_eq!(screen::move_trust_choice(&frame, &path), Some(1), "{frame}");
        assert_eq!(
            screen::move_trust_choice(&screen::visible(&frame, false), &path),
            Some(1)
        );
        for refused in [
            format!("unrelated heading\n{frame}"),
            frame.replace("Folder access", "Other access"),
            frame.replace("Folder access", "Folder access extra"),
            frame.replace("  Folder access", "  Folder access\n  Folder access"),
            frame.replacen("\x1b[0m\n", "\x1b[0m\nother\n", 1),
            tui::folder_trust_frame(
                root.to_str()
                    .ok_or_else(|| io::Error::other("root encoding"))?,
                1,
            ),
            tui::folder_trust_frame(&format!("{raw}/missing"), 1),
            tui::folder_trust_frame(&format!("{raw}…"), 1),
            tui::folder_trust_frame(raw, 2),
            frame.replace("Trust this folder?", "Select a session to resume"),
            frame.replace("Trust this folder?", "Sign in with device code"),
            frame.replace("  decision will be saved.", ""),
        ] {
            assert_eq!(
                screen::move_trust_choice(&refused, &path),
                None,
                "{refused}"
            );
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn input_preserves_multiline_paste_as_one_submission() -> Result<()> {
    let mut input = io::Cursor::new(b"\x1b[200~first line\n\nlast line\x1b[201~\r\nnext\n");
    assert_eq!(read_input(&mut input)?, "first line\n\nlast line");
    assert_eq!(read_input(&mut input)?, "next");
    assert!(read_input(&mut io::Cursor::new(b"\x1b[200~unfinished\n")).is_err());
    assert!(render(&Screen::Ready, Runtime::Claude).contains("\x1b[?2004h"));
    Ok(())
}

fn base() -> Value {
    json!({"fixture_root":"/fixture","runtime":"claude","session_id":"fixture-session",
        "receipt":"receipt.json","transcript":"sessions/session.jsonl",
        "clock":["2026-01-01T00:00:00Z"],"steps":[]})
}

#[test]
fn strict_scenario_and_all_faults() -> Result<()> {
    let mut value = base();
    value["steps"] = json!([
        {"action":"crash","code":42},{"action":"hang"},{"action":"partial","text":"x","bytes":3},
        {"action":"rotate"},{"action":"truncate"},{"action":"exit","code":1,"delay_ms":10},
        {"action":"ignore_sigterm","ms":100},{"action":"sleep","ms":10}
    ]);
    assert_eq!(
        Scenario::parse(&serde_json::to_vec(&value)?)?.steps.len(),
        8
    );
    value["unknown"] = json!(true);
    assert!(Scenario::parse(&serde_json::to_vec(&value)?).is_err());
    for path in ["../escape", "/outside", "nested/../../escape", ""] {
        let mut value = base();
        value["transcript"] = json!(path);
        assert!(Scenario::parse(&serde_json::to_vec(&value)?).is_err());
    }
    for field in ["clock", "session_id", "deadline_ms"] {
        let mut value = base();
        value[field] = match field {
            "clock" => json!([]),
            "session_id" => json!(""),
            _ => json!(0),
        };
        assert!(Scenario::parse(&serde_json::to_vec(&value)?).is_err());
    }
    Ok(())
}

#[test]
fn both_launch_shapes() -> Result<()> {
    for (argv, resumed) in [
        (
            vec![
                "fake",
                "--scenario",
                "case.json",
                "--session-id",
                "session",
                "--settings",
                "settings.json",
                "--permission-mode",
                "acceptEdits",
                "--model",
                "fixture-model",
                "--effort",
                "high",
            ],
            false,
        ),
        (
            vec![
                "fake",
                "--scenario",
                "case.json",
                "-m",
                "fixture-model",
                "-c",
                "model_reasoning_effort=high",
                "-s",
                "workspace-write",
                "-a",
                "on-request",
                "resume",
                "session",
            ],
            true,
        ),
        (
            vec![
                "fake",
                "--scenario",
                "case.json",
                "exec",
                "resume",
                "session",
                "--json",
                "-o",
                "output",
                "-c",
                "approval_policy=never",
            ],
            true,
        ),
    ] {
        let argv = argv.into_iter().map(OsString::from).collect::<Vec<_>>();
        let (path, launch) = launch_args(&argv)?;
        assert_eq!(path, Path::new("case.json"));
        assert_eq!(launch.session.as_deref(), Some("session"));
        assert_eq!(launch.resume, resumed);
    }
    assert!(launch_args(&["fake".into()]).is_err());
    Ok(())
}

#[test]
fn deterministic_screens_and_fingerprint() {
    let dialog = Screen::Dialog {
        text: "Do you want to proceed?".into(),
        options: vec!["Yes".into(), "No".into()],
    };
    let first = render(&dialog, Runtime::Claude);
    assert_eq!(first, render(&dialog, Runtime::Claude));
    assert!(first.contains("fingerprint:"));
    assert!(first.contains("❯ 1. Yes"));
    assert!(render(&Screen::Busy, Runtime::Codex).contains("esc to interrupt"));
    assert!(render(&Screen::Ready, Runtime::Claude).contains('❯'));
    assert!(render(&Screen::LoginRequired, Runtime::Claude).contains("/login"));
}

fn file_case(steps: Value, check: impl FnOnce(&Session<'_>, Outcome) -> Result<()>) -> Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "airship-fake-unit-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let mut value = base();
    value["fixture_root"] = json!(root);
    value["clock"] = json!([
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:01Z",
        "2026-01-01T00:00:02Z"
    ]);
    value["steps"] = steps;
    let scenario = Scenario::parse(&serde_json::to_vec(&value)?)?;
    let mut session = Session {
        scenario: &scenario,
        root: root.clone(),
        home: root.clone(),
        transcript: root.join("session.jsonl"),
        launch: Launch::default(),
        next_id: 0,
        clock_index: 0,
        last_user: String::new(),
        last_assistant: String::new(),
        stop_blocked: false,
    };
    let signals = SignalWindow {
        start: Instant::now(),
        ignore_until: Arc::new(AtomicU64::new(0)),
    };
    let code = session.run(&mut io::Cursor::new([]), &mut Vec::new(), &signals)?;
    check(&session, code)?;
    fs::remove_dir_all(root)
}

#[test]
fn crash_at_scripted_step() -> Result<()> {
    file_case(
        json!([
            {"action":"assistant","text":"before"},{"action":"crash","code":42},
            {"action":"assistant","text":"never"}
        ]),
        |session, code| {
            assert_eq!(code, Outcome::Exit(42));
            assert_eq!(session.next_id, 1);
            assert!(!fs::read_to_string(&session.transcript)?.contains("never"));
            Ok(())
        },
    )
}

#[test]
fn partial_record_preserves_exact_prefix() -> Result<()> {
    file_case(
        json!([{"action":"partial","text":"unfinished","bytes":7}]),
        |session, code| {
            assert_eq!(code, Outcome::Exit(0));
            let bytes = fs::read(&session.transcript)?;
            assert_eq!(bytes.len(), 7);
            assert!(serde_json::from_slice::<Value>(&bytes).is_err());
            assert!(!bytes.ends_with(b"\n"));
            Ok(())
        },
    )
}

#[test]
fn rotation_retains_old_file() -> Result<()> {
    file_case(
        json!([
            {"action":"assistant","text":"before"},{"action":"rotate"},{"action":"assistant","text":"after"}
        ]),
        |session, _| {
            assert!(
                fs::read_to_string(session.transcript.with_extension("jsonl.rotated"))?
                    .contains("before")
            );
            let current = fs::read_to_string(&session.transcript)?;
            assert!(current.contains("after"));
            assert!(!current.contains("before"));
            Ok(())
        },
    )
}

#[test]
fn truncation_removes_previous_bytes() -> Result<()> {
    file_case(
        json!([{"action":"assistant","text":"before"},{"action":"truncate"}]),
        |session, _| {
            assert!(fs::read(&session.transcript)?.is_empty());
            Ok(())
        },
    )
}

#[test]
fn delayed_exit_waits_and_preserves_code() -> Result<()> {
    let start = Instant::now();
    file_case(
        json!([{"action":"exit","code":19,"delay_ms":25}]),
        |_, code| {
            assert_eq!(code, Outcome::Exit(19));
            assert!(start.elapsed() >= Duration::from_millis(25));
            Ok(())
        },
    )
}

#[test]
fn sigterm_window_uses_monotonic_deadline() {
    let window = SignalWindow {
        start: Instant::now(),
        ignore_until: Arc::new(AtomicU64::new(0)),
    };
    window.ignore(100);
    assert!(window.ignore_until.load(Ordering::SeqCst) >= 100);
}

#[test]
fn resume_flags_can_precede_session_id() -> Result<()> {
    let argv = [
        "fake",
        "--scenario",
        "case.json",
        "exec",
        "resume",
        "--json",
        "-o",
        "last.txt",
        "-c",
        "approval_policy=never",
        "session",
        "continuation",
    ]
    .into_iter()
    .map(OsString::from)
    .collect::<Vec<_>>();
    let (_, launch) = launch_args(&argv)?;
    assert_eq!(launch.session.as_deref(), Some("session"));
    assert!(launch.resume);
    Ok(())
}

#[test]
fn hang_stops_the_scenario_before_later_steps() -> Result<()> {
    file_case(
        json!([{"action":"hang"},{"action":"assistant","text":"never"}]),
        |session, outcome| {
            assert_eq!(outcome, Outcome::Hang);
            assert!(!session.transcript.exists());
            Ok(())
        },
    )
}

#[test]
fn literal_resume_prompt_preserves_explicit_session() -> Result<()> {
    let argv = [
        "fake",
        "--scenario",
        "case.json",
        "--session-id",
        "session",
        "resume",
    ]
    .into_iter()
    .map(OsString::from)
    .collect::<Vec<_>>();
    let (_, launch) = launch_args(&argv)?;
    assert_eq!(launch.session.as_deref(), Some("session"));
    assert!(!launch.resume);
    Ok(())
}
