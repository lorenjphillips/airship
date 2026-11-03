# Frameworks

A framework is the policy layer on top of airship core: which roles exist, what agents are told,
how hard they think, when they get nudged, what status chips mean, and what a move must check.
This spec defines the contract (framework API 1), the override rules, the `none` framework, the
`framework` commands, the shipped `default` framework, and a worked custom framework.

Related specs: `00-architecture.md` (unit model, roles and caps), `cli.md` (command surface,
envelope, exit codes), `config.md` (config keys, model and context defaults), `runtimes.md`
(adapter argv, permission flags), `moves.md` (move protocol, check catalogue),
`tmux-and-decisions.md` (inbox, tick, notifications), `app.md`, `testing.md`. The ready gate and
the refresh cycle are in `runtimes.md` §7 and §9.

---

## 1. Principles

1. **Core owns mechanisms; a framework owns policy and words.** Core runs tmux, units,
   placement, the inbox, refresh, the tick, moves, permissions and runtime argv. A framework
   supplies data (roles, tiers, text, settings) and small executables that core calls at fixed
   points. Core never imports framework code and never branches on a role name, tier name or
   setting.
2. **Eight building blocks, each replaceable alone:** `roles`, `brief`, `tiers`, `refresh`,
   `ticks`, `status`, `move`, `skills`. A user or framework can replace a whole block, one entry
   in a block, or one brief section, and inherit everything else.
3. **Language-agnostic.** Hooks take one JSON request on stdin and print one JSON response on
   stdout. Runners (the program a lane runs) read a spec file and write a result file.
4. **Everything degrades to `none`.** A missing, invalid or incompatible framework leaves core
   fully working with `none` semantics plus a warning on every envelope. Only commands that need
   it (`lane <role>`, `--tier`) refuse, with exit 14 (`cli.md` §3.2).
5. **No model ids in any shipped framework.** Shipped tiers set effort only. Models come from the
   user's config (`config.md`).
6. **Frameworks never pass permission flags.** Core computes the permission mode on the host
   that runs the unit; frameworks only declare what a role needs (§4.2, §13.9).

---

## 2. What core provides to frameworks

These core primitives are part of the contract.

