Synthetic runtime records only. The compressed fixture is the zstd encoding of codex.jsonl.
No session was captured from a runtime. Tests append partial records and replace files to exercise growth and rotation.

`notices.jsonl` holds synthetic native lifecycle records with expected human notices, including
empty hook metadata, a blocking hook reason and both adapters’ fallback labels.
