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
                XCTAssertTrue(store.showsTerminal(store.terminal!))
                XCTAssertEqual(ShellState.shared.shownKey(store), row.key)
                XCTAssertEqual(store.terminalAttachment(store.terminal!).arguments, ["attach", pane.paneRef, "--host", host])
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

@MainActor private final class FakeTerminal: CachedTerminal {
    let attachment: TerminalAttachment
    var ended = false
    var closed = 0
    init(_ attachment: TerminalAttachment) { self.attachment = attachment }
    func close() { closed += 1 }
}

final class TerminalCacheTests: XCTestCase {
    private func attachment(_ name: String, launch: String = "launch-1") -> TerminalAttachment {
        var unit = Unit(name: name, role: "agent", runtime: "stub")
        unit.unit_id = "unit-" + name; unit.launch_id = launch
        return TerminalAttachment(target: TermTarget(host: "studio", target: name, title: name), unit: unit)
    }

    @MainActor func testSwitchingThreadsReusesTheSameSurfaceAndEvictsTheLeastRecent() {
        let cache = TerminalCache<FakeTerminal>(capacity: 2)
        var made = 0
        func open(_ name: String, launch: String = "launch-1") -> FakeTerminal {
            cache.terminal(for: attachment(name, launch: launch)) { made += 1; return FakeTerminal(attachment(name, launch: launch)) }
        }
        let a = open("a"), b = open("b")
        XCTAssertTrue(open("a") === a, "switching back is a cache hit, not a new attach")
        XCTAssertEqual(made, 2)
        let c = open("c")
        XCTAssertEqual(b.closed, 1, "the least recently shown surface is released")
        XCTAssertEqual(a.closed + c.closed, 0)
        XCTAssertEqual(Set(cache.keys), ["studio|a", "studio|c"])
        XCTAssertEqual(cache.keys.count, 2, "the cache never exceeds its capacity")
    }

    @MainActor func testRestartedOrEndedSurfacesAreReplacedAndEveryReleaseCloses() {
        let cache = TerminalCache<FakeTerminal>(capacity: 4)
        let first = cache.terminal(for: attachment("a")) { FakeTerminal(attachment("a")) }
        let restarted = cache.terminal(for: attachment("a", launch: "launch-2")) { FakeTerminal(attachment("a", launch: "launch-2")) }
        XCTAssertFalse(first === restarted)
        XCTAssertEqual(first.closed, 1)
        restarted.ended = true
        let reattached = cache.terminal(for: attachment("a", launch: "launch-2")) { FakeTerminal(attachment("a", launch: "launch-2")) }
        XCTAssertFalse(reattached === restarted)
        XCTAssertEqual(restarted.closed, 1)
        let other = cache.terminal(for: attachment("b")) { FakeTerminal(attachment("b")) }
        cache.release("studio|b")
        XCTAssertEqual(other.closed, 1)
        XCTAssertNil(cache.peek("studio|b"))
        cache.releaseAll()
        XCTAssertEqual(reattached.closed, 1)
        XCTAssertTrue(cache.keys.isEmpty)
    }

    func testReconnectBacksOffThenStopsAndForgivesAfterAHealthyAttach() {
        var policy = TerminalReconnect()
        XCTAssertEqual(TerminalReconnect.delays.compactMap { _ in policy.next(lifetime: 0.2) }, TerminalReconnect.delays)
        XCTAssertNil(policy.next(lifetime: 0.2), "an attach that keeps failing stops retrying and shows Reconnect")
        XCTAssertEqual(policy.next(lifetime: TerminalReconnect.settled), TerminalReconnect.delays[0], "a link that dropped after working reconnects again")
        policy.reset()
        XCTAssertEqual(policy.next(lifetime: 0), TerminalReconnect.delays[0])
    }

    @MainActor func testModeIsTerminalFirstPersistedPerThreadAndSurvivesRelaunch() throws {
        let suite = "airship-modes-\(UUID().uuidString)"
        let preferences = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { preferences.removePersistentDomain(forName: suite) }
        func store() -> AirshipStore {
            let store = AirshipStore(env: [:], runner: MockCLI(fixtures: nil), preferences: preferences)
            store.inventory = [InventoryHost(id: "studio", local: true)]
            store.frames["studio"] = HostStatus(id: "studio", units: [Unit(name: "worker", role: "agent", runtime: "stub", activity: "idle"), Unit(name: "other", role: "agent", runtime: "stub", activity: "idle"), Unit(name: "job", role: "lane", activity: "done")])
            return store
        }
        let first = store()
        defer { first.shutdown() }
        first.openTerminal("studio", "worker")
        let worker = try XCTUnwrap(first.terminal)
        XCTAssertFalse(first.showsTerminal(worker), "threads open in chat")
        first.terminalModes[worker.id] = true
        let generation = first.termGeneration
        first.visibility(false); first.visibility(true, locked: true); first.visibility(true)
        first.terminalModes[worker.id] = false; first.terminalModes[worker.id] = true
        XCTAssertEqual(first.termGeneration, generation, "hide, lock and mode toggles never rebuild the terminal")
        let job = TermTarget(host: "studio", target: "job", title: "job")
        first.terminalModes[job.id] = true
        XCTAssertTrue(first.showsTerminal(job), "a finished lane opens its terminal once that is chosen")
        let second = store()
        defer { second.shutdown() }
        XCTAssertTrue(second.showsTerminal(worker), "the choice is remembered per thread")
        XCTAssertFalse(second.showsTerminal(TermTarget(host: "studio", target: "other", title: "other")))
        XCTAssertFalse(second.movesEnabled, "Move stays off until it is switched on")
        XCTAssertFalse(ShellActions.enabled(.move, second))
    }
}
