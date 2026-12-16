use super::{Reader, Stamp};

impl From<&std::fs::Metadata> for Stamp {
    fn from(metadata: &std::fs::Metadata) -> Self {
        Self::new(metadata)
    }
}

impl super::Parser {
    pub(crate) fn unresolved(&self) -> bool {
        !self.calls.is_empty()
            || self.events.iter().any(|event| {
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
