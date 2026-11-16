import XCTest
@testable import Airship

/// The keyboard table's contract (docs/design/system.md §8.1 rule 6 and §8.4): one key per action within a
/// scope, nothing macOS owns, text-editing keys only where the router gates them on the first responder, and
/// every menu entry drawn from the table.
final class ShellShortcutTests: XCTestCase {
    @MainActor func testUnitStepsRevealTheDisplayedChildBeforeMoving() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], feedsEnabled: false)
        let shell = ShellState.shared
        let selected = shell.panel.id, collapsed = shell.collapsedHosts, expanded = shell.expandedParents
        let filter = shell.filterText, autofocus = shell.terminalAutofocus
        defer {
            store.shutdown(); shell.panel.id = selected; shell.collapsedHosts = collapsed; shell.expandedParents = expanded
            shell.filterText = filter; shell.terminalAutofocus = autofocus
        }
        shell.collapsedHosts = []; shell.expandedParents = []; shell.filterText = ""
        store.frames["box-a"] = HostStatus(id: "box-a", units: [
            Unit(name: "planner", role: "orchestrator"), Unit(name: "build-auth", role: "lane", parent: "planner"),
            Unit(name: "review", role: "lane", parent: "planner"), Unit(name: "docs", role: "agent")])
        store.frames["box-b"] = HostStatus(id: "box-b", units: [Unit(name: "cache", role: "agent")])
        shell.activate(RowID.unit(host: "box-a", name: "build-auth").key, store, focusTerminal: false)
        XCTAssertFalse(ShellActions.visualUnits(store).contains { $0.1.displayName == "build-auth" })
        for _ in 0..<4 {
            ShellActions.perform(.nextUnit, store)
            XCTAssertEqual(store.terminal?.target, "review")
            ShellActions.perform(.previousUnit, store)
            XCTAssertEqual(store.terminal?.target, "build-auth")
        }
        XCTAssertEqual(shell.expandedParents, ["box-a:planner"])
        shell.collapsedHosts.insert("box-a")
        ShellActions.perform(.nextUnit, store)
        XCTAssertEqual(store.terminal?.target, "review"); XCTAssertFalse(shell.collapsedHosts.contains("box-a"))
    }

    @MainActor func testRapidUnitStepsUseTheDisplayedRow() {
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"], feedsEnabled: false)
        let shell = ShellState.shared
        let selected = shell.panel.id, collapsed = shell.collapsedHosts, expanded = shell.expandedParents
        let filter = shell.filterText, focused = shell.terminalFocused, autofocus = shell.terminalAutofocus
        defer {
            store.shutdown(); shell.panel.id = selected; shell.collapsedHosts = collapsed; shell.expandedParents = expanded
            shell.filterText = filter; shell.terminalFocused = focused; shell.terminalAutofocus = autofocus
        }
        shell.collapsedHosts = []; shell.expandedParents = []; shell.filterText = ""
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "first"), Unit(name: "middle"), Unit(name: "last")])
        store.frames["box-b"] = HostStatus(id: "box-b", units: [Unit(name: "first")])
        let rows = ShellActions.visualUnits(store).map { RowID.unit(host: $0.0, name: $0.1.displayName).key }
        XCTAssertEqual(rows.count, 4)
        for focus in [false, true] {
            shell.terminalFocused = focus
            shell.activate(rows[1], store, focusTerminal: focus)
            for _ in 0..<4 {
                ShellActions.perform(.nextUnit, store)
                XCTAssertEqual(shell.shownKey(store), rows[2]); XCTAssertEqual(shell.panel.id, rows[2])
                ShellActions.perform(.previousUnit, store)
                XCTAssertEqual(shell.shownKey(store), rows[1]); XCTAssertEqual(shell.panel.id, rows[1])
            }
            ShellActions.perform(.nextUnit, store)
            shell.panel.id = rows[0]
            XCTAssertEqual(shell.shownKey(store), rows[2])
            ShellActions.perform(.previousUnit, store)
            XCTAssertEqual(shell.shownKey(store), rows[1]); XCTAssertEqual(shell.panel.id, rows[1])
            XCTAssertEqual(shell.terminalAutofocus, focus)
        }
        shell.activate(rows[0], store, focusTerminal: false)
        ShellActions.perform(.previousUnit, store)
        XCTAssertEqual(shell.shownKey(store), rows[3])
        ShellActions.perform(.nextUnit, store)
        XCTAssertEqual(shell.shownKey(store), rows[0])
        ShellActions.perform(.unitN, store, n: 2)
        XCTAssertEqual(shell.shownKey(store), rows[1])
    }

    private var bound: [Shortcut] { Shortcuts.all.filter { !$0.system && !$0.reference && $0.chord != nil } }

    func testEveryActionAppearsOnce() {
        let ids = Shortcuts.all.map(\.id)
        XCTAssertEqual(Set(ids).count, ids.count, "duplicate shortcut ids")
        for id in ShortcutID.allCases { XCTAssertTrue(ids.contains(id), "\(id) missing from the table") }
    }

    func testNoTwoActionsShareAKeyInOneScope() {
        for scope in ShortcutScope.allCases {
            var seen: [Chord: ShortcutID] = [:]
            for sc in bound where sc.scope == scope {
                for chord in sc.chord!.expanded {
                    if let other = seen[chord] { XCTFail("\(scope): \(sc.id) and \(other) both use \(chord)") }
                    seen[chord] = sc.id
                }
            }
        }
        // Global chords are live whenever the list is, so they may not reuse a list, needs-you or terminal chord.
        let global = Set(bound.filter { $0.scope == .global }.flatMap { $0.chord!.expanded })
        for sc in bound where [.chat, .list, .rows, .needsYou, .terminal, .explorer].contains(sc.scope) {
            for chord in sc.chord!.expanded { XCTAssertFalse(global.contains(chord), "\(sc.id) (\(sc.scope)) collides with a global \(chord)") }
        }
    }

    func testNothingReservedBySystemIsBound() {
        for sc in bound { for c in sc.chord!.expanded { XCTAssertFalse(Shortcuts.reservedSystem.contains(c), "\(sc.id) binds \(c), which macOS owns") } }
        for sc in Shortcuts.all where sc.system { XCTAssertTrue(Shortcuts.reservedSystem.contains(sc.chord!), "system entry \(sc.id) should be in the reserved set") }
    }

    func testTextEditingKeysAreNeverGlobal() {
        for sc in bound where Shortcuts.textEditing.contains(sc.chord!) || sc.menuChord.map(Shortcuts.textEditing.contains) == true {
            XCTAssertNotEqual(sc.scope, .global, "\(sc.id) binds \(sc.chord!) globally; text editing owns it")
            XCTAssertFalse(sc.scope == .list && sc.bindsInMenu && !sc.menuEquivalent!.mods.contains(.command), "\(sc.id): a non-⌘ text key must not be a menu equivalent")
        }
        XCTAssertFalse(bound.contains { $0.chord == Chord("1–9", .control) }, "⌃1–9 was dropped for Mission Control")
        XCTAssertFalse(bound.contains { $0.chord == Chord("↑", .option) || $0.chord == Chord("↓", .option) }, "⌥↑↓ belong to paragraph movement")
    }

    func testEveryAppChordCarriesCommandUnlessRouterOnly() {
        for sc in bound where sc.bindsInMenu { XCTAssertTrue(sc.menuEquivalent!.mods.contains(.command), "\(sc.id) is a menu equivalent without ⌘") }
        // A menu chord stands in only for a list key that carries no ⌘ (Space, ⏎), and is itself a ⌘ chord.
        for sc in bound where sc.menuChord != nil {
            XCTAssertFalse(sc.chord!.mods.contains(.command), "\(sc.id) has a menu chord although its own chord already carries ⌘")
            XCTAssertTrue(sc.alternates.contains(sc.menuChord!.description), "\(sc.id): the ⌘/ reference must list the menu chord")
        }
    }

    func testChordDisplayAndMatching() {
        XCTAssertEqual(Chord("N", [.option, .shift, .command]).description, "⌥⇧⌘N")
        XCTAssertEqual(Chord("⏎").description, "⌘⏎")
        XCTAssertEqual(Chord("1–7", [.option, .command]).description, "⌥⌘1–7")
        XCTAssertEqual(Chord("1–7", [.option, .command]).expanded.count, 7)
        XCTAssertNil(Chord("1–9").keyEquivalent)
        XCTAssertNotNil(Chord("⌫").keyEquivalent)
        XCTAssertEqual(Shortcuts.key(.pickAgent), "⌃⌘A")
        XCTAssertEqual(Shortcuts.key(.pickWhere), "⌘P")
        XCTAssertEqual(Shortcuts.help("Reconnect", .reconnect), "Reconnect  ⌘R")
        XCTAssertNil(Shortcuts.key(.removeHost))
    }

    /// Menu key equivalents are unique across every menu, including the ones AppKit adds (§8.4 audit).
    func testNoDuplicateMenuKeyEquivalents() {
        // What the standard Edit, Window and View menus bind on their own.
        let system: [Chord: String] = [Chord("Z"): "Edit › Undo", Chord("Z", [.shift, .command]): "Edit › Redo", Chord("X"): "Edit › Cut", Chord("C"): "Edit › Copy", Chord("V"): "Edit › Paste",
                                       Chord("V", [.option, .shift, .command]): "Edit › Paste and Match Style", Chord("A"): "Edit › Select All", Chord(";"): "Edit › Spelling", Chord(":", [.shift, .command]): "Edit › Spelling…",
                                       Chord("␣", [.control, .command]): "Edit › Emoji", Chord("M"): "Window › Minimize", Chord("F", [.control, .command]): "View › Enter Full Screen", Chord("T", [.option, .command]): "View › Show Toolbar"]
        var seen = system
        for sc in bound where sc.bindsInMenu && sc.menu != .none && !sc.menuEquivalent!.isDigitRange {
            if let other = seen[sc.menuEquivalent!] { XCTFail("\(sc.id) binds \(sc.menuEquivalent!) in the menu bar, already \(other)") }
            seen[sc.menuEquivalent!] = sc.id.rawValue
        }
        // Digit ranges in the Go and View menus: ⌘1–9, ⌥⌘1–7 and ⌃⌘1–3 never overlap each other or a bound chord.
        var digits: [Chord: ShortcutID] = [:]
        for sc in bound where sc.bindsInMenu && sc.menuEquivalent!.isDigitRange {
            for c in sc.menuEquivalent!.expanded {
                XCTAssertNil(seen[c], "\(sc.id) expands onto \(c)")
                if let other = digits[c] { XCTFail("\(sc.id) and \(other) both expand onto \(c)") }
                digits[c] = sc.id
            }
        }
    }

    /// The resolutions of the conflict audit (§8.4) stay resolved.
    func testConflictAuditResolutions() {
        XCTAssertEqual(Shortcuts.key(.copyCommand), "⇧⌘C", "⌥⌘C is Copy Style")
        XCTAssertEqual(KeyCap.copyCommand, Shortcuts.key(.copyCommand), "the design system's Copy caps follow the table")
        XCTAssertEqual(Shortcuts.key(.toggleTerminal), "⌃⌘T", "⌥⌘T is Show/Hide Toolbar")
        XCTAssertEqual(Shortcuts.key(.toggleExplorer), "⇧⌘E", "⌘E is Use Selection for Find")
        XCTAssertEqual(Shortcuts.key(.settings), "⌘,")
        XCTAssertEqual(Shortcuts.find(.settings).scope, .global, "⌘, routes even while the terminal has the keyboard")
        XCTAssertEqual(Shortcuts.key(.quit), "⌘Q")
        XCTAssertEqual(Shortcuts.key(.nextDecision), "⌥⌘J", "⌘J is Jump to Selection")
        XCTAssertEqual(Shortcuts.key(.previousDecision), "⌥⇧⌘J")
        XCTAssertFalse(Shortcuts.find(.accept).bindsInMenu, "Accept shares ⌘⏎ with Send Message; the router scopes it")
        XCTAssertFalse(Shortcuts.find(.copyName).bindsInMenu, "Edit › Copy owns ⌘C in the menu bar")
        XCTAssertFalse(Shortcuts.find(.undoAction).bindsInMenu, "Edit › Undo is one item that dispatches by focus")
        XCTAssertEqual(Shortcuts.key(.filter), "⌘F")
        XCTAssertEqual(Shortcuts.key(.undoAction), "⌘Z")
        XCTAssertTrue(Shortcuts.textEditing.contains(Chord("J")) && Shortcuts.textEditing.contains(Chord("C", [.option, .command])))
        XCTAssertTrue(Shortcuts.reservedSystem.contains(Chord("T", [.option, .command])))
        // ⌘. is Cancel everywhere on macOS: reserved, and Stop moved to ⌃⌘. (round 2).
        XCTAssertTrue(Shortcuts.reservedSystem.contains(Chord(".")), "⌘. is the system's Cancel")
        XCTAssertEqual(Shortcuts.key(.stop), "⌃⌘.")
        XCTAssertEqual(Shortcuts.cancelChord, Chord("."))
        XCTAssertTrue(Shortcuts.find(.escape).alternates.contains("⌘.") && Shortcuts.find(.sheetCancel).alternates.contains("⌘."))
        // Details and Open Terminal keep their list keys and gain ⌘ menu equivalents, so every Unit item shows a chord.
        XCTAssertEqual(Shortcuts.find(.details).menuEquivalent, Chord("I"))
        XCTAssertEqual(Shortcuts.find(.openTerminal).menuEquivalent, Chord("O"))
        XCTAssertTrue(Shortcuts.find(.details).bindsInMenu && Shortcuts.find(.openTerminal).bindsInMenu)
        for sc in Shortcuts.menu(.unit) { XCTAssertTrue(sc.bindsInMenu || sc.id == .copyName, "\(sc.id): every Unit menu item shows a chord") }
        XCTAssertEqual(Shortcuts.key(.tour), "⌘T")
        XCTAssertEqual(Shortcuts.find(.appearance).chord?.digitRange, 1...Appearance.allCases.count)
        XCTAssertEqual(Shortcuts.key(.sheetCopyReport), "⌥⇧⌘C", "⇧⌘C stays with the rows' Copy fix inside the Doctor sheet")
        XCTAssertEqual(Shortcuts.key(.moveAnotherHost), Shortcuts.key(.move), "another host for a rolled-back move is a move")
        // Digit ranges derive from the real counts.
        XCTAssertEqual(Shortcuts.find(.settingsPane).chord?.digitRange, 1...SettingsView.panes.count)
        XCTAssertEqual(Shortcuts.find(.sheetSegment).chord?.digitRange, 1...ASegmentedLimit.max)
        XCTAssertEqual(SettingsView.panes.count, 7)
    }

    /// Every user-facing action has a key (§8.1 rule 6), except the ones the spec leaves to menus by design.
    func testEveryActionHasAKeyUnlessByDesign() {
        for sc in Shortcuts.all where !sc.reference {
            if sc.chord == nil { XCTAssertFalse(sc.noKeyReason?.isEmpty ?? true, "\(sc.id) must explain its intentional lack of a key") }
            else { XCTAssertNil(sc.noKeyReason, "\(sc.id) has a key and needs no exception") }
        }
    }

    func testEscapeReadsAsEscOnScreen() {
        XCTAssertEqual(KeyCap.display("⎋"), "esc")
        XCTAssertEqual(KeyCap.display("⌘␣"), "⌘Space")
        XCTAssertEqual(KeyCap.help("Dismiss", "⎋"), "Dismiss  esc")
        XCTAssertEqual(KeyCap.spoken("⎋"), "escape")
    }

    func testMenusCoverTheSpec() {
        let file = Shortcuts.menu(.file).map(\.id)
        XCTAssertEqual(file, [.new, .addHost, .close, .closeWindow])
        XCTAssertEqual(Shortcuts.menu(.host).map(\.id), [.permissions, .hostModels, .doctor, .reap, .evacuate, .removeHost])
        XCTAssertTrue(Shortcuts.menu(.unit).map(\.id).contains(.stop))
        XCTAssertTrue(Shortcuts.menu(.unit).map(\.id).contains(.details))
        XCTAssertTrue(Shortcuts.menu(.go).map(\.id).contains(.filter))
        XCTAssertTrue(Shortcuts.menu(.edit).map(\.id).contains(.undoAction))
        XCTAssertTrue(Shortcuts.menu(.needsYou).map(\.id).contains(.accept))
        XCTAssertTrue(Shortcuts.menu(.help).map(\.id).contains(.shortcuts))
        for sc in Shortcuts.all where sc.menu != .none && sc.bindsInMenu && sc.chord != nil && !sc.menuEquivalent!.isDigitRange {
            XCTAssertNotNil(sc.menuEquivalent!.keyEquivalent, "\(sc.id) has no SwiftUI key equivalent")
        }
        XCTAssertTrue(Shortcuts.menu(.help).map(\.id).contains(.tour))
        XCTAssertTrue(Shortcuts.menu(.view).map(\.id).contains(.appearance))
    }

    /// Compound labels were shortened for the ⌘/ reference (round 2): one verb per row.
    func testReferenceLabelsAreShort() {
        for sc in Shortcuts.all {
            XCTAssertFalse(sc.title.contains(" · "), "\(sc.id): compound label “\(sc.title)”")
            XCTAssertLessThanOrEqual(sc.title.count, 26, "\(sc.id): label too long")
        }
    }
    @MainActor func testDetailsAndPermissionUndoYieldToTextFields() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let state = ShellState.shared
        let oldFocus = state.fieldFocused, oldKey = state.mainWindowIsKey
        defer { state.fieldFocused = oldFocus; state.mainWindowIsKey = oldKey }
        state.mainWindowIsKey = true
        state.fieldFocused = true
        s.toast = Toast(message: "Stopped worker", error: false, undo: {})
        XCTAssertFalse(ShellActions.enabled(.details, s))
        XCTAssertFalse(ShellActions.enabled(.undoAction, s))
        state.detailsRequest = nil
        ShellActions.perform(.details, s)
        XCTAssertNil(state.detailsRequest)
        state.fieldFocused = false
        XCTAssertTrue(ShellActions.enabled(.undoAction, s))
        let terminal = state.terminalFocused, explorer = state.explorerFocused
        defer { state.terminalFocused = terminal; state.explorerFocused = explorer }
        state.terminalFocused = true
        XCTAssertFalse(ShellActions.enabled(.undoAction, s))
        state.terminalFocused = false; state.explorerFocused = true
        XCTAssertFalse(ShellActions.enabled(.undoAction, s))
    }

    func testConversationKeysAndTerminalBoundary() {
        XCTAssertEqual(Shortcuts.key(.focusComposer), "⇧⌘L")
        XCTAssertEqual(Shortcuts.key(.chatMode), "⇧⌘J")
        XCTAssertEqual(Shortcuts.key(.chatSend), "⌘⏎")
        XCTAssertEqual(Shortcuts.key(.chatNewline), "⇧⏎")
        XCTAssertEqual(Shortcuts.key(.dialogChoice), "1–9")
        XCTAssertEqual(Shortcuts.find(.dialogChoice).scope, .dialog)
        XCTAssertEqual(Shortcuts.key(.chooseOption), "1–9")
        XCTAssertEqual(Shortcuts.key(.sessionNext), "⇧⌘]")
        XCTAssertEqual(Shortcuts.key(.sessionPrevious), "⇧⌘[")
        for id in Shortcuts.chatCommands {
            let sc = Shortcuts.find(id)
            XCTAssertTrue(sc.chord!.mods.contains(.command))
            if id != .chatSend { XCTAssertFalse(Shortcuts.textEditing.contains(sc.chord!)) }
            XCTAssertFalse(Shortcuts.terminalAppActions.contains(id))
        }
        for id in Shortcuts.terminalAppActions {
            let sc = Shortcuts.find(id)
            XCTAssertEqual(sc.scope, .global)
            XCTAssertTrue(sc.chord!.mods.contains(.command))
            XCTAssertFalse(Shortcuts.textEditing.contains(sc.chord!))
        }
        for id: ShortcutID in [.stop, .accept, .dialogChoice, .chooseOption, .copyName, .closeToHistory, .restart] {
            XCTAssertFalse(Shortcuts.terminalAppActions.contains(id))
        }
    }

    func testZoomIsGlobalAndDiscoverable() {
        for id: ShortcutID in [.fontBigger, .fontSmaller, .fontReset] {
            XCTAssertEqual(Shortcuts.find(id).scope, .global)
            XCTAssertEqual(Shortcuts.find(id).menu, .view)
            XCTAssertTrue(Shortcuts.terminalAppActions.contains(id))
        }
        XCTAssertEqual(Shortcuts.find(.fontBigger).alternates, ["⌘+"])
        XCTAssertEqual(Shortcuts.key(.fontReset), "⌘0")
    }

    @MainActor func testConversationActionsAreDiscoverable() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        defer { s.shutdown() }
        s.frames["studio"] = HostStatus(id: "studio", units: [Unit(name: "worker", runtime: "stub", activity: "working")])
        s.openTerminal("studio", "worker"); s.terminalModes["studio|worker"] = false; s.chat.draft = "Ready to send"
        let state = ShellState.shared, selection = ShellState.shared.selection
        defer { state.selection = selection }
        state.selection = .unit(host: "studio", name: "worker")
        let commands = Palette.commands(s)
        for id in Shortcuts.chatCommands {
            let shortcut = Shortcuts.find(id)
            if shortcut.menu != .none {
                XCTAssertTrue(shortcut.bindsInMenu, "\(id) must bind its menu route")
            } else {
                // Send and Interrupt are composer controls with tooltip and palette discovery.
                let command = commands.first { $0.id == "action-" + id.rawValue }
                XCTAssertNotNil(command, "\(id) needs a real discovery route")
                XCTAssertEqual(command?.title, shortcut.title)
                XCTAssertEqual(command?.key, shortcut.key)
                XCTAssertEqual(command?.group, "Conversation")
            }
        }
        XCTAssertEqual(Shortcuts.find(.chatSend).scope, .chat, "composer tooltip and palette own Send; list Send Message owns the menu equivalent")
        XCTAssertEqual(Shortcuts.digitKey(.unitN, 9), "⌘9")
        XCTAssertNil(Shortcuts.digitKey(.unitN, 10))
        XCTAssertEqual(Shortcuts.digitKey(.hostN, 7), "⌥⌘7")
        XCTAssertNil(Shortcuts.digitKey(.hostN, 8), "Zoom is reserved")
    }

    @MainActor func testChatActionsValidateAgainstVisibleConversation() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        XCTAssertFalse(ShellActions.enabled(.chatSend, s))
        XCTAssertFalse(ShellActions.enabled(.chatEarlier, s))
        XCTAssertFalse(ShellActions.enabled(.toolToggle, s))
        XCTAssertFalse(ShellActions.enabled(.copyLastReply, s))
        XCTAssertFalse(ShellActions.enabled(.focusComposer, s))
        s.openTerminal("studio", "planner")
        XCTAssertTrue(ShellActions.enabled(.focusComposer, s))
        s.terminalModes[s.terminal!.id] = true
        for id in Shortcuts.chatCommands { XCTAssertFalse(ShellActions.enabled(id, s), "\(id) must yield to the terminal") }
    }

}
