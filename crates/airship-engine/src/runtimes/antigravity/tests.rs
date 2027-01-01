use super::*;
use serde_json::json;
use std::path::Path;

fn spec() -> Result<LaunchSpec, serde_json::Error> {
    serde_json::from_value(
        json!({"unit":"synthetic","cwd":"/fixture/work","unit_dir":"/fixture/unit","mode":"tui","model":"fixture-model","effort":"high","permission":"ask","allow":[],"brief":"Brief","prompt":"Prompt","session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":["/fixture/extra"],"env":{"GEMINI_HOME":"/fixture/gemini"}}),
    )
}

fn has(plan: &LaunchPlan, flag: &str, value: &str) -> bool {
    plan.argv.windows(2).any(|pair| pair == [flag, value])
}

#[test]
fn launch_permissions_homes_prompts_and_resume() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = spec()?;
    assert_eq!(
        Antigravity.probe_argv("status"),
        ["agy", "login", "--status"]
    );
    for mode in ["ask", "auto", "unattended"] {
        spec.permission = mode.into();
        let plan = Antigravity.launch(&spec)?;
        assert_eq!(
            &plan.argv[..4],
            [
                "agy",
                "--gemini_dir=/fixture/gemini",
                "--add-dir",
                "/fixture/work"
            ]
        );
        assert_eq!(
            plan.argv.contains(&"--dangerously-skip-permissions".into()),
            mode == "unattended"
        );
        assert_eq!(has(&plan, "--mode", "accept-edits"), mode == "ask");
        assert!(has(&plan, "--prompt-interactive", "Brief\n\nPrompt"));
        assert!(has(&plan, "--model", "fixture-model"));
        assert_eq!(plan.env["AGY_ACP_FORCE_FILE_STORAGE"], "1");
        assert_eq!(plan.env["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
        assert!(plan.files.is_empty());
        assert!(plan.session_id.is_none());
    }
    spec.resume_id = Some("fixture-session".into());
    let plan = Antigravity.resume(&spec)?;
    assert!(has(&plan, "--conversation", "fixture-session"));
    assert_eq!(plan.session_id, spec.resume_id);
    spec.mode = "exec".into();
    let plan = Antigravity.resume(&spec)?;
    assert!(has(&plan, "-p", "Brief\n\nPrompt"));
    assert!(has(&plan, "--output-format", "text"));
    assert_eq!(plan.stdin.as_deref(), Some("/dev/null"));
    Ok(())
}

#[test]
fn unsupported_and_invalid_launches_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
    for (field, value) in [
        ("permission", "invalid"),
        ("effort", "invalid"),
        ("mode", "unknown"),
    ] {
        let mut value_spec = serde_json::to_value(spec()?)?;
        value_spec[field] = json!(value);
        assert!(
            Antigravity
                .launch(&serde_json::from_value(value_spec)?)
                .is_err()
        );
    }
    let mut spec = spec()?;
    assert!(Antigravity.resume(&spec).is_err());
    spec.resume_id = Some("../outside".into());
    assert!(Antigravity.resume(&spec).is_err());
    spec.env.insert("AIRSHIP_ACCESS".into(), "read".into());
    let refusal = Antigravity
        .launch(&spec)
        .err()
        .ok_or("read-only access was accepted")?;
    assert_eq!(refusal.code, "unsupported");
    assert!(refusal.message.contains("cannot enforce read-only access"));
    assert!(refusal.message.contains("Select Claude or Codex"));
    spec.env.remove("AIRSHIP_ACCESS");
    spec.env
        .insert("GEMINI_API_KEY".into(), "synthetic-key".into());
    let error = Antigravity
        .launch(&spec)
        .err()
        .ok_or("key must be refused")?;
    assert!(!error.to_string().contains("synthetic-key"));
    assert_eq!(
        ReadAdapter::Antigravity.login_home_arguments(Path::new("/fixture/work")),
        ["--gemini_dir=/fixture/work"]
    );
    Ok(())
}

#[test]
fn probe_environments_and_identity_support_stay_with_the_adapter() {
    assert_eq!(ReadAdapter::Antigravity.login_environment(), environment());
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        assert!(adapter.login_environment().is_empty());
    }
}

#[test]
fn prompts_are_bounded_and_exec_requires_one() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = spec()?;
    let limit = 128 * 1024 - 1;
    let joined = "Brief\n\n".len();
    for mode in ["tui", "exec"] {
        spec.mode = mode.into();
        spec.prompt = Some("x".repeat(limit - joined));
        let plan = Antigravity.launch(&spec)?;
        assert_eq!(plan.argv.iter().map(String::len).max(), Some(limit));
        spec.prompt = Some("x".repeat(limit - joined + 1));
        let refusal = Antigravity
            .launch(&spec)
            .err()
            .ok_or("oversized prompt was accepted")?;
        assert_eq!(refusal.code, "invalid_value");
        assert!(refusal.message.contains(&limit.to_string()));
    }
    spec.prompt = None;
    assert!(has(&Antigravity.launch(&spec)?, "-p", "Brief"));
    spec.brief = None;
    for prompt in [None, Some(String::new()), Some(" \n".into())] {
        spec.prompt = prompt;
        spec.mode = "exec".into();
        let refusal = Antigravity
            .launch(&spec)
            .err()
            .ok_or("empty exec prompt was accepted")?;
        assert_eq!(refusal.code, "invalid_value");
        spec.mode = "tui".into();
        let plan = Antigravity.launch(&spec)?;
        assert!(!plan.argv.contains(&"--prompt-interactive".into()));
    }
    Ok(())
}