| Primitive | What a framework gets |
|---|---|
| **Unit dir** `$AIRSHIP_HOME/units/<unit>/` | `spec.json` (launch spec, §7.1), `exec.json` (agent sessions core recorded for `airship exec`), `runner.json` (runner checkpoints, opaque to core), `result.json` (runner outcome), `handoff.md`, `prompts/` (rendered templates), `logs/`. A move carries the whole directory. |
| **cwd strategies** (prepared by core before the runner or agent starts) | `caller` (invoking cwd; local placement only), `repo` (the host's checkout of the repo), `worktree` (new linked worktree at `$AIRSHIP_HOME/worktrees/<repo-name>/<unit>`; options `base`, `branch`, `fetch` refspecs, `detach`, `reuse: "branch"`), `none` (`$AIRSHIP_HOME/units/<unit>/`). `@default` means the remote's default branch (`refs/remotes/<remote>/HEAD`). Repo resolution and identity are defined in `moves.md` §8 (implemented in `airship/repo/`), so worktrees core creates are understood by moves. |
| **`airship exec`** | The only supported way for a runner to run an agent turn: headless, never prompts, resumable by key, applies the host's permission mode (§7.2). |
| **`airship _rehydrate <dir> [--json]`** | Explicit dependency setup for a runner's own workspace. The default `gate` calls it. Moves never invoke it or install dependencies. |
| **`$AIRSHIP_BIN`** | Absolute path of the `airship` wrapper. Hooks and runners call back into the CLI with `--json` through it, so a non-login PATH never matters. |
| **Permission mode** | `ask`, `auto` or `unattended`, computed on the host that runs the unit (destination host on a move). Exposed as `spec.mode` and `AIRSHIP_MODE`. |
| **Template rendering** | §8. Core renders every brief section, prompt and name template. |
| **Hook state** | Up to 64 KB of JSON per hook id, persisted by core (§6.2). |

---

## 3. Layout, discovery, identity

### 3.1 One framework on disk

```
<framework>/
  framework.json          required; the only file core must find
  README.md               shown by `framework show`
  brief/NN-<id>.md        brief sections (templates)
  prompts/*.md            role prompts, refresh, tick and move texts (templates)
  bin/*                   hooks and runners
  skills/<name>/SKILL.md  optional skills
```

- A block in `framework.json` may be inline JSON or a relative path to a JSON file
  (`"roles": "roles.json"`).
- **Provenance rule.** A relative path resolves against the directory of the framework that
  declared that entry, not the leaf. A child overriding only `tiers` still runs its parent's
  `bin/build`. In a child, `"$base/<path>"` names a file in the parent explicitly.

### 3.2 Name resolution

`framework use <x>` and the `framework` config key accept a name or a path.

1. A value containing `/` is a path, used as is.
2. `$AIRSHIP_HOME/frameworks/<name>/`: user frameworks. `framework new` and `framework eject`
   write here.
3. `$AIRSHIP_HOME/lib/frameworks/<name>/`: built-ins (`default`, `none`). Core extracts them from
   the native executable resources on `init`, `host deploy`, and the first run after a core version change, because
   executables must be real files. Core owns this directory; `validate` warns when a built-in's
   digest differs from the shipped manifest (remedy: `airship framework new <name> --extends
   default`).

`default` and `none` are reserved: `framework new default` and a user directory named `none` are
refused (exit 2, `reserved_name`).

### 3.3 Identity and multi-host sync

- **Identity** is `name@version+digest`. The digest is sha256 over the sorted
  `(relpath, exec-bit, bytes)` of every file in the resolved chain, plus the active config
  overrides and repo overlay data (§5.1).
- Each unit records the identity it launched with (`@airship_framework`, unit state). Its
  refresh, tick, status and move hooks keep using that framework while it exists on the host;
  otherwise core uses the active one and adds warning `framework_changed` to the unit.
- `host deploy` and `framework use … --host all` copy the active chain to each host (tar over the
  existing ssh connection) into `$AIRSHIP_HOME/frameworks/.synced/<name>@<digest>/`. Before a lane
  launches on a host, core compares digests and re-syncs on mismatch. `doctor --mesh` reports
  skew.

### 3.4 Repo overlay (optional; zero config by default)

A repository may carry `<repo>/.airship/`. This spec owns the files below; `moves.md` owns
`move.json`. Its retained `rehydrate` entries apply only to explicit runner dependency setup.

| File | Kind | Content |
|---|---|---|
| `.airship/framework.json` | data | An overlay layer limited to `settings`, `brief.sections` (files resolve inside `.airship/`), and `roles.<r>.vars`. `extends`, new roles, executables and permissions are refused (`validate` error; ignored at runtime with a warning). |
| `.airship/gate` | executable | The gate command used by the default framework (§13.4). |
| `.airship/rehydrate` | executable | Dependency setup used only by the runner `_rehydrate` command. It requires repo trust and is read from the committed base, never executed by a move. |

Rules for every `.airship/` file core reads, here and in `moves.md`:

- **Read at the base, not the working tree.** Core reads `git show <base>:.airship/<file>`, where
  base is the merge-base of HEAD with its upstream, else with the default branch. With no remote,
  it reads `HEAD:` and adds warning `repo_overlay_unpinned`. An agent editing its worktree
  cannot change what core runs.
- **Data is always honored. Executables run only in trusted repos.** `airship repo trust <dir>`
  records the repo identity (root commits plus normalized remote, `moves.md`) for that host.
  In an untrusted repo, any command that would run one reports
  `warn: .airship/gate present but this repo is not trusted on box-a — run: airship repo trust <dir>`
  and falls back to the next source. Nothing from a freshly cloned repo runs without the operator.
- `repo trust` is operator-only (refused from a managed pane; an external caller passes
  `--operator`; `cli.md` §4.2). `repo trust <dir> --operator | untrust <dir> | ls`, each with the
  global `--host`.

---

## 4. `framework.json` (API 1)

### 4.1 Top level

| Key | Type | Req | Meaning |
|---|---|---|---|
| `api` | int | yes | Contract major. Core 1.x accepts `1`. Additive fields never bump it. |
| `name` | `^[a-z][a-z0-9-]{0,31}$` | yes | |
| `version` | semver | yes | |
| `summary` | string ≤ 120 | yes | Shown by `framework ls` and the app. |
| `requires_core` | range | yes | Comma-separated comparators, e.g. `">=1.0,<2"`. Mismatch → `framework_incompatible`. |
| `extends` | name, path or null | no | Parent. Chain depth ≤ 4, no cycles. |
| `requires` | object | no | `{"commands": {"gh": {"check": ["gh","auth","status"], "remedy": "gh auth login", "for_roles": ["build","review","resolve"]}}, "runtimes": ["claude","codex"]}`. Checked by `doctor`, `validate --host`, lane launch, and the move destination check (`moves.md`, `dest.tools`). |
| `settings` | object | no | Per key: `{type: string\|int\|number\|bool\|list\|enum, default, enum?, minimum?, maximum?, description}`. Dotted keys for nesting (`"merge.mode"`). Templates and hook requests see resolved values. The app renders a form from it. |
| `roles` `brief` `tiers` `refresh` `ticks` `status` `move` `skills` | object | no | The blocks, §4.2–§4.9. |
| `ejected_from` | identity | no | Set by `framework eject`; used by `framework diff`. |

Unknown keys warn (forward compatibility); `validate --strict` makes them errors.

### 4.2 `roles`: role name → role

```json
"build": {
  "kind": "lane",
  "summary": "Implement an issue on a fresh branch and open a PR",
  "ref": {"type": "issue", "pattern": "^[0-9]+$", "help": "issue number"},
  "flags": [{"name": "draft", "type": "bool", "help": "open the PR as draft"}],
  "name": "build-{{ref}}",
  "runtime": null,
  "tier": "balanced",
  "weight": "heavy",
  "needs": {"host_tags": []},
  "cwd": {"strategy": "worktree", "base": "@default", "branch": "airship/build-{{ref}}", "reuse": "branch"},
  "resolve": "bin/roles",
  "run": "bin/build",
  "prompt": "prompts/build.md",
  "kickoff": null,
  "on_move": null,
  "vars": {},
  "permissions": {
    "requires_unattended": "no",
    "allow": {"access": "write", "bash": ["git status", "git diff", "git add", "git commit"], "write_dirs": []}
  }
}
```

| Field | Meaning |
|---|---|
| `kind` | `lane` or `orchestrator`. Maps to core's role presets and caps (`00-architecture.md`). A lane never gets `inbox` or `may_ask`; `validate` rejects any attempt. |
| `ref.type` | `issue`, `pr`, `text` or `none`. Drives validation, the app's create form and `lane <role> <ref>`. `text` refs pass through as is. |
| `flags` | Extra `lane` flags (`bool`, `string`, `int`, `list`), passed to `role.resolve` and the runner. |
| `name` | Unit-name template. Variables: `ref`, `slug` (slugified ref, ≤ 24 chars), `n` (per-role counter on the host), `parent`, `vars.*`. Must render to `[A-Za-z0-9_-]{1,40}`. |
| `runtime` | `claude`, `codex`, `none` (runner only, no agent), or null/absent: the user's default runtime for this kind (`config.md`). |
| `tier` | Default tier; `--tier` overrides. |
| `weight` | `light` or `heavy`; `role.resolve` or `--weight` override. |
| `needs.host_tags` | Placement constraint. |
| `cwd` | §2 strategies. String fields are templates. |
| `resolve` | Optional `role.resolve` hook executable (§6.3). |
| `run` | Lanes: the runner (§7). Absent: the lane is an interactive agent session started with `prompt`. Orchestrators never have `run`. |
| `prompt` | Template. Lanes: the task prompt handed to the runner (`spec.prompt_file`) or to the session. |
| `kickoff` | Orchestrators: first message template. `start --prompt T` is rendered into it as `{{goal}}` (there is no separate `--goal` flag; `cli.md` §6.6). |
| `on_move` | `resume`, `restart` or `refuse`. Default: `restart` for roles with `run` (the runner is re-entrant, §7.1), else `resume`. Semantics in `moves.md`. |
| `vars` | Free-form template variables; the repo overlay may set these. |
| `permissions.requires_unattended` | `no`, `recommended`, `required`. `required` on a host not in `unattended` mode refuses launch and moves (exit 6, `needs_unattended`). `recommended` launches and prints the permission block (§13.9). |
| `permissions.allow` | What the role may do when the unit launches in `ask` or `auto` mode (in `unattended` launches only `write_dirs` still applies, as extra writable directories): `access` (`read`/`write`), `bash` (command prefixes), `write_dirs` (templates, e.g. `{{unit.unit_dir}}`). Core resolves it before adapters translate the decision (`runtimes.md`). Read access resolves to `ask` with read-only narrowing. |

Role names may not collide with core `lane` verbs (`run`, `ls`, `stop`, `reap`). `start NAME
--role R` accepts core presets (`agent`, `orchestrator`) and framework roles of kind
`orchestrator`; `--role orchestrator` resolves to the framework role named `orchestrator` when one
exists, else to the core preset with the core brief only.

### 4.3 `brief`

```json
"brief": {"sections": [
  {"id": "role",       "file": "brief/10-role.md",       "for": ["orchestrator"]},
  {"id": "lane-rules", "file": "brief/15-lane-rules.md", "for": ["lane"]},
  {"id": "context",    "file": "brief/70-context.md",    "for": ["orchestrator"], "when": "unit.caps.refresh"}
]}
```

- Orchestrators get core's mechanics brief (core-owned, generated from inventory) followed by the
  sections tagged `orchestrator`, in order. Delivery is the adapter's system-prompt channel
  (`runtimes.md`).
- Lanes get core's lane preamble, then sections tagged `lane`, then the role prompt.
  `airship exec` assembles this; interactive lanes get it as their first prompt.
- `when` is a template truthiness test over the context (§8).

Preview rendered briefs with `framework show [NAME] --render ROLE [--host H]`. This read-only
mode reuses launch rendering, skips executable resolvers and uses reported sample inputs.
See [the authoring guide](../framework-example.md) for those inputs and the JSON result.

### 4.4 `tiers`

```json
"tiers": {
  "default": "balanced",
  "order": ["fast", "balanced", "best", "max"],
  "levels": {
    "fast":     {"effort": {"codex": "low",    "claude": "low"},    "use": "mechanical edits, one-file fixes"},
    "balanced": {"effort": {"codex": "medium", "claude": "medium"}, "use": "routine features with a clear spec"},
    "best":     {"effort": {"codex": "high",   "claude": "high"},   "use": "reviews; cross-cutting or security-sensitive work"},
    "max":      {"effort": {"codex": "xhigh",  "claude": "max"},    "use": "architecture; a slice that already failed at best"}
  }
}
```

- `order` is the escalation order the brief tells agents to follow.
- A level may also carry `model: {"claude": "<model>", "codex": "<model>"}`. This is allowed in
  user and custom frameworks only; the scrub test forbids it in shipped frameworks. The usual
  place for a user's per-tier model is config (`config.md`).
- `effort["*"]` applies to any runtime without its own entry.

### 4.5 `refresh`

```json
"refresh": {
  "handoff_path": "{{unit.unit_dir}}/handoff.md",
  "request": "prompts/refresh-request.md",
  "resume": "prompts/refresh-resume.md",
  "session_start": ["identity", "handoff", "units", "decisions", "answers"],
  "max_asks": 2, "cooldown_s": 600, "giveup_cooldown_s": 1800, "clear_timeout_s": 900,
  "busy_probe": {"exec": "bin/probe", "timeout_s": 5}
}
```

Core has a built-in value for every key, so refresh works under `none`. The cycle itself is core
(`runtimes.md` §9): Stop hook over `ctx_limit` → `request` → handoff written → clear
watcher waits for idle, `refresh.busy` false and the ready gate → `/clear` → SessionStart
injects the `session_start` parts → `resume`. The busy probe sees only the unit's own process
tree. Codex units compact natively; the framework text tells them to keep `handoff_path` current.

Built-in `request`: "Context refresh: this session is at {{k}}K tokens (limit {{lim}}K). Write your
handoff to {{unit.handoff_path}} now (in-flight work, open PRs, blockers, open decision ids, next
step), then end your turn. airship clears context and resumes you from it within a minute; lanes
keep running."

### 4.6 `ticks`

```json
"ticks": {"min_gap_minutes": 20, "checks": [
  {"id": "lane-done", "exec": "bin/ticks", "every_minutes": 10, "applies_to": "orchestrator"},
  {"id": "stall",     "exec": "bin/ticks", "every_minutes": 10, "applies_to": "orchestrator", "enabled": true}
]}
```

`applies_to` is a role kind, a role name, or a list. Core tick order per unit:

1. Skip units that are moving or mid-refresh.
2. Restart exited units (caps.restart) after the configured grace.
3. Deliver queued answers verbatim through the ready gate.
4. Run due framework checks for ready units in `applies_to`.

Each action is `{unit, kind, text}`. Hooks return plain text without a tick stamp. Core owns
the stamp, using the host's local time, and replaces any leading tick stamps from older hooks.
`kind: "send"` (the default) is delivered as
`[airship-tick HH:MM <check-id>] <text>` through the ready gate (dropped, never queued, when the gate
is closed), at most one framework message per unit per tick and at least `min_gap_minutes` apart per
unit. `kind: "notify"` becomes a `framework` notification event instead (`tmux-and-decisions.md`
§4.3, §5). An action whose text matches the forgery pattern (`cli.md` §4.2) is dropped and logged.
`airship auto <unit> off` stops nudges and restarts but keeps answer delivery.

### 4.7 `status`

```json
"status": {"exec": "bin/status", "ttl_s": 120, "timeout_s": 60}
```

Runs in each host's tick and when a status read finds the cache older than `ttl_s` (refreshed in
the background; the read returns the cache with `stale_s`). Output lands at
`unit.framework = {chips, data}`, `host.framework = {chips, data}`, and
`status.framework = {identity, errors[], warnings[]}`. The app, `lane ls` and the orchestrator's
SessionStart `units` part render chips generically.

