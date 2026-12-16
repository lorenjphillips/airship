use super::{Batch, READ_LIMIT, Reader};
use serde_json::Value;
use sha2::Digest;

impl Reader {
    pub(super) fn clear_record(&mut self) {
        if self.partial.capacity() > READ_LIMIT {
            self.partial = Vec::new();
        } else {
            self.partial.clear();
        }
    }

    pub(super) fn consume(&mut self, bytes: &[u8], batch: &mut Batch) {
        let limit = if self.parser.rolling {
            crate::delivery::transcript::LINE as usize - 1
        } else {
            READ_LIMIT
        };
        self.digest.update(bytes);
        for byte in bytes {
            self.cursor += 1;
            if *byte == b'\n' {
                if !self.skipping {
                    match serde_json::from_slice::<Value>(&self.partial) {
                        Ok(value) => batch.events.extend(self.parser.feed(&value, self.offset)),
                        Err(_) => {
                            self.parser.reconcile = true;
                            if batch.diagnostics.len() < 16 {
                                batch
                                    .diagnostics
                                    .push(format!("invalid rollout record at {}", self.offset));
                            }
                        }
                    }
                }
                self.clear_record();
                self.skipping = false;
                self.offset = self.cursor;
            } else if !self.skipping {
                if self.partial.len() == limit {
                    self.clear_record();
                    self.skipping = true;
                    self.parser.reconcile = true;
                    batch.reconcile = true;
                    if batch.diagnostics.len() < 16 {
                        batch.diagnostics.push(format!(
                            "oversized rollout record skipped at {}",
                            self.offset
                        ));
                    }
                } else {
                    self.partial.push(*byte);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::transcript::LINE;

    #[test]
    fn live_record_limit_includes_newline_and_releases_large_buffer() {
        for (suffix, oversized) in [(&b"\n"[..], false), (&b" \n"[..], true)] {
            let mut reader = Reader::observing("fixture");
            let mut batch = Batch {
                reset: false,
                events: Vec::new(),
                offset: 0,
                bytes_read: 0,
                pending: false,
                reconcile: false,
                diagnostics: Vec::new(),
            };
            reader.partial = vec![b' '; LINE as usize - 1];
            reader.partial[..2].copy_from_slice(b"{}");
            reader.cursor = reader.partial.len() as u64;
            reader.consume(suffix, &mut batch);
            assert_eq!(reader.parser.reconcile, oversized);
            assert_eq!(batch.reconcile, oversized);
            assert_eq!(reader.offset, reader.cursor);
            assert!(reader.partial.capacity() <= READ_LIMIT);
        }
    }
}
