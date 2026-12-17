use super::{Reader, Stamp};

impl From<&std::fs::Metadata> for Stamp {
    fn from(metadata: &std::fs::Metadata) -> Self {
        Self::new(metadata)
    }
}

impl super::Parser {
    pub(crate) fn unresolved(&self) -> bool {
        self.calls.iter().chain(&self.events).any(|event| {
            event
                .tool
                .as_ref()
                .is_some_and(|tool| tool["status"] == "running")
        })
    }
}

impl Reader {
    pub(crate) fn observing(sid: &str) -> Self {
        let mut reader = Self::new(sid);
        reader.parser.rolling = true;
        reader
    }

    pub(crate) fn validated_stamp(&self, path: &std::path::Path) -> Option<Stamp> {
        self.stamp.clone().filter(|stamp| {
            self.current && self.path.as_deref() == Some(path) && stamp.size == self.offset
        })
    }

    pub(crate) fn record_offset(&self) -> u64 {
        self.offset
    }

    pub(crate) fn progress(&self) -> (u64, u64) {
        (
            self.cursor,
            self.verification
                .as_ref()
                .map_or(0, |(_, offset, _)| *offset),
        )
    }
}

#[test]
fn aborted_call_can_receive_a_result_without_keeping_the_turn_active() {
    use serde_json::json;
    let mut parser = super::Parser::new("sample");
    parser.feed(&json!({"type":"session_meta","payload":{"id":"sample"}}), 0);
    parser.feed(&json!({"type":"response_item","payload":{"type":"function_call","call_id":"a","name":"shell"}}), 1);
    assert!(parser.unresolved());
    let abort = json!({"type":"event_msg","payload":{"type":"turn_aborted"}});
    parser.feed(&abort, 2);
    assert!(!parser.unresolved());
    assert_eq!(parser.feed(&abort, 3).len(), 1);
    let late = parser.feed(&json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"a","output":{"exit_code":1}}}), 4);
    assert_eq!(
        late[0].tool.as_ref().map(|tool| &tool["status"]),
        Some(&json!("error"))
    );
    assert!(!parser.unresolved());
}

#[test]
fn abort_interrupts_in_progress_items_across_checkpoints() {
    use serde_json::json;
    let item = |status: &str| json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"cmd","type":"CommandExecution","command":["pwd"],"status":status}}});
    let mut parser = super::Parser::for_index("sample", vec![]);
    let running = parser.feed(&item("in_progress"), 1);
    parser.index_checkpoint();
    assert!(parser.unresolved());
    let updates = parser.feed(
        &json!({"type":"event_msg","payload":{"type":"turn_aborted"}}),
        2,
    );
    assert_eq!(updates[0].id, running[0].id);
    assert_eq!(
        updates[0].tool.as_ref().map(|tool| &tool["status"]),
        Some(&json!("interrupted"))
    );
    assert!(!parser.unresolved());
    let completed = parser.feed(&item("completed"), 3);
    assert_eq!(completed[0].id, running[0].id);
    assert_eq!(parser.call_count(), 0);
}
