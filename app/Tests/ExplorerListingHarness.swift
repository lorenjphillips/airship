import Foundation

private final class SlowListings: @unchecked Sendable {
    private let lock = NSLock()
    private var calls: [(String, Bool, String?)] = []
    let gate = DispatchSemaphore(value: 0)
    var count: Int { lock.lock(); defer { lock.unlock() }; return calls.count }
    func list(_ path: String, _ hidden: Bool, _ cwd: String?) -> [FileEntry] {
        precondition(!Thread.isMainThread, "listing blocked the main thread")
        lock.lock()
        calls.append((path, hidden, cwd))
        let number = calls.count
        lock.unlock()
        precondition(gate.wait(timeout: .now() + 5) == .success, "test did not release listing")
        return [FileEntry(name: "scan\(number)", path: path + "/scan\(number)", isDir: false)]
    }
}

@main struct ExplorerListingHarness {
    @MainActor static func until(_ condition: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(3)
        while !condition() {
            precondition(Date() < deadline, "loader did not make progress")
            try await Task.sleep(nanoseconds: 1_000_000)
        }
    }

    @MainActor static func main() async throws {
        let slow = SlowListings()
        let loader = ExplorerListings(list: { slow.list($0, $1, $2) })
        let original = ExplorerListings.Context(root: "/synthetic/old", hidden: false, cwd: nil)
        loader.configure(original, directories: [original.root, "/synthetic/dir"])
        try await until { slow.count == 1 }
        var heartbeat = false
        Task { @MainActor in heartbeat = true }
        try await until { heartbeat }
        for _ in 0..<100 { loader.refresh() }
        precondition(slow.count == 1, "polls overlapped")
        loader.configure(.init(root: original.root, hidden: true, cwd: nil), directories: [original.root])
        loader.configure(.init(root: original.root, hidden: true, cwd: "/synthetic/unit"), directories: [original.root])
        let current = ExplorerListings.Context(root: "/synthetic/new", hidden: true, cwd: "/synthetic/unit")
        loader.configure(current, directories: [current.root, "/synthetic/dir"])
        precondition(slow.count == 1)
        slow.gate.signal()
        try await until { slow.count == 2 }
        precondition(loader.children.isEmpty, "old context result was applied")
        slow.gate.signal()
        try await until { slow.count == 3 }
        precondition(loader.children[current.root]?.first?.name == "scan2")
        loader.configure(current, directories: [current.root])
        loader.configure(current, directories: [current.root, "/synthetic/dir"])
        for _ in 0..<100 { loader.refresh() }
        slow.gate.signal()
        try await until { slow.count == 4 }
        precondition(loader.children["/synthetic/dir"] == nil, "collapsed expansion result was applied")
        slow.gate.signal()
        try await until { loader.children["/synthetic/dir"]?.first?.name == "scan4" }
        loader.refresh()
        try await until { slow.count == 5 }
        let beforeStop = loader.children
        loader.stop()
        slow.gate.signal()
        try await Task.sleep(nanoseconds: 50_000_000)
        precondition(slow.count == 5 && loader.children == beforeStop, "stop published or started work")

        loader.configure(current, directories: [current.root])
        try await until { slow.count == 6 }
        loader.stop()
        let reopening = loader.children
        loader.configure(current, directories: [current.root])
        precondition(slow.count == 6)
        slow.gate.signal()
        try await until { slow.count == 7 }
        precondition(loader.children == reopening, "closed inspector result replaced cached rows on reopening")
        slow.gate.signal()
        try await until { loader.children[current.root]?.first?.name == "scan7" }
        loader.stop()

        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        for dir in ["b-dir", ".hidden/inner", ".git"] {
            try FileManager.default.createDirectory(at: root.appendingPathComponent(dir), withIntermediateDirectories: true)
        }
        for name in ["a.txt", ".env", ".DS_Store"] {
            try Data().write(to: root.appendingPathComponent(name))
        }
        let eventScan = SlowListings()
        let duringScan = ExplorerListings(watchFiles: true) { eventScan.list($0, $1, $2) }
        duringScan.configure(.init(root: root.path, hidden: false, cwd: nil), directories: [root.path])
        try await until { eventScan.count == 1 }
        try await Task.sleep(for: .milliseconds(150))
        try Data().write(to: root.appendingPathComponent("during-scan.txt"))
        try await Task.sleep(for: .milliseconds(150))
        eventScan.gate.signal()
        try await until { eventScan.count == 2 }
        eventScan.gate.signal()
        try await until { duringScan.rows.first?.entry.name == "scan2" }
        duringScan.stop()
        try FileManager.default.removeItem(at: root.appendingPathComponent("during-scan.txt"))
        let watched = ExplorerListings()
        watched.configure(.init(root: root.path, hidden: false, cwd: nil), directories: [root.path])
        try await until { !watched.rows.isEmpty }
        try await Task.sleep(for: .milliseconds(100))
        try Data().write(to: root.appendingPathComponent("event-created.txt"))
        try await until { watched.rows.contains { $0.entry.name == "event-created.txt" } }
        try FileManager.default.removeItem(at: root.appendingPathComponent("event-created.txt"))
        try await until { !watched.rows.contains { $0.entry.name == "event-created.txt" } }
        let quietRevision = watched.revision
        try await Task.sleep(for: .milliseconds(100))
        precondition(watched.revision == quietRevision)
        watched.stop()
        let entries = await Task.detached {
            FileEntry.list(root.path, hidden: false, keep: root.appendingPathComponent(".hidden/inner").path)
        }.value
        precondition(entries.map(\.name) == [".hidden", "b-dir", "a.txt"])
        let folders = (0..<100).map { "/synthetic/tree/dir-\($0)" }
        let tree = ExplorerListings { path, _, _ in
            if path == "/synthetic/tree" { return folders.map { FileEntry(name: ($0 as NSString).lastPathComponent, path: $0, isDir: true) } }
            return (0..<200).map { FileEntry(name: "file-\($0)", path: path + "/file-\($0)", isDir: false) }
        }
        let context = ExplorerListings.Context(root: "/synthetic/tree", hidden: false, cwd: nil)
        tree.configure(context, directories: [context.root] + folders)
        try await until { tree.rows.count == 20100 }
        let identities = tree.rows.map(\.id)
        precondition(Set(identities).count == identities.count)
        precondition(tree.rows.filter { $0.depth == 0 }.count == 100)
        precondition(tree.rows.filter { $0.depth == 1 }.count == 20000)
        let revision = tree.revision
        tree.refresh()
        try await Task.sleep(for: .milliseconds(100))
        precondition(tree.revision == revision && tree.rows.map(\.id) == identities, "unchanged refresh rebuilt rows")
        tree.configure(context, directories: [context.root])
        precondition(tree.rows.count == 100 && tree.rows.allSatisfy { $0.depth == 0 })
        precondition(tree.revision > revision, "collapse did not invalidate native rows")
        tree.configure(context, directories: [context.root] + folders)
        try await until { tree.rows.map(\.id) == identities }
        let cached = tree.children
        tree.configure(.init(root: context.root, hidden: true, cwd: folders[0]), directories: [context.root] + folders)
        precondition(tree.children == cached && tree.rows.map(\.id) == identities, "same-root context refresh blanked cached rows")
        tree.stop()
        let bounded = ExplorerListings { path, _, _ in
            (0..<40_000).map { FileEntry(name: "item-\($0)", path: path + "/item-\($0)", isDir: false) }
        }
        bounded.configure(context, directories: [context.root])
        try await until { !bounded.rows.isEmpty }
        precondition(bounded.rows.count == 32_768 && bounded.children.values.reduce(0) { $0 + $1.count } <= 32_768 && bounded.notice.contains("truncated"), "publication and retained entries must be bounded with visible feedback")
        bounded.stop()
        let expanded = ExplorerListings { _, _, _ in [] }
        expanded.configure(context, directories: [context.root] + (0..<200).map { "/synthetic/expanded-\($0)" })
        precondition(expanded.notice.contains("126 expanded folders"), "expanded-folder overflow is explicit and recoverable")
        expanded.stop()
        print("Explorer listing checks passed: responsive actor, single flight, context/expansion fences, stop, Finder ordering")
    }
}
