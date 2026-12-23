use super::ReadBudget;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Result, Seek, SeekFrom},
};

pub(super) const UNVERIFIED: &str = "transcript prefix verification pending";
const ANCHOR: usize = 1024;
const SLICE: usize = 8192;
const QUIET_SLICE: usize = 128 * 1024;

#[derive(Clone, Debug)]
struct Audit {
    expected: Sha256,
    end: u64,
    digest: Sha256,
    offset: u64,
    stale: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Prefix {
    digest: Sha256,
    length: u64,
    anchor: Vec<u8>,
    audit: Option<Audit>,
}

pub(super) struct Source {
    pub grew: bool,
    pub unread: bool,
    pub turn_active: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Check {
    Intact,
    Rewritten,
    Deferred,
}

impl Prefix {
    pub fn extend(&mut self, bytes: &[u8]) {
        self.digest.update(bytes);
        self.length += bytes.len() as u64;
        let kept = &bytes[bytes.len().saturating_sub(ANCHOR)..];
        let excess = (self.anchor.len() + kept.len()).saturating_sub(ANCHOR);
        self.anchor.drain(..excess);
        self.anchor.extend_from_slice(kept);
    }

    pub fn unverified(&self) -> bool {
        self.audit.is_some()
    }

    pub fn audited(&self) -> u64 {
        self.audit.as_ref().map_or(0, |audit| audit.offset)
    }

    fn start(&self) -> Audit {
        Audit {
            expected: self.digest.clone(),
            end: self.length,
            digest: Sha256::new(),
            offset: 0,
            stale: false,
        }
    }

    fn anchored(&self, file: &mut File, budget: &mut ReadBudget) -> Result<bool> {
        let mut bytes = [0; ANCHOR];
        let bytes = &mut bytes[..self.anchor.len()];
        file.seek(SeekFrom::Start(self.length - bytes.len() as u64))?;
        file.read_exact(bytes)?;
        budget.consume(bytes.len());
        Ok(*bytes == self.anchor[..])
    }

    pub fn check(
        &mut self,
        file: &mut File,
        source: &Source,
        budget: &mut ReadBudget,
    ) -> Result<Check> {
        let carried = self.audit.is_some();
        if source.grew {
            if !budget.available() {
                return Ok(Check::Deferred);
            }
            if !self.anchored(file, budget)? {
                return Ok(Check::Rewritten);
            }
        }
        let settled = !source.turn_active && !source.unread;
        if self
            .audit
            .as_ref()
            .is_none_or(|audit| audit.stale && settled)
        {
            if !carried && !source.grew {
                return Ok(Check::Intact);
            }
            self.audit = Some(self.start());
        } else if let Some(audit) = self.audit.as_mut() {
            audit.stale |= source.grew;
        }
        let Some(audit) = self.audit.as_mut() else {
            return Ok(Check::Intact);
        };
        let mut limit = match (source.turn_active, source.grew || source.unread) {
            (true, false) => QUIET_SLICE,
            (true, true) => SLICE,
            (false, true) if carried => SLICE,
            (false, _) => usize::MAX,
        };
        let mut chunk = [0; 8192];
        file.seek(SeekFrom::Start(audit.offset))?;
        while audit.offset < audit.end && limit > 0 && budget.available() {
            let take = chunk
                .len()
                .min(limit)
                .min(budget.remaining())
                .min(usize::try_from(audit.end - audit.offset).unwrap_or(usize::MAX));
            file.read_exact(&mut chunk[..take])?;
            audit.digest.update(&chunk[..take]);
            audit.offset += take as u64;
            limit -= take;
            budget.consume(take);
        }
        if audit.offset < audit.end {
            return Ok(Check::Intact);
        }
        if audit.digest.clone().finalize() != audit.expected.clone().finalize() {
            return Ok(Check::Rewritten);
        }
        let stale = audit.stale;
        self.audit = stale.then(|| self.start());
        Ok(Check::Intact)
    }
}
