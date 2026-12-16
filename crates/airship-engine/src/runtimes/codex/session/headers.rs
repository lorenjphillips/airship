use super::*;
use crate::runtimes::{ReadBudget, SourceStamp, codex::transcript::READ_LIMIT};
use std::collections::BTreeMap;
use std::io::{Seek, SeekFrom};

#[derive(Default)]
pub struct Headers {
    pub(super) done: BTreeMap<PathBuf, (SourceStamp, Option<Value>)>,
    partial: Option<(SourceStamp, Vec<u8>)>,
}

impl Headers {
    pub(crate) fn progress(&self) -> (usize, usize) {
        (
            self.done.len(),
            self.partial.as_ref().map_or(0, |(_, bytes)| bytes.len()),
        )
    }

    pub(crate) fn matches(&self, path: &Path, stamp: &SourceStamp) -> bool {
        self.done.get(path).is_some_and(|(old, _)| old == stamp)
            && self
                .done
                .iter()
                .all(|(path, (old, _))| SourceStamp::at(path).as_ref() == Some(old))
    }

    pub(super) fn retain(&mut self, candidates: &[OpenRollout]) {
        self.done
            .retain(|path, _| candidates.binary_search_by(|c| c.path.cmp(path)).is_ok());
    }

    pub(super) fn read(
        &mut self,
        path: &Path,
        budget: &mut ReadBudget,
    ) -> Option<(Value, FileIdentity)> {
        let id = filename_id(path)?;
        let stamp = SourceStamp::at(path)?;
        let file = FileIdentity {
            device: stamp.device,
            inode: stamp.inode,
        };
        if let Some((old, meta)) = self.done.get(path)
            && old == &stamp
        {
            return Some((meta.clone()?, file));
        }
        self.done.remove(path);
        let meta = if path.extension().is_some_and(|s| s == "zst") {
            Some(serde_json::json!({"id":id}))
        } else {
            if self
                .partial
                .as_ref()
                .is_some_and(|(old, bytes)| old == &stamp && bytes.len() == READ_LIMIT)
            {
                return None;
            }
            let mut stream = File::open(path).ok()?;
            let stat = stream.metadata().ok()?;
            if !stat.is_file() || SourceStamp::new(&stat) != stamp {
                return None;
            }
            let mut bytes = self
                .partial
                .take()
                .filter(|(old, _)| old == &stamp)
                .map(|(_, bytes)| bytes)
                .unwrap_or_default();
            stream.seek(SeekFrom::Start(bytes.len() as u64)).ok()?;
            while budget.available() && bytes.len() < READ_LIMIT {
                let limit = budget.remaining().min(8192).min(READ_LIMIT - bytes.len());
                let mut chunk = [0; 8192];
                let n = stream.read(&mut chunk[..limit]).ok()?;
                if n == 0 {
                    break;
                }
                budget.consume(n);
                if let Some(end) = chunk[..n].iter().position(|&byte| byte == b'\n') {
                    bytes.extend_from_slice(&chunk[..=end]);
                    break;
                }
                bytes.extend_from_slice(&chunk[..n]);
            }
            if bytes.last() != Some(&b'\n') && (bytes.len() == READ_LIMIT || !budget.available()) {
                self.partial = Some((stamp, bytes));
                return None;
            }
            parse_header(&id, &bytes).and_then(|meta| {
                let source = meta.get("thread_source").unwrap_or(&meta["source"]);
                if source == "subagent"
                    || source.get("subagent").is_some()
                    || source.get("sub_agent").is_some()
                {
                    return None;
                }
                let cwd = meta["cwd"].as_str().filter(|cwd| cwd.len() <= 4096);
                Some(serde_json::json!({"id":id, "cwd":cwd}))
            })
        };
        self.done.insert(path.into(), (stamp, meta.clone()));
        Some((meta?, file))
    }
}
