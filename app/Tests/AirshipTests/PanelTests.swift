import XCTest
import SwiftUI
@testable import Airship

/// The list column's keyboard layer: chord parsing, the keys the panel binds, and the reserved set (system.md §8.4).
final class PanelTests: XCTestCase {
    /// Every chord the panel's rows, cards, menus and palette entries carry (PanelView, OtherPanes, DecisionsView,
    /// CommandPalette). Scopes: `list` keys route only to the focused row or card; `global` ones are window-wide.
    static let listChords = ["⏎", "⎋", "Space", "⌘I", "⌘O", "⌘⏎", "⇧⌘⏎", "⌥⌘,", "⌥⌘R", "⌥⌘A", "⌃⌘R", "⇧⌘R", "⇧⌘M", "⌘C", "⌃⌘.", "⌘.", "⌘⌫", "⌥⌘B",
                             "⌥⌘P", "⌥⇧⌘,", "⇧⌘D", "⌥⌘⌫", "⌥⌘E", "↑", "↓", "⌘↑", "⌘↓", "⌥⌘J", "⌥⇧⌘J", "←", "→"]
    static let globalChords = ["⌘K", "⌘/", "⌘,", "⌘N", "⇧⌘N", "⌃⌘N", "⌥⌘N", "⌥⇧⌘N", "⌘R", "⌘W", "⌘F", "⌃⌘T", "⇧⌘A", "⇧⌘C", "⌘T", "⌃⌘1", "⌥⇧⌘E"]

    /// Keys macOS or text editing own; never bound by the app (§8.4).
    static let reserved = ["⌘Q", "⌘H", "⌥⌘H", "⌘M", "⌥⌘M", "⌘Tab", "⌘Space", "⌥⌘Space", "⌃⌘F", "⌃⌘Q", "⌃⌘D", "⌃⌘Space", "⌥⌘D", "⌥⌘Esc",
                           "⇧⌘3", "⇧⌘4", "⇧⌘5", "⇧⌘6", "⇧⌘/", "⌥⌘8", "⌥⌘I", "⌥⌘T",
                           "⌘A", "⌘Z", "⇧⌘Z", "⌘X", "⌘V", "⌘E", "⌘G", "⌘J", "⌥⌘C", "⌥⌘V", "⌥⇧⌘V", "⇧⌘T", "⌘B", "⌘U",
                           "⌥←", "⌥→", "⌥↑", "⌥↓", "⌥⌫", "⌃A", "⌃E", "⌃K", "⌃N", "⌃P", "⌃B", "⌃F", "⌃D", "⌃H", "⌃T", "⌃O", "⌃Y", "⌃L", "⌃V",
                           "⌃↑", "⌃↓", "⌃←", "⌃→", "⌃1", "⌃2", "⌃3", "⌃4", "⌃5", "⌃6", "⌃7", "⌃8", "⌃9"]

    func testChordParsing() {
        let p = KeyChord("⌥⇧⌘,")
        XCTAssertEqual(p?.modifiers, [.option, .shift, .command])
        XCTAssertEqual(p?.key.character, ",")
        XCTAssertEqual(KeyChord("⌘⏎")?.key, .return)
        XCTAssertEqual(KeyChord("Space")?.key, .space)
        XCTAssertEqual(KeyChord("Space")?.modifiers, [])
        XCTAssertEqual(KeyChord("⌘⌫")?.key, .delete)
        XCTAssertEqual(KeyChord("⎋")?.key, .escape)
        XCTAssertEqual(KeyChord("⌘↑")?.key, .upArrow)
        XCTAssertEqual(KeyChord("⇧⌘R")?.key.character, "r")
        XCTAssertNil(KeyChord(""))
        XCTAssertNil(KeyChord("⌘"))
        XCTAssertNil(KeyChord("⌘ab"))
    }

    func testEveryPanelChordParsesAndIsUnique() {
        for cap in Self.listChords + Self.globalChords { XCTAssertNotNil(KeyChord(cap), "unparsable chord \(cap)") }
        XCTAssertEqual(Set(Self.listChords).count, Self.listChords.count, "duplicate list chord")
        XCTAssertEqual(Set(Self.globalChords).count, Self.globalChords.count, "duplicate global chord")
        XCTAssertTrue(Set(Self.listChords).isDisjoint(with: Self.globalChords), "a list chord shadows a global one")
    }

    func testNoPanelChordIsReserved() {
        let bound = Set(Self.listChords + Self.globalChords)
        XCTAssertTrue(bound.isDisjoint(with: Self.reserved), "reserved keys bound: \(bound.intersection(Self.reserved).sorted())")
        // Plain ⌘-letter editing keys are list-only (§8.1 rule 4): only ⌘C is bound, and only on a focused row.
        XCTAssertTrue(Self.globalChords.allSatisfy { !["⌘C", "⌘.", "⌘⌫", "⌘⏎"].contains($0) })
    }

    /// ⌘. is macOS's Cancel: the table reserves it, Stop lives on ⌃⌘., and the only row handlers for ⌘. disarm or deselect.
    func testCommandPeriodOnlyCancels() throws {
        XCTAssertTrue(Shortcuts.reservedSystem.contains(Chord(".")))
        XCTAssertEqual(Shortcuts.key(.stop), "⌃⌘.")
        XCTAssertTrue(Shortcuts.find(.escape).alternates.contains("⌘."))
        XCTAssertTrue(Shortcuts.find(.sheetCancel).alternates.contains("⌘."))
        let sources = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Sources/Airship")
        for file in try FileManager.default.subpathsOfDirectory(atPath: sources.path) where file.hasSuffix(".swift") {
            let text = try String(contentsOf: sources.appendingPathComponent(file), encoding: .utf8)
            for line in text.components(separatedBy: "\n") where line.contains(".onChord(\"⌘.\")") {
                XCTAssertTrue(line.contains("disarm()") && !line.contains("fire()") && !line.contains("arm(\""), "\(file): ⌘. must only cancel: \(line.trimmingCharacters(in: .whitespaces))")
            }
        }
    }

