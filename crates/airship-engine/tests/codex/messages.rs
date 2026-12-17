use super::{Result, SID, Scratch, meta, transcript};
use airship_engine::{delivery::transcript::Window, runtimes::ReadAdapter::Codex};
use serde_json::{Value, json};
use std::{fs, io::Write};

#[test]
fn codex_chat_preserves_first_receipt_identity_across_polls() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("chat.jsonl");
    let header = meta(SID, &scratch.0);
    let response = json!({"type":"response_item","timestamp":2,"payload":{"type":"message","role":"user","id":"message","internal_chat_message_metadata_passthrough":{"turn_id":"turn","content_item_kinds":["user.text"]},"content":[{"type":"input_text","text":"inspect fixture"}]}});
    let mut completed = json!({"type":"event_msg","timestamp":3,"payload":{"type":"item_completed","thread_id":SID,"turn_id":"turn","item":{"type":"UserMessage","id":"item","content":[{"type":"text","text":"inspect fixture"}]}}});
    for with_id in [true, false] {
        if !with_id {
            completed["payload"]["item"]["id"] = Value::Null;
        }
        for (first, second) in [(&response, &completed), (&completed, &response)] {
            fs::write(&path, format!("{header}\n{first}\n"))?;
            let tail = Codex.read_transcript(&path, SID, Window::Tail(20))?;
            let mut source = tail.source.clone();
            source.offset = 0;
            let native = Codex.receipt_events(&source, SID)?;
            let receipt = &native.events[0];
            assert_eq!(tail.events.len(), 2);
            let row = &tail.events[1];
            assert_eq!(row["kind"], "user");
            assert_eq!(row["id"], receipt.event.id);
            assert_eq!(row["text"], receipt.event.text);
            assert_eq!(row["ts"], receipt.event.ts);
            assert_eq!(tail.offsets[&receipt.event.id], receipt.source.offset);
            let cursor = tail.cursor.as_deref().ok_or("cursor")?;
            writeln!(fs::OpenOptions::new().append(true).open(&path)?, "{second}")?;
            let delta = Codex.read_transcript(&path, SID, Window::Follow(cursor, 1))?;
            assert!(delta.events.is_empty());
            assert!(!delta.reset);
            let fresh = Codex.read_transcript(&path, SID, Window::Tail(20))?;
            assert_eq!(fresh.events, tail.events);
            assert_eq!(fresh.offsets, tail.offsets);
            assert_eq!(Codex.receipt_events(&source, SID)?.events.len(), 2);
        }
    }
    Ok(())
}

#[test]
fn codex_chat_pairs_prompt_forms_once_within_their_turn() {
    let mut parser = transcript::Parser::for_transcript(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    let response = |id, turn| json!({"type":"response_item","payload":{"type":"message","role":"user","id":id,"content":[{"type":"input_text","text":"repeat"}]},"metadata":{"retained_source":{"id":{"turn_id":turn}}}});
    let completed = |id, turn, thread| json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":turn,"item":{"type":"UserMessage","id":id,"content":[{"type":"text","text":"repeat"}]}}});
    for (offset, record) in [
        response("a", "one"),
        response("b", "one"),
        completed("c", "one", SID),
        completed("d", "one", SID),
        completed("e", "two", SID),
        response("f", "three"),
        completed("g", "three", "wrong-session"),
    ]
    .iter()
    .enumerate()
    {
        parser.feed(record, offset as u64 + 1);
    }
    assert_eq!(
        parser
            .snapshot()
            .iter()
            .filter(|event| event.kind == "user")
            .count(),
        4
    );
}

#[test]
fn codex_chat_final_answer_survives_either_order_and_poll_boundaries() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("answer.jsonl");
    let header = meta(SID, &scratch.0);
    let agent = json!({"type":"event_msg","payload":{"type":"agent_message","message":"reply"}});
    let final_agent = json!({"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":"reply"}});
    let complete =
        json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"reply"}});
    let response = json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"answer","content":[{"type":"output_text","text":"reply"}]}});
    for (first, second) in [
        (&complete, &response),
        (&response, &complete),
        (&final_agent, &response),
    ] {
        fs::write(&path, format!("{header}\n{agent}\n{first}\n"))?;
        let tail = Codex.read_transcript(&path, SID, Window::Tail(20))?;
        assert_eq!(tail.events.len(), 2);
        assert_eq!(tail.events[1]["kind"], "assistant");
        assert_eq!(tail.events[1]["text"], "reply");
        let cursor = tail.cursor.as_deref().ok_or("cursor")?;
        let idle = Codex.read_transcript(&path, SID, Window::After(cursor, 20))?;
        assert_eq!(idle.cursor, tail.cursor);
        writeln!(fs::OpenOptions::new().append(true).open(&path)?, "{second}")?;
        let delta = Codex.read_transcript(&path, SID, Window::After(cursor, 20))?;
        assert!(delta.events.is_empty());
        assert_ne!(delta.cursor, tail.cursor);
        assert_eq!(
            Codex.read_transcript(&path, SID, Window::Tail(20))?.events,
            tail.events
        );
        let start = json!({"type":"event_msg","payload":{"type":"task_started"}});
        writeln!(
            fs::OpenOptions::new().append(true).open(&path)?,
            "{start}\n{complete}"
        )?;
        let next = Codex.read_transcript(
            &path,
            SID,
            Window::Follow(delta.cursor.as_deref().ok_or("cursor")?, 1),
        )?;
        assert_eq!(next.events.len(), 1);
        assert_ne!(next.events[0]["id"], tail.events[1]["id"]);
    }
    Ok(())
}

