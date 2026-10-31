import Foundation

@MainActor private final class FolderRunner: CLIRunner {
    nonisolated let path: String? = nil
    var calls: [[String]] = []
    var pending: [String: CheckedContinuation<Envelope, Never>] = [:]
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        return await withCheckedContinuation { pending[host ?? "local"] = $0 }
    }
    func finish(_ host: String, path: String, entries: [String] = [], cursor: String? = nil) {
        let rows: [JSONValue] = entries.map { .object(["name": .string($0), "path": .string(path + "/" + $0), "repository": .bool(false), "symlink": .bool(false)]) }
        pending.removeValue(forKey: host)?.resume(returning: .success(.object([
            "host": .string(host), "home": .string("/fixture/accounts/destination-user"), "path": .string(path),
            "parent": .string("/fixture/accounts"), "entries": .array(rows), "next_cursor": cursor.map(JSONValue.string) ?? .null
        ])))
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("No detached jobs") }
}

@main struct ProjectFoldersHarness {
    @MainActor static func main() async {
        var checks = 0
        func check(_ value: @autoclosure () -> Bool, _ message: String) { precondition(value(), message); checks += 1 }
        let inventory = [InventoryHost(id: "studio", local: true), InventoryHost(id: "box-a", local: false)]
        check(ProjectFolderPath.local("studio", inventory: inventory), "Native panel allowed on inventory local host")
        check(!ProjectFolderPath.local("box-a", inventory: inventory), "Remote host cannot use native panel")
        check(!ProjectFolderPath.local("unregistered", inventory: inventory), "Unknown host cannot use native panel")
        check(ProjectFolderPath.normalized("~/project/../work/") == "~/work", "Normalization never expands destination home")
        check(ProjectFolderPath.label("/fixture/accounts/source-user/work", home: "/fixture/accounts/destination-user") == "/fixture/accounts/source-user/work", "Source home never abbreviates against destination")
        let runner = FolderRunner(), model = ProjectFolders()
        let first = Task { await model.browse(host: "studio", path: "", runner: runner) }
        while runner.pending["studio"] == nil { await Task.yield() }
        check(runner.calls[0].contains("~"), "Empty chooser path sends home token")
        let second = Task { await model.browse(host: "box-a", path: "~/Projects", runner: runner) }
        while runner.pending["box-a"] == nil { await Task.yield() }
        check(model.page == nil && model.host == "box-a", "Host change immediately clears old listing")
        runner.finish("box-a", path: "/fixture/accounts/destination-user/Projects", entries: ["alpha"], cursor: "page-2")
        await second.value
        runner.finish("studio", path: "/fixture/accounts/source-user")
        await first.value
        check(model.page?.path == "/fixture/accounts/destination-user/Projects", "Late source response cannot replace destination")
        check(model.page?.entries.count == 1 && model.page?.next_cursor == "page-2", "Directory page and cursor retained")
        let more = Task { await model.browse(host: "box-a", path: model.page!.path, runner: runner, more: true) }
        while runner.pending["box-a"] == nil { await Task.yield() }
        check(runner.calls.last?.contains("page-2") == true, "Next page uses host cursor")
        runner.finish("box-a", path: "/fixture/accounts/destination-user/Projects", entries: ["alpha", "beta"])
        await more.value
        check(model.page?.entries.map(\.name) == ["alpha", "beta"], "Pages append without duplicate directories")
        let missing = Task { await model.browse(host: "box-a", path: "~/gone", runner: runner) }
        while runner.pending["box-a"] == nil { await Task.yield() }
        runner.pending.removeValue(forKey: "box-a")?.resume(returning: .local("invalid_value", "Folder missing", hint: "Choose Home"))
        await missing.value
        check(model.page == nil && model.failure?.error?.hint == "Choose Home", "Missing path clears selectable state and retains remedy")
        let abandoned = Task { await model.browse(host: "box-a", path: "~", runner: runner) }
        while runner.pending["box-a"] == nil { await Task.yield() }
        model.invalidate()
        runner.finish("box-a", path: "/fixture/accounts/destination-user")
        await abandoned.value
        check(model.page == nil && !model.loading, "Closing picker invalidates late replies")
        let before = runner.calls.count
        await model.browse(host: "studio", path: "~", runner: runner, mock: true)
        check(runner.calls.count == before && model.page?.path == "/fixture/accounts/source-user", "Synthetic browsing never reads real folders")
        check(runner.calls.allSatisfy { $0.first == "folders" }, "Browsing never starts, clones, or submits")
        print("Project folders harness: \(checks) checks passed")
    }
}