#[test]
fn observed_permission_matches_the_launch() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = spec()?;
    for mode in ["ask", "auto", "unattended"] {
        spec.permission = mode.into();
        let argv = Antigravity.launch(&spec)?.argv;
        assert_eq!(
            ReadAdapter::Antigravity.observed_launch(&argv)["permission"],
            mode
        );
    }
    assert_eq!(
        ReadAdapter::Antigravity.observed_launch(&["agy".into(), "--mode=auto".into()])["permission"],
        "auto"
    );
    Ok(())
}

#[test]
fn sessions_bind_from_open_files_without_scanning() -> Result<(), Box<dyn std::error::Error>> {
    use crate::{
        host::process::{NativeStartIdentity, ProcessIdentity},
        runtimes::{OpenFile, ReadInput},
    };
    use std::{fs, os::unix::fs::MetadataExt};
    let root = std::env::temp_dir().join(format!(
        "airship-agy-bind-{}",
        crate::units::new_launch_id()?
    ));
    let conversations = root.join("antigravity-cli/conversations");
    fs::create_dir_all(&conversations)?;
    let process = |pid| ProcessIdentity {
        boot_id: "fixture".into(),
        pid,
        start: NativeStartIdentity::LinuxTicks(1),
        uid: 501,
    };
    let processes = [process(1), process(2)];
    let open = |name: &str, pid| -> std::io::Result<OpenFile> {
        let path = conversations.join(name);
        fs::write(&path, b"opaque")?;
        let metadata = path.metadata()?;
        Ok(OpenFile {
            process: process(pid),
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    };
    let live = open("live.db", 1)?;
    let shared = open("live.db", 2)?;
    let journal = open("live.db-wal", 1)?;
    let other = open("other.db", 1)?;
    let foreign = open("foreign.db", 3)?;
    let mut replaced = live.clone();
    replaced.inode = other.inode;
    let state = json!({});
    let bound = |opened: &[OpenFile], expected_session: Option<&str>| {
        session::selected(&ReadInput {
            config: &root,
            cwd: &root,
            launch: "fixture",
            pane: "%1",
            pane_pid: 1,
            processes: &processes,
            opened,
            expected_session,
            frame: "",
            running: true,
            recent: false,
            now: 1,
            state: &state,
        })
    };
    let live_only = [live.clone(), shared, journal, foreign];
    assert_eq!(bound(&live_only, None).as_deref(), Some("live"));
    assert_eq!(bound(&live_only, Some("live")).as_deref(), Some("live"));
    assert_eq!(bound(&live_only, Some("other")), None);
    let ambiguous = [live, other];
    assert_eq!(bound(&ambiguous, None), None);
    assert_eq!(bound(&ambiguous, Some("other")).as_deref(), Some("other"));
    assert_eq!(bound(&[replaced], None), None);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn sign_in_requires_native_evidence() {
    let probe = |exit, body: &[u8]| ReadAdapter::Antigravity.probed_identity(Some(exit), body, b"");
    let signed_in = b"Signed in as user@example.invalid (Google OAuth).\nignored";
    let signed_out = b"Error: not signed in; run 'agy login' to sign in\n";
    let identity = probe(0, signed_in);
    assert_eq!(identity.signed_in, Some(true));
    assert_eq!(identity.email.as_deref(), Some("user@example.invalid"));
    assert_eq!(probe(1, signed_out).signed_in, Some(false));
    let mut oversized = signed_in.to_vec();
    oversized.resize(65537, b'x');
    for (exit, body) in [
        (1, signed_in.as_slice()),
        (0, signed_out),
        (1, b"not signed in"),
        (0, b"Signed in as token (OAuth)."),
        (0, &oversized),
    ] {
        assert_eq!(probe(exit, body), Default::default());
    }
    let listed = |exit, stdout: &[u8], stderr: &[u8]| {
        let output = crate::host::probe::Output {
            stdout: stdout.into(),
            stderr: stderr.into(),
            exit: Some(exit),
        };
        super::super::signin::supports(&output, "--status")
    };
    let help = b"Flags:\n  --status  Check authentication status\n";
    assert!(listed(0, help, b""));
    assert!(listed(0, b"", help));
    assert!(!listed(2, b"", help));
    assert!(!listed(0, b"", b"  --statusline\n"));
    assert!(!listed(0, b"Usage: agy login\n", help));
    assert!(!listed(0, &vec![b' '; 65537], help));
}

#[test]
fn only_google_code_urls_with_the_native_redirect_are_kept() {
    let url = "https://accounts.google.com/o/oauth2/auth?response_type=code&redirect_uri=https://antigravity.google/oauth-callback";
    let parsed =
        |url: &str| super::super::signin::progress(ReadAdapter::Antigravity, url.as_bytes());
    assert_eq!(parsed(url).url.as_deref(), Some(url));
    for other in [
        url.replace("google.com", "google.com.invalid"),
        url.replace("oauth-callback", "elsewhere"),
        url.replace("response_type=code&", ""),
        url.replace("=code", "=token"),
        format!("{url}&redirect_uri=https://example.invalid"),
        format!("{url}&access_token=secret"),
    ] {
        assert_eq!(parsed(&other), Default::default());
    }
}

#[test]
fn first_run_setup_is_found_in_short_and_narrow_terminals() -> Result<(), Box<dyn std::error::Error>>
{
    for (fixture, top, bottom, width) in [
        (
            include_str!("../../../tests/fixtures/runtimes/screens/antigravity/setup--theme.json"),
            7,
            14,
            24,
        ),
        (
            include_str!("../../../tests/fixtures/runtimes/screens/antigravity/setup--terms.json"),
            4,
            8,
            20,
        ),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(fixture)?;
        let frame = fixture["screen"].as_str().ok_or("screen")?;
        let rows: Vec<_> = frame.lines().collect();
        let fingerprint = screen::detect(frame, 7).ok_or("setup missing")?.fingerprint;
        let found = |frame: &str| {
            screen::detect(frame, 7).is_some_and(|blocked| blocked.fingerprint == fingerprint)
        };
        for height in top..=rows.len() {
            let page = rows[..height].join("\n");
            assert!(found(&page), "{page}");
            for other in [
                format!("{page}\n────\n>\n────\n? for shortcuts\n"),
                format!("{page}\n────\n> Draft\n────\n"),
                format!("{page}\n────\n> dark\n────\n"),
                format!("{page}\n> dark mode please\n"),
                format!("{page}\n> Next, run tests\n"),
                format!("{page}\n> Done, continue\n"),
                format!("{page}\n> [x] item\n"),
            ] {
                assert!(!found(&other), "{other}");
            }
            if height < rows.len() - 3 {
                let quoted = format!("Here is the page:\n{page}");
                assert!(!found(&quoted), "{quoted}");
            }
        }
        for height in bottom..=rows.len() {
            let page = rows[rows.len() - height..].join("\n");
            assert!(found(&page), "{page}");
        }
        for width in width..=80 {
            let page: Vec<String> = rows
                .iter()
                .flat_map(|row| {
                    let cells: Vec<_> = row.chars().collect();
                    cells
                        .chunks(width)
                        .map(|cells| cells.iter().collect())
                        .collect::<Vec<String>>()
                })
                .collect();
            assert!(found(&page.join("\n")), "{width}: {}", page.join("\n"));
        }
    }
    Ok(())
}

#[test]
fn first_run_setup_needs_the_operator_only_while_it_covers_the_screen()
-> Result<(), Box<dyn std::error::Error>> {
    let adapter = ReadAdapter::Antigravity;
    for fixture in [
        include_str!("../../../tests/fixtures/runtimes/screens/antigravity/setup--theme.json"),
        include_str!("../../../tests/fixtures/runtimes/screens/antigravity/setup--terms.json"),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(fixture)?;
        let frame = fixture["screen"].as_str().ok_or("screen")?;
        let blocked = screen::detect(frame, 7).ok_or("setup missing")?;
        assert_eq!(blocked.kind, "setup");
        assert!(blocked.options.is_empty());
        assert_eq!(adapter.dialog_key(frame, 1), None);
        let moved = frame
            .replace("  > ", "    ")
            .replace("[Next]", "\u{1b}[1m>  Next\u{1b}[0m")
            .replace("[Done]", ">  Done");
        let again = screen::detect(&moved, 9).ok_or("moved selection missing")?;
        assert_eq!(again.fingerprint, blocked.fingerprint);
        for other in [
            format!("{frame}\n────\n>\n────\n? for shortcuts\n"),
            format!("{frame}\n╭────╮\n│ >  │\n╰────╯\n"),
            format!("{frame}\n────\n!\n────\n"),
            frame.replace("[Next]", "").replace("[Done]", ""),
            frame
                .replace("Choose your color scheme:", "Color Scheme")
                .replace("colorblind-friendly", "high contrast")
                .replace("solarized", "warm")
                .replace("tokyo night", "night")
                .replace("Terms of Service & Data Use", "Terms")
                .replace("AI coding agents", "Coding agents")
                .replace("help improve", "improve")
                .replace("https://", ""),
        ] {
            assert!(screen::detect(&other, 7).is_none(), "{other}");
        }
    }
    Ok(())
}
