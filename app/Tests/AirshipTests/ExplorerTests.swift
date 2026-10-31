import XCTest
@testable import Airship

/// The Explorer and terminal drops (app.md §11.3): paths are typed the way Terminal types a drop, the tree
/// opens down to the unit's folder, and New remembers folders per host.
final class ExplorerTests: XCTestCase {
    func testDroppedPathsAreEscapedLikeTerminal() {
        XCTAssertEqual(DropPaths.escape("/tmp/drop test.txt"), "/tmp/drop\\ test.txt")
        XCTAssertEqual(DropPaths.escape("/a/it's (1)&$x"), "/a/it\\'s\\ \\(1\\)\\&\\$x")
        XCTAssertEqual(DropPaths.typed(["/a b", "/c"]), "/a\\ b /c ")
    }

    func testAncestorsRunFromTheRootDownToTheParent() {
        XCTAssertEqual(FileEntry.ancestors(of: "/srv/root/work/app/src", below: "/srv/root"), ["/srv/root/work", "/srv/root/work/app"])
        XCTAssertEqual(FileEntry.ancestors(of: "/srv/root/work", below: "/srv/root"), [])
        XCTAssertEqual(FileEntry.ancestors(of: "/private/tmp/x", below: "/"), ["/private", "/private/tmp"])
    }

    func testListingSortsFoldersFirstAndKeepsHiddenFoldersOnTheUnitsPath() throws {
        let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSTemporaryDirectory(), isDirectory: true).appendingPathComponent("explorer-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        for d in ["b-dir", ".hidden/inner", ".git"] { try FileManager.default.createDirectory(at: root.appendingPathComponent(d), withIntermediateDirectories: true) }
        for f in ["a.txt", ".env", ".DS_Store"] { FileManager.default.createFile(atPath: root.appendingPathComponent(f).path, contents: Data()) }
        XCTAssertEqual(FileEntry.list(root.path, hidden: false).map(\.name), ["b-dir", "a.txt"])
        XCTAssertEqual(FileEntry.list(root.path, hidden: false, keep: root.appendingPathComponent(".hidden/inner").path).map(\.name), [".hidden", "b-dir", "a.txt"])
        XCTAssertEqual(FileEntry.list(root.path, hidden: true).map(\.name), [".hidden", "b-dir", ".env", "a.txt"], ".git and .DS_Store never show")
    }

    func testRecentFoldersArePerHostNewestFirstAndCapped() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "explorer-tests-\(UUID().uuidString)"))
        for i in 0..<10 { RecentFolders.use("/w/\(i)", host: "box-a", defaults: defaults) }
        RecentFolders.use("/w/3", host: "box-a", defaults: defaults)
        let list = RecentFolders.list(host: "box-a", defaults: defaults)
        XCTAssertEqual(list.count, RecentFolders.keep)
        XCTAssertEqual(list.first, "/w/3")
        XCTAssertEqual(list.filter { $0 == "/w/3" }.count, 1)
        XCTAssertEqual(RecentFolders.list(host: "studio", defaults: defaults), [])
    }
}
