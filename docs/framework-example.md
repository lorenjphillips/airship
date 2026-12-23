# A custom framework

[The quickfix example](../crates/airship-framework-default/data/examples/quickfix/framework.json) defines one lane that
makes a failing command pass. Its [runner](../crates/airship-framework-default/data/examples/quickfix/bin/fix.sh) calls
`airship exec --key agent`, commits only staged changes and writes a result. The keyed agent step
resumes after a move or restart; repeated commits are skipped when the tree is clean.

```sh
airship framework validate ./crates/airship-framework-default/data/examples/quickfix --deep
airship framework use ./crates/airship-framework-default/data/examples/quickfix
airship framework settings check 'make test'
airship lane fix 'login test times out'
```

To customize the shipped pipeline one block at a time:

```sh
airship framework new mine --extends default --block brief.pipeline --block roles.build
airship framework use mine
```

Edit the copied files under `$AIRSHIP_HOME/frameworks/mine/`. Inherited runners continue to resolve
inside the framework that declared them. `framework eject` copies the resolved policy into a
standalone directory; `framework use none` keeps core sessions, decisions, refresh and moves.

Preview a role's rendered launch brief before starting a unit:

```sh
airship framework show --render build
airship framework show mine --render orchestrator --host build-box --json
```

`show` already inspects a framework, so `--render ROLE` keeps authoring inspection together.
For a lane role that has a `run` entry, the preview joins text that a launch splits: sections that
are the same for every lane form the system prompt, and the rest goes in the first message.
It prints the brief as text; JSON returns `identity`, `role`, `host`, `brief` and `inputs`.
The command uses the same role compilation and mechanics renderer as launches. `--host` uses
normal forwarding, so the selected host's framework, inventory and permissions apply.
It neither launches a unit nor writes state, installs built-ins or runs framework hooks.

A role alone has no task or prepared checkout: the preview uses unit name `preview`, the
selected host's current directory, an empty reference and goal, default role settings/runtime,
and no parent. Executable role resolvers are skipped; unresolved `vars.*` values render empty and the
resulting variables are reported in `inputs.vars`. These sample inputs appear in `inputs`;
a real task, resolver output, checkout or explicit launch overrides can change the brief.
Hook-less runtimes include the skill text appended at launch. `--render` cannot be combined
with `--resolved` or `--block`; unknown roles return `role_not_found` (exit 4).

Launches, rebuilt briefs and previews read repository metadata from the working directory using
local Git queries. Before a planned worktree exists, launches use its source repository for
metadata and retain the destination as the unit directory. The origin remote's repository name
takes precedence over the common Git directory's name, so linked worktrees retain their repository
identity. The default branch comes
from `refs/remotes/origin/HEAD`; an absent reference stays unknown rather than assuming a branch
or contacting the remote. Unknown repository names and default branches omit their introducing
words in the bundled brief.

Templates can use `{{display value}}` for readable maps and lists. Empty values disappear;
a map whose nonempty values agree displays that value once, otherwise entries display as
`key value` separated by commas. Plain interpolation keeps its existing serialization behavior.
Bundled role and tier lists have no blank lines between items, and brief composition trims section
boundaries and inserts one blank line. A brief containing a template marker after rendering is
rejected, including markers introduced through input values.

Refresh requests report observed context usage and the effective context limit in thousands of
tokens. Percentage limits use the observed context window. Missing observations display `unknown`
instead of an invented zero; an observed zero remains zero.

Timed checks keep their repeat counts and send times per orchestrator unit ID. The hook
proposes the next record in its send action; delivery saves that record in the same
transaction that accepts the message. A refused idle nudge followed by an accepted stall
nudge therefore leaves idle's repeat count and send time unchanged. The shared last-send
time still enforces the minimum gap between different checks. Accepted records are capped
at 256 entries per check; insertion at capacity evicts another key in lexical order.
