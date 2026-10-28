"""Blocking file growth notifications, with a bounded stat fallback and stdin cancellation."""
from __future__ import annotations

import contextlib
import ctypes
import os
import select
import sys
from pathlib import Path


class FileWatch:
    """Wake on file writes or stdin; also wake every half second for session-state checks."""
    def __init__(self, path: str | None, stdin=None):
        self.path = path
        self.stdin = None
        self.queue = None
        self.file = None
        self.notify = None
        try:
            self.stdin = stdin.fileno() if stdin is not None else None
        except (AttributeError, OSError, ValueError):
            pass
        self._arm()

    def _arm(self):
        path = self.path
        try:
            if path and hasattr(select, 'kqueue'):
                self.file = os.open(path, os.O_RDONLY)
                self.queue = select.kqueue()
                event = select.kevent(self.file, filter=select.KQ_FILTER_VNODE,
                    flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                    fflags=select.KQ_NOTE_WRITE | select.KQ_NOTE_EXTEND |
                           select.KQ_NOTE_DELETE | select.KQ_NOTE_RENAME | select.KQ_NOTE_ATTRIB)
                self.queue.control([event], 0, 0)
            elif path and sys.platform.startswith('linux'):
                libc = ctypes.CDLL(None, use_errno=True)
                fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
                if fd >= 0:
                    self.notify = fd
                    # Watch the directory so replacement files also wake the reader.
                    if libc.inotify_add_watch(fd, os.fsencode(Path(path).parent), 0x00000FCE) < 0:
                        os.close(fd)
                        self.notify = None
        except (OSError, AttributeError):
            self.close()

    def rearm(self):
        """Watch the replacement inode after rotation."""
        self.close()
        self._arm()

    def wait(self) -> bool:
        """False on stdin EOF. Reading and discarding input never prompts."""
        descriptors = [x for x in (self.stdin, self.notify,
                                   self.queue.fileno() if self.queue else None) if x is not None]
        ready, _, _ = select.select(descriptors, [], [], .5)
        if self.stdin in ready:
            try:
                if not os.read(self.stdin, 4096):
                    return False
            except OSError:
                return False
        if self.notify in ready:
            with contextlib.suppress(OSError):
                os.read(self.notify, 65536)
        if self.queue and self.queue.fileno() in ready:
            self.queue.control(None, 16, 0)
        return True

    def close(self):
        if self.queue is not None:
            self.queue.close()
            self.queue = None
        for attr in ('file', 'notify'):
            fd = getattr(self, attr)
            if fd is not None:
                os.close(fd)
                setattr(self, attr, None)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
