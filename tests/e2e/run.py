"""Run the framework matrix in isolated processes within the release budget."""
import concurrent.futures
from datetime import datetime, timezone
import os
from pathlib import Path
import subprocess
import sys
import tempfile


DEFAULT_TIMEOUT = 850


def _positive_int(environ, name, default):
    raw = environ.get(name)
    if raw is None or raw.strip() == "":
        return default
    try:
        value = int(raw.strip())
    except ValueError:
        value = 0
    if value < 1:
        raise ValueError(f"{name} must be a positive integer, got {raw!r}")
    return value


def parse_budget(environ, frameworks):
    """Return (timeout seconds, parallel jobs) from the environment; raise ValueError if invalid."""
    timeout = _positive_int(environ, "AIRSHIP_E2E_TIMEOUT", DEFAULT_TIMEOUT)
    jobs = _positive_int(environ, "AIRSHIP_E2E_JOBS", len(frameworks))
    return timeout, min(jobs, len(frameworks))


def main():
    root = Path(__file__).resolve().parents[2]
    frameworks = [os.environ["AIRSHIP_E2E_FRAMEWORK"]] if os.environ.get("AIRSHIP_E2E_FRAMEWORK") else ["default", "none", "deleted"]
    try:
        timeout, jobs = parse_budget(os.environ, frameworks)
    except ValueError as error:
        print(error, file=sys.stderr, flush=True)
        return 2
    archive = root / "tests/e2e/out"
    archive.mkdir(parents=True, exist_ok=True)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ-")
    out = Path(tempfile.mkdtemp(prefix=stamp, dir=archive))
    # Atomic replacement also permits two release matrices to run concurrently.
    link = archive / (".latest-" + out.name)
    link.symlink_to(out.name, target_is_directory=True)
    link.replace(archive / "latest")
    print(f"E2E logs: {out.relative_to(root)}", flush=True)
    def run(framework):
        env = {**os.environ, "AIRSHIP_E2E_RUN": "1", "AIRSHIP_E2E_FRAMEWORK": framework,
               "AIRSHIP_E2E_OUT": str(out)}
        log = out / (framework + ".log")
        print(f"E2E framework={framework}", flush=True)
        try:
            with log.open("w") as stream:
                result = subprocess.run([sys.executable, "-m", "unittest", "tests.e2e", "-v"], env=env, cwd=root,
                    stdin=subprocess.DEVNULL, stdout=stream, stderr=subprocess.STDOUT,
                    start_new_session=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            print(f"{framework}: exceeded the {timeout}s budget; raise AIRSHIP_E2E_TIMEOUT ({log.relative_to(root)})", flush=True)
            return 1
        print(f"{framework}: {'PASS' if result.returncode == 0 else 'FAIL'} ({log.relative_to(root)})", flush=True)
        if result.returncode:
            failures = [line for line in log.read_text(errors="replace").splitlines()
                        if line.startswith(("FAIL: ", "ERROR: "))]
            print("\n".join(failures) if failures else "No test summary; inspect " + str(log.relative_to(root)), flush=True)
        return int(result.returncode != 0)
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
        return max(pool.map(run, frameworks))


if __name__ == "__main__":
    sys.exit(main())
