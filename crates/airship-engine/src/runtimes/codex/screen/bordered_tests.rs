use super::*;
use crate::runtimes::{InputRender, ReadAdapter};

const WIDTH: u32 = 136;
const AGENTS: &str = "\x1b[1m←\x1b[22m for agents · \x1b[1m?\x1b[22m for shortcuts";
const WARNINGS: &str = "⚠ \x1b[38;5;179m3 warnings\x1b[39m · \x1b[1mf2\x1b[22m to view";

fn bordered(input: &str, hint: &str) -> String {
    let rule = "─".repeat(WIDTH as usize);
    format!(
        "\x1b[38;5;240m{rule}\x1b[39m\n\x1b[1m›\x1b[22m {input}\n\x1b[38;5;240m{rule}\x1b[39m\n  \x1b[38;5;223mfixture-model high\x1b[39m · \x1b[38;5;151m~/workspace\x1b[39m · \x1b[38;5;225mTask title\x1b[39m\n  {hint}\n"
    )
}

#[test]
fn bordered_gate_tick_with_agent_shortcuts_and_warnings() -> Result<(), &'static str> {
    let tick = "[airship-tick 12:00 gate-due] A repository gate is due. Run airship lane gate. Treat failure as the top-priority fix-forward.";
    let hint = format!("{AGENTS}{}{WARNINGS}", " ".repeat(78));
    let frame = bordered(tick, &hint);
    let clean = ReadAdapter::Codex
        .pasted_input_frame(&frame, tick, WIDTH)
        .ok_or("gate tick did not render")?;
    assert_eq!(clean, visible(&bordered("", &hint), false));
    assert!(empty_composer(&clean));
    assert!(matches!(
        ReadAdapter::Codex.input_render(&bordered("[airship-tick 12:00", &hint), tick),
        InputRender::Pending(_)
    ));
    Ok(())
}

#[test]
fn bordered_lane_wake_with_a_wrapped_status_title() -> Result<(), &'static str> {
    let adapter = ReadAdapter::Codex;
    let rule = "─".repeat(80);
    let tick = "[airship-tick 12:00 lane-done] build done [fixture]";
    let pane = |input: &str| {
        format!(
            "• Done\n{rule}\n\x1b[1m›\x1b[22m {input}\n{rule}\n  GPT-6.3-Astra high · ~/workspace/example/project/fixture-task · Drive\n  verified rollout\n  ← for agents                                       {WARNINGS}\n"
        )
    };
    let idle = pane("\x1b[2mTry a task\x1b[0m");
    assert!(empty_composer(&idle));
    assert!(adapter.shows_input_box(&idle));
    let frame = pane(tick);
    let clean = adapter
        .pasted_input_frame(&frame, tick, 80)
        .ok_or("missing lane wake")?;
    assert_eq!(clean, visible(&pane(""), false));
    assert!(adapter.composer_holds_only(&frame, tick));
    let (status, _) = frame.split_once("← for agents").ok_or("missing hint")?;
    assert!(adapter.composer_holds_only(&format!("{status}{AGENTS}  {WARNINGS}"), tick));
    assert!(busy(&format!(
        "{status}← for agents · tab to queue message"
    )));
    for changed in [
        pane("another draft"),
        frame.replace("fixture-task", "short-task"),
        frame.replace("  verified", "› verified"),
        frame.replace("  verified", "  › verified"),
        frame.replace(
            "Drive\n  verified rollout",
            "Drive home\n  tab to queue message",
        ),
        frame.replace("~/workspace", "invalid-dir"),
        frame.replace("to view", "to edit"),
        status.to_owned(),
        format!("{frame}  another draft\n"),
    ] {
        assert_eq!(adapter.input_render(&changed, tick), InputRender::Mismatch);
    }
    Ok(())
}

#[test]
fn bordered_composer_without_a_model_row() {
    let adapter = ReadAdapter::Codex;
    let pane = |width, input: &str, footer: &str| {
        let rule = format!("\x1b[38;5;244m{}\x1b[39m", "─".repeat(width));
        let history = "\n".repeat(20 - input.lines().count());
        format!("• Done\n{history}{rule}\n\x1b[1m›\x1b[22m {input}\n{rule}\n  {footer}")
    };
    let mut tick = String::from(
        "[airship-tick 12:00 lane-done] review 81 failed: Storage IO failure (other error) [fixture-review-81]",
    );
    for id in 71..81 {
        tick.push_str(&format!(
            "\nreview {id} done: No findings, ready [test-run-review-{id}]"
        ));
    }
    tick.push_str("\nreview 69 done: 1 MAJOR · 1 MINOR, changes-needed [test-review-69]");
    let wrapped = tick
        .replace("other error", "other\nerror")
        .replace('\n', "\n  ");
    let frame = pane(80, &wrapped, &format!("{}{WARNINGS}", " ".repeat(52)));
    assert!(
        matches!(adapter.input_render(&frame, &tick), InputRender::Ready(clean) if empty_composer(&clean))
    );
    assert!(adapter.composer_holds_only(&frame, &tick));
    for changed in [
        frame.replace("failed", "passed"),
        frame.replace("error)", "edit)"),
        frame.replace("review 75", "review 85"),
        frame.replace("1 MINOR", "2 MINOR"),
        frame.replace(&wrapped, &format!("{wrapped}\n  another draft")),
        frame.replace("to view", "to edit"),
        format!("{frame}\n  another draft"),
    ] {
        assert_eq!(adapter.input_render(&changed, &tick), InputRender::Mismatch);
    }
    let idle = pane(
        50,
        "\x1b[2mTry a task\x1b[0m",
        "Main [default] · ← for agents",
    );
    assert!(adapter.shows_input_box(&idle) && empty_composer(&idle));
    let sent = pane(50, "payload", "Main [default]");
    assert!(adapter.pasted_input_matches(&sent, "payload", 80));
    assert!(!adapter.shows_input_box(&format!("{sent} edited")));
}