### 4.8 `move`

Declares what a move needs from this framework. The protocol, built-in checks, levels and the
repo-side `.airship/move.json` are in `moves.md`; precedence is repo > framework > built-in.

```json
"move": {
  "blockers": [
    {"label": "merge in progress", "argv": "\\bgh pr merge\\b", "status": "wait", "remedy": "wait for the merge"}
  ],
  "preflight": {"exec": "bin/move", "timeout_s": 10},
  "carry": [], "skip": [], "max_carry_mb": null,
  "rehydrate": {"mode": "extend", "jobs": [], "exec": null, "timeout_s": 900},
  "resume_note": "prompts/moved-note.md"
}
```

| Field | Meaning |
|---|---|
| `blockers[]` | Entries of shape `{label, pidfile \| argv \| command, status: wait\|fail, remedy}` (format in `moves.md`). |
| `preflight` | `move.preflight` hook: extra checks on source and destination (§6.3). |
| `carry`, `skip`, `max_carry_mb` | Concatenated with built-ins and repo values. |
| `rehydrate.mode` | Retained configuration for explicit runner `_rehydrate`: `extend` adds framework jobs to detected jobs, `replace` uses framework jobs only, `off` disables framework/default jobs. Ignored by moves. |
| `rehydrate.jobs`, `rehydrate.exec`, `rehydrate.timeout_s` | Runner-only dependency jobs `[{"id", "dir", "argv"}]`, optional hook (§6.3), and hook deadline. These fields remain under `move` for compatibility; moves neither plan nor run them. |
| `resume_note` | Template appended to core's resume prompt. |

The busy probe used before freeze is `refresh.busy_probe` (one probe for both). Destination
requirements come from `requires.commands` and `roles.<r>.permissions.requires_unattended`.
Dependency directories skipped during carry stay behind. Destination agents handle missing
dependencies; a move does not promise workspace setup before resuming the unit.

### 4.9 `skills`

```json
"skills": {"handoff": {"dir": "skills/handoff", "for": ["orchestrator"]}}
```

- **Claude:** core packages the unit's skills into
  `$AIRSHIP_HOME/state/plugins/<framework-digest>/` (`.claude-plugin/plugin.json` + `skills/`) and
  passes `--plugin-dir` for that unit. Nothing global is edited.
- **Codex:** each skill's SKILL.md body is appended to the unit's developer instructions.
- No core mechanism depends on a skill. The refresh request always contains the full steps.

---

## 5. Override and merge rules

### 5.1 Layers (lowest to highest)

1. Core built-ins (refresh values, generic move checks, runner dependency setup, lane preamble).
2. The framework chain, root ancestor first (`default`, then `mine` extends default, …).
3. `framework_overrides` in config: an inline layer with child syntax. Data only; any `exec`,
   `run` or `resolve` must be an absolute path.
4. The repo overlay (§3.4), limited to `settings`, `brief.sections`, `roles.<r>.vars`.
5. Per launch: `--tier`, `--model`, `--effort`, `--ctx-limit`, `--weight`, `--runtime`,
   `--set key=val`.

`framework_settings` (dotted keys, config) and `--set` change `settings` values only.

### 5.2 Merge semantics (same for every layer)

| Block | Unit of replacement | Remove | Notes |
|---|---|---|---|
| `roles` | one role, whole | `"build": null` | `"$merge": true` inside an entry shallow-merges its fields over the inherited role. |
| `tiers.levels` | one level | `null` | `default`, `order` are plain fields. |
| `brief.sections` | one section by `id` | `{"id": "x", "remove": true}` | A new id goes at `"after": "<id>"` / `"before": "<id>"`, else at the end. Inherited order is kept. |
| `ticks.checks` | one check by `id` | `{"id": "x", "enabled": false}` or `"remove": true` | |
| `move.blockers` | one entry by `label` | `{"label": "x", "remove": true}` | |
| `move.carry`, `move.skip` | list | n/a | Concatenated. |
| `skills` | one skill | `null` | |
| `settings` | one key | n/a | A child may change `default`, `description`, `enum`; never `type`. |
| `refresh`, `status`, `move` (scalar fields) | one field | `null` restores the core built-in | |
| any block | `"$replace": true` at the block's top | | Discards everything inherited for that block only. |

Every resolved entry carries provenance (`"$from": "default@1.0.0"`), shown by
`framework show --resolved`.

### 5.3 Common changes

| Goal | Command |
|---|---|
| Retune one effort | `airship config set framework_overrides.tiers.levels.balanced.effort.codex low` |
| Change a setting | `airship framework settings merge.mode ask` |
| Swap one brief section | `airship framework new mine --extends default --block brief.pipeline`, edit `~/.airship/frameworks/mine/brief/20-pipeline.md`, `airship framework use mine` |
| Replace the build runner | `airship framework new mine --extends default --block roles.build` (copies the role, its native entrypoint/sh launcher and its prompt) |
| Turn off one tick check | override `{"ticks": {"checks": [{"id": "stall", "enabled": false}]}}` |
| Own everything | `airship framework eject --use` |
| Drop the framework | `airship framework use none` |

---

## 6. Hook contract (JSON in, JSON out)

### 6.1 Invocation

- Executable hooks of any language run as `[exe, hook]`. A non-executable `.py` hook resolves optional host-scoped config `frameworks.python` (an absolute interpreter path), else python3 on the hook environment PATH. Airship bundles no interpreter. An invalid explicit path or absent PATH interpreter records hook_interpreter_missing with an actionable hint to configure the path/install python3 or use an executable entrypoint. It is a hook-failure classification in result/log; §6.5 determines the outer command behavior, not an unconditional outer exit 6. This intentionally replaces the legacy bundled-interpreter guarantee. Other non-executable files are refused.
- cwd is the declaring framework's directory, except the runner's `move.rehydrate` hook (workspace root).
- stdin: one JSON request, then EOF. No TTY. Started with `start_new_session=True`; on timeout core
  kills the process group.
- Environment: `AIRSHIP_API=1`, `AIRSHIP_HOME`, `AIRSHIP_BIN`, `AIRSHIP_HOST`,
  `AIRSHIP_FRAMEWORK_DIR` (declaring dir), `AIRSHIP_FRAMEWORK` (identity), `AIRSHIP_HOOK`, plus
  core's PATH augmentation. `AIRSHIP_UNIT` and `TMUX`/`TMUX_PANE` are removed, so a hook calling
  back into the CLI has restricted helper/job authority, cannot impersonate a unit and cannot gain operator authority. The service records helper process roots; cleared identity environment is not authority. No DB transaction or unit claim is held while awaiting hooks, so synchronous read/ask callbacks cannot deadlock the original request. Ask is attributed to the served unit (preserving caps/ask restrictions), or to the framework label for a unit-less job; see the table below.
- stdout: exactly one JSON object, ≤ 1 MB. stderr is appended to
  `$AIRSHIP_HOME/logs/framework.log`; its last 20 lines go into error details.
- Success is exit 0 with `"ok": true`. A hook may close stdin before consuming the complete request;
  a broken pipe from the request writer does not fail an otherwise successful response. Other
  write failures, deadlines, cancellation and unsuccessful exits retain their failure behavior (§6.5).
- `"dry_run": true` means no side effects; `validate --deep` relies on it.

#### Callback and runner authority

This table is an intentional compatibility change from treating cleared-environment callbacks
as external operator callers. Identity is recorded before spawn and verified from the helper
process root. Apply exactly the same scope through authenticated SSH delegation. Names, target
arguments and environment cannot broaden the recorded served unit or job. Helpers cannot grant
caps to themselves; runtime hooks retain their separate launch/session admission contract.

