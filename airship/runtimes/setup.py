"""Runtime-specific setup guidance and a credential-free remote probe."""
from .. import errors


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
