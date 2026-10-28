import XCTest
@testable import Airship

private final class UnitActionCLI: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    var replies: [Envelope]
    private let lock = NSLock()
    private var recorded: [[String]] = []
    var calls: [[String]] { lock.withLock { recorded } }
    init(_ replies: [Envelope]) { self.replies = replies }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        lock.withLock {
            recorded.append(CLIArgs.full(args, host: host))
            return replies.isEmpty ? .success() : replies.removeFirst()
        }
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { .success() }
}

final class UnitActionTests: XCTestCase {
    @MainActor func testStopImmediatelyAndUndoOnceOnOriginalHost() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = UnitActionCLI([.success()]); s.cli = cli
        await UnitActions.run("box-a", Unit(name: "worker"), s, closing: false)
        XCTAssertEqual(cli.calls, [CLIArgs.full(["stop", "worker"], host: "box-a")])
        XCTAssertEqual(s.toast?.undoLabel, "Restart")
        XCTAssertNotNil(s.toast?.undo)
        ShellActions.perform(.undoAction, s)
        ShellActions.perform(.undoAction, s)
        for _ in 0..<100 where cli.calls.count < 2 { await Task.yield() }
        XCTAssertEqual(cli.calls, [CLIArgs.full(["stop", "worker"], host: "box-a"), CLIArgs.full(["restart", "worker"], host: "box-a")])
        s.shutdown()
    }
    @MainActor func testCloseUsesReturnedArchiveIDAndClosesDetail() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = UnitActionCLI([.success(.object(["history": .object(["id": .string("h-archive")])]))]); s.cli = cli
        s.openTerminal("box-a", "worker")
        await UnitActions.run("box-a", Unit(name: "worker"), s, closing: true)
        XCTAssertEqual(cli.calls.first, CLIArgs.full(["close", "worker"], host: "box-a"))
        XCTAssertNil(s.terminal)
        XCTAssertEqual(s.toast?.undoLabel, "Bring back")
        ShellActions.perform(.undoAction, s)
        for _ in 0..<100 where cli.calls.count < 2 { await Task.yield() }
        XCTAssertEqual(cli.calls.last, CLIArgs.full(["history", "resume", "h-archive"], host: "box-a"))
        s.shutdown()
    }
    @MainActor func testFailureKeepsRecoveryAndNeverOffersUndo() async {
        for closing in [false, true] {
            let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
            s.cli = UnitActionCLI([.local("unreachable", "Machine unreachable", hint: "Reconnect and retry")])
            await UnitActions.run("box-a", Unit(name: "worker"), s, closing: closing)
            XCTAssertEqual(s.toast?.message, "Machine unreachable")
            XCTAssertEqual(s.toast?.hint, "Reconnect and retry")
            XCTAssertTrue(s.toast?.command?.contains(closing ? "close" : "stop") == true)
            XCTAssertNil(s.toast?.undo)
            s.shutdown()
        }
    }
    @MainActor func testUndoOnlyExistsWhileItsToastIsVisible() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        var undos = 0
        s.toast = Toast(message: "Stopped", error: false, undo: { undos += 1 })
        s.toast = nil
        ShellActions.perform(.undoAction, s)
        XCTAssertEqual(undos, 0)
        s.toast = Toast(message: "Stopped", error: false, undo: { undos += 1 })
        s.setToast(Toast(message: "Another action", error: false))
        ShellActions.perform(.undoAction, s)
        XCTAssertEqual(undos, 0)
        s.shutdown()
    }
    @MainActor func testUnitUndoTakesPriorityOverComposerAndTerminal() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let state = ShellState.shared
        let field = state.fieldFocused, terminal = state.terminalFocused, explorer = state.explorerFocused
        defer { state.fieldFocused = field; state.terminalFocused = terminal; state.explorerFocused = explorer }
        s.toast = Toast(message: "Stopped", error: false, undo: {}, undoLabel: "Restart", undoTakesFocus: true)
        state.fieldFocused = true
        XCTAssertTrue(ShellActions.enabled(.undoAction, s))
        state.terminalFocused = true
        XCTAssertTrue(ShellActions.enabled(.undoAction, s))
        s.toast = nil
        XCTAssertFalse(ShellActions.enabled(.undoAction, s))
        s.shutdown()
    }
    @MainActor func testTerminalModeWithoutResponderDoesNotRunScopedStopOrClose() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let state = ShellState.shared
        let selection = state.selection, field = state.fieldFocused, terminal = state.terminalFocused, key = state.mainWindowIsKey
        defer { state.selection = selection; state.fieldFocused = field; state.terminalFocused = terminal; state.mainWindowIsKey = key }
        s.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "worker")])
        s.openTerminal("box-a", "worker")
        state.selection = .unit(host: "box-a", name: "worker")
        state.fieldFocused = false; state.terminalFocused = false; state.mainWindowIsKey = true
        s.terminalModes[s.terminal!.id] = true
        XCTAssertFalse(ShellActions.enabled(.stop, s))
        XCTAssertFalse(ShellActions.enabled(.closeToHistory, s))
        s.shutdown()
    }
    @MainActor func testToastExpirationRemovesUndo() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        s.setToast(Toast(message: "Stopped", error: false, undo: {}), duration: 0.01)
        try? await Task.sleep(for: .milliseconds(50))
        XCTAssertNil(s.toast)
        s.shutdown()
    }
    @MainActor func testFailedRestoreRetainsHintAndCopyableCommand() async {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let cli = UnitActionCLI([.success(), .local("unreachable", "Machine unreachable", hint: "Reconnect")]); s.cli = cli
        await UnitActions.run("box-a", Unit(name: "worker"), s, closing: false)
        ShellActions.perform(.undoAction, s)
        for _ in 0..<100 where s.toast == nil { await Task.yield() }
        XCTAssertEqual(s.toast?.hint, "Reconnect")
        XCTAssertTrue(s.toast?.command?.contains("restart worker") == true)
        XCTAssertNil(s.toast?.undo)
        s.shutdown()
    }
    @MainActor func testPaletteStopAndCloseRunOnFirstActivation() async {
        let state = ShellState.shared
        let hosts = state.collapsedHosts, parents = state.collapsedParents
        defer { state.collapsedHosts = hosts; state.collapsedParents = parents }
        state.collapsedHosts = []; state.collapsedParents = []
        for closing in [false, true] {
            let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
            let cli = UnitActionCLI([.success()]); s.cli = cli
            s.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "worker")])
            s.inventory = [InventoryHost(id: "box-a")]
            s.paletteQuery = closing ? "Close to history" : "Stop"
            let rows = Palette.results(s)
            guard let index = rows.firstIndex(where: { $0.id == "\(closing ? "close" : "stop")-box-a:worker" }) else { XCTFail("Missing action"); continue }
            XCTAssertEqual(rows[index].key, Shortcuts.key(closing ? .closeToHistory : .stop))
            s.paletteIndex = index; Palette.run(s)
            for _ in 0..<100 where cli.calls.isEmpty { await Task.yield() }
            XCTAssertEqual(cli.calls.first, CLIArgs.full([closing ? "close" : "stop", "worker"], host: "box-a"))
            s.shutdown()
        }
    }
}