| Execution context | Verified principal | Allowed callback operations | Scope and denials |
|---|---|---|---|
| Framework role resolver | Helper{job} | status, ls, show, whoami, guide, transcript, decisions ls/get; ask; send --queue | Reads keep ordinary visibility checks. Ask is attributed to the served unit, or framework label if unit-less. Queued send only to that served unit. |
| Framework tick/status collector | Helper{job} | Same callback set | Same served-unit/framework-label attribution; no unit-less queued send. |
| Refresh/install/move framework hook | Helper{job} | Same callback set | Same served-unit restrictions; hosting a move hook grants no move RPC authority. |
| Framework runner (custom or built-in) | Unit{unit_id,launch_id} | Unit's ordinary caps plus own exec --key, _rehydrate, finish/dependency/provider-step paths | Runner-specific paths bind own unit, current launch and unfinished step. Existing refusal codes cover cross-unit, stale-launch or completed-step calls. A runner is not a Helper. |

Helper callbacks never invoke operator-only commands, permission/provider/config writes, internal
underscore helpers, moves, start, or stop of other units. Their allowed list is exhaustive; they
cannot start/stop even their served unit through an omitted operation. A queued send cannot skip
normal forgery/capability/attachment/queue checks. Ask attribution does not let a helper bypass
its served unit's oneshot/inbox/ask-cap restrictions or change the immutable parent.

Never await an external hook while holding the SQLite writer, a DB transaction, unit claim or
input claim. Run hooks on bounded blocking contexts with their existing per-hook deadlines;
synchronous callbacks remain reentrant and a hung hook cannot stall delivery or unrelated work.
Runner exec/finish/provider-step authority survives only checked unit launch/step transitions;
a move preserves the native step/session and rebinds authority to the destination launch.

### 6.2 Envelope

Request:
```json
{"api": 1, "hook": "tick.check", "id": "stall", "dry_run": false, "now": 1760450000,
 "core": {"version": "1.0.0"}, "framework": {"name": "default", "version": "1.0.0", "dir": "…"},
 "host": {"id": "box-a", "label": "Box A"}, "settings": {"merge.mode": "auto"},
 "state": {}, "input": {}}
```

Response:
```json
{"api": 1, "ok": true, "result": {}, "state": {}, "log": ["optional lines for framework.log"]}
{"api": 1, "ok": false, "error": {"code": "gh_not_authed", "message": "gh is not logged in on box-a", "hint": "run: gh auth login"}}
```

The native service runs external and builtin hooks through the same recorded Helper release
boundary in service.md §3. It loads saved state before execution and commits completion through
the writer after execution without retaining lifecycle or input claims. Failure returns the
typed outer policy below; refresh retains busy, ticks skip with durable notification dedupe,
status retains stale cache, preflight produces a leavable fail and explicit runner rehydrate returns warning
notes. These outcomes are consumed by their owning lifecycle schedulers or runner, never by granting a
hook authority to invoke those lifecycle commands itself.

`state` (≤ 64 KB) is persisted per hook and id in
the service framework-state table keyed by framework/hook/id, committed with its event and passed back on the
next call. Ticks and status use it for "last nudged at" and similar.

### 6.3 Hook catalogue (API 1; stable names)

| Hook | Runs on | `input` | `result` |
|---|---|---|---|
| `describe` | anywhere | `{}` | `{hooks: [..], version}`. Every executable must answer it. |
| `role.resolve` | invoking host, before placement | `{role, ref, flags, caller: {unit?, kind?, cwd, repo: {remote, default_branch}}}` | `{name?, weight?, tier?, cwd?{…}, needs?{host_tags}, affinity?{worktree_branch}, vars?{…}, tags?{k: v}, parent? (accepted and ignored; ancestry comes from the caller), refuse?{code, message, hint}}` |
| `refresh.busy` | unit's host | `{unit, process_tree: [{pid, argv}]}` | `{busy: bool, reason}` |
| `tick.check` | unit's host, in the tick | `{units: [unit], all: {hosts: [{id, units: [..]}]}, last_sent: {unit: ts}}` | `{actions: [{unit, kind: "send"\|"notify", text}]}` |
| `status.collect` | each host | `{units: [unit + tags + result]}` | `{units: {<unit>: {chips: [chip], data: {…}}}, host: {chips: [], data: {}}}` |
| `move.preflight` | source and destination | `{side: "src"\|"dst", unit, spec, process_tree, cwd, repo, mode}` | `{checks: [check]}` |
| `move.rehydrate` | runner's host and workspace, only during explicit `_rehydrate`; retained hook name, never called by moves | `{root, unit: name}` | `{jobs: [{id, dir, argv}], replace: bool, notes: [text]}` |

Launch `parent` comes from the calling unit for every caller role, or is null for an
external launch. Resolver output cannot override it. The same caller identity survives
remote placement.

`unit` objects in inputs are the unit JSON from `status` (`cli.md`), including `tags`, `parent`
and `result`. The runner's `move.rehydrate` input carries its unit name instead.

`affinity.worktree_branch`: core prefers the host whose repo index already has a worktree on that
branch (placement rules in `00-architecture.md`).

### 6.4 Shared shapes

**Chip:** `{text, tone: ok|warn|bad|info|muted, url?, hint?}`.

**Check** (the same shape as the move report in `moves.md`):
```json
{"id": "framework.gh_auth", "level": "fail", "title": "gh is not logged in on box-b",
 "detail": "build, review and resolve lanes push and open PRs with gh.",
 "remedy": "Log in to gh on box-b.", "command": ["ssh", "box-b", "gh", "auth", "login"], "leavable": false}
```
Levels: `pass`, `info`, `warn`, `wait`, `fail`. Framework check ids are prefixed `framework.` by
core if the hook did not.

### 6.5 Failure policy (core-enforced)

| Hook | On crash, timeout, bad JSON or `ok:false` |
|---|---|
| `role.resolve` | Lane refused. Exit 14, `error.code=framework_hook_failed`, hook hint, stderr tail. A deliberate `refuse{}` exits 6 `role_refused` with the hook's own code in `details.framework_code`. |
| runner exits non-zero or interpreter dispatch fails | Unit ends `failed` with its runner result/summary (exit 2 = `blocked`, §7.1). Missing/invalid user interpreter records hook_interpreter_missing with a remedy; preserve unfinished step/session, no automatic retry. Outer operation follows runner failure handling, not an unconditional exit 6. |
| `refresh.busy` | Treated as busy until `clear_timeout_s`, then the cycle gives up for `giveup_cooldown_s`. Never `/clear` on doubt. |
| `tick.check` | Skipped this tick; added to `status.framework.errors[]`; one notification per check per 24 h. Core tick duties are unaffected. |
| `status.collect` | Last cache kept and marked `stale_s`. A status read never blocks on a framework. |
| `move.preflight` | Becomes check `framework.preflight`, level `fail`, `leavable: true`, title "framework preflight crashed: <tail>". |
| `move.rehydrate` | Returns warning notes to the runner's `_rehydrate` operation. No move check or resume-prompt side effect. |

A missing interpreter is recorded as hook_interpreter_missing in hook error/result/log and maps
through this same table: role.resolve is framework_hook_failed (exit 14); refresh.busy remains
busy/gives up safely; tick.check skips/reports; status.collect retains stale cache; move.preflight
is a leavable fail; the runner's move.rehydrate hook returns warning notes. Preserve the interpreter remedy through those paths.
It is registered in the refused error class for direct hook failure representation, not a global
exit-6 override of the outer command. Install hook callers preserve their existing per-hook
isolation and refuse only when their contract makes that hook fatal.

---

## 7. Runner contract (lane programs)

### 7.1 Runner

- Core starts `role.run` in the lane's pane (`remain-on-exit on`) in the cwd it prepared, via the
  user's login shell only when the role sets `"login_shell": true`.
- A non-executable `.py` role.run runner, including one with no shebang, uses the same user
  interpreter route as hooks: absolute host-scoped frameworks.python, else python3 from the
  runner environment PATH. An invalid explicit interpreter does not fall back silently.
  Preserve the prepared cwd and runner environment below, Unit{unit_id,launch_id} principal,
  unfinished step and native session resume across restart/move. Executable runners retain
  their language/shebang dispatch. No bundled interpreter or first-party Python is introduced.
- Missing/invalid interpreter records a hook_interpreter_missing-class runner launch/result
  failure with an actionable remedy. Apply the runner-specific failure policy (§6.5): report
  the failed runner without automatic retry or a global outer exit-6 override; preserve its
  unfinished step/session for authorized restart/move recovery under G0-CB-03. Interpreter
  validation failure cannot mark a step completed or substitute a fresh native session.
- Environment: `AIRSHIP_SPEC` (path to `spec.json`), `AIRSHIP_UNIT`, `AIRSHIP_UNIT_DIR`,
  `AIRSHIP_FRAMEWORK_DIR`, `AIRSHIP_BIN`, `AIRSHIP_HOST`, `AIRSHIP_PARENT`, `AIRSHIP_MODE`
  (`ask|auto|unattended`), `AIRSHIP_RESUME` (`1` when restarted by a move, `restart`, or the tick).
