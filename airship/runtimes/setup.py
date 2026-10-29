"""Runtime-specific setup guidance and a credential-free remote probe."""
import contextlib
import uuid

from .. import errors, paths, store, util


_ACTIVE_SIGN_IN = {"starting", "waiting", "cancelling"}


def _runtime(name):
    from . import get, stub_enabled

    if name == "stub" and not stub_enabled():
        raise errors.usage("The stub runtime is available only in test mode", "stub_disabled")
    return get(name)


def _login_check(name, host):
    """Fresh authentication diagnostics, with runtime knowledge kept in this layer."""
    from ..host import tmux
    from ..model import Check
    from . import get

    runtime = get(name)
    managed = tmux.Server().running()
    logged_in = runtime.sign_in_status()
    label = {True: "logged in", False: "not logged in", None: "login state unknown"}[logged_in]
    context = "managed context" if managed else "shell context; no managed tmux server is running"
    detail = f"{label} ({context})"
    if name == "claude":
        detail = runtime._login_detail(logged_in, managed, detail)
    return Check(id=f"runtime.{name}.login", area="runtime",
                 level="fail" if logged_in is False else "pass" if logged_in else "info",
                 title=f"{name}: {label} ({'managed' if managed else 'shell'} context)", detail=detail,
                 remedy=f"airship runtimes sign-in {name} --host {host}" if logged_in is not True else None)


def _sign_in_snapshot(runtime, document):
    active = document.get("state") in _ACTIVE_SIGN_IN
    expired = active and util.now() > document.get("expires_at", 0) + 5
    installed = runtime.check().installed
    logged_in = runtime.sign_in_status() if installed and not active else None
    state = document.get("state", "signed_out")
    if expired:
        state = "expired"
    elif not active:
        if logged_in is True:
            state = "signed_in"
        elif state == "signed_in" or not document:
            state = "signed_out" if logged_in is False else "unknown"
    if not installed:
        state = "not_installed"
    visible = active and not expired
    return {"runtime": runtime.name, "installed": installed, "logged_in": logged_in,
            "state": state, "attempt": document.get("attempt"),
            "expires_at": document.get("expires_at") if visible else None,
            "url": document.get("url") if visible else None,
            "device_code": document.get("device_code") if visible else None,
            "manual_code": document.get("manual_code", False),
            "input_required": document.get("input_required", False) if visible else False}


def cmd_sign_in_status(ctx, a):
    runtime = _runtime(a.runtime)
    return _sign_in_snapshot(runtime, store.read_json(paths.sign_in_file(runtime.name), {}))


def cmd_sign_in(ctx, a):
    runtime = _runtime(a.runtime)
    file = paths.sign_in_file(runtime.name)
    code = getattr(a, "code", None)
    cancel = getattr(a, "cancel", False)
    attempt = getattr(a, "attempt", None)
    if bool(code is not None or cancel) != bool(attempt):
        raise errors.usage("--code and --cancel require --attempt; starting a sign-in takes neither", "bad_args")
    if not ctx.dry_run:
        paths.ensure_layout()
    with contextlib.nullcontext() if ctx.dry_run else store.locked(store.lock_path(file)):
        document = store.read_json(file, {})
        snapshot = _sign_in_snapshot(runtime, document)
        if code is not None or cancel:
            if document.get("attempt") != attempt or snapshot["state"] not in _ACTIVE_SIGN_IN:
                raise errors.not_ready("This sign-in attempt is no longer active", "sign_in_changed")
            if ctx.dry_run:
                return snapshot
            if cancel:
                store.update_json(file, lambda current: current.update(cancel_requested=True, state="cancelling"))
            else:
                value = runtime.sign_in_input(code)
                try:
                    util.write_pipe(paths.sign_in_pipe(runtime.name, attempt), value)
                except OSError:
                    raise errors.not_ready("Sign-in is not ready for a return code; check its status", "sign_in_changed") from None
            return _sign_in_snapshot(runtime, store.read_json(file, {}))
        if snapshot["state"] in _ACTIVE_SIGN_IN:
            return snapshot
        if not snapshot["installed"]:
            raise errors.not_found("Install the runtime on this host first", "runtime_not_installed")
        plan = runtime.sign_in_plan()
        if ctx.dry_run:
            return {**snapshot, "manual_code": plan.get("manual_code", False)}
        document = {"attempt": uuid.uuid4().hex, "state": "starting", "expires_at": util.now() + 600,
                    "manual_code": plan.get("manual_code", False), "cancel_requested": False}
        store.write_json(file, document)
        try:
            from ..host import _context
            argv = [*paths.self_argv(), "_sign-in", runtime.name, document["attempt"], "--json"]
            if not _context._spawn(argv):
                util.spawn_detached(argv, paths.log_file("sign-in.log"))
        except Exception:
            store.write_json(file, {**document, "state": "failed"})
            raise errors.not_ready("Could not start sign-in; retry on this host", "sign_in_changed") from None
        return _sign_in_snapshot(runtime, document)


