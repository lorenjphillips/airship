import XCTest
@testable import Airship

final class PaneSelectionTests: XCTestCase {
    @MainActor private func store() -> AirshipStore {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        store.inventory = [InventoryHost(id: "studio", local: true), InventoryHost(id: "box-a")]
        for host in store.hosts {
            store.frames[host] = HostStatus(id: host, units: [Unit(name: "agent", role: "agent", runtime: "stub")], other: [
                OtherPane(id: "default:%0", server: "default", session: "scratch", pane_id: "%0", command: "zsh", activity: "shell"),
                OtherPane(id: "default:%1", server: "default", session: "build", pane_id: "%1", runtime: "stub", activity: "working"),
                OtherPane(id: "default:%2", server: "default", session: "review", pane_id: "%2", runtime: "stub", activity: "needs_you")
            ])
        }
        ShellState.shared.openPanes = Set(store.hosts)
        return store
    }

    @MainActor private func reset() {
        let shell = ShellState.shared
        shell.panel.id = nil; shell.panel.order = []; shell.panel.scrollers = [:]
        shell.collapsedHosts = []; shell.expandedParents = []; shell.openPanes = []
        shell.filterText = ""; shell.fieldFocused = false; shell.terminalFocused = false
    }

    @MainActor func testOneSelectionOpensEveryLocalAndRemotePane() {
        reset(); defer { reset() }
        let store = store()
        for host in store.hosts {
            for pane in store.frames[host]?.other ?? [] {
                let row = RowID.pane(host: host, ref: pane.paneRef)
                XCTAssertEqual(RowID(key: row.key), row)
                ShellState.shared.activate(row.key, store, focusTerminal: true)
                XCTAssertTrue(ShellState.shared.terminalAutofocus)
                XCTAssertEqual(ShellState.shared.selection, row)
                XCTAssertEqual(store.terminal?.host, host)
                XCTAssertEqual(store.terminal?.target, pane.paneRef)
                XCTAssertEqual(store.terminalModes[store.terminal!.id], true)
                XCTAssertEqual(ShellState.shared.shownKey(store), row.key)
                XCTAssertEqual(CLIArgs.full(AttachPlan.arguments(for: store.terminal!), host: host), ["attach", pane.paneRef, "--dry-run", "--host", host, "--json"])
            }
        }
    }

    @MainActor func testSelectingAnAlreadyOpenPaneRestoresTerminalAfterChatToggle() {
        reset(); defer { reset() }
        let store = store(), row = RowID.pane(host: "box-a", ref: "default:%0")
        ShellState.shared.activate(row.key, store, focusTerminal: false)
        ShellActions.perform(.chatMode, store)
        XCTAssertEqual(store.terminalModes["box-a|default:%0"], true)
        store.terminalModes["box-a|default:%0"] = false
        ShellState.shared.activate(row.key, store, focusTerminal: false)
        XCTAssertEqual(store.terminalModes["box-a|default:%0"], true)
        XCTAssertFalse(ShellActions.enabled(.chatMode, store))
        XCTAssertFalse(ShellActions.enabled(.focusComposer, store))
    }

    @MainActor func testArrowOrderMatchesHostRowsAndReturnAttaches() {
        reset(); defer { reset() }
        let store = store(), shell = ShellState.shared
        let expected = store.hosts.flatMap { host in
            [RowID.unit(host: host, name: "agent").key] + (store.frames[host]?.other ?? []).map { RowID.pane(host: host, ref: $0.paneRef).key }
        }
        shell.panel.order = SidebarTree.order(store)
        XCTAssertEqual(shell.panel.order, expected)
        for key in expected {
            ShellActions.perform(.selectDown, store)
            XCTAssertEqual(shell.panel.id, key)
            XCTAssertEqual(shell.shownKey(store), key)
            XCTAssertFalse(shell.terminalAutofocus)
            ShellActions.perform(.openTerminal, store)
            XCTAssertEqual(store.terminalModes[store.terminal!.id], true)
            XCTAssertTrue(shell.terminalAutofocus)
        }
        ShellActions.perform(.selectUp, store)
        XCTAssertEqual(shell.panel.id, expected[expected.count - 2])
    }

    @MainActor func testOpeningPaneWithoutFeedRowIgnoresSavedChatMode() {
        reset(); defer { reset() }
        let store = store()
        store.frames["box-a"]?.other = []
        store.terminalModes["box-a|default:%0"] = false
        store.openTerminal("box-a", "default:%0")
        XCTAssertTrue(store.terminal!.isPane)
        XCTAssertEqual(store.terminalModes[store.terminal!.id], true)
        ShellActions.perform(.focusComposer, store)
        ShellActions.perform(.chatMode, store)
        XCTAssertEqual(store.terminalModes[store.terminal!.id], true)
        XCTAssertFalse(ShellActions.chatLive(store))
    }

    @MainActor func testKeyboardOrderRespectsDisclosureAndFilter() {
        reset(); defer { reset() }
        let store = store(), shell = ShellState.shared
        shell.openPanes.remove("studio")
        shell.collapsedHosts.insert("box-a")
        XCTAssertEqual(SidebarTree.order(store), [RowID.unit(host: "studio", name: "agent").key])
        shell.filterText = "scratch"
        XCTAssertEqual(SidebarTree.order(store), ["pane:studio:default:%0", "pane:box-a:default:%0"])
    }

    func testPaneStatusLabels() {
        XCTAssertEqual(OtherPane(activity: "shell").statusLabel, "Idle shell")
        XCTAssertEqual(OtherPane(runtime: "stub", activity: "working").statusLabel, "Running agent")
        XCTAssertEqual(OtherPane(runtime: "stub", activity: "needs_you").statusLabel, "Waiting for input")
        XCTAssertEqual(OtherPane(runtime: "stub", activity: "idle", blocked: Blocked(kind: "permission")).statusLabel, "Waiting for input")
        XCTAssertEqual(OtherPane(activity: "running").statusLabel, "Running")
        XCTAssertEqual(OtherPane(activity: "future").statusLabel, "Unknown")
    }

    @MainActor func testSelectionSurvivesReorderedMissingAndRestoredFeedPanes() {
        reset(); defer { reset() }
        let store = store(), shell = ShellState.shared
        let row = RowID.pane(host: "box-a", ref: "default:%1")
        shell.activate(row.key, store, focusTerminal: false)
        let target = store.terminal
        var frame = store.frames["box-a"]!
        frame.other = frame.other?.reversed()
        store.apply(.host(id: "box-a", status: frame, ts: nil))
        let restored = frame
        frame.other = []
        store.apply(.host(id: "box-a", status: frame, ts: nil))
        XCTAssertEqual(store.terminal, target)
        XCTAssertEqual(shell.shownKey(store), row.key)
        shell.activate(nil, store, focusTerminal: false)
        XCTAssertEqual(shell.selection, row)
        store.apply(.host(id: "box-a", status: restored, ts: nil))
        XCTAssertEqual(shell.shownKey(store), row.key)
        XCTAssertEqual(store.terminalModes[target!.id], true)
    }
}
