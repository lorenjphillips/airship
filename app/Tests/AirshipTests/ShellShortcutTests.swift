import XCTest
@testable import Airship

/// The keyboard table's contract (docs/design/system.md §8.1 rule 6 and §8.4): one key per action within a
/// scope, nothing macOS owns, text-editing keys only where the router gates them on the first responder, and
/// every menu entry drawn from the table.
final class ShellShortcutTests: XCTestCase {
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
                if let other = seen[sc.chord!] { XCTFail("\(scope): \(sc.id) and \(other) both use \(sc.chord!)") }
                seen[sc.chord!] = sc.id
            }
        }
        // Global chords are live whenever the list is, so they may not reuse a list, needs-you or terminal chord.
        let global = Set(bound.filter { $0.scope == .global }.map { $0.chord! })
        for sc in bound where [.list, .needsYou, .terminal].contains(sc.scope) {
            XCTAssertFalse(global.contains(sc.chord!), "\(sc.id) (\(sc.scope)) collides with a global \(sc.chord!)")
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
        XCTAssertEqual(Shortcuts.key(.newAgent), "⌥⌘N")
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
        XCTAssertFalse(Shortcuts.find(.undoPermission).bindsInMenu, "Edit › Undo is one item that dispatches by focus")
        XCTAssertEqual(Shortcuts.key(.filter), "⌘F")
        XCTAssertEqual(Shortcuts.key(.undoPermission), "⌘Z")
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
        XCTAssertEqual(SettingsView.panes.count, 5)
    }

    /// Every user-facing action has a key (§8.1 rule 6), except the ones the spec leaves to menus by design.
    func testEveryActionHasAKeyUnlessByDesign() {
        let byDesign: Set<ShortcutID> = [.removeHost]
        for sc in Shortcuts.all where !sc.reference && !byDesign.contains(sc.id) {
            XCTAssertNotNil(sc.chord, "\(sc.id) has no key")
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
        XCTAssertEqual(file, [.new, .newOrchestrator, .newLane, .newAgent, .addHost, .close, .closeWindow])
        XCTAssertEqual(Shortcuts.menu(.host).map(\.id), [.permissions, .hostModels, .doctor, .reap, .evacuate, .removeHost])
        XCTAssertTrue(Shortcuts.menu(.unit).map(\.id).contains(.stop))
        XCTAssertTrue(Shortcuts.menu(.unit).map(\.id).contains(.details))
        XCTAssertTrue(Shortcuts.menu(.go).map(\.id).contains(.filter))
        XCTAssertTrue(Shortcuts.menu(.edit).map(\.id).contains(.undoPermission))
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
        let oldUndo = state.permissionUndo
        defer { state.fieldFocused = oldFocus; state.mainWindowIsKey = oldKey; state.permissionUndo = oldUndo }
        state.mainWindowIsKey = true
        state.fieldFocused = true
        state.permissionUndo = ("Undo", Date().addingTimeInterval(30), {})
        XCTAssertFalse(ShellActions.enabled(.details, s))
        XCTAssertFalse(ShellActions.enabled(.undoPermission, s))
        state.detailsRequest = nil
        ShellActions.perform(.details, s)
        XCTAssertNil(state.detailsRequest)
        state.fieldFocused = false
        XCTAssertTrue(ShellActions.enabled(.undoPermission, s))
    }

}
