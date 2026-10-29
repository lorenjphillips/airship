#!/usr/bin/env python3
"""Run local checks in disposable homes without services, downloads, or a simulator."""
from pathlib import Path
import json
import os
import plistlib
import struct
import subprocess
import tempfile
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]


def main():
    with tempfile.TemporaryDirectory(prefix="airship-ios-check-") as temporary:
        scratch = Path(temporary)
        env = dict(os.environ)
        env.update({
            "HOME": str(scratch / "home"),
            "CFFIXED_USER_HOME": str(scratch / "home"),
            "AIRSHIP_HOME": str(scratch / "airship"),
            "AIRSHIP_TEST_NO_SERVICES": "1",
            "CLANG_MODULE_CACHE_PATH": str(scratch / "clang-cache"),
            "SWIFTPM_MODULECACHE_OVERRIDE": str(scratch / "swift-cache"),
        })
        (scratch / "home").mkdir()

        def run(*args, timeout=240):
            subprocess.run(args, cwd=ROOT, env=env, stdin=subprocess.DEVNULL, timeout=timeout, check=True)

        run("swift", "run", "--jobs", "2", "--scratch-path", str(scratch / "build"),
            "--cache-path", str(scratch / "cache"), "--config-path", str(scratch / "config"),
            "--security-path", str(scratch / "security"), "--disable-sandbox", "AirshipMobileChecks")
        app_files = sorted((ROOT / "App").glob("*.swift"))
        if app_files:
            run("swiftc", "-frontend", "-parse", *(str(path) for path in app_files), timeout=60)
        for path in sorted((ROOT / "App").glob("*.plist")):
            run("plutil", "-lint", str(path), timeout=30)
        for path in sorted((ROOT / "App").glob("*.xcprivacy")):
            run("plutil", "-lint", str(path), timeout=30)
        project = ROOT / "AirshipMobile.xcodeproj" / "project.pbxproj"
        if project.exists():
            run("plutil", "-lint", str(project), timeout=30)
            result = subprocess.run(("plutil", "-convert", "json", "-o", "-", str(project)),
                                    cwd=ROOT, env=env, stdin=subprocess.DEVNULL, timeout=30,
                                    check=True, capture_output=True)
            validate_project(json.loads(result.stdout))
        print("Local checks passed. Native iOS compilation and device UI validation require Xcode.")


def validate_project(project):
    """Catch missing sources/resources and broken local-package or scheme references."""
    objects = project["objects"]
    root = objects[project["rootObject"]]
    target_id, = root["targets"]
    target = objects[target_id]
    assert target["productType"] == "com.apple.product-type.application"

    files = {}

    def walk(identifier, parent):
        item = objects[identifier]
        if item.get("sourceTree") == "BUILT_PRODUCTS_DIR":
            return
        path = parent / item.get("path", "")
        if item["isa"] == "PBXGroup":
            for child in item["children"]:
                walk(child, path)
        elif item["isa"] == "PBXFileReference":
            assert path.exists(), f"Missing project input: {path.relative_to(ROOT)}"
            files[identifier] = path

    walk(root["mainGroup"], ROOT)
    phases = [objects[identifier] for identifier in target["buildPhases"]]
    sources = next(phase for phase in phases if phase["isa"] == "PBXSourcesBuildPhase")
    source_files = {files[objects[identifier]["fileRef"]] for identifier in sources["files"]}
    assert source_files == set((ROOT / "App").glob("*.swift")), "Source files missing from build phase"
    resources = next(phase for phase in phases if phase["isa"] == "PBXResourcesBuildPhase")
    resource_files = {files[objects[identifier]["fileRef"]] for identifier in resources["files"]}
    assert resource_files == {ROOT / "App/Assets.xcassets", ROOT / "App/PrivacyInfo.xcprivacy"}
    for identifier in root["packageReferences"]:
        reference = objects[identifier]
        assert reference["isa"] == "XCLocalSwiftPackageReference", "Unexpected remote package"
        assert (ROOT / reference["relativePath"] / "Package.swift").is_file()
    for identifier in target["packageProductDependencies"]:
        product = objects[identifier]
        assert product["package"] in root["packageReferences"]
        assert product["productName"] == "AirshipMobileCore"
    scheme = ET.parse(ROOT / "AirshipMobile.xcodeproj/xcshareddata/xcschemes/AirshipMobile.xcscheme")
    for reference in scheme.iter("BuildableReference"):
        assert reference.attrib["BlueprintIdentifier"] == target_id
        assert reference.attrib["BuildableName"] == objects[target["productReference"]]["path"]
    for path in (ROOT / "App/Assets.xcassets").rglob("Contents.json"):
        catalog = json.loads(path.read_text())
        for entry in catalog.get("images", []):
            image = path.parent / entry["filename"]
            assert image.is_file(), "Missing catalog image"
            assert struct.unpack(">II", image.read_bytes()[16:24]) == (1024, 1024)
    info = plistlib.loads((ROOT / "App/Info.plist").read_bytes())
    assert "NSAppTransportSecurity" not in info, "Unexpected transport-security exception"
    assert not info.get("UIBackgroundModes"), "Unexpected background service mode"
    print("Project sources, local package, scheme, assets and transport metadata: OK")


if __name__ == "__main__":
    main()
