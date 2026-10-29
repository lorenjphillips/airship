#!/bin/sh
# Install a verified release zipapp without reading stdin or editing shell startup files.
#
#   curl -fsSL https://airship.party/install.sh | sh
#
# With no flags the latest GitHub release is downloaded over HTTPS and its SHA256SUMS is
# verified before anything is written. AIRSHIP_RELEASE_URL or --from point at another
# release: an HTTPS base URL or a local directory holding airship.pyz and SHA256SUMS.
set -eu
default_release='https://github.com/marker-ai/airship/releases/latest/download'
release=${AIRSHIP_RELEASE_URL:-$default_release}
python=${AIRSHIP_PYTHON:-}
initialize=1
schedule=1
usage() {
  echo 'Usage: install.sh [--from RELEASE_DIR_OR_HTTPS_URL] [--python PATH] [--no-init] [--no-scheduler]'
  echo "  --from          release directory or HTTPS base URL (default: $default_release)"
  echo '  --python PATH   pin the wrapper to this interpreter (Python 3.12 or newer)'
  echo '  --no-init       install the files only; run `airship init` yourself'
  echo '  --no-scheduler  initialize without the periodic tick and tmux service'
  echo '  AIRSHIP_RELEASE_URL and AIRSHIP_PYTHON are honoured when the flags are absent.'
}
while [ "$#" -gt 0 ]; do
  case "$1" in
    --from) [ "$#" -ge 2 ] || { echo "$1 needs a value: a release directory or HTTPS URL" >&2; exit 2; }; release=$2; shift 2 ;;
    --python) [ "$#" -ge 2 ] || { echo "$1 needs a value: the path of a Python 3.12+ interpreter" >&2; exit 2; }; python=$2; shift 2 ;;
    --no-init) initialize=0; shift ;;
    --no-scheduler) schedule=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown installer option: $1" >&2; usage >&2; exit 2 ;;
  esac
done
[ -n "$release" ] || { echo 'The release location is empty: set AIRSHIP_RELEASE_URL or pass --from.' >&2; exit 2; }
probe='import os,sys; assert sys.version_info >= (3,12); print(os.path.realpath(sys.executable))'
if [ -n "$python" ]; then
  resolved=$(command -v "$python" 2>/dev/null) || { echo "Python executable not found: $python" >&2; exit 1; }
  if [ "$resolved" = /usr/bin/python3 ] && [ "$(uname -s)" = Darwin ] && ! xcode-select -p >/dev/null 2>&1; then
    echo 'The macOS Python developer-tools stub is not a usable interpreter.' >&2; exit 1
  fi
  python=$("$python" -c "$probe" </dev/null) || { echo "The requested Python must be 3.12 or newer: $resolved" >&2; exit 1; }
else
  for candidate in python3.14 python3.13 python3.12 "$HOME/.local/bin/python3.12" /opt/homebrew/bin/python3 /usr/local/bin/python3 python3; do
    # /usr/bin/python3 may be a developer-tools stub that opens an installation dialog.
    resolved=$(command -v "$candidate" 2>/dev/null) || continue
    if [ "$resolved" = /usr/bin/python3 ] && [ "$(uname -s)" = Darwin ] && ! xcode-select -p >/dev/null 2>&1; then continue; fi
    python=$("$candidate" -c "$probe" </dev/null 2>/dev/null) && break
    python=
  done
