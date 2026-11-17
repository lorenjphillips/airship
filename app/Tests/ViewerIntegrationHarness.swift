import AppKit
import SwiftUI

struct ViewerIntegrationHarness {
    @MainActor static func main() async throws {
        var checks = 0
        func check(_ value: Bool, _ message: String) { checks += 1; precondition(value, message) }
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_THREAD_MODE": "chat"], feedsEnabled: false)
        store.inventory = [InventoryHost(id: "remote", ssh: "synthetic.invalid", local: false)]
        var unit = Unit(name: "reference", runtime: "codex", activity: "idle", session_id: "synthetic")
        unit.unit_id = "stable-unit"
        store.frames["remote"] = HostStatus(id: "remote", units: [unit])
        store.openTerminal("remote", "reference")
        store.activateViewer(store.terminal!)
        let original = store.terminal
        store.localHost = "remote"
        store.openViewer("/workspace/example.swift", pinned: true)
        store.viewer.focused = true
        ShellState.shared.mainWindowIsKey = true
        check(store.terminal == original, "opening file retains session identity")
        check(store.viewer.active?.location.local == false, "remote identity stays remote")
        for (key, code, flags) in [("f", UInt16(3), NSEvent.ModifierFlags.command), ("]", UInt16(30), NSEvent.ModifierFlags([.command, .shift])), ("\r", UInt16(36), NSEvent.ModifierFlags.command)] {
            if code == 36 { store.historyHit = HistoryHit(host: "remote", unit: "reference", session_id: "synthetic", event_id: "synthetic", snippet: "") }
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0, context: nil, characters: key, charactersIgnoringModifiers: key, isARepeat: false, keyCode: code)!
            check(ViewerCommands.route(event, store: store), "viewer owns command \(code)")
        }
        store.historyHit = nil
        check(store.chat.draft.isEmpty, "disabled viewer command never submits or changes draft")
        check(store.viewer.findOpen, "file find is scoped")
        check(!ShellActions.enabled(.pickWhere, store), "project picker cannot steal viewer focus")
        check(!ShellActions.enabled(.pickAgent, store), "agent picker cannot steal viewer focus")
        check(!ShellActions.enabled(.pickModel, store), "model picker cannot steal viewer focus")
        ShellActions.perform(.close, store)
        check(store.terminal == original && store.viewer.tabs.isEmpty, "viewer close cannot close session")
        store.viewer.reopen()
        check(store.viewer.filesVisible && store.viewer.active != nil, "last file reopens")
        let oldKey = store.viewer.key
        store.inventory = [InventoryHost(id: "remote", ssh: "replacement.invalid", local: false)]
        store.activateViewer(store.terminal!)
        check(store.viewer.key != oldKey && store.viewer.tabs.isEmpty, "host endpoint changes isolate restoration")
        for width in [440.0, 640.0] {
            for zoom in [1.0, 1.4] { check(ViewerWorkspaceView<EmptyView>.compact(width: width, zoom: zoom, previous: false), "compact at narrow actual width") }
        }
        check(ViewerWorkspaceView<EmptyView>.compact(width: 840, zoom: 1, previous: true), "compact hysteresis")
        check(!ViewerWorkspaceView<EmptyView>.compact(width: 840, zoom: 1, previous: false), "split hysteresis")
        check(ViewerFind.ranges("alpha beta ALPHA", query: "alpha").count == 2, "page find")
        store.viewer.suspend(); store.chat.close()
        print("Viewer integration: \(checks) checks passed")
    }
}
