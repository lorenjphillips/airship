import AppKit

@main struct ShortcutHarness {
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
