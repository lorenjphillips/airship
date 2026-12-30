# Picker refresh audit report

P09 publishes launch options, projects and per-host accounts as their reads finish. An omitted host keeps its cached options and is marked stale. Partial project replies keep cached rows for hosts named in the failure map. Legacy model discovery reads up to four hosts at once and publishes each result before admitting the next host.

P10 treats the confirmed host inventory as the picker’s membership. A forced request during a refresh keeps the latest inventory for one follow-up pass. The freshness window begins after the last pass, and `settle()` waits through it.

P23 decodes project rows from the CLI response on the CLI executor. The typed envelope carries errors and warnings, and project rows use the existing lossy decoding rules.

## Verification

The existing LaunchHarness passed in an optimized, headless model build. Continuation-controlled reads verified that healthy options and accounts appeared while projects and a peer account read were held, a healthy legacy result appeared while the first host was held, a fifth legacy host waited for a slot, and two forced inventory changes produced one follow-up. The harness also verified partial errors, warnings, malformed rows and the resulting picker listings. `make lint`, Swift source parsing and `git diff --check` passed.

On the M4, an optimized Swift 6.1.2 probe decoded a 94,696-byte synthetic reply with 500 projects. Each path used 61 timed samples after warm-up. The decoded rows, search results, recents and per-host listings matched. Timings cover decoding and conversion.

| Decode path | Median | p95 |
| --- | ---: | ---: |
| JSONValue with two project conversions | 17.23 ms | 19.40 ms |
| JSONValue with one project conversion | 13.32 ms | 15.47 ms |
| Typed envelope | 1.78 ms | 3.35 ms |