fi
[ -n "$python" ] || { echo 'Install Python 3.12 or newer, then rerun with --python /absolute/path.' >&2; exit 1; }
case "$python" in
  /*) [ -x "$python" ] || { echo 'Python did not report a usable absolute executable.' >&2; exit 1; } ;;
  *) echo 'Python did not report a usable absolute executable.' >&2; exit 1 ;;
esac
tmp=$(mktemp -d "${TMPDIR:-/tmp}/airship-install.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
case "$release" in
  https://*)
    command -v curl >/dev/null 2>&1 || {
      echo 'curl is required to download the release; install it, or pass --from with a local release directory.' >&2; exit 1; }
    release=${release%/}
    for file in airship.pyz SHA256SUMS; do
      curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        "$release/$file" -o "$tmp/$file" </dev/null || {
        echo "Could not download $release/$file. Check the release URL (is there a published release?) or your network." >&2; exit 1; }
    done
    ;;
  *://*) echo "Release URLs must use HTTPS: $release" >&2; exit 2 ;;
  *)
    [ -d "$release" ] || { echo "No release directory at $release." >&2; exit 1; }
    [ -f "$release/airship.pyz" ] && [ -f "$release/SHA256SUMS" ] || {
      echo "No release found in $release (it needs airship.pyz and SHA256SUMS; build one with make zipapp)." >&2; exit 1; }
    cp "$release/airship.pyz" "$tmp/airship.pyz"; cp "$release/SHA256SUMS" "$tmp/SHA256SUMS" ;;
esac
"$python" - "$tmp" <<'PY'
import hashlib, json, os, pathlib, shlex, sys, tempfile
source = pathlib.Path(sys.argv[1])
data = (source / 'airship.pyz').read_bytes()
entries = [line.split() for line in (source / 'SHA256SUMS').read_text().splitlines()]
expected = [row[0].lower() for row in entries if len(row) == 2 and row[1].lstrip('*') in ('airship.pyz', './airship.pyz')]
if len(expected) != 1 or hashlib.sha256(data).hexdigest() != expected[0]:
    raise SystemExit('airship checksum verification failed; nothing installed')
root = pathlib.Path((os.environ.get('AIRSHIP_HOME') or str(pathlib.Path.home() / '.airship'))).expanduser().absolute()
root.mkdir(parents=True, exist_ok=True, mode=0o700)
os.chmod(root, 0o700)
for part in ('bin', 'lib'): (root / part).mkdir(exist_ok=True)
def atomic(path, content, mode=0o600):
    fd, name = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(content); stream.flush(); os.fsync(stream.fileno())
        os.chmod(name, mode); os.replace(name, path)
        descriptor = os.open(path.parent, os.O_RDONLY)
        try: os.fsync(descriptor)
        finally: os.close(descriptor)
    finally:
        if os.path.exists(name): os.unlink(name)
atomic(root / 'lib/airship.pyz', data, 0o755)
wrapper = root / 'bin/airship'
atomic(wrapper, ('#!/bin/sh\nexec ' + shlex.quote(sys.executable) + ' ' + shlex.quote(str(root / 'lib/airship.pyz')) + ' "$@"\n').encode(), 0o755)
localbin = pathlib.Path.home() / '.local/bin'
link = localbin / 'airship'
# Reuse the package's locking and ownership journal, including on reinstallation.
sys.path.insert(0, str(root / 'lib/airship.pyz'))
from airship import paths, store
if localbin.is_dir() and str(localbin) in os.environ.get('PATH', '').split(os.pathsep):
    with store.locked(store.lock_path(paths.install_file())):
        if not link.exists() and not link.is_symlink(): link.symlink_to(wrapper)
        if link.is_symlink() and os.readlink(link) == str(wrapper):
            record = store.read_json(paths.install_file(), {'version': 1, 'outside': []})
            entry = {'kind': 'symlink', 'path': str(link), 'target': str(wrapper)}
            if entry not in record.setdefault('outside', []): record['outside'].append(entry)
            store.write_json(paths.install_file(), record)
        else:
            print('Existing ~/.local/bin/airship retained; use ' + str(wrapper), file=sys.stderr)
else:
    print('Add this directory to PATH: ' + str(wrapper.parent))
print('Installed ' + str(wrapper) + ' (python: ' + sys.executable + '; change with --python)')
PY
# Let Python expand a custom home containing ~ consistently with the package.
root=$("$python" -c 'import os,pathlib; print(pathlib.Path((os.environ.get("AIRSHIP_HOME") or "~/.airship")).expanduser().absolute())' </dev/null)
if [ "$initialize" = 1 ]; then
  # A pushed worker upgrades its local installation without authoring controller config.
  set --
  if [ -f "$root/host.json" ] && [ ! -f "$root/config.json" ]; then set -- --host-mode; fi
  if [ "$schedule" = 0 ]; then "$root/bin/airship" init "$@" --no-scheduler </dev/null
  else "$root/bin/airship" init "$@" </dev/null
  fi
fi
