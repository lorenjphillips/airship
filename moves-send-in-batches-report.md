# Issue 337 implementation decisions

Transfer requests carry only batches in the payload; the former optional single-block wire field is removed. Both early copy and final delivery use at most 32 blocks and 4 MiB of raw bytes. The receiver validates the batch before caching it and checks cache folder bounds once after the request. Cached blocks are not synced individually; final assembly still uses the existing synced session writer.

Final delivery opens each needed source file once and retains its handle across blocks, validates every requested range against the inventory, and sends batches across file boundaries. Resuming asks the destination for missing content digests, preserving blocks already received. Reconciliation removes short or hash-mismatched cached blocks and requests them again. Existing host operation authority and lifecycle checks remain around each batch.

The shared internal base64 helper supplies the provider encoder, account decoder and transfer serialization without a new dependency. Account decoding retains its existing input size limit.

# Verification

All cargo commands run sequentially on the designated build machine with `AIRSHIP_TEST_NO_SERVICES=1` and test stdin closed. No local compilation or live service operations are used.

- `cargo check -p airship-engine`: passed.
- `cargo test -p airship-engine moves::transfer`: 5 passed.
- `cargo test -p airship --lib service::moves`: 14 passed.
- `cargo test -p airship-engine --lib transport::move_scope`: 1 passed.
- `cargo clippy -p airship-engine -p airship --all-targets -- -D warnings`: passed.
- `make lint`: passed, zero violations.
- `git diff --check`: passed.

The cache recovery test covers both a same-length hash mismatch and a short block, then verifies successful assembly. The inventory reuse test reconciles between deliveries to verify that interrupted transfers do not request arrived blocks again. The bulk transport test uses a full 32-block batch with base64 bytes.
