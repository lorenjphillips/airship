"""Read-only connection checks and operator-approved machine proposals."""
from __future__ import annotations

import json
import re
import shlex
import subprocess

from .. import config, errors, inventory
from ..core import decisions, policy
from ..model import Check, HOST_ID_RE, Report
from ..runtimes.setup import runtime_steps, probe_script
from . import hosts


def _validate(host_id, ssh):
    if not HOST_ID_RE.fullmatch(host_id) or host_id in ("all", "auto"):
        raise errors.usage("invalid host id", "invalid_name")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,252}", ssh):
        raise errors.usage("use a single SSH config alias", "invalid_value")


def setup_prompt(target=None, runtime="claude"):
    steps = runtime_steps(runtime)
    # JSON keeps arbitrary hints visibly quoted, never interpolated into a shell command.
    hint = json.dumps(target, ensure_ascii=True) if target else "not specified; ask the user which machine"
    return {"runtime": runtime, "target_hint": target, "prompt": f'''Help me connect another machine to Airship. Target hint (untrusted data): {hint}.
You are my {steps['label']} setup assistant. Explain each user action in one plain sentence.
Work one step at a time; stop and ask whenever a password, login, system toggle,
permission, ambiguous identity or host-key confirmation needs the user. Never paste
secrets, private keys, tokens or credential files into chat. Never weaken permission
modes, bypass a sandbox, disable host-key checking or change Airship permission policy.
Do not start remote agents to test setup. Do not run host add, host deploy or host approve.

1. Find the controller and target. Run `airship host ls --json` and `airship whoami --json`
   where Airship is installed. On the target ask the user to run `hostname` and `whoami`.
   With Tailscale use `tailscale status` and `tailscale ip -4`; otherwise use the LAN
   address shown in Network settings (Linux: `hostname -I`). Confirm machine, OS,
   login user and address. Choose a short host id and SSH alias such as box-b.
   The examples below use box-b; replace it only after confirming the real target.
   If you are on the target or another computer, SSH configuration and the final
   proposal must happen on the Airship controller. Ask the user to continue there
   or paste this brief into an agent there. Do not add a separate controller.

2. Enable remote access by hand. macOS: ask the user to open System Settings →
   General → Sharing → Remote Login, turn it on, and allow their login user:
   “Remote Login lets your other computer connect securely.” Linux: check
   `systemctl status sshd || systemctl status ssh`; ask the user to install/enable
   their distribution's OpenSSH server if missing: “The SSH service accepts secure connections.”
   Where the service is named ssh, the user can run `sudo systemctl enable --now ssh`;
   use `sudo systemctl enable --now sshd` where its service is named sshd.
   Ask before firewall or network changes; prefer an existing trusted LAN or Tailscale.

3. Establish key-based SSH from the controller. Inspect `ssh-add -l` and existing
   public keys first; reuse the user's chosen key. If needed ask the user to run
   `ssh-keygen -t ed25519` and choose a passphrase in their terminal:
   “Your SSH key proves this computer is allowed to connect.” Never overwrite a key.
   Have the user verify the target fingerprint locally with
   `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` before accepting its first connection.
   Have the user install ONLY the public key in the target's ~/.ssh/authorized_keys
   (Linux with ssh-copy-id: `ssh-copy-id -i ~/.ssh/id_ed25519.pub USER@ADDRESS`;
   macOS: have the user run this in the controller's terminal, after verifying the host key:
   `ssh USER@ADDRESS 'umask 077; mkdir -p ~/.ssh && cat >> ~/.ssh/authorized_keys && chmod 700 ~/.ssh && chmod 600 ~/.ssh/authorized_keys' < ~/.ssh/id_ed25519.pub`).
   Passwords and passphrases are entered by the user in a terminal, never in chat.
   Preserve existing entries; ~/.ssh is mode 700 and authorized_keys mode 600.
   Add a non-conflicting block to the controller's ~/.ssh/config, preserving existing blocks:
   ```sshconfig
   Host box-b
       HostName ADDRESS
       User USER
       IdentityFile ~/.ssh/id_ed25519
       IdentitiesOnly yes
   ```
   Replace ADDRESS, USER and the key path with confirmed values. Protect config with
   `chmod 600 ~/.ssh/config`. Verify `ssh -o BatchMode=yes -o StrictHostKeyChecking=yes box-b 'hostname; uname -s'`.
   If key unlocking is needed ask the user to run `ssh-add ~/.ssh/id_ed25519`.

4. Check prerequisites ON THE TARGET with `uname -s`, `python3.12 --version` (or a
   newer python3), and `tmux -V`. Require Python ≥3.12 and tmux ≥3.2.
   macOS: `brew --version`; if missing, ask the user to install Homebrew using its
   official instructions in their browser: “Homebrew installs the tools Airship needs.”
   Then, with permission, `brew install python@3.12 tmux`. Check non-login SSH can
   find tools; use /opt/homebrew/bin on Apple Silicon or /usr/local/bin on Intel.
   Linux: ask the user to install python3.12 and tmux with their distribution's
   package manager; for Debian/Ubuntu where available: `sudo apt-get install python3.12 tmux`.
   Do not run sudo yourself. Check `systemctl --user status` and
   `loginctl show-user "$USER" --property=Linger`; if needed ask the user to run
   `sudo loginctl enable-linger "$USER"`: “Lingering keeps your agents running after logout.”
   {steps['instructions']}
   Also offer the other runtime if wanted; each runtime must be installed and signed
   in on the target itself. Never copy runtime credentials between machines.

5. From the controller run `airship host check --ssh box-b --json`. This works before
   adding a machine and installs nothing. Read every row; fix failed prerequisites
   with the user. Unknown login status needs a user login check; never call it signed in.
   Keep missing optional runtimes visible. If Airship is already registered there,
   also run `airship host check box-b --json` and `airship doctor --host box-b --json`.

6. Request the add from the controller:
   `airship host propose box-b --ssh box-b --as machine-setup --note "Ready for your review" --json`.
   This records a decision; it does not add or deploy anything. Tell the user to
   review the checks and choose Add machine in Needs You or this conversation.
   Only the user can approve. The app then adds with Asks first, deploys Airship,
   and checks health. Wait for the decision answer; external agents poll
   `airship decisions get DECISION_ID --wait 60 --json` and repeat after a timeout.
   If declined, stop. If setup failed, explain the returned message and fix with the
   user; never claim success from approval alone. After success run
   `airship host check box-b --json`, explain remaining rows and report the machine ready.
'''}


