use super::{ReadTurn, Reader};
use std::collections::BTreeSet;

const CHANGED_LIMIT: usize = 1024;

#[derive(Clone, Debug, Default)]
pub(crate) struct Unsaved(Option<BTreeSet<String>>);

impl Unsaved {
    pub(crate) fn touch(&mut self, id: &str) {
        if let Some(changed) = &mut self.0 {
            changed.insert(id.to_owned());
            if changed.len() > CHANGED_LIMIT {
                self.0 = None;
            }
        }
    }

    fn holds(&self, id: &str) -> bool {
        self.0.as_ref().is_none_or(|changed| changed.contains(id))
    }
}

impl Reader {
    fn unsaved(&mut self) -> Option<&mut Unsaved> {
        match self {
            Self::Antigravity => None,
            Self::Claude { reader, .. } => Some(&mut reader.parser.unsaved),
            Self::Codex { reader, .. } => Some(&mut reader.parser.unsaved),
        }
    }

    pub fn events_saved(&mut self) {
        if let Some(unsaved) = self.unsaved() {
            unsaved.0 = Some(BTreeSet::new());
        }
    }

    pub fn events_lost(&mut self) {
        if let Some(unsaved) = self.unsaved() {
            unsaved.0 = None;
        }
    }

    pub(super) fn keep_unsaved(&mut self, turn: &mut ReadTurn) {
        if turn.retained.is_some()
            && let Some(unsaved) = self.unsaved()
        {
            turn.events.retain(|event| unsaved.holds(&event.id));
        }
    }
}