    @MainActor func testPaletteEntriesCarryTheirKeys() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        let all = Palette.commands(s)
        let byId = Dictionary(all.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(byId["new-orchestrator"]?.key, "⇧⌘N")
        XCTAssertEqual(byId["new-lane"]?.key, "⌃⌘N")
        XCTAssertEqual(byId["new-agent"]?.key, "⌥⌘N")
        XCTAssertEqual(byId["add-host"]?.key, "⌥⇧⌘N")
        XCTAssertEqual(byId["settings"]?.key, "⌘,")
        XCTAssertEqual(byId["shortcuts"]?.key, "⌘/")
        for a in Appearance.allCases { XCTAssertNotNil(byId["appearance-\(a.rawValue)"], "missing palette entry for Appearance: \(a.label)") }
        for icon in AppIconManager.all { XCTAssertNotNil(byId["icon-\(icon.id)"], "missing palette entry for App icon: \(icon.id)") }
        XCTAssertEqual(byId["filter"]?.key, Shortcuts.key(.filter))
        XCTAssertEqual(byId["appearance-dark"]?.key, "⌃⌘3")
        XCTAssertEqual(byId["tour"]?.key, Shortcuts.key(.tour))
        // A decision row carries no cap: ⌥⌘J is "Next decision", not a chord to that decision (§3.18).
        for c in all where c.id.hasPrefix("decision-") { XCTAssertNil(c.key, "decision rows show no key cap") }
        for c in all { if let k = c.key { XCTAssertNotNil(KeyChord(k), "palette entry \(c.id) has an unparsable key \(k)") } }
        for c in all { XCTAssertTrue(Palette.groups.contains(c.group), "palette entry \(c.id) in unknown group \(c.group)") }
        XCTAssertFalse(all.contains { $0.key.map(Self.reserved.contains) ?? false })
    }

    @MainActor func testPaletteGroupsStayInOrderWithAnEmptyQuery() {
        let s = AirshipStore(env: ["AIRSHIP_MOCK": "1"])
        s.paletteQuery = ""
        let groups = Palette.results(s).map(\.group)
        let order = groups.compactMap { Palette.groups.firstIndex(of: $0) }
        XCTAssertEqual(order, order.sorted(), "palette groups out of order: \(groups)")
        XCTAssertFalse(groups.contains("History"), "history entries are search-only")
    }

    func testRawCheckValuesAreCleaned() {
        XCTAssertEqual(Fmt.clean("tmux (3, 7) found: True"), "tmux 3.7 found: yes")
        XCTAssertEqual(Fmt.clean("remedy: None"), "remedy: —")
        XCTAssertEqual(Fmt.clean("Nonesuch"), "Nonesuch")
    }

    /// Framework keys surface as labels; the raw key stays in the Info popover (§6.10).
    func testFrameworkKeysAreHumanised() {
        XCTAssertEqual(Fmt.humanize("review.max_files"), "Max files")
        XCTAssertEqual(Fmt.humanize("strict"), "Strict")
        XCTAssertEqual(Fmt.humanize("lanes.auto-merge"), "Auto merge")
        XCTAssertEqual(Fmt.humanize(""), "")
    }

    func testSelectionMovesInVisualOrder() async {
        await MainActor.run {
            let sel = PanelSelection()
            sel.order = ["a", "b", "c"]
            sel.move(1); XCTAssertEqual(sel.id, "a")
            sel.move(1); XCTAssertEqual(sel.id, "b")
            sel.move(5); XCTAssertEqual(sel.id, "c")
            sel.move(-1); XCTAssertEqual(sel.id, "b")
            sel.first(); XCTAssertEqual(sel.id, "a")
            sel.last(); XCTAssertEqual(sel.id, "c")
        }
    }

    /// One selection model (system.md §10): the router's `ShellState.selection` and the rows' `PanelSelection`
    /// are the same storage, and every row kind round-trips through `RowID.key`.
    @MainActor func testRouterAndRowsShareOneSelection() {
        let st = ShellState.shared
        let ids: [RowID] = [.unit(host: "studio", name: "planner"), .pane(host: "box-a", ref: "default:%7"), .history(host: "box-b", id: "h-1"), .decision(id: "d-1"), .host("studio")]
        for id in ids { XCTAssertEqual(RowID(key: id.key), id, id.key) }
        XCTAssertNil(RowID(key: "bogus"))
        st.panel.order = ids.map(\.key)
        st.panel.id = nil
        ShellActions.perform(.selectDown, AirshipStore(env: ["AIRSHIP_MOCK": "1"]))
        XCTAssertEqual(st.selection, ids[0], "↓ from nothing selects the first row the list shows")
        st.selection = ids[2]
        XCTAssertEqual(st.panel.id, ids[2].key, "the menu's selection is what the rows render")
        st.panel.move(1)
        XCTAssertEqual(st.selection, ids[3])
        st.selection = nil
        XCTAssertNil(st.panel.id)
    }
}
