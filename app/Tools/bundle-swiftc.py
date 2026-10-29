#!/usr/bin/env python3
"""Compile SwiftPM resource accessors for a sealed macOS application bundle.

SwiftPM regenerates these files during planning, so adjust only compiler inputs,
after generation. Dependencies remain pinned and their source stays untouched.
"""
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


for source in inputs(sys.argv[1:]):
    original = source.read_text()
    adjusted = original.replace(
        "Bundle.main.bundleURL.appendingPathComponent(",
        "(Bundle.main.resourceURL ?? Bundle.main.bundleURL).appendingPathComponent(",
    )
    if adjusted != original:
        source.write_text(adjusted)

os.execv(os.environ["AIRSHIP_REAL_SWIFTC"], [os.environ["AIRSHIP_REAL_SWIFTC"], *sys.argv[1:]])
