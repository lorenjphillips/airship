import SwiftUI
import AppKit

@MainActor final class KeyRouter {
    static let debug = ProcessInfo.processInfo.environment["AIRSHIP_DEBUG_KEYS"] == "1"
    private var eventMonitors: [Any] = []
    private var observers: [NSObjectProtocol] = []
    private var commandHeld: Task<Void, Never>?
    weak var store: AirshipStore?

    init(store: AirshipStore) {
        self.store = store
        if let m = NSEvent.addLocalMonitorForEvents(matching: .keyDown, handler: { [weak self] e in self.map { $0.route(e) } ?? e }) { eventMonitors.append(m) }
        if let m = NSEvent.addLocalMonitorForEvents(matching: .flagsChanged, handler: { [weak self] e in HoldToQuit.shared.flagsChanged(e); self?.flags(e); return e }) { eventMonitors.append(m) }
        if let m = NSEvent.addLocalMonitorForEvents(matching: [.keyUp, .leftMouseUp, .rightMouseUp], handler: { e in
            if e.type == .keyUp { HoldToQuit.shared.keyUp(e) }
            DispatchQueue.main.async { ShellState.shared.refreshFocus() }; return e
        }) { eventMonitors.append(m) }
        if let m = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown], handler: { [weak self] e in AFocus.keyboard = false; if let store = self?.store { ViewerCommands.mouse(e, store: store) }; return e }) { eventMonitors.append(m) }
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification] {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { _ in
                DispatchQueue.main.async { MainActor.assumeIsolated { ShellState.shared.refreshFocus() } }
            })
        }
        observers.append(NotificationCenter.default.addObserver(forName: NSWindow.didUpdateNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { ShellState.shared.refreshSidebarFocus() }
        })
    }
    func stop() {
        for m in eventMonitors { NSEvent.removeMonitor(m) }
        for o in observers { NotificationCenter.default.removeObserver(o) }
        eventMonitors.removeAll(); observers.removeAll(); commandHeld?.cancel()
    }

    private func flags(_ e: NSEvent) {
        let mods = Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask))
        commandHeld?.cancel()
        if mods == .command {
            commandHeld = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(300))
                guard !Task.isCancelled, let s = self?.store, ShellState.shared.listFocused(s) else { return }
                s.showNumbers = true
            }
        } else if store?.showNumbers == true { store?.showNumbers = false }
    }

    private func route(_ e: NSEvent) -> NSEvent? {
        if HoldToQuit.shared.keyDown(e) { return nil }
        if [48, 123, 124, 125, 126].contains(e.keyCode) { AFocus.keyboard = true }
        guard let s = store else { return e }
        let st = ShellState.shared
        st.refreshFocus()
        if Self.debug { NSLog("Airship keys: code %d mods %@ key=%d sheet=%d settings=%d field=%d terminal=%d row=%@ responder=%@", e.keyCode, Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask)).display, st.mainWindowIsKey ? 1 : 0, s.sheet == nil ? 0 : 1, s.settingsOpen ? 1 : 0, st.fieldFocused ? 1 : 0, st.terminalFocused ? 1 : 0, st.shownKey(s), String(describing: type(of: (NSApp.keyWindow ?? PreviewWindow.window)?.firstResponder as Any))) }
        for id: ShortcutID in [.tour, .palette, .fontBigger, .fontSmaller, .fontReset] {
            if Shortcuts.find(id).chord?.match(e) != nil, ShellActions.enabled(id, s) {
                ShellActions.perform(id, s); return nil
            }
        }
        if s.paletteOpen {
            let window = e.window ?? (NSApp as NSApplication?)?.keyWindow ?? PreviewWindow.window
            return Self.palette(e, s, responder: window?.firstResponder)
        }
        if Self.tour(e, s) { return nil }
        if GuidedTour.shared.active, Self.navigationModifiers(e).isEmpty { return e }
        if Shortcuts.find(.settings).chord?.match(e) != nil, s.sheet == nil { ShellActions.perform(.settings, s); return nil }
        if ViewerCommands.route(e, store: s) { return nil }
        for id: ShortcutID in [.sessionNext, .sessionPrevious, .pickWhere, .pickAgent, .pickModel] {
            if Shortcuts.find(id).chord?.match(e) != nil, ShellActions.enabled(id, s) {
                ShellActions.perform(id, s); return nil
            }
        }
        guard st.mainWindowIsKey, s.sheet == nil, !s.settingsOpen, !PreviewWindow.ownsScopedKeys else { return e }
        if let target = s.terminal, s.showsTerminal(target),
           !st.sidebarFocused, !st.fieldFocused,
           [.filter, .findNext, .findPrevious].contains(where: { Shortcuts.find($0).chord?.match(e) != nil }) {
            if st.terminalFocused { (NSApp.keyWindow ?? PreviewWindow.window)?.firstResponder?.keyDown(with: e) }
            return nil
        }
        for id: ShortcutID in [.findNext, .findPrevious, .findClose] {
            if Shortcuts.find(id).chord?.match(e) != nil, ShellActions.enabled(id, s) { ShellActions.perform(id, s); return nil }
        }
        if !st.fieldFocused && !st.terminalFocused && !st.sidebarFocused && !st.explorerFocused && !ViewerCommands.owns(s) && DialogKeys.route(e) { return nil }
        for sc in Shortcuts.all where sc.scope == .global && !sc.system && sc.chord?.mods.contains(.command) == true {
            if st.terminalFocused && !Shortcuts.terminalAppActions.contains(sc.id) { continue }
            if let n = sc.chord?.match(e), ShellActions.enabled(sc.id, s) { ShellActions.perform(sc.id, s, n: n); return nil }
        }
        if s.toast?.undoTakesFocus == true, e.keyCode == 53 || Shortcuts.cancelChord.match(e) != nil {
            ShellActions.perform(.escape, s); return nil
        }
        if Shortcuts.find(.undoAction).chord?.match(e) != nil, ShellActions.enabled(.undoAction, s) {
            ShellActions.perform(.undoAction, s); return nil
        }
        if st.explorerFocused || ViewerCommands.owns(s) { return e }
        let modsOnly = Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask))
        if SidebarTree.handleDisclosure(e, s) { return nil }
        if !st.terminalFocused && !st.sidebarFocused && ShellActions.chatLive(s) {
            for id in Shortcuts.chatCommands + [.stop, .closeToHistory] where Shortcuts.find(id).chord?.match(e) != nil {
                if id == .chatSend, let text = NSApp.keyWindow?.firstResponder as? NSTextView, text.hasMarkedText() { return e }
                if ShellActions.enabled(id, s) { ShellActions.perform(id, s); return nil }
                if id == .chatSend { return nil }
            }
        }
        if !st.terminalFocused, st.armed != nil, e.keyCode == 53 || Shortcuts.cancelChord.match(e) != nil {
            ShellActions.disarm(s); return nil
        }
        if st.fieldFocused {
            return e
        }
        if !st.terminalFocused {
            for shortcut in Shortcuts.all where shortcut.scope == .list && shortcut.menuEquivalent != shortcut.chord {
                if let alias = shortcut.menuEquivalent, alias.match(e) != nil, ShellActions.enabled(shortcut.id, s) {
                    ShellActions.perform(shortcut.id, s)
                    return nil
                }
            }
        }
        if st.terminalFocused {
            guard modsOnly.contains(.command), Shortcuts.cancelChord.match(e) == nil else { return e }
            for sc in Shortcuts.all where sc.scope == .terminal { if let c = sc.chord, c.match(e) != nil { return e } }
            for sc in Shortcuts.all where Shortcuts.terminalAppActions.contains(sc.id) && !sc.system && !sc.reference {
                if let c = sc.chord, let n = c.match(e), ShellActions.enabled(sc.id, s) || sc.scope == .global { ShellActions.perform(sc.id, s, n: n); return nil }
            }
            return e
        }
        if ShellActions.chatLive(s) && !st.sidebarFocused && (st.chatToolFocused || Shortcuts.find(.dialogChoice).chord?.match(e) != nil) { return e }
        let navigation: Set<ShortcutID> = [.selectDown, .selectUp, .selectFirst, .selectLast]
        let sidebarFocused = st.sidebarFocused
        for sc in Shortcuts.all where (sc.scope == .list || sc.scope == .needsYou || sc.id == .unitN || sc.id == .hostN || sc.id == .escape || sc.id == .snoozeEvacuate) && !sc.reference {
            if sidebarFocused && navigation.contains(sc.id) { continue }
            guard let c = sc.chord, let n = c.match(e) ?? (sc.id == .escape ? Shortcuts.cancelChord.match(e) : nil) else { continue }
            if sc.id == .escape {
                if s.toast != nil || !st.filterText.isEmpty { ShellActions.perform(.escape, s); return nil }
                if st.selection == nil && s.evacuateOffer == nil { return e }
                ShellActions.perform(.escape, s); return nil
            }
            guard ShellActions.enabled(sc.id, s) || [.selectDown, .selectUp, .selectFirst, .selectLast, .chooseOption].contains(sc.id) else { continue }
            if Self.debug { NSLog("Airship keys: routed %@ (order %d rows, selection %@)", sc.id.rawValue, st.panel.order.count, st.panel.id ?? "none") }
            ShellActions.perform(sc.id, s, n: n); return nil
        }
        return e
    }

    private static func navigationModifiers(_ event: NSEvent) -> Mods {
        Mods(event.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.numericPad, .function]))
    }

    private static func tour(_ event: NSEvent, _ store: AirshipStore) -> Bool {
        guard let step = GuidedTour.shared.step else { return false }
        if event.keyCode == 53 || Shortcuts.cancelChord.match(event) != nil {
            GuidedTour.shared.finish(store)
            return true
        }
        guard navigationModifiers(event).isEmpty else { return false }
        switch event.keyCode {
        case 36, 124: GuidedTour.shared.go(step + 1, store)
        case 123: GuidedTour.shared.go(max(0, step - 1), store)
        default: return false
        }
        return true
    }

    static func palette(_ e: NSEvent, _ s: AirshipStore, responder: NSResponder?) -> NSEvent? {
        if [36, 76, 125, 126].contains(e.keyCode),
           let editor = responder as? NSTextView, editor.hasMarkedText() { return e }
        if tour(e, s) { return nil }
        let mods = navigationModifiers(e)
        if Shortcuts.cancelChord.match(e) != nil { s.paletteOpen = false; return nil }
        switch (e.keyCode, mods) {
        case (53, []): s.paletteOpen = false; return nil
        case (125, []): Palette.move(s, 1); return nil
        case (126, []): Palette.move(s, -1); return nil
        case (126, .command): Palette.jump(s, toEnd: false); return nil
        case (125, .command): Palette.jump(s, toEnd: true); return nil
        case (36, []), (76, []): Palette.run(s); return nil
        case (36, .command), (76, .command): Palette.run(s, keepOpen: true); return nil
        default: return e
        }
    }
}
