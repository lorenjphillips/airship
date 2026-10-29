"""Check native permission labels and wire arguments without UI or runtime dependencies."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

APP = Path(__file__).resolve().parents[1]


@unittest.skipUnless(shutil.which("swiftc"), "Swift toolchain unavailable")
class PermissionLabelsTests(unittest.TestCase):
    def test_display_name_preserves_permission_ids_and_confirmation(self):
        sheet = (APP / "Sources/Airship/PermissionsSheet.swift").read_text()
        model = sheet[sheet.index("enum PermissionMode:"):sheet.index("/// The permission pill")]
        marks = (APP / "Sources/Airship/DesignSystem/Marks.swift").read_text()
        label = marks[marks.index("    static func label("):marks.index("    var body:", marks.index("    static func label("))]
        wire = (APP.parent / "ios/Sources/AirshipMobileCore/Wire.swift").read_text()
        mobile = wire[wire.index("public struct Permissions:"):wire.index("public struct UnitStatus:")]
        source = "import Foundation\nenum PermissionMark {\n" + label + "}\n" + model + mobile + '''
@main struct PermissionHarness {
    static func main() throws {
        precondition(PermissionMode.allCases.map(\\.rawValue) == ["ask", "auto", "unattended"])
        precondition(PermissionMode.allCases.map(\\.label) == ["Asks first", "Auto-review", "Full Access"])
        precondition(PermissionMark.label(nil) == "Asks first")
        var change = PermissionChange(host: "box-a", mode: .unattended, previous: "ask")
        precondition(!change.canConfirm)
        change.typed = "box-a"
        precondition(change.canConfirm)
        precondition(change.argv() == ["host", "set", "box-a", "--permissions", "unattended",
                                      "--apply", "next-restart", "--confirm", "unattended box-a"])
        precondition(!change.argv(dryRun: true).contains("--confirm"))
        let mobile = try JSONDecoder().decode(Permissions.self, from: Data(#"{"mode":"unattended"}"#.utf8))
        precondition(mobile.displayName == "Full Access" && mobile.mode == "unattended")
    }
}
'''
        with tempfile.TemporaryDirectory(prefix="airship-permissions-") as directory:
            root = Path(directory)
            swift = root / "Permissions.swift"
            swift.write_text(source)
            build = subprocess.run([shutil.which("swiftc"), "-parse-as-library", str(swift), "-o", str(root / "check")],
                                   stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(root / "check")], stdin=subprocess.DEVNULL,
                                 capture_output=True, text=True, timeout=10)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)


if __name__ == "__main__":
    unittest.main()
