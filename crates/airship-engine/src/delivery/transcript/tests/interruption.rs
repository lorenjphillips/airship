use super::*;

#[test]
fn interruption_updates_foreground_calls_and_late_results_reuse_the_row() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let fixture = Fixture::new()?;
        let read = |window| {
            adapter
                .read_transcript(&fixture.path(), SESSION, window)
                .map(Snapshot::page)
        };
        let codex = matches!(adapter, ReadAdapter::Codex);
        let tool = |id: &str, background: bool| {
            if codex {
                json!({"type":"response_item","payload":{"type":"function_call","name":"shell","call_id":id,"arguments":{"background":background}}})
            } else {
                let mut event = call(id);
                event["message"]["content"][0]["input"]["run_in_background"] = json!(background);
                event
            }
        };
        let done = |id: &str| {
            if codex {
                json!({"type":"response_item","payload":{"type":"function_call_output","call_id":id,"output":"done"}})
            } else {
                result(id)
            }
        };
        if codex {
            fixture.append(&[json!({"type":"session_meta","payload":{"id":SESSION}})])?;
        }
        fixture.append(&[
            tool("done", false),
            done("done"),
            tool("a", false),
            tool("b", false),
            tool("bg", true),
        ])?;
        let initial = read(Window::Tail(20))?;
        let row = |page: &Value, id: &str| -> Value {
            let matches: Vec<_> = page["events"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|event| event["tool"]["call_id"] == id)
                .collect();
            assert_eq!(matches.len(), 1, "{page}");
            matches[0].clone()
        };
        let original = row(&initial, "a");
        assert_eq!(original["tool"]["status"], "running");
        if codex {
            fixture.append(&[
                json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":"next"}}),
            ])?;
        } else {
            fixture.append(&[user(1, "[Request interrupted by user]"), user(2, "next")])?;
        }
        let delta = read(Window::Follow(
            initial["cursor"].as_str().ok_or(Error::NotFound)?,
            20,
        ))?;
        assert_eq!(delta["events"].as_array().map(Vec::len), Some(4));
        let reload = read(Window::Tail(20))?;
        for page in [&delta, &reload] {
            assert_eq!(row(page, "a")["id"], original["id"]);
            for id in ["a", "b"] {
                assert_eq!(row(page, id)["tool"]["status"], "interrupted");
            }
            assert_eq!(texts(page).last().map(String::as_str), Some("next"));
        }
        assert_eq!(row(&reload, "bg")["tool"]["status"], "running");
        assert_eq!(row(&reload, "done")["tool"]["status"], "ok");
        fixture.append(&[done("a")])?;
        let late = read(Window::Follow(
            delta["cursor"].as_str().ok_or(Error::NotFound)?,
            20,
        ))?;
        for page in [late, read(Window::Tail(20))?] {
            let resolved = row(&page, "a");
            assert_eq!(resolved["id"], original["id"]);
            assert_eq!(resolved["tool"]["status"], "ok");
            assert_eq!(resolved["tool"]["result"]["text"], "done");
        }
    }
    Ok(())
}