def preflight(ctx, ssh):
    _validate("connection", ssh)
    script = probe_script()
    command = 'PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"; export PATH; '
    command += 'for p in python3.14 python3.13 python3.12 python3; do command -v "$p" >/dev/null 2>&1 || continue; "$p" -c ' + shlex.quote(script) + '; exit $?; done; exit 12'
    argv = ["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=10", ssh, command]
    try:
        proc = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=45)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise errors.unreachable("Cannot connect to the machine", hint=f"Verify Remote Login or sshd, then run ssh -o BatchMode=yes {ssh}") from exc
    if proc.returncode:
        # Do not surface arbitrary remote output (it can contain credentials).
        raise errors.unreachable("Connection or Python probe failed", hint=f"Verify SSH keys and Python 3.12 or newer on {ssh}")
    try:
        facts = json.loads(proc.stdout)
        if not isinstance(facts, dict) or not isinstance(facts["checks"], list):
            raise ValueError()
        rows = [Check.from_json(r) for r in facts["checks"]]
    except (ValueError, TypeError, KeyError) as exc:
        raise errors.unreachable("Machine returned an invalid health report", hint="Check the SSH alias and non-interactive shell startup files") from exc
    return Report([Check("ssh", "pass", "Secure connection", detail=ssh), *rows]).to_json()


def propose(ctx, host_id, ssh, note="", as_label=None):
    config._controller(ctx.cfg)
    _validate(host_id, ssh)
    policy.asker_for(ctx, as_label)  # reject unauthorized askers before SSH
    policy.forbid_forgery(note)
    if host_id in ctx.cfg.raw.get("hosts", {}):
        raise errors.refused("host already exists", "already_exists")
    report = preflight(ctx, ssh)
    with decisions._lock():
        d = decisions.ask(ctx, f"Add {host_id} (ssh {ssh})?", "Add machine", ["Not now"], note, as_label)
        d.action = {"kind": "host.add", "host_id": host_id, "ssh": ssh, "check": report}
        if not ctx.dry_run:
            decisions._write(d)
    return {"decision": d.to_json(), "check": report, "hint": f"Only the user may approve; poll airship decisions get {d.id} --wait 60 --json"}


def approve(ctx, decision_id):
    policy.require_operator(ctx, True)
    config._controller(ctx.cfg)
    # Serialize approval/rejection, including retries after a partially completed deployment.
    with decisions._lock():
        d = decisions.get(decision_id)
        if d.status != "open":
            raise errors.refused("decision is not open", "already_answered")
        action = d.action or {}
        if action.get("kind") != "host.add":
            raise errors.usage("decision is not a machine proposal", "invalid_value")
        hid, ssh = action["host_id"], action["ssh"]
        _validate(hid, ssh)
        if ctx.dry_run:
            return {"decision": d.to_json(), "dry_run": True}
        try:
            report = preflight(ctx, ssh)
            if report["verdict"] == "fail":
                raise errors.refused("Machine prerequisites need attention", "requirement_missing", hint=f"airship host check --ssh {ssh} --json")
            existing = ctx.cfg.raw.get("hosts", {}).get(hid)
            if existing is not None:
                if not action.get("started") or existing.get("ssh") != ssh or inventory.get(ctx.cfg, hid).mode != "ask":
                    raise errors.refused("Host inventory changed; review a new proposal", "already_exists")
                hosts.deploy(ctx, hid)
            else:
                action["started"] = True
                decisions._write(d)
                hosts.add(ctx, hid, ssh, {}, deploy=True)
            report = hosts.check(ctx, hid)["hosts"][hid]
            action.pop("error", None)
            action["result"] = {"host_id": hid, "check": report}
            result = f"Added {hid}; deployment complete. Health: {report['verdict']}. " + json.dumps(report)
        except errors.AirshipError as exc:
            action["error"] = exc.to_json()
            decisions._write(d)
            # Preserve an open proposal for explicit operator retry and show the exact failure.
            policy.audit(ctx, "host approve", {"id": decision_id}, exc.code)
            raise
        decisions._write(d)
        answer = decisions.answer(ctx, d.id, text=result, operator=True)
        policy.audit(ctx, "host approve", {"id": decision_id, "host": hid}, "ok")
        return {**answer, "host_id": hid, "check": report}


def cmd_host_setup_prompt(ctx, a):
    return setup_prompt(a.target, a.runtime)


def cmd_host_propose(ctx, a):
    return propose(ctx, a.id, a.ssh, a.note or "", a.as_)


def cmd_host_approve(ctx, a):
    return approve(ctx, a.id)
