use super::{Batch, Reader, Stamp};
use crate::runtimes::ReadBudget;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

impl Reader {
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

    pub(super) fn verify_prefix(
        &mut self,
        file: &mut File,
        stamp: &Stamp,
        budget: &mut ReadBudget,
        batch: &mut Batch,
    ) -> io::Result<Option<bool>> {
        let (target, offset, digest) = self
            .verification
            .get_or_insert_with(|| (stamp.clone(), 0, Sha256::new()));
        if target != stamp {
            self.verification = Some((stamp.clone(), 0, Sha256::new()));
            return Ok(None);
        }
        file.seek(SeekFrom::Start(*offset))?;
        let mut chunk = [0; 8192];
        while *offset < self.cursor && budget.available() {
            let take = chunk
                .len()
                .min(budget.remaining())
                .min((self.cursor - *offset) as usize);
            file.read_exact(&mut chunk[..take])?;
            digest.update(&chunk[..take]);
            *offset += take as u64;
            batch.bytes_read += take;
            budget.consume(take);
        }
        if *offset < self.cursor {
            return Ok(None);
        }
        let matches = digest.clone().finalize() == self.digest.clone().finalize();
        self.verification = None;
        Ok(Some(matches))
    }
}
