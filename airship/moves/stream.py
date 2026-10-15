"""Verified tar streams relayed through the controller, with atomic staging."""
from __future__ import annotations

import os
import shutil
import tarfile
from pathlib import Path

from .. import errors, paths, store, util
from . import records



class _Counter:
    def __init__(self, out):
        self.out = out
        self.count = 0

    def write(self, data):
        n = self.out.write(data)
        if n is not None and n != len(data):
            raise OSError("short bundle write")
        self.count += len(data)
        return len(data)

    def flush(self):
        self.out.flush()


def send(ctx, move_id: str, out) -> int:
    """Write the staged bundle as a tar stream to the binary file `out`; returns bytes."""
    with records.move_lock(move_id):
        rec = records.load(move_id, "src")
        if not rec:
            raise errors.not_found(f"no source move {move_id}", "move_not_found")
        if rec["state"] not in ("snapshotted", "committing"):
            raise errors.refused("source bundle is not ready", "preflight_failed")
        root = paths.move_file(move_id, "")
        _, bad = records._verify_bundle(root, rec.get("manifest_sha256"))
        if bad:
            raise errors.refused("invalid source bundle: " + "; ".join(bad), "preflight_failed")
        counter = _Counter(out)
        with tarfile.open(fileobj=counter, mode="w|") as tar:
            for p in sorted(root.rglob("*")):
                if p.is_symlink() or not (p.is_file() or p.is_dir()):
                    raise errors.refused("bundle contains a link or special file", "preflight_failed")
                tar.add(p, arcname=p.relative_to(root).as_posix(), recursive=False)
        counter.flush()
        return counter.count


def recv(ctx, move_id: str, inp) -> dict:
    """Read a tar stream from the binary file `inp`, verify sha256s, mark `staged`."""
    with records.move_lock(move_id):
        rec = records.load(move_id, "dst")
        if not rec:
            raise errors.not_found(f"no reservation {move_id}", "move_not_found")
        if rec["state"] in ("aborted", "expired"):
            raise errors.refused("destination reservation was closed", "preflight_failed")
        if not rec.get("manifest_sha256"):
            raise errors.refused("receive needs the source manifest checksum", "preflight_failed")
        root = paths.move_file(move_id, "")
        partial = paths.move_file(move_id, ".partial")
        if rec["state"] != "reserved":
            # A replay still consumes stdin so the sender cannot deadlock on a full pipe.
            while inp.read(1 << 20):
                pass
            return rec
        shutil.rmtree(partial, ignore_errors=True)
        partial.mkdir(mode=0o700, parents=True)
        try:
            seen = set()
            total = 0
            opts = records._options(ctx)
            limit = int(opts.get("max_bundle_bytes", 16 * 1024**3))
            with tarfile.open(fileobj=inp, mode="r|") as tar:
                for member in tar:
                    name = Path(member.name)
                    normalized = name.as_posix()
                    if name.is_absolute() or ".." in name.parts or normalized in seen \
                            or not (member.isfile() or member.isdir()):
                        raise ValueError("unsafe or duplicate tar member")
                    seen.add(normalized)
                    total += member.size
                    if total > limit or len(seen) > 1_000_000:
                        raise ValueError("bundle exceeds receive limits")
                    tar.extract(member, partial, filter="data")
                    if member.isfile():
                        os.chmod(partial / name, member.mode & 0o777)
            manifest, bad = records._verify_bundle(partial, rec.get("manifest_sha256"))
            if bad:
                raise ValueError("; ".join(bad))
            if (manifest.get("id") or manifest.get("move_id")) != move_id:
                raise ValueError("manifest move id does not match reservation")
            for p in partial.rglob("*"):
                if p.is_file():
                    with p.open("rb") as fh:
                        os.fsync(fh.fileno())
            for directory in sorted((p for p in partial.rglob("*") if p.is_dir()),
                                    key=lambda p: len(p.parts), reverse=True):
                store._fsync_dir(directory)
            store._fsync_dir(partial)
            # A crash after rename but before the record write is safe: a retry replaces it.
            if root.exists():
                shutil.rmtree(root)
            os.replace(partial, root)
            store._fsync_dir(paths.moves_dir())
            rec["manifest"] = manifest
            rec["bytes"] = total
            records.transition(rec, "staged")
            records.save(move_id, "dst", rec)
            return rec
        except (OSError, ValueError, tarfile.TarError) as exc:
            shutil.rmtree(partial, ignore_errors=True)
            raise errors.refused(f"bundle transfer failed: {util.one_line(exc)}", "preflight_failed",
                                 hint=f"airship move resume {move_id}") from exc
