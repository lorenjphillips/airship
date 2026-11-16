import SwiftUI
import AppKit

// MARK: Router

/// Routes the list-scoped chords and palette navigation (§8.1 rule 6). Menu-bound chords reach the menu bar
/// on their own; the router only steps in where AppKit cannot know the context: when the window (not a field)
/// has the keyboard, and when the terminal is first responder (so its view never swallows an app chord). While
/// the sidebar's outline view is first responder its own ↑ ↓ ← → stay native.
@MainActor final class KeyRouter {
    /// `AIRSHIP_DEBUG_KEYS=1` logs every routing decision (the preview harness uses it to verify key scripts).
    static let debug = ProcessInfo.processInfo.environment["AIRSHIP_DEBUG_KEYS"] == "1"
    private var eventMonitors: [Any] = []
    private var observers: [NSObjectProtocol] = []
    private var commandHeld: Task<Void, Never>?
    weak var store: AirshipStore?

    init(store: AirshipStore) {
        self.store = store
        // `route` returns nil for a key it consumed; that nil must reach AppKit (a `?? event` fallback would hand the
        // key on to the menu bar and the terminal, so an action could run twice and ⌘Q would quit on a tap).
        if let m = NSEvent.addLocalMonitorForEvents(matching: .keyDown, handler: { [weak self] e in self.map { $0.route(e) } ?? e }) { eventMonitors.append(m) }
        if let m = NSEvent.addLocalMonitorForEvents(matching: .flagsChanged, handler: { [weak self] e in HoldToQuit.shared.flagsChanged(e); self?.flags(e); return e }) { eventMonitors.append(m) }
        if let m = NSEvent.addLocalMonitorForEvents(matching: [.keyUp, .leftMouseUp, .rightMouseUp], handler: { e in
            if e.type == .keyUp { HoldToQuit.shared.keyUp(e) }
            DispatchQueue.main.async { ShellState.shared.refreshFocus() }; return e
        }) { eventMonitors.append(m) }
        // Focus rings appear only after keyboard navigation (§2.5): a click hides them, ⇥ or an arrow shows them.
        if let m = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown], handler: { e in AFocus.keyboard = false; return e }) { eventMonitors.append(m) }
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification] {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { _ in
                DispatchQueue.main.async { MainActor.assumeIsolated { ShellState.shared.refreshFocus() } }
            })
        }
    }
    func stop() {
        for m in eventMonitors { NSEvent.removeMonitor(m) }
        for o in observers { NotificationCenter.default.removeObserver(o) }
        eventMonitors.removeAll(); observers.removeAll(); commandHeld?.cancel()
    }

    /// ⌘ held for 300 ms shows the ⌘1–9 caps on the first nine units (§8.1 rule 7).
    private func flags(_ e: NSEvent) {
        let mods = Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask))
        commandHeld?.cancel()
        if mods == .command {
            commandHeld = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(300))
                guard !Task.isCancelled, let s = self?.store, ShellState.shared.listFocused(s) else { return }
                s.showNumbers = true
            }
        } else { store?.showNumbers = false }
    }

    private func route(_ e: NSEvent) -> NSEvent? {
        // Before every other check: ⌘Q is held to quit even with no window, a sheet or Settings in front.
        if HoldToQuit.shared.keyDown(e) { return nil }
        if [48, 123, 124, 125, 126].contains(e.keyCode) { AFocus.keyboard = true }
        guard let s = store else { return e }
        let st = ShellState.shared
        st.refreshFocus()
        if Self.debug { NSLog("Airship keys: code %d mods %@ key=%d sheet=%d settings=%d field=%d terminal=%d row=%@ responder=%@", e.keyCode, Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask)).display, st.mainWindowIsKey ? 1 : 0, s.sheet == nil ? 0 : 1, s.settingsOpen ? 1 : 0, st.fieldFocused ? 1 : 0, st.terminalFocused ? 1 : 0, st.shownKey(s), String(describing: type(of: (NSApp.keyWindow ?? PreviewWindow.window)?.firstResponder as Any))) }
        // These global entry points must work before a menu has ever been opened, including immediately
        // after setup and while a text field or Settings owns focus. Consume the event once here.
        for id: ShortcutID in [.tour, .palette, .fontBigger, .fontSmaller, .fontReset] {
            if Shortcuts.find(id).chord?.match(e) != nil, ShellActions.enabled(id, s) {
                ShellActions.perform(id, s); return nil
            }
        }
        if GuidedTour.shared.active {
            if e.keyCode == 53 || Shortcuts.cancelChord.match(e) != nil { GuidedTour.shared.finish(s); return nil }
            let mods = e.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.numericPad, .function])
            if mods.isEmpty, let step = GuidedTour.shared.step {
                if e.keyCode == 36 || e.keyCode == 124 { GuidedTour.shared.go(step + 1, s); return nil }
                if e.keyCode == 123 { GuidedTour.shared.go(max(0, step - 1), s); return nil }
                // Tab/Space stay with the coach controls; ordinary keys never reach list actions or a terminal.
                if !s.paletteOpen { return e }
            }
        }
        if s.paletteOpen { return palette(e, s) }
        // ⌘, opens (or fronts) Settings from anywhere, before the terminal's view can take it as a key equivalent.
        if Shortcuts.find(.settings).chord?.match(e) != nil, s.sheet == nil { ShellActions.perform(.settings, s); return nil }
        // A session chooser may become the key popover window. Adjacent-chip commands still
        // belong to its conversation, so route them before the main-window responder guard.
        for id: ShortcutID in [.sessionNext, .sessionPrevious, .pickWhere, .pickAgent, .pickModel] {
            if Shortcuts.find(id).chord?.match(e) != nil, ShellActions.enabled(id, s) {
                ShellActions.perform(id, s); return nil
            }
        }
        guard st.mainWindowIsKey, s.sheet == nil, !s.settingsOpen, !PreviewWindow.ownsScopedKeys else { return e }
        // AppKit can fall through a disabled Cmd-F item to the shifted search item.
        // Give Terminal its find keys directly, before menu-equivalent fallback runs.
        if let target = s.terminal, s.terminalModes[target.id] == true,
           !st.sidebarFocused, !st.fieldFocused,
           [.filter, .findNext, .findPrevious].contains(where: { Shortcuts.find($0).chord?.match(e) != nil }) {
            if st.terminalFocused { (NSApp.keyWindow ?? PreviewWindow.window)?.firstResponder?.keyDown(with: e) }
            return nil
        }
        for id: ShortcutID in [.findNext, .findPrevious, .findClose] {
            if Shortcuts.find(id).chord?.match(e) != nil, ShellActions.enabled(id, s) { ShellActions.perform(id, s); return nil }
        }
        if !st.fieldFocused && !st.terminalFocused && !st.sidebarFocused && !st.explorerFocused && DialogKeys.route(e) { return nil }
        // Route catalog globals once, including before a menu has been opened. Scoped controls
        // and the terminal retain everything outside this explicit set of app navigation.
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
        if st.explorerFocused { return e }
        let modsOnly = Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask))
        if !st.fieldFocused && !st.terminalFocused && modsOnly.isEmpty && [123, 124].contains(e.keyCode),
           SidebarTree.disclose(e.keyCode == 124, s) { return nil }
        if !st.terminalFocused && !st.sidebarFocused && ShellActions.chatLive(s) {
            for id in Shortcuts.chatCommands + [.stop, .closeToHistory] where Shortcuts.find(id).chord?.match(e) != nil {
                // IME composition must finish before Command Return can submit.
                if id == .chatSend, let text = NSApp.keyWindow?.firstResponder as? NSTextView, text.hasMarkedText() { return e }
                if ShellActions.enabled(id, s) { ShellActions.perform(id, s); return nil }
                if id == .chatSend { return nil }
            }
        }
        if !st.terminalFocused, st.armed != nil, e.keyCode == 53 || Shortcuts.cancelChord.match(e) != nil {
            ShellActions.disarm(s); return nil
        }
        if st.fieldFocused {
            // The field owns everything except the global menu chords, which the menu bar already handles.
            return e
        }
        // AppKit consumes menu equivalents before SwiftUI's row key handlers. Route the table's aliases
        // once here; text fields returned above and keep ⌘I for their own editing.
        if !st.terminalFocused {
            for shortcut in Shortcuts.all where shortcut.scope == .list && shortcut.menuEquivalent != shortcut.chord {
                if let alias = shortcut.menuEquivalent, alias.match(e) != nil, ShellActions.enabled(shortcut.id, s) {
                    ShellActions.perform(shortcut.id, s)
                    return nil
                }
            }
        }
        if st.terminalFocused {
            // Every non-⌘ key belongs to the agent; the terminal's own monitor takes ⌘C ⌘V. ⌘. is the
            // terminal's interrupt, never an app action (§8.4).
            guard modsOnly.contains(.command), Shortcuts.cancelChord.match(e) == nil else { return e }
            for sc in Shortcuts.all where sc.scope == .terminal { if let c = sc.chord, c.match(e) != nil { return e } }
            for sc in Shortcuts.all where Shortcuts.terminalAppActions.contains(sc.id) && !sc.system && !sc.reference {
                if let c = sc.chord, let n = c.match(e), ShellActions.enabled(sc.id, s) || sc.scope == .global { ShellActions.perform(sc.id, s, n: n); return nil }
            }
            return e
        }
        // Conversation controls own bare arrows, Space and approval digits.
        if ShellActions.chatLive(s) && !st.sidebarFocused && (st.chatToolFocused || Shortcuts.find(.dialogChoice).chord?.match(e) != nil) { return e }
        // The window has the keyboard: list, needs-you and digit chords route here; menu chords stay with the menu bar.
        // ⎋ goes to a toast or the search first.
        let navigation: Set<ShortcutID> = [.selectDown, .selectUp, .selectFirst, .selectLast]
        // The sidebar's outline view moves its own selection (pages included) and opens and closes its groups.
        let sidebarFocused = st.sidebarFocused
        // Snooze is global but has no menu item (it lives only while the banner shows), so the router carries it.
        for sc in Shortcuts.all where (sc.scope == .list || sc.scope == .needsYou || sc.id == .unitN || sc.id == .hostN || sc.id == .escape || sc.id == .snoozeEvacuate) && !sc.reference {
            if sidebarFocused && navigation.contains(sc.id) { continue }
            // ⌘. cancels wherever ⎋ does (§8.4).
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

    /// ⎋ · ↑↓ · ⌘↑ ⌘↓ · ⏎ · ⌘⏎ while the palette is open; everything else types into its field.
    private func palette(_ e: NSEvent, _ s: AirshipStore) -> NSEvent? {
        let mods = Mods(e.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.numericPad, .function]))
        if Shortcuts.cancelChord.match(e) != nil { s.paletteOpen = false; return nil }
        switch (e.keyCode, mods) {
        case (53, []): s.paletteOpen = false; return nil
        case (125, []): Palette.move(s, 1); return nil
        case (126, []): Palette.move(s, -1); return nil
        case (126, .command): s.paletteIndex = 0; return nil
        case (125, .command): s.paletteIndex = max(0, Palette.results(s).count - 1); return nil
        case (36, []): Palette.run(s); return nil
        case (36, .command): Palette.run(s, keepOpen: true); return nil
        default: return e
        }
    }
}