#[test]
fn codex_chat_replays_both_repeated_prompts_until_both_are_paired() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("repeat.jsonl");
    let mut file = fs::File::create(&path)?;
    writeln!(file, "{}", meta(SID, &scratch.0))?;
    for id in ["first", "second"] {
        writeln!(
            file,
            "{}",
            json!({"type":"response_item","payload":{"type":"message","role":"user","id":id,"turn_id":"same","content":"repeat"}})
        )?;
    }
    let mut tail = Codex.read_transcript(&path, SID, Window::Tail(20))?;
    assert_eq!(tail.events.len(), 3);
    for id in ["first-item", "second-item"] {
        writeln!(
            file,
            "{}",
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"same","item":{"type":"UserMessage","id":id,"content":"repeat"}}})
        )?;
        tail = Codex.read_transcript(
            &path,
            SID,
            Window::After(tail.cursor.as_deref().ok_or("cursor")?, 20),
        )?;
        assert!(tail.events.is_empty());
    }
    Ok(())
}

#[test]
fn codex_chat_replays_interleaved_prompt_and_answer_across_polls() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("interleaved.jsonl");
    let prompt = json!({"type":"response_item","payload":{"type":"message","role":"user","turn_id":"one","content":"question"}});
    let answer = json!({"type":"response_item","payload":{"type":"message","role":"assistant","turn_id":"one","content":"reply"}});
    let item = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one","item":{"type":"UserMessage","content":"question"}}});
    let complete = json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"one","last_agent_message":"reply"}});
    for (first, second) in [(&prompt, &answer), (&answer, &prompt)] {
        let mut file = fs::File::create(&path)?;
        writeln!(file, "{}\n{first}\n{second}", meta(SID, &scratch.0))?;
        let mut page = Codex.read_transcript(&path, SID, Window::Tail(20))?;
        assert_eq!(page.events.len(), 3);
        for record in [&item, &complete] {
            writeln!(file, "{record}")?;
            page = Codex.read_transcript(
                &path,
                SID,
                Window::After(page.cursor.as_deref().ok_or("cursor")?, 20),
            )?;
            assert!(page.events.is_empty());
        }
        assert_eq!(
            Codex
                .read_transcript(&path, SID, Window::Tail(20))?
                .events
                .len(),
            3
        );
    }
    Ok(())
}

#[test]
fn codex_chat_replays_recent_prompt_after_older_prompt_expires() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("expired.jsonl");
    let mut file = fs::File::create(&path)?;
    let prompt = |body| json!({"type":"response_item","payload":{"type":"message","role":"user","turn_id":"one","content":body}});
    writeln!(file, "{}\n{}", meta(SID, &scratch.0), prompt("expired"))?;
    let page = Codex.read_transcript(&path, SID, Window::Tail(20))?;
    writeln!(
        file,
        "{}\n{}",
        " ".repeat(8 * 1024 * 1024),
        prompt("recent")
    )?;
    let recent = Codex.read_transcript(
        &path,
        SID,
        Window::After(page.cursor.as_deref().ok_or("cursor")?, 20),
    )?;
    assert_eq!(recent.events.len(), 1);
    let item = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one","item":{"type":"UserMessage","content":"recent"}}});
    writeln!(file, "{item}")?;
    let delta = Codex.read_transcript(
        &path,
        SID,
        Window::After(recent.cursor.as_deref().ok_or("cursor")?, 20),
    )?;
    assert!(delta.events.is_empty());
    Ok(())
}

#[test]
fn codex_chat_late_commands_match_fresh_tail_across_polls() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("late.jsonl");
    let mut file = fs::File::create(&path)?;
    writeln!(file, "{}", meta(SID, &scratch.0))?;
    writeln!(
        file,
        "{}",
        super::script_call("a", "text(await tools.exec_command({cmd:'echo ok'}))")
    )?;
    writeln!(file, "{}", super::script_output("a", "ok"))?;
    let mut page = Codex.read_transcript(&path, SID, Window::Tail(20))?;
    let mut ids = vec![page.events[1]["id"].clone()];
    for (child, cmd, count) in [("b", "echo ok", 1), ("c", "echo next", 2)] {
        writeln!(file, "{}", super::command(child, cmd, 0))?;
        page = Codex.read_transcript(
            &path,
            SID,
            Window::After(page.cursor.as_deref().ok_or("cursor")?, 20),
        )?;
        assert!(!page.reset);
        assert_eq!(page.events.len(), 1);
        let row = &page.events[0];
        assert_eq!(row["tool"]["call_id"], child);
        if !ids.contains(&row["id"]) {
            ids.push(row["id"].clone());
        }
        assert_eq!(ids.len(), count);
        let fresh = Codex.read_transcript(&path, SID, Window::Tail(20))?;
        let tools: Vec<_> = fresh
            .events
            .iter()
            .filter(|e| e["kind"] == "tool")
            .collect();
        assert_eq!(
            ids,
            tools.iter().map(|e| e["id"].clone()).collect::<Vec<_>>()
        );
    }
    Ok(())
}

#[test]
fn codex_chat_command_preserves_both_streams_unless_aggregated() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("streams.jsonl");
    let mut command = json!({"type":"CommandExecution","id":"c","command":["echo","ok"],"status":"completed","exit_code":0,"stdout":"ok","stderr":"warning"});
    for (aggregate, expected) in [
        (Value::Null, "stdout:\nok\n\nstderr:\nwarning"),
        (json!("combined"), "combined"),
    ] {
        if !aggregate.is_null() {
            command["aggregated_output"] = aggregate;
        }
        fs::write(
            &path,
            format!(
                "{}\n{}\n",
                meta(SID, &scratch.0),
                super::item(command.clone())
            ),
        )?;
        let page = Codex.read_transcript(&path, SID, Window::Tail(20))?;
        assert_eq!(page.events[1]["tool"]["result"]["text"], expected);
    }
    Ok(())
}
