import AppKit
import SwiftUI

@MainActor enum TitleRendering {
    static func run(_ window: NSWindow, output: URL) async throws {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_THREAD_MODE": "chat"], runner: TitleRenderingRunner(), feedsEnabled: false)
        defer { store.shutdown() }
        let title = "Improve search results and keyboard navigation across every conversation in the workspace"
        let units = [
            Unit(title_edit_supported: true, title: title, title_source: "local", name: "search-worker", runtime: "codex", activity: "working", session_id: "synthetic-search"),
            Unit(title: "Review release notes", title_source: "manual", name: "release-review", runtime: "claude", activity: "idle"),
            Unit(title: "Review release notes", title_source: "generated", name: "release-check", runtime: "codex", activity: "idle"),
            Unit(name: "legacy-worker", runtime: "claude", activity: "idle")
        ]
        store.inventory = [InventoryHost(id: "fixture", local: true)]
        store.frames["fixture"] = HostStatus(id: "fixture", label: "Synthetic workspace", reachable: true, units: units, history: [
            HistoryEntry(title: title, title_source: "local", id: "closed-search", name: "search-worker", runtime: "codex", session_id: "synthetic-earlier", closed: Date().timeIntervalSince1970 - 300),
            HistoryEntry(title: "Review release notes", title_source: "manual", id: "closed-review", name: "release-review", runtime: "claude", closed: Date().timeIntervalSince1970 - 600)
        ])
        store.connection = .connected; store.feedUp = true; store.lastSeen["fixture"] = Date()
        let shell = ShellState.shared
        let selection = shell.selection, page = shell.page, filter = shell.filterText
        defer { shell.selection = selection; shell.page = page; shell.filterText = filter }
        shell.filterText = ""
        for appearance in ["dark", "light"] {
            ThemeState.shared.choose("airship-" + appearance)
            store.openTerminal("fixture", "search-worker")
            await RenderingHarness.mount(RootView().environment(store))
            for (width, suffix) in [(1200.0, ""), (700.0, "-narrow")] {
                window.setContentSize(NSSize(width: width, height: 760))
                await RenderingHarness.settle(0.2)
                RenderingHarness.check(store.chat.failure == nil && !store.chat.history.items.isEmpty, "titled sidebar fixture has a readable conversation")
                try await ViewerRendering.snapshot(window, to: output.appendingPathComponent("titled-rows\(suffix)-\(appearance).png"))
            }
            window.setContentSize(NSSize(width: 1200, height: 760))
            await RenderingHarness.mount(UnitTextSheet(host: "fixture", unit: units[0], rename: true).environment(store))
            try await ViewerRendering.snapshot(window, to: output.appendingPathComponent("title-rename-\(appearance).png"))
            shell.activate(RowID.page(.history).key, store, focusTerminal: false)
            await RenderingHarness.mount(RootView().environment(store))
            window.setContentSize(NSSize(width: 1200, height: 760))
            await RenderingHarness.settle(0.2)
            try await ViewerRendering.snapshot(window, to: output.appendingPathComponent("title-history-\(appearance).png"))
            store.historySearch.query = "search"
            store.historySearch.searched = true
            store.historySearch.results = [
                HistoryHit(title: title, title_source: "local", host: "fixture", unit: "search-worker", session_id: "synthetic-earlier", event_id: "", snippet: title),
                HistoryHit(title: "Review search behavior", title_source: "manual", host: "fixture", unit: "search-review", session_id: "synthetic-review", event_id: "event-1", snippet: "Search results preserve the original conversation and matching message.")
            ]
            await RenderingHarness.mount(HistorySearchSheet(search: store.historySearch).environment(store))
            try await ViewerRendering.snapshot(window, to: output.appendingPathComponent("title-search-\(appearance).png"))
        }
        print("Title screenshots passed: 10 captures")
    }
}

@MainActor private final class TitleRenderingRunner: CLIRunner {
    nonisolated let path: String? = nil
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        guard args.first == "transcript" else { return .success() }
        return .success(.object(["session_id": .string("synthetic-search"), "events": .array([
            .object(["id": .string("request"), "kind": .string("user"), "text": .string("Improve search results and keyboard navigation across the workspace.")]),
            .object(["id": .string("reply"), "kind": .string("assistant"), "text": .string("Conversation titles now appear in the sidebar, history, and search. Stable identifiers keep each conversation connected.")])
        ])]))
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("Title rendering cannot spawn processes") }
}
