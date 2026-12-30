import AppKit

@main struct ShortcutHarness {
    private final class PaletteFieldEditor: NSTextView {
        var composing = true
        override func hasMarkedText() -> Bool { composing }
    }

    @MainActor static func paletteChecks(_ store: AirshipStore, check: (Bool, String) -> Void) {
        let shell = ShellState.shared
        defer {
            shell.collapsedHosts = []
            shell.expandedParents = []
            shell.filterText = ""
        }

        func key(_ code: UInt16, _ characters: String, modifiers: NSEvent.ModifierFlags = [], repeating: Bool = false) -> NSEvent {
            NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers, timestamp: 0, windowNumber: 0,
                             context: nil, characters: characters, charactersIgnoringModifiers: characters, isARepeat: repeating, keyCode: code)!
        }

        store.frames["box-a"] = HostStatus(id: "box-a", units: (0..<256).map { Unit(name: "worker-\($0)") })
        store.paletteQuery = "worker"
        let snapshot = store.paletteResults.snapshot(store)
        let down = key(125, "\u{F701}", repeating: true)
        let up = key(126, "\u{F700}", repeating: true)
        check(snapshot.rows.filter { $0.id.hasPrefix("attach-") }.count == 256, "Large inventory is searchable")
        let start = ContinuousClock.now
        for event in Array(repeating: down, count: 100) + Array(repeating: up, count: 20) {
            check(KeyRouter.palette(event, store, responder: nil) == nil, "Palette consumes vertical navigation")
            check(store.paletteResults.snapshot(store) === snapshot, "Render after each arrow reuses the original ranking")
        }
        check(store.paletteIndex == 80, "Repeated arrows move the selection")
        let repeatDuration = start.duration(to: ContinuousClock.now)
        print("Palette reused one ranking over 120 arrow presses and render reads in \(repeatDuration)")

        store.paletteQuery = "worker-255"
        check(store.paletteIndex == 0 && Palette.results(store).first?.id == "attach-box-a:worker-255",
              "Query changes refresh rankings and reset keyboard selection immediately")
        store.paletteQuery = ""
        let beforeProject = store.paletteResults.snapshot(store)
        var launch = store.launchCatalog.snapshot
        launch.projects = [ProjectEntry(host: "box-a", path: "/srv/palette-example", name: "Palette example", last_used: Date().timeIntervalSince1970)]
        store.launchCatalog.replace(launch, persist: false)
        check(!beforeProject.rows.contains { $0.id == "new-in-box-a:/srv/palette-example" } &&
              Palette.results(store).contains { $0.id == "new-in-box-a:/srv/palette-example" }, "Project changes refresh the open palette")

        let owner = Unit(name: "owner", role: "orchestrator", unit_id: "owner-id")
        let settled = Unit(name: "settled", role: "lane", activity: "done", owner: "owner-id")
        var child = Unit(title: "旧候補", name: "candidate", role: "lane", activity: "idle", owner: "owner-id")
        store.frames["box-a"] = HostStatus(id: "box-a", units: [owner, settled])
        store.frames["box-b"] = HostStatus(id: "box-b", units: [child])
        let childID = "attach-box-b:candidate"
        func hint(_ id: String) -> String? { Palette.results(store).first { $0.id == id }?.key }

        let collapsed = Palette.results(store).map(\.id)
        check(collapsed.filter { $0 == childID }.count == 1 && !collapsed.contains("attach-box-a:settled"),
              "Collapsed cross-host children appear once and settled lanes stay out")
        check(hint("attach-box-a:owner") == Shortcuts.digitKey(.unitN, 1) && hint(childID) == nil,
              "Collapsed children have no number hint")
        shell.expandedParents = ["box-a:owner"]
        check(hint(childID) == Shortcuts.digitKey(.unitN, 2), "Expanding the parent refreshes the number hint")
        shell.collapsedHosts = ["box-a"]
        check(hint("attach-box-a:owner") == nil && hint(childID) == nil, "Collapsing the machine clears its number hints")
        shell.filterText = "unrelated-filter"
        store.paletteQuery = child.visibleTitle
        check(Palette.results(store).first?.id == childID, "The sidebar filter leaves exact palette matches available")

        child.title = "候補ツール"
        store.frames["box-b"]?.units = [child]
        check(Palette.results(store).isEmpty, "A catalog update removes the old title from the same query")
        store.paletteQuery = child.visibleTitle
        check(Palette.results(store).first?.id == childID && hint(childID) == nil,
              "The renamed thread ranks first and carries no shortcut while filtered")