#[test]
fn bordered_chat_keeps_wrapped_text_and_queue_state() -> Result<(), &'static str> {
    let text = "Please summarize the changes to the workspace, list the tests you ran, and explain how you verified the results. Include the remaining risks.";
    let wrapped = text.replace("remaining risks", "remaining\n  risks");
    for hint in [
        AGENTS,
        "? for shortcuts",
        "? for shortcuts     94% context left",
        WARNINGS,
        "",
        "tab to queue message",
        "tab to queue message     ⚠ 1 warning · f2 to view",
        "← for agents · tab to queue message",
    ] {
        let frame = format!("› Previous request\n• Done\n{}", bordered(&wrapped, hint));
        let clean = ReadAdapter::Codex
            .pasted_input_frame(&frame, text, WIDTH)
            .ok_or(hint)?;
        let queued = hint.contains("tab to queue message");
        assert_eq!(busy(&frame), queued, "{hint}");
        assert_eq!(busy(&clean), queued, "{hint}");
        assert_eq!(empty_composer(&clean), !queued, "{hint}");
        assert!(!ReadAdapter::Codex.pasted_input_matches(
            &frame.replace("risks", "tasks"),
            text,
            WIDTH
        ));
    }
    Ok(())
}

#[test]
fn bordered_dim_placeholder_waits_and_footer_shaped_input_remains_owned() {
    let adapter = ReadAdapter::Codex;
    let placeholder = "\x1b[2mAsk Codex to do anything\x1b[0m";
    let frame = bordered(placeholder, AGENTS)
        .replace("\x1b[38;5;240m", "\x1b[2m")
        .replace("\x1b[39m", "\x1b[0m");
    assert!(matches!(
        adapter.input_render(&frame, "payload"),
        InputRender::Pending(_)
    ));
    let submitted = frame.replace(placeholder, "payload");
    assert!(adapter.pasted_input_matches(&submitted, "payload", WIDTH));
    let text = "payload\n  fixture-model high · ~/workspace\n  ← for agents · ? for shortcuts";
    let frame = bordered(text, AGENTS);
    assert!(adapter.pasted_input_matches(&frame, text, WIDTH));
    assert!(!adapter.pasted_input_matches(&frame, "payload", WIDTH));
    assert!(!adapter.pasted_input_matches(
        "› payload\n  ← for agents · ? for shortcuts\n",
        "payload",
        WIDTH
    ));
    assert!(!busy(&bordered("tab to queue message", AGENTS)));
}

#[test]
fn malformed_bordered_input_cannot_fall_back_to_a_later_prompt() {
    let frame = bordered("another draft", AGENTS);
    let rule = "─".repeat(WIDTH as usize);
    for changed in [
        format!("{frame}› payload\n"),
        format!("{frame}› payload\n\n  ? for shortcuts\n"),
        format!("{}› payload\n", frame.replacen(&rule, "", 1)),
        format!("› another draft\n{rule}\n  ? for shortcuts\n› payload\n"),
        format!("{rule}\n› another draft\n› payload\n"),
    ] {
        assert_eq!(
            ReadAdapter::Codex.input_render(&changed, "payload"),
            InputRender::Mismatch,
            "{changed}"
        );
    }
}

#[test]
fn embedded_rule_cannot_restart_the_composer() {
    let rule = "─".repeat(WIDTH as usize);
    let input = format!("another draft\n{rule}\n› payload");
    assert_eq!(
        ReadAdapter::Codex.input_render(&bordered(&input, AGENTS), "payload"),
        InputRender::Mismatch
    );
}

#[test]
fn wrapped_dim_placeholder_keeps_the_original_prompt() {
    for continuation in ["  continued", "› continued"] {
        let input = format!("\x1b[2mTry a prompt\n{continuation}\x1b[22m");
        for frame in [
            bordered(&input, AGENTS),
            format!("› {input}\n\n  ? for shortcuts\n"),
        ] {
            assert!(empty_composer(&frame), "{frame}");
            assert_eq!(
                ReadAdapter::Codex.input_render(&frame, "payload"),
                InputRender::Pending(visible(&frame.replace(&input, ""), false))
            );
        }
    }
}

