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
        // The actor can execute a heartbeat while filesystem work is deliberately blocked.
        var heartbeat = false
        Task { @MainActor in heartbeat = true }
        try await until { heartbeat }
        for _ in 0..<100 { loader.refresh() }
        precondition(slow.count == 1, "polls overlapped")
        // Change each part of the context while a scan is blocked. Only the final request survives.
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
        // Collapse/reexpand during the directory scan: the old expansion must not publish.
        loader.configure(current, directories: [current.root])
        loader.configure(current, directories: [current.root, "/synthetic/dir"])
        for _ in 0..<100 { loader.refresh() }
        slow.gate.signal()
        try await until { slow.count == 4 }
        precondition(loader.children["/synthetic/dir"] == nil, "collapsed expansion result was applied")
        slow.gate.signal()
        try await until { loader.children["/synthetic/dir"]?.first?.name == "scan4" }
        // A coalesced root poll may already be running. Closing cancels queued work and publication.
        loader.refresh()
        try await until { slow.count == 5 }
        let beforeStop = loader.children
        loader.stop()
        slow.gate.signal()
        try await Task.sleep(nanoseconds: 50_000_000)
        precondition(slow.count == 5 && loader.children == beforeStop, "stop published or started work")

        // Reopen before a canceled scan returns, even with identical context: its token is obsolete.
        loader.configure(current, directories: [current.root])
        try await until { slow.count == 6 }
        loader.stop()
        loader.configure(current, directories: [current.root])
        precondition(slow.count == 6)
        slow.gate.signal()
        try await until { slow.count == 7 }
        precondition(loader.children.isEmpty, "closed inspector result survived reopening")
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
        let entries = await Task.detached {
            FileEntry.list(root.path, hidden: false, keep: root.appendingPathComponent(".hidden/inner").path)
        }.value
        precondition(entries.map(\.name) == [".hidden", "b-dir", "a.txt"])
        print("Explorer listing checks passed: responsive actor, single flight, context/expansion fences, stop, Finder ordering")
    }
}