- `spec.json`:
  ```json
  {"unit": "build-42", "role": "build", "kind": "lane", "ref": "42", "flags": {}, "vars": {},
   "cwd": "…", "branch": "airship/build-42", "base": "<sha>",
   "repo": {"remote": "github.com/you/app", "default_branch": "main", "path": "…"},
   "runtime": "codex", "model": null, "effort": "medium", "tier": "balanced", "ctx_limit": null,
   "weight": "heavy", "mode": "ask", "parent": "planner", "settings": {},
   "prompt_file": "…/units/build-42/prompts/build.md", "framework": "default@1.0.0+<digest>"}
  ```
  `model: null` inherits the next non-null value in config.md §7.2. Only an empty resolution chain uses the runtime's own default.
- **Re-entrant.** The runner keeps step checkpoints in `runner.json` and skips completed steps
  when `AIRSHIP_RESUME=1`. Its agent steps use `airship exec --key …`, which resumes the recorded
  session instead of starting over. This is what lets any framework's lanes move or restart from
  their last completed step.
- At the end it writes `result.json`:
  ```json
  {"status": "done|blocked|failed", "summary": "one line", "chips": [chip],
   "links": [{"label": "PR #<n>", "url": "…"}],
   "blocked": [{"question": "…", "recommend": "…"}], "assumed": ["…"],
   "denied": ["npm test (network)"], "data": {}}
  ```
- Exit codes: 0 done, 2 blocked, 1 failed. Status shows activity `done` or `failed`, with
  `result{status, summary, chips}`. Progress text goes to the pane for anyone who attaches.
- A runner is a lane: `airship ask` from it is refused (exit 6, `lane_cannot_ask`). Questions go
  in `result.blocked`, and the parent decides.

### 7.2 `airship exec` (core)

```
airship exec [--key K] (--prompt-file F | --prompt T) [--access read|write]
             [--runtime R] [--model M] [--effort E] [--last-message F] [--again] [--json]
```

- Defaults come from `$AIRSHIP_SPEC`. The final prompt is core's lane preamble, the framework's
  `lane` brief sections, then the given prompt.
- `--access` may narrow, never widen, the role's `permissions.allow.access`.
- The adapter builds a headless, non-prompting invocation from the host's mode
  (`runtimes.md` has exact argv): in `ask`/`auto`, writes are limited to the workspace (plus
  `write_dirs`) and commands to `allow.bash`; anything else is denied, never prompted. In
  `unattended`, core adds the runtime's bypass flag. Frameworks never add flags.
- Records `{key: {runtime, session_id, started, finished, exit, last_message, denied[]}}` in
  `exec.json`. A move carries every session listed there (`moves.md`).
- A key with an unfinished session resumes it with a continuation: core's move resume text after
  a move, else "Continue from your last completed step." A finished key returns the recorded
  result without running, unless `--again`.
- Denials are recorded so runners can report what the mode cost.

---

## 8. Template language

- `{{a.b}}` substitutes (no escaping). `{{#if a.b}}…{{else}}…{{/if}}`, `{{#unless a.b}}…{{/unless}}`,
  `{{#each list}}…{{this.x}}…{{/each}}`. Nothing else: no expressions, no comparisons.
- Strict: an unknown variable is a render error. `validate` renders every template against a
  sample context.
- Context:
  ```
  operator, core{version},
  unit{name, role, kind, runtime, dir, unit_dir, handoff_path, caps{refresh, inbox, restart}, parent},
                                              dir = working directory; unit_dir = $AIRSHIP_HOME/units/<unit>
  host{id, label}, hosts[{id, label, accepts, tags, slots, heavy_slots, mode}],
  repo{name, remote, default_branch},
  roles[{name, kind, summary, ref, default_tier, weight}],
  tiers[{name, use, effort, model}],          model = the user's resolved model or "runtime default"
  settings, runtime{claude, codex},           booleans: which runtime this unit uses
  permission{mode, ask, auto, unattended},    booleans for when/if tests
  decisions{max_open}, ctx_limit,
  ref, slug, vars, goal, k, lim               (k/lim only in refresh texts)
  ```
- Rendered text may contain the user's model id at runtime; shipped files never do.

---

## 9. Tiers, models and context

Users own model and context choices (`config.md`). A framework contributes only tier effort, an
optional tier model (custom frameworks), and each role's default tier.

Resolution, per field, first non-null wins, on the host that runs the unit:

| Field | Chain |
|---|---|
| model | `--model` → tier model (config tier overlay, then framework tier) → config role/runtime defaults (`config.md`) → none (no model flag; the runtime picks) |
| effort | `--effort` → tier effort for this runtime (`effort[rt]`, then `effort["*"]`) → config role/runtime defaults → none |
| ctx_limit | entirely config and flags (`config.md`); frameworks do not set it |

- The tier is `--tier`, else the role's `tier`, else `tiers.default`.
- An explicit `--effort` the model doesn't support exits 2 (`invalid_effort`, valid values
  listed). A **tier** effort the model doesn't support is clamped to the nearest supported value,
  with warning `effort_clamped` on the envelope and the unit.
- A configured model missing from the runtime roster is used as given and flagged
  `model_warning` (`config.md`); never swapped.
- `airship tiers ls` shows each tier's use, effort per runtime and the model it resolves to now.

---

## 10. `none`, missing and incompatible

`lib/frameworks/none/framework.json` is the whole framework:

```json
{"api": 1, "name": "none", "version": "1.0.0", "requires_core": ">=1.0,<2",
 "summary": "Core only: sessions, lanes via `lane run`, inbox, refresh, tick, moves. No roles."}
```

Under `none`:

- `start`, `adopt`, `send`, `wait`, `attach`, history, status, placement, the inbox, refresh
  (built-in texts), the tick (restarts and answer delivery, no nudges), notifications, moves,
  evacuate and the app all work.
- `lane run <name> -- argv` and `start --worktree` work. `lane <role>` exits 4,
  `role_not_found`, hint: "no framework roles: use `airship lane run` or `airship framework use
  default`".
- `--tier` exits 4, `tier_not_found`, hint: "no tiers under framework none: use --effort, or
  `airship framework use default`". `--model` and `--effort` work.
- Briefs are core mechanics only. Status has no `framework` extras.

A configured framework that is missing, invalid or incompatible behaves exactly like `none`, and
every envelope carries `warnings: [{code: "framework_missing"|"framework_invalid"|"framework_incompatible", message, hint}]`;
the app shows a banner. The difference from a chosen `none`: `lane <role>` and `--tier` exit 14 with
that same code, because the operator asked for a framework that is broken. Running units whose launch framework is gone use `none` for their hooks.
CI deletes `lib/frameworks/default` and runs the full suite to prove this.

---

## 11. Commands

```
framework ls                                   name, version, source (builtin|user|path), active, digest per host
framework show [NAME] [--resolved] [--block B] [--render ROLE] README, blocks, provenance per entry
framework describe [--json]                    feed for the app and `guide` (shape below)
framework use NAME|PATH [--host H|all]         switch; lists running units that keep their launch framework
framework new NAME [--extends P] [--block B]...   scaffold; --block = partial eject of that block
framework eject [NAME] [--to DIR] [--use]      flatten the chain into one standalone framework
framework diff [NAME]                          against its `extends` parent or `ejected_from`
framework validate [NAME|PATH] [--deep] [--strict] [--host H|all]
framework settings [KEY [VALUE]]               = config get/set framework_settings.KEY
role ls · tiers ls · repo trust|untrust|ls [--host H|all]
```

- `ls`, `show`, `describe`, `validate`, `role ls`, `tiers ls`, `repo ls` are read-only and
  `agent_safe`. `use`, `new`, `eject`, `settings` (set) are writes, `agent_safe: false`.
  `repo trust|untrust` are operator-only.
- `--block` takes `roles.<name>`, `brief.<id>`, `tiers`, `refresh`, `ticks.<id>`, `status`,
  `move`, `skills.<name>`.

`describe --json` data:
```json
{"identity": "default@1.0.0+<digest>", "source": "builtin", "extends": [],
 "roles": [{"name": "build", "kind": "lane", "summary": "…", "ref": {"type": "issue", "pattern": "^[0-9]+$", "help": "issue number"},
            "flags": [], "default_tier": "balanced", "weight": "heavy", "runtime": "codex", "requires_unattended": "no"}],
 "tiers": [{"name": "best", "use": "…", "effort": {"claude": "high", "codex": "high"}, "model": {"claude": null, "codex": null}}],
 "settings": [{"key": "merge.mode", "type": "enum", "default": "auto", "value": "auto", "enum": ["auto", "ask"], "description": "…"}],
 "ticks": [{"id": "stall", "every_minutes": 10, "enabled": true}],
 "warnings": []}