def cmd__sign_in(ctx, a):
    if ctx.dry_run:
        return {}
    runtime = _runtime(a.runtime)
    file = paths.sign_in_file(runtime.name)
    with store.locked(store.lock_path(file)):
        document = store.read_json(file, {})
        if (document.get("attempt") != a.attempt or document.get("worker_started")
                or document.get("state") not in _ACTIVE_SIGN_IN):
            return {}
        store.update_json(file, lambda current: current.update(worker_started=True))
    output_tail = ""

    def continuing():
        current = store.read_json(file, {})
        return current.get("attempt") == a.attempt and not current.get("cancel_requested")

    def output(chunk):
        nonlocal output_tail
        output_tail = (output_tail + chunk)[-32768:]
        update = runtime.sign_in_update(output_tail)
        if update:
            def save(current):
                if current.get("attempt") == a.attempt and not current.get("cancel_requested"):
                    current.update(update, state="waiting")
            store.update_json(file, save)

    outcome = "failed"
    try:
        remaining = document["expires_at"] - util.now()
        if remaining <= 0:
            outcome = "expired"
        elif not continuing():
            outcome = "cancelled"
        else:
            plan = runtime.sign_in_plan()
            outcome = util.run_terminal_flow(plan["argv"], env=plan.get("env", {}),
                                            input_path=paths.sign_in_pipe(runtime.name, a.attempt),
                                            output=output, continuing=continuing, timeout=remaining)
            if outcome == "completed":
                outcome = "signed_in" if runtime.sign_in_status() is True else "failed"
                runtime.check(fresh=True)
    except Exception:
        outcome = "failed"
    finally:
        output_tail = ""
        def finish(current):
            if current.get("attempt") == a.attempt:
                current.update(state=outcome, url=None, device_code=None, input_required=False)
        store.update_json(file, finish)
    return {"state": outcome}


def runtime_steps(name):
    choices = {
        "claude": {"label": "Claude Code", "instructions": 'Claude Code: check `claude --version` and `claude auth status --json`. If missing, ask the user to install Claude Code from its official site. Ask the user to run `claude auth login` in a target terminal: “Signing in lets Claude Code work on this machine.”'},
        "codex": {"label": "Codex", "instructions": 'Codex: check `codex --version` and `codex login status`. If missing, ask the user to install Codex from its official site. Ask the user to run `codex login` in a target terminal: “Signing in lets Codex work on this machine.”'},
    }
    if name not in choices:
        raise errors.usage("unknown setup runtime", "invalid_value")
    return choices[name]


def probe_script():
    # Fixed commands only. Auth output stays inside this process; only classified booleans leave it.
    return '''import json,sys,subprocess,shutil,re,platform,os
rows=[]
def row(id,level,title,detail='',remedy=None):
 rows.append(dict(id=id,level=level,title=title,detail=detail,remedy=remedy))
def run(argv):
 try:
  p=subprocess.run(argv,stdin=subprocess.DEVNULL,capture_output=True,text=True,timeout=8)
  return p.returncode,p.stdout+p.stderr
 except (OSError,subprocess.TimeoutExpired): return -1,''
row('python','pass' if sys.version_info>=(3,12) else 'fail','Python 3.12 or newer',platform.python_version(),'Install Python 3.12 or newer')
rc,out=run(['tmux','-V']); m=re.search(r'(\\d+)\\.(\\d+)',out); v=tuple(map(int,m.groups())) if m else ()
row('tmux','pass' if rc==0 and v>=(3,2) else 'fail','tmux 3.2 or newer','.'.join(map(str,v)) if v else 'missing','Install tmux 3.2 or newer')
available=False
for name,auth in [('claude',['claude','auth','status','--json']),('codex',['codex','login','status'])]:
 if not shutil.which(name):
  row('runtime.'+name,'warn',name+' missing',remedy='Install '+name+' on this machine'); continue
 available=True
 rc,out=run([name,'--version']); m=re.search(r'\\d+(?:\\.\\d+)+',out)
 row('runtime.'+name,'pass' if rc==0 else 'warn',name+' installed',m.group() if m else 'version unknown')
 rc,out=run(auth)
 logged=None
 if name=='claude':
  try: logged=json.loads(out).get('loggedIn')
  except (ValueError,AttributeError): pass
 else:
  if 'not logged' in out.lower(): logged=False
  elif 'logged in' in out.lower(): logged=True
 row('runtime.'+name+'.login','pass' if logged is True and rc==0 else 'warn',name+' sign-in','signed in' if logged is True and rc==0 else 'sign-in needs checking','Sign in to '+name+' in a terminal on this machine')
if not available: row('runtime.available','fail','Install an agent runtime',remedy='Install and sign in to Claude Code or Codex on this machine')
if platform.system()=='Darwin':
 row('homebrew','pass' if shutil.which('brew') else 'warn','Homebrew',remedy='Install Homebrew using its official instructions')
elif platform.system()=='Linux':
 rc,out=run(['loginctl','show-user',str(os.getuid()),'--property=Linger','--value'])
 row('linger','pass' if rc==0 and out.strip()=='yes' else 'warn','Keep running after logout',remedy='Ask the user to enable loginctl lingering')
 rc,out=run(['systemctl','--user','show-environment'])
 row('systemd','pass' if rc==0 else 'warn','User services',remedy='Ask the user to check their systemd user session')
else: row('os','fail','Unsupported operating system',remedy='Use macOS or Linux')
sys.stdout.write(json.dumps(dict(checks=rows)))
'''
