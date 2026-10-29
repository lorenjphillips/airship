# Security

Report vulnerabilities privately through [GitHub's security advisory form](https://github.com/marker-ai/airship/security/advisories/new).
Include the affected version, platform, a minimal reproduction using synthetic data,
the impact and any proposed fix. Never include API keys, credentials, private transcripts
or personal host paths. If private reporting is unavailable, open an issue requesting a
private contact without disclosing the vulnerability.

Security fixes target the latest release. There is no guaranteed response time or
long-term support window yet. Please coordinate disclosure until a fix is available.

Airship runs as your user. It is not a sandbox. Host permission policy controls the
flags passed to a runtime; **Full Access** removes runtime approval prompts and sandbox
restrictions. Agents may then access your files, credentials and network services.
Switch back to `ask` and restart affected units to restore runtime restrictions.
In-place adopted sessions retain their existing permission flags.

Only the operator may answer decisions or loosen host permissions. These checks prevent
accidental misuse by managed agents; a process already running as your user can edit
local state. Treat host access as trusted. Use ssh key authentication and verify host keys.
The CLI does not expose a public network listener.

Framework hooks and trusted repository executables run code as your user. Review them
before enabling them. Moves transfer workspaces and runtime session records to another
host; both hosts must be trusted. Review carry rules before moving sensitive files.

The installer downloads over HTTPS and verifies SHA256SUMS. Checksums detect corruption;
they do not protect against a compromised release account serving both files. Release
DMGs are Developer ID signed and notarized; verify that the release is published from
the expected repository. See [release procedures](docs/releasing.md) and the
[permission model](docs/spec/config.md#6-permission-modes-and-full-access).

Agent-assisted machine setup preserves the operator boundary. `host setup-prompt` and
`host check --ssh` are read-only. `host propose` checks a connection and creates a typed
decision; it cannot change inventory, deploy, answer, or loosen permissions. Only the
operator can run `host approve --operator`, `host add`, or `host deploy`. Approval rechecks
the target and uses Asks first. Generic decision acceptance cannot execute typed actions.
SSH host keys must already be verified; setup probes require strict checking and key-based
BatchMode access. Passwords, passphrases, system toggles and runtime logins stay with the
user. Auth output is classified on the target; credentials are never returned in reports.
The brief never authorizes permission bypasses or credential copying. An external agent
must request the add on the controller and poll its decision rather than impersonate the user.