```
`runtime` in `describe` is the effective runtime after config defaults.

### 11.1 `framework new`

- Writes `$AIRSHIP_HOME/frameworks/<NAME>/framework.json` with `api`, `name`, `version: 0.1.0`,
  `requires_core`, `summary`, `extends` (default `default`; `--extends none` for standalone).
- Each `--block` copies that block's resolved entries and every file they reference (runner,
  shared libs it imports from the same `bin/`, prompts, brief files) and rewrites paths to the new
  directory. Without `--block` only `framework.json` and a README stub are written.
- Validates the result; does not switch to it.

### 11.2 `framework eject`

- Copies every file referenced by the resolved chain into one directory (default
  `$AIRSHIP_HOME/frameworks/<name>-ejected`), rewrites `$base/…` paths, removes `extends`,
  applies `framework_overrides` into the files, and sets `"ejected_from": "<identity>"`.
- Validates the result. `--use` switches config to it.
- After a core upgrade, `framework diff` shows what the parent changed since ejection.

### 11.3 `framework validate`

Checks, each reported as a Check (§6.4):

- schema, `api`, `requires_core`;
- `extends` resolves, depth ≤ 4, no cycles;
- every referenced file exists; executables are `.py` or have the exec bit and a shebang;
- every template renders against the sample context; `hosts` contains a sample serialized host with the same fields as launch inventory rows, so unknown fields inside `{{#each hosts}}` are checked; name templates render to valid unit names;
- tier efforts are known for each runtime (`runtimes.md` effort lists);
- shipped frameworks contain no model ids;
- settings defaults satisfy their schema; child settings don't change types;
- no lane role gains `inbox`/`may_ask`; role names don't collide with `lane` verbs;
- `permissions.allow.write_dirs` render inside the workspace or the unit dir;
- repo overlay (when run inside a repo): only allowed keys; executables present but untrusted →
  `warn`.

`--deep` also runs `describe` and every hook with sample input and `dry_run: true` in a temp
`AIRSHIP_HOME` (10 s each) and validates outputs. `--host` also runs `requires.commands` checks on
each host. Exit 0 when nothing fails; otherwise exit 14, `error.code=framework_checks_failed`, with
the checks in `error.details.checks`.
Dry-run helpers use a disposable working directory and runtime configuration, retain the declaring
framework directory for assets, and run under native containment that denies network access and
writes outside scratch. Each describe/hook result includes a bounded output tail; unavailable
containment or failed execution is a failed check rather than an unexecuted warning.

---

## 12. Errors and exit codes

Frameworks use the global exit table (`cli.md` §3). Exit 14 (`framework`) means the framework
itself is broken; everything else maps to the ordinary kinds.

| Situation | Exit | `error.code` |
|---|---|---|
| `framework use`, or a command that needs the framework, names one that doesn't resolve | 14 | `framework_missing` |
| the configured framework fails validation at load, and the command needs it | 14 | `framework_invalid` |
| `requires_core` mismatch (on `use`, or when the command needs it) | 14 | `framework_incompatible` |
| hook crash, timeout or bad output | 14 | `framework_hook_failed` (`details.stderr_tail`) |
| `validate` found fails | 14 | `framework_checks_failed` (`details.checks`) |
| unknown role, or `lane <role>` under `none` | 4 | `role_not_found` |
| unknown tier, or `--tier` under `none` | 4 | `tier_not_found` |
| explicit unsupported effort | 2 | `invalid_effort` |
| `ref` fails `ref.pattern` | 2 | `invalid_ref` |
| `framework new default` / `none` | 2 | `reserved_name` |
| role `requires_unattended: required`, host not Full Access | 6 | `needs_unattended` (hint = the permission block, `config.md` §6.4) |
| `role.resolve` returned `refuse` | 6 | `role_refused` (`details.framework_code` = the hook's code) |
| required command missing for the role (`requires.commands`) | 6 | `requirement_missing` (hint = its `remedy`) |

At runtime (not on `use`), invalid/incompatible/missing frameworks degrade to `none` with a
warning instead of failing (§10).

---

## 13. The default framework

The default framework ships orchestrator → build → review → resolve → gate as one opinionated
pipeline on GitHub. Every part is a block from §4 and can be replaced on its own.

### 13.1 Layout and executables

Built-in framework data retains framework.json, brief sections, prompts and skills under
lib/frameworks/default/. Native modes of the single executable implement default runners,
role resolution, forge helper, ticks, status, probes and move hooks through API 1. Engine never
imports this working method. Ejected frameworks use executable POSIX sh entrypoints invoking
those native modes or user replacements; no first-party required Python path.

`gh` remains a dependency of this framework only, with existing per-role requirements.
The forge JSON helper retains issue-get/pr-get/pr-create/pr-comment/pr-review/pr-list/
pr-merged-since/pr-fetch-refspec operations, replaceable inside an ejected framework. Role names,
tier policy, forge behavior and runner checkpoints stay outside the engine. Historical .py
entrypoint names in frozen reference fixtures do not prescribe shipped native files.

### 13.2 Settings

| Key | Default | Used by |
|---|---|---|
| `merge.mode` | `auto` (`auto`, `ask`) | brief: merge on green checks plus one addressed review, or batch one decision "Merge N green PRs?" |
| `merge.method` | `squash` | brief |
| `slice.max_lines` | 1000 | brief, build prompt |
| `slice.stacking` | false | brief: branch from the default branch only |
| `review.skip_below_lines` | 100 | brief: the orchestrator reads small diffs itself |
| `review.post_as` | `comment` (`comment`, `review`) | review runner; never approves |
| `gate.command` | null (autodetect) | gate runner |
| `gate.every_merges` / `gate.every_hours` | 6 / 2 | brief, `gate-due` tick |
| `gate.host_tags` | [] | gate placement |
| `labels.owner_prefix` | `airship:` | ownership label `airship:<orchestrator>` |
| `labels.light` | `airship:light` | weight from issue labels |
| `tests.allow` | [] | extra command prefixes restricted lanes may run (e.g. `npm test`) |
| `tick.idle_minutes` / `tick.idle_minutes_with_lanes` / `tick.stall_hours` / `tick.nudge_gap_minutes` | 45 / 20 / 2 / 60 | ticks |

### 13.3 Roles

| Role | kind | ref | runtime | tier | weight | cwd | runner |
|---|---|---|---|---|---|---|---|
| `orchestrator` | orchestrator | none (`start NAME --role orchestrator [--prompt GOAL]`) | user default for orchestrators | balanced | n/a | worktree, `detach: true`, base `@default` | none: interactive session with brief and kickoff |
| `build` | lane | `issue` (number) or free text | user default for lanes | balanced | heavy, light if the issue has `labels.light` | worktree, branch `airship/build-{{slug}}` from `@default`, `reuse: branch` | `bin/build` |
| `review` | lane | `pr` | user default for lanes | best | light | worktree detached at the PR head (`fetch` from `forge pr-fetch-refspec`) | `bin/review` |
| `resolve` | lane | `pr` | user default for lanes | balanced | heavy, or light per the linked issue | worktree on the PR head branch, `reuse: branch`, `affinity.worktree_branch` | `bin/resolve` |
| `gate` | lane | none; flag `--prs <n>,<n>` | `none` | n/a | heavy | worktree detached at `@default`; `needs.host_tags` from `gate.host_tags` | `bin/gate` |

`role.resolve` (`bin/roles`):

- **build:** a numeric ref → `forge issue-get` gives `vars.title` and the weight (from
  `labels.light`). A text ref skips the forge; name `build-{{slug}}`.
- **review / resolve:** `forge pr-get` gives head branch, base and labels; the linked issue comes
  from `Closes #<n>` in the PR body.
- **gate:** returns `needs.host_tags` from settings and validates `--prs`.
- **all:** when the caller is an orchestrator unit, sets `parent` and tag `owner=<parent>`.

Permissions: every lane role is `requires_unattended: "no"`. `orchestrator` is `"recommended"`,
with `allow.bash` = `airship`, `gh pr`, `gh issue`, `gh run view`, `git fetch`, `git status`,
`git diff`, `git log`, `git show`, and `allow.write_dirs` = `{{unit.unit_dir}}`.

### 13.4 Runners (each step checkpointed in `runner.json`; all re-entrant)

**`build.py`**: `fetch → agent → finalize → push → pr → report`

1. **fetch:** `forge issue-get <ref>` (title, body, labels, last 20 comments, ≤ 20k chars) →
   `unit_dir/issue.json`. A text ref uses the text.
2. **agent:** render `prompts/build.md`; `airship exec --key agent --access write`.
3. **finalize:** if the tree is dirty, `git add -A && git commit -m "<title> (#<ref>)"`. Nothing
   ahead of base → `failed: no changes`, or `blocked` if BLOCKED lines exist.
4. **parse:** `BLOCKED: <q> — recommend: <a>` lines (em dash or `--`) from the last message;
   decision entries in the owning specification/report; denials from exec state.
5. **push:** `git push -u origin HEAD:refs/heads/<branch>`. The runner pushes (outside the agent
   sandbox), so this works in every mode. Refuses if the branch is the default branch.
6. **pr:** skip if a PR exists for the branch. Else `forge pr-create`: title
   `<issue title> (#<ref>)`; body = the agent's `SUMMARY:` block, `Closes #<ref>`, `## Notes`
   (ASSUMED list, BLOCKED lines, "Not run here: …" for denials), footer
   `airship lane build-<ref> · tier balanced · ask`; label `airship:<parent>` when there is a
   parent; draft when `--draft` or any BLOCKED line. If `gh` reports the owner label missing,
   run `gh label create` in the same repository and retry PR creation; ignore an
   already-existing label (including a concurrent creation). If label creation fails or
   times out, omit that label, append a label warning to the PR body and open the PR.
   `forge pr-create` returns any such notes as `warnings: [string]` beside `url` and `number`;
   the PR checkpoint retains them. Other PR errors still fail the step.
7. **report:** `result.json` with chips such as `PR #<n>`, `blocked`, `2 denied`, and
   `owner label missing` (`tone: warn`, note in `hint`) when needed. Label notes are also
   in `result.data.warnings`. Exit 0/2/1; a label warning alone does not fail the lane.

A PR failure leaves the completed fetch, agent, finalize and push checkpoints intact.
A rerun retries only the PR step, including the branch lookup for an already-open PR;
it does not rerun the agent, commit or push. Once the PR checkpoint is saved, reruns
rebuild the report from it, retaining any label warning without another forge write.

**`review.py`**: `fetch → agent → post → report`

- **fetch:** PR metadata and `git diff <merge-base>...HEAD --stat`.
- **agent:** `--access read`.
- The prompt requires findings as `[BLOCKER|MAJOR|MINOR|NIT] path:line — finding — fix`, then
  `VERDICT: ready|changes-needed`, with severity definitions.
- **post:** one `forge pr-comment` (or `pr-review --comment` when `review.post_as=review`) with
  findings, verdict and footer. Never approves or requests changes.
- **report:** `result.data.counts`, chip e.g. `2 BLOCKER · 1 MAJOR`.

**`resolve.py`**: `fetch → agent → finalize → push → comment → report`

- **fetch:** reviews, inline comments, failing checks (`forge pr-get --with-reviews --with-checks`).
- **agent:** `--access write`. Fix every BLOCKER and MAJOR, MINOR/NIT only when trivial, decline
  others with a reason, end with a `RESOLUTION:` table.
- **push:** plain push to the same branch; on non-fast-forward, one `git pull --rebase` and retry,
  else `failed`.
- **comment:** the findings → outcome table on the PR.

**`gate.py`**: `setup → deps → run → bisect → report` (no agent)

1. **setup:** without `--prs`, gate the default-branch head. With `--prs`, create local branch
   `airship/gate-<n>`, fetch each PR head, `git merge --no-ff` in order; a conflict → `failed`
   naming the first conflicting PR.
2. **deps:** `$AIRSHIP_BIN _rehydrate .`.
3. **run:** `settings.gate.command`, else a trusted `.airship/gate`, else autodetect: `make check`,
   else `make test`; the package manager's `test` script if `package.json` defines one; `pytest`
   if pytest config exists; `go test ./...`; `cargo test`. Nothing found → `failed`, remedy
   `airship framework settings gate.command "<cmd>"`.
4. **bisect:** only on failure with more than one PR: binary-search the merge prefix, rerunning
   only the gate command, to find `first_bad_pr`.
5. **report:** status, failing command, last 40 log lines, `first_bad_pr`. Never pushes, merges
   or files issues.

### 13.5 Brief (neutral; "operator", no company, person or model ids)

- **10 role:** You are `{{unit.name}}`, an orchestrator for `{{repo.name}}` on
  `{{host.label}}`. Your output is merged PRs on `{{repo.default_branch}}`. Restate your goal as
  your scope first. Own work through the `{{settings.labels.owner_prefix}}{{unit.name}}` label.
  Don't launch, review, resolve or merge another orchestrator's work; sequence shared files,
  never race them. Serialize hotspots such as migration numbers and generated snapshots.
- **15 lane-rules (lanes):** You are a lane: one task, no questions, no operator. Fill gaps with
  a real decision in the owning specification/report and keep going. If a fork truly blocks you, finish what you can and end with
  `BLOCKED: <question> — recommend: <answer>`. Stay in your worktree and scope. Don't push or open
  PRs; your runner does. End with `SUMMARY:` (3–6 bullets).
- **20 pipeline:** per slice:
  1. `lane build` from the default branch (stacking only if `slice.stacking`), ≤
     `slice.max_lines` lines.
  2. One review: `lane review` at `best` for security, data or permission changes, else
     `balanced`. Below `review.skip_below_lines`, read the diff yourself and leave a one-line
     comment.
  3. `lane resolve` for BLOCKER/MAJOR findings; check its diff. MINOR/NIT become follow-up issues.
  4. Merge when checks are green and the review is addressed. `merge.mode=auto`: one at a time
     with `{{settings.merge.method}}`. `ask`: batch "Merge N green PRs?" into one decision.
  5. Gate the default branch every `gate.every_merges` merges or `gate.every_hours` hours with
     `lane gate`. A failure becomes the top-priority fix-forward.

  Start each wake-up with the oldest open PR. Don't write wrapper scripts, copy reports between
  hosts, keep bookkeeping files beyond your handoff, re-review unchanged code, or narrate.
- **30 lanes:** table of `lane <role> <ref> [--tier] [--weight] [--host]` rendered from
  `roles`, plus `lane run`, `lane ls`, `lane reap`. Exit 3 means no capacity: do other work and
  retry. Label light work `{{settings.labels.light}}` when planning. Track lanes by PR. Read a pane
  only when stuck (`airship peek <lane> --lines 40`). A lane shown `moving → <host>` is left alone.
- **40 tiers:** table rendered from `tiers` with the live resolved model. Escalate one tier when a
  lane stalls or the work is harder than advertised. Model choice never settles a product question.
- **50 judgment:** decide by default. Record real decisions in the owning specification or report. Decide reversible details by default: defaults, limits, display details,
  copy, internal mechanisms, tightening a rule, anything reversible. Merge-blocking decisions
  (security, data deletion, billing, permission defaults) are built, then ratified in one decision
  per wave. Ask on its own only for irreversible or production actions, spending beyond an
  approved cap, new product direction, pricing or legal terms, or reversing an operator ruling.
- **60 decisions:** `airship ask --question … --rec … [--option …] [--context …]`. Question ≤ 200
  chars, rec ≤ 600, context ≤ 400. At most `{{decisions.max_open}}` open; exit 6 means batch.
  `--rec` must be right if accepted verbatim. Answers arrive as `[answer <id>] Q: … — A: …`; apply
  them as the ruling; don't poll. Lanes don't ask; you decide their BLOCKED lines. Never use an
  interactive question tool.
- **70 context** (`when: unit.caps.refresh`): `{{#if runtime.claude}}` At the limit airship asks
  for a handoff at `{{unit.handoff_path}}`; write it and end the turn; you are cleared and resumed.
  `{{/if}}` `{{#if runtime.codex}}` You compact at the limit and this brief survives; keep
  `{{unit.handoff_path}}` current at every wave boundary. `{{/if}}` Never restart yourself; use
  `airship refresh {{unit.name}}`.
- **80 loop:** the service schedules tick checks: it delivers answers, nudges you when idle or stalled,
  reports finished lanes, and restarts you if you exit. No cron jobs, watchdogs or headless copies
  of yourself. End your turn while you wait.
- **90 safety:** never `rm`/`find -delete` on an unguarded variable path (`"${D:?}"`). Never kill a
  lane whose PR isn't merged. Never run destructive volume or data commands.
- **95 restricted** (`when: permission.ask` — and a twin for `permission.auto`): commands outside
  your allowlist pause for the operator; prefer the pre-allowed `airship`, `gh` and git read
  commands.

Kickoff: "Goal: {{goal}}. Read {{unit.handoff_path}} if it exists. Check `airship lane ls` and
`gh pr list --label {{settings.labels.owner_prefix}}{{unit.name}}`. Plan the next wave and start."

### 13.6 Ticks (native framework mode, four check ids)

| Id | Fires when | Sends |
|---|---|---|
| `lane-done` | lanes with `parent` = this orchestrator wrote `result.json` since the last tick | one batched line per lane: `build-<ref> done: PR #<n>` or `blocked: <q> — recommend <a>` |
| `idle` | idle ≥ `tick.idle_minutes` (≥ `idle_minutes_with_lanes` while owned lanes run), at most once per `nudge_gap_minutes` | `tick-idle.md`: start with the oldest open PR; if nothing is actionable, say in one line what you wait on and end the turn |
| `stall` | owned PRs open and none merged for `tick.stall_hours` (`forge pr-merged-since`) | `tick-stall.md` |
| `gate-due` | ≥ `gate.every_merges` owned merges, or ≥ `gate.every_hours` hours with at least one merge, since the last gate lane | `tick-gate-due.md` |

### 13.7 Status (`bin/status`)

- **Lanes:** one `forge pr-list` per repo, matched by branch → chips `PR #<n>` (with url), checks
  `✓`/`✗`/`…`, review `approved`/`changes`; plus `result.json` chips.
- **Orchestrators:** owned throughput `{merged_24h, merged_2h, open, oldest_open}`, chip
  `3 merged/2h`.

### 13.8 Move

- `blockers`: `gh pr merge` in the unit's tree → `wait` ("merge in progress").
- `preflight` (`bin/move`): src → `info` when the lane's PR has checks running ("checks
  continue on the forge; unaffected"); dst → covered by `requires.commands.gh` (`dest.tools`).
- `rehydrate`: `extend`, no jobs; used only by explicit runner `_rehydrate`.
- `moved-note.md`: "Your branch, pushed commits and PR are unaffected. Don't relaunch lanes shown
  as moving."

### 13.9 Permission modes (framework side)

**Lanes never need Full Access.** Runner lanes call `airship exec`, which is headless and cannot
block on a prompt. In `ask`/`auto`, the agent writes only inside its workspace and runs only
allowed commands; the trusted runner does the network steps (fetch issue, push, open PR, comment).
The whole pipeline works with Full Access off; it loses only what the restrictions deny (for
example network tests), and that loss is always reported: `denied[]` in `result.json`, a chip
`2 denied`, and in the PR's `## Notes`: "Not run here: `npm test` (network). Allow with
`airship framework settings tests.allow '["npm test"]'` or turn on Full Access for this host."

Core renders permission UX from role fields, identically for any framework:

- `start --role orchestrator` on a host not in `unattended` (and `lane` of a role marked
  `recommended`) prints the permission block from `config.md` §6.4 and returns it as
  `data.permissions{mode, label, explanation, undo}`. The allowlist it mentions is the role's
  `permissions.allow`.
- Every `lane` launch line ends with `· asks first`, `· auto-review` or `· FULL ACCESS`.
- A `required` role on such a host exits 6 `needs_unattended` with the same block as the hint.
- Command names and confirmation phrases are owned by `cli.md` §6.2 and `config.md` §6; this
  framework never spells its own.

---

## 14. Example custom framework

A standalone framework: one lane role that makes a failing command pass on a fresh branch. No PRs,
no orchestrator.

`~/.airship/frameworks/quickfix/framework.json`:
```json
{
  "api": 1,
  "name": "quickfix",
  "version": "0.1.0",
  "summary": "Lanes that make one failing command pass on a fresh branch. No PRs, no orchestrator.",
  "requires_core": ">=1.0,<2",
  "settings": {
    "check": {"type": "string", "default": "make test", "description": "Command that must pass"}
  },
  "tiers": {
    "default": "normal",
    "order": ["normal", "hard"],
    "levels": {
      "normal": {"effort": {"claude": "medium", "codex": "medium"}, "use": "most fixes"},
      "hard":   {"effort": {"claude": "high",   "codex": "high"},   "use": "a fix that failed once"}
    }
  },
  "roles": {
    "fix": {
      "kind": "lane", "summary": "Make settings.check pass",
      "ref": {"type": "text", "help": "what is failing"},
      "name": "fix-{{slug}}", "runtime": "claude", "weight": "light",
      "cwd": {"strategy": "worktree", "base": "@default", "branch": "fix/{{slug}}"},
      "run": "bin/fix.sh", "prompt": "prompts/fix.md",
      "permissions": {"allow": {"access": "write", "bash": ["git", "make test"]}}
    }
  },
  "brief": {"sections": [{"id": "rules", "file": "rules.md", "for": ["lane"]}]}
}
```

The quickfix example uses fixed `make test`; changing its check also updates this launcher and prompt. It requires no Python.

`bin/fix.sh` (re-entrant: `exec --key` resumes the recorded session; the commit is idempotent):
```sh
#!/bin/sh
set -eu
check='make test'
"$AIRSHIP_BIN" exec --key agent --access write --prompt-file "$AIRSHIP_UNIT_DIR/prompts/fix.md"
git add -A && git commit -qm "fix: $(basename "$PWD")" || true
if sh -c "$check"; then s=done; else s=failed; fi
printf '{"status":"%s","summary":"%s after fix"}\n' "$s" "$check" > "$AIRSHIP_UNIT_DIR/result.json"
[ "$s" = done ]
```

`prompts/fix.md`: `Make \`{{settings.check}}\` pass. Problem: {{ref}}. Change only what the fix needs.`
`rules.md`: `Run {{settings.check}} before you finish. Don't edit tests to make them pass.`

Use: `airship framework use quickfix`, then `airship lane fix "login test times out"`.

**Override-only variant** (`~/.airship/frameworks/mine/framework.json`): inherits `default`,
changes four things.
```json
{"api": 1, "name": "mine", "version": "0.1.0", "requires_core": ">=1.0,<2",
 "summary": "default, with Claude builds at best, my pipeline section, no stall nudges, merges by decision",
 "extends": "default",
 "roles": {"build": {"$merge": true, "runtime": "claude", "tier": "best"}},
 "brief": {"sections": [{"id": "pipeline", "file": "brief/20-pipeline.md", "for": ["orchestrator"]}]},
 "ticks": {"checks": [{"id": "stall", "enabled": false}]},
 "settings": {"merge.mode": {"default": "ask"}}}
```
`brief/20-pipeline.md` resolves inside `mine/`; `bin/build` still resolves inside `default/`
(provenance rule).

---

## 15. Enforcement and tests

- **Boundary lint:** scans identifiers and string literals (not prose) in `airship/core`,
  `airship/runtimes`, `airship/moves` and fails on default-framework role names, tier names,
  setting keys, `gh`, `ASSUMED`, `BLOCKED`.
- **Suites:** the e2e suite runs under `default`, `none`, `quickfix` (§14), and with
  `lib/frameworks/default` deleted. `framework validate --deep` runs on all shipped and example
  frameworks.
- **Contract tests:**
  - every row of §5.2, with provenance;
  - every row of §6.5, using a fixture framework whose hooks crash, hang, print garbage or return
    `ok:false`;
  - provenance: a child overriding `tiers` still runs the parent's runner;
  - runner re-entrancy: kill `build.py` after `agent`, restart with `AIRSHIP_RESUME=1`; the agent
    is not re-run and the PR is created once;
  - a restricted (`ask`) build against stub codex/claude/gh produces a PR whose `## Notes` lists
    the denial;
  - tick actions containing `[answer` are dropped;
  - hooks run without `AIRSHIP_UNIT`/`TMUX_PANE`; a hook calling `airship ask` is an external
    caller;
  - repo overlay read at base: editing `.airship/framework.json` in the worktree has no effect
    until committed on the base; untrusted `.airship/gate` never runs;
  - `framework new --block roles.build` and `eject` validate and produce identical resolved
    output (`framework show --resolved` diff empty, ignoring provenance);
  - `none`: `lane build` → 4 `role_not_found`, `--tier` → 4 `tier_not_found`, refresh/tick/moves pass;
    a configured-but-deleted framework: the same commands → 14 `framework_missing`.
- **Scrub:** shipped framework files contain no model ids and no company or person names.

Custom role records may set `provider` and `model` together. These become the UnitSpec defaults; explicit `--provider` and `--model` flags override them. Provider metadata and host-local credentials follow config.md §9. A role never supplies a credential or runtime-specific config override.

## Native callback and interpreter acceptance

Executable hooks remain unchanged across languages. Non-executable .py uses explicit host-scoped
frameworks.python first, otherwise python3 from hook PATH; missing interpreter records
hook_interpreter_missing with the §6.5 outer isolation policy. Built-in/quickfix flows are
Python-free; user Python project detection remains supported. Callback and runner identity
follow the table in §6.1 and service.md §3. Synchronous callbacks never wait on held writer,
unit/input claims; hung hooks cannot stall core delivery or cached status.collect. G0-EXT-01/02
and G0-CB-01/02/03 in testing.md cover the exact supported/denied paths.
