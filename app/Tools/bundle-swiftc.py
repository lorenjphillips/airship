#!/usr/bin/env python3
"""Compile SwiftPM resource accessors for a sealed macOS application bundle.

Map generated inputs through a compiler VFS overlay. Never rewrite SwiftPM's
inputs: changing them during compilation makes every subsequent build dirty.
Dependencies remain pinned and their source stays untouched.
"""
import json
import os
from pathlib import Path
import shlex
import sys


def inputs(arguments):
    for argument in arguments:
        if argument.startswith("@") and Path(argument[1:]).is_file():
            yield from inputs(shlex.split(Path(argument[1:]).read_text()))
        elif Path(argument).name == "resource_bundle_accessor.swift":
            yield Path(argument)


def write_changed(path, content):
    if not path.exists() or path.read_text() != content:
        path.write_text(content)


arguments = sys.argv[1:]
for source in dict.fromkeys(inputs(arguments)):
    original = source.read_text()
    adjusted = original.replace(
        "Bundle.main.bundleURL.appendingPathComponent(",
        "(Bundle.main.resourceURL ?? Bundle.main.bundleURL).appendingPathComponent(",
    )
    if adjusted == original:
        continue
    directory = source.parent / ".airship-bundle-inputs"
    directory.mkdir(exist_ok=True)
    mapped = directory / source.name
    write_changed(mapped, adjusted)
    overlay = directory / "overlay.json"
    write_changed(overlay, json.dumps({
        "version": 0,
        "use-external-names": False,
        # Swift may retain a lexical /tmp path while resolve() follows /private/tmp.
        # Cover both spellings so an alias cannot bypass the accessor replacement.
        "roots": [{"type": "file", "name": name,
                   "external-contents": str(mapped.resolve())}
                  for name in dict.fromkeys((str(source.absolute()), str(source.resolve())))],
    }))
    arguments += ["-vfsoverlay", str(overlay)]

compiler = os.environ["AIRSHIP_REAL_SWIFTC"]
os.execv(compiler, [compiler, *arguments])