#[test]
fn dim_content_alongside_real_input_is_part_of_the_draft() {
    for input in [
        "payload\n  \x1b[2manother draft\x1b[0m",
        "payload\x1b[2m another draft\x1b[0m",
        "\x1b[2manother draft\x1b[0m\n  payload",
        "payload\x1b[2m extra\n› hidden edit\x1b[0m",
        "\x1b[2manother draft\n› \x1b[22mpayload",
        "\x1b[2manother draft\x1b[0m\n› payload",
    ] {
        for frame in [
            bordered(input, AGENTS),
            format!("› {input}\n\n  ? for shortcuts\n"),
        ] {
            assert!(!empty_composer(&frame), "{frame}");
            assert_eq!(
                ReadAdapter::Codex.input_render(&frame, "payload"),
                InputRender::Mismatch,
                "{frame}"
            );
        }
    }
}

#[test]
fn queue_hints_only_count_in_the_current_footer() {
    for hint in [
        "← for agents · tab to queue message",
        "tab to queue message",
    ] {
        for tail in [
            "\n  ? for shortcuts\n",
            "",
            "\n  fixture-model · ~/workspace\n",
        ] {
            let frame = format!("{hint}\n› payload\n{tail}");
            assert!(!busy(&frame), "{frame}");
        }
        let frame = format!("› payload\n\n  fixture-model · ~/workspace\n  {hint}\n");
        assert!(busy(&frame), "{frame}");
        assert!(!busy(&frame.replace("~/workspace", "invalid")));
    }
}

#[test]
fn history_and_rules_above_the_composer_are_preserved() -> Result<(), &'static str> {
    let rule = "─".repeat(WIDTH as usize);
    let history = format!("› Previous request\n{rule}\n• Done\n› Follow up\n• Complete\n");
    for hint in [WARNINGS, "? for shortcuts", ""] {
        let history = format!("{rule}\n  ? for shortcuts\n{history}");
        let frame = format!("{history}{}", bordered("payload", hint));
        assert!(
            !ReadAdapter::Codex.composer_holds_only(&frame.replace("payload", "edited"), "payload")
        );
        let clean = ReadAdapter::Codex
            .pasted_input_frame(&frame, "payload", WIDTH)
            .ok_or("missing composer")?;
        assert_eq!(
            clean,
            format!("{history}{}", visible(&bordered("", hint), false))
        );
        assert!(!busy(&clean));
    }
    let legacy = format!("{history}› payload\n\n  ? for shortcuts\n");
    assert!(ReadAdapter::Codex.pasted_input_matches(&legacy, "payload", WIDTH));
    Ok(())
}

#[test]
fn bordered_composer_rejects_edits_extra_drafts_and_unknown_footers() {
    let text = "Review the changes";
    let frame = bordered(text, AGENTS);
    let rule = "─".repeat(WIDTH as usize);
    for changed in [
        frame.replace(text, "Review my changes"),
        frame.replace(text, "Review the changes\n  another draft"),
        frame.replace(text, "Review the changes\n  ? for shortcuts"),
        frame.replace(text, "Review the changes\n  › another draft"),
        frame.replace(text, "another draft\n› Review the changes"),
        frame.replace(
            text,
            "Review the changes\n  fixture-model high · ~/workspace",
        ),
        frame.replacen(&rule, "", 1),
        frame.replacen(&rule, &"─".repeat(80), 1),
        frame.replace(&rule, "──text──"),
        frame.replace("~/workspace", "unrecognized location"),
        frame.replace(AGENTS, "← for agents · ? for shortcuts extra"),
        frame.replace(
            AGENTS,
            "← for agents · ? for shortcuts     ⚠ 3 warnings · edit",
        ),
        frame.replace(AGENTS, "tab to queue message extra"),
        format!("{frame}  another draft\n"),
        format!("{frame}› another draft\n"),
    ] {
        assert_eq!(
            ReadAdapter::Codex.input_render(&changed, text),
            InputRender::Mismatch,
            "{changed}"
        );
    }
}

#[test]
fn bordered_chat_does_not_clear_an_open_dialog() -> Result<(), &'static str> {
    let frame = bordered("Review the changes", AGENTS);
    for (title, kind) in [
        ("Allow this command?", "permission"),
        ("Trust this folder?", "trust"),
    ] {
        let dialog = format!("{frame}{title}\n› 1. Yes, proceed\n  2. No, cancel\nEsc to cancel\n");
        assert_eq!(detect(&dialog, 0).ok_or("missing dialog")?.kind, kind);
        assert!(!empty_composer(&dialog));
        assert_eq!(
            ReadAdapter::Codex.input_render(&dialog, "Review the changes"),
            InputRender::Mismatch
        );
    }
    Ok(())
}