        _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)
        let editor = PaletteFieldEditor(frame: .zero)
        editor.isFieldEditor = true
        let enter = key(36, "\r")
        for event in [up, down, enter, key(36, "\r", modifiers: .command), key(125, "\u{F701}", modifiers: .command)] {
            check(KeyRouter.palette(event, store, responder: editor) === event, "Composition passes through to the field editor")
        }
        check(store.paletteOpen && store.terminal == nil && store.paletteIndex == 0, "Candidate navigation and acceptance leave the palette alone")

        editor.composing = false
        check(KeyRouter.palette(enter, store, responder: editor) == nil && !store.paletteOpen &&
              store.terminal?.host == "box-b" && store.terminal?.target == "candidate", "A separate Return opens the hidden thread on its execution host")
        store.paletteQuery = ""
        store.paletteOpen = true
        let recent = Palette.results(store).filter { $0.group == "Recent" && $0.id == childID }
        check(recent.count == 1, "Keyboard activation records the opened thread")

        var activations = 0
        let command = PaletteCommand(id: "new-thread", group: "Create", title: "New thread") { activations += 1 }
        Palette.activate(command, in: store, keepOpen: true)
        check(activations == 1 && store.paletteOpen && Palette.results(store).first?.id == command.id,
              "Keep-open activation runs once and refreshes recents without a query change")
    }

    @MainActor static func main() {
        var checks = 0
        func check(_ condition: Bool, _ message: String) {
            checks += 1
            if !condition { fatalError(message) }
        }
        let all = Shortcuts.all
        check(Set(all.map(\.id)).count == all.count, "duplicate IDs")
        check(Set(all.map(\.id)) == Set(ShortcutID.allCases), "catalog coverage")
        let bound = all.filter { !$0.system && !$0.reference && $0.chord != nil }
        for sc in all {
            check(sc.title.count <= 26, "long label: \(sc.id)")
            check(sc.chord != nil || sc.noKeyReason?.isEmpty == false, "missing key: \(sc.id)")
        }
        for scope in ShortcutScope.allCases {
            var seen = Set<Chord>()
            for sc in bound where sc.scope == scope {
                for c in sc.chord!.expanded { check(seen.insert(c).inserted, "\(scope): duplicate \(c)") }
            }
        }
        let global = Set(bound.filter { $0.scope == .global }.flatMap { $0.chord!.expanded })
        for sc in bound {
            for c in sc.chord!.expanded {
                check(!Shortcuts.reservedSystem.contains(c), "system: \(sc.id) \(c)")
                if [.chat, .list, .rows, .needsYou, .terminal, .explorer].contains(sc.scope) {
                    check(!global.contains(c) || sc.id == .explorerReveal, "global collision: \(sc.id) \(c)")
                }
                if sc.scope == .global { check(!Shortcuts.textEditing.contains(c), "text editing: \(sc.id) \(c)") }
            }
        }
        var menu: Set<Chord> = [Chord("Z"), Chord("Z", [.shift, .command]), Chord("X"), Chord("C"), Chord("V"), Chord("A"), Chord("M"), Chord("F", [.control, .command]), Chord("T", [.option, .command])]
        for sc in bound where sc.bindsInMenu && sc.menu != .none {
            for c in sc.menuEquivalent!.expanded {
                check(menu.insert(c).inserted, "menu collision: \(sc.id) \(c)")
                check(c.keyEquivalent != nil, "missing menu equivalent: \(c)")
            }
        }
        for id in Shortcuts.terminalAppActions {
            let sc = Shortcuts.find(id)
            check(sc.scope == .global && sc.chord!.mods.contains(.command), "terminal scope: \(id)")
            check(!Shortcuts.textEditing.contains(sc.chord!), "terminal text key: \(id)")
        }
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1"]), shell = ShellState.shared
        store.frames["box-a"] = HostStatus(id: "box-a", units: [Unit(name: "worker")])
        shell.selection = .unit(host: "box-a", name: "worker")
        shell.mainWindowIsKey = true
        for focus in [false, true] {
            shell.fieldFocused = focus
            check(ShellActions.enabled(.rename, store), "rename works from the list and the composer")
        }
        shell.explorerFocused = true
        check(!ShellActions.enabled(.rename, store), "rename yields its key to Reveal in Finder")
        shell.explorerFocused = false; shell.mainWindowIsKey = false
        check(!ShellActions.enabled(.rename, store), "rename needs the main window")
        shell.mainWindowIsKey = true; store.paletteOpen = true
        check(!ShellActions.enabled(.rename, store), "rename waits for the palette to close")
        paletteChecks(store, check: check)
        store.shutdown()
        for id in Shortcuts.chatCommands {
            check(!Shortcuts.terminalAppActions.contains(id), "chat steals terminal: \(id)")
        }
        check(Shortcuts.key(.filter) == "⌘F", "contextual find")
        check(Shortcuts.key(.findNext) == "⌘G" && Shortcuts.find(.findNext).scope == .chat, "next match scope")
        check(Shortcuts.key(.findPrevious) == "⇧⌘G", "previous match")
        check(!Shortcuts.terminalAppActions.contains(.filter), "terminal owns Command F")
        check(!Shortcuts.terminalAppActions.contains(.findNext), "terminal owns Command G")
        check(Shortcuts.key(.historySearch) == "⇧⌘F", "cross-conversation search")
        check(Shortcuts.key(.dialogChoice) == "1–9" && Shortcuts.find(.dialogChoice).scope == .dialog, "approval scope")
        check(Shortcuts.key(.chooseOption) == "1–9" && Shortcuts.find(.chooseOption).scope == .needsYou, "inbox scope")
        check(Shortcuts.key(.chatSend) == "⌘⏎", "send")
        check(Shortcuts.composerReturn == Chord("⏎", []), "composer Return")
        check(!Shortcuts.find(.chatSend).bindsInMenu, "duplicate Send menu")
        check(Shortcuts.key(.stop) == "⌃⌘.", "stop versus cancel")
        check(Shortcuts.key(.closeToHistory) == "⌘⌫", "close to history")
        check(Shortcuts.key(.undoAction) == "⌘Z", "visible toast undo")
        check(!Shortcuts.find(.undoAction).bindsInMenu, "one focus-aware Undo menu item")
        check(Shortcuts.digitKey(.hostN, 8) == nil, "Zoom")
        check(SettingsView.panes.firstIndex(of: "Models & tiers") == 6 && Shortcuts.digitKey(.settingsPane, 7) == "⌘7", "Models & tiers shortcut")
        check(SettingsView.panes.last == "About" && Shortcuts.digitKey(.settingsPane, SettingsView.panes.count) == "⌘9", "Last settings pane remains reachable")
        for (id, raw, keyCode): (ShortcutID, String, UInt16) in [(.sessionNext, "}", 30), (.sessionPrevious, "{", 33), (.explorerHidden, ">", 47)] {
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command, .shift], timestamp: 0, windowNumber: 0, context: nil, characters: raw, charactersIgnoringModifiers: raw, isARepeat: false, keyCode: keyCode)!
            check(Shortcuts.find(id).chord!.match(event) != nil, "shift punctuation: \(id)")
        }
        for id: ShortcutID in [.fontBigger, .fontSmaller, .fontReset] {
            check(Shortcuts.terminalAppActions.contains(id), "zoom must cross terminal focus")
            check(Shortcuts.find(id).menu == .view, "zoom discovery")
        }
        check(Shortcuts.find(.fontBigger).alternates == ["⌘+"], "plus alias discovery")
        for (raw, mods, matches): (String, NSEvent.ModifierFlags, Bool) in [
            ("=", .command, true), ("+", .command, true),
            ("+", [.command, .shift], true), ("=", [.command, .shift], true),
            ("=", [], false), ("+", [.command, .option], false),
        ] {
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: mods, timestamp: 0, windowNumber: 0, context: nil, characters: raw, charactersIgnoringModifiers: raw, isARepeat: false, keyCode: 24)!
            check((Shortcuts.find(.fontBigger).chord!.match(event) != nil) == matches, "zoom alias \(raw) \(mods)")
        }
        print("\(checks) checks passed; \(all.count) catalog actions; \(all.filter { $0.chord != nil }.count) keyed; \(all.filter { $0.chord == nil }.count) intentional menu-only")
        for sc in all { print("\(sc.id.rawValue)\t\(sc.title)\t\(sc.keys.joined(separator: " / "))\t\(sc.scope.rawValue)\t\(sc.menu.rawValue)") }
    }
}
