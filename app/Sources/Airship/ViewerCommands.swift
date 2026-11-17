import SwiftUI
import AppKit

extension AirshipStore {
    var sessionSurfaceVisible: Bool { chatVisible && viewer.sessionVisible }
    func activateViewer(_ target: TermTarget) {
        let host = inventory.first { $0.id == target.host }
        let hostKey = target.host + "|" + (host?.isLocal == true ? "local" : "remote") + "|" + (host?.ssh ?? (host == nil ? "missing" : "present"))
        viewer.eligible = { [weak self] location in
            guard let current = self?.inventory.first(where: { $0.id == location.host }) else { return false }
            return current == host && current.isLocal == location.local
        }
        viewer.restoreSessionFocus = { [weak self] in
            guard let self else { return }
            let key = self.viewer.key
            let destination: ShortcutID = self.terminal.map { self.showsTerminal($0) } == true ? .focusTerminal : .focusComposer
            ShellState.shared.terminalAutofocus = true
            DispatchQueue.main.async {
                guard self.viewer.key == key, !self.viewer.filesVisible else { return }
                ShellActions.perform(destination, self)
            }
        }
        let unitID = unitForDisplay(target)?.unit_id
        viewer.activate(hostKey + "|" + (unitID ?? "temporary:" + target.id), persistent: unitID != nil)
    }
    func openViewer(_ path: String, pinned: Bool = false, focus: Bool = false) {
        guard let target = terminal else { return }
        activateViewer(target)
        if focus, viewer.compact, explorerOpen { toggleExplorer() }
        viewer.open(ViewerLocation(host: target.host, path: path, local: inventory.first(where: { $0.id == target.host })?.isLocal == true), pinned: pinned, focus: focus)
    }
    var viewerCanCompose: Bool {
        guard let target = terminal else { return false }
        return canCompose(target) && historyHit == nil && chat.contextSession == nil
    }
    func addViewerPath() {
        guard viewerCanCompose, let target = terminal, let tab = viewer.active else { return }
        chat.selectDraft(target, store: self)
        let separator = chat.draft.isEmpty || chat.draft.last?.isWhitespace == true ? "" : "\n"
        chat.draft += separator + tab.location.reference
        chat.persistDraft()
        viewer.showSession()
        ShellActions.perform(.focusComposer, self)
    }
}

@MainActor enum ViewerCommands {
    static func isDescendant(_ view: NSView?) -> Bool {
        var current = view
        while let node = current {
            if node.identifier?.rawValue == "airship-file-viewer" { return true }
            current = node.superview
        }
        return false
    }
    static func mouse(_ event: NSEvent, store: AirshipStore) {
        guard let window = event.window, let content = window.contentView else { return }
        let point = content.convert(event.locationInWindow, from: nil)
        store.viewer.focused = isDescendant(content.hitTest(point))
        if !store.viewer.focused, !(content.hitTest(point) is ExplorerNativeTable) { store.viewer.ownsExplorer = false }
    }
    static func owns(_ store: AirshipStore) -> Bool {
        guard store.viewer.filesVisible else { return false }
        let responder = ((NSApp as NSApplication?)?.keyWindow ?? PreviewWindow.window)?.firstResponder
        if isDescendant(responder as? NSView) { return true }
        if let editor = responder as? NSTextView, editor.isFieldEditor, isDescendant(editor.delegate as? NSView) { return true }
        if responder is ExplorerNativeTable { return store.viewer.ownsExplorer }
        if let responder, !(responder is NSWindow) { return false }
        return store.viewer.focused
    }
    static func route(_ event: NSEvent, store: AirshipStore) -> Bool {
        guard ShellState.shared.mainWindowIsKey, store.sheet == nil, !store.settingsOpen, !store.paletteOpen else { return false }
        if Shortcuts.find(.viewerReopen).chord?.match(event) != nil, !store.viewer.workspace.closed.isEmpty {
            store.viewer.reopen(); return true
        }
        guard owns(store), !store.viewer.popoverOpen else { return false }
        for id: ShortcutID in [.focusComposer, .focusTerminal, .focusList, .chatMode] where Shortcuts.find(id).chord?.match(event) != nil {
            store.viewer.showSession(); ShellActions.perform(id, store); return true
        }
        let mapping: [(ShortcutID, ShortcutID)] = [(.close, .viewerClose), (.filter, .viewerFind), (.findNext, .viewerNextMatch), (.findPrevious, .viewerPreviousMatch), (.sessionNext, .viewerNext), (.sessionPrevious, .viewerPrevious), (.chatSend, .viewerAddPath)]
        for (chord, action) in mapping where Shortcuts.find(chord).chord?.match(event) != nil { perform(action, store); return true }
        if event.keyCode == 53 { if store.viewer.findOpen { store.viewer.findOpen = false } else { store.viewer.showSession() }; return true }
        for shortcut in Shortcuts.scope(.viewer) where shortcut.chord?.match(event) != nil {
            if shortcut.id == .viewerWrap, !(((NSApp as NSApplication?)?.keyWindow ?? PreviewWindow.window)?.firstResponder is ViewerTextView) { return false }
            perform(shortcut.id, store); return true
        }
        for id: ShortcutID in [.pickWhere, .pickAgent, .pickModel] where Shortcuts.find(id).chord?.match(event) != nil { return true }
        return false
    }
    static func enabled(_ id: ShortcutID, _ store: AirshipStore) -> Bool {
        if [.viewerFind, .viewerNextMatch, .viewerPreviousMatch].contains(id), !store.viewer.canFind { return false }
        if id == .viewerWrap, !store.viewer.canWrap { return false }
        if id == .viewerReopen { return !store.viewer.workspace.closed.isEmpty }
        if id == .viewerFocus { return store.viewer.active != nil }
        if id == .viewerAddPath { return owns(store) && store.viewerCanCompose }
        return owns(store) && store.viewer.active != nil
    }
    static func perform(_ id: ShortcutID, _ store: AirshipStore) {
        let viewer = store.viewer
        switch id {
        case .viewerClose: viewer.close()
        case .viewerKeep: viewer.keep()
        case .viewerReopen: viewer.reopen()
        case .viewerFocus:
            if store.explorerOpen { store.toggleExplorer() }
            viewer.showFiles(); viewer.focused = true; viewer.focusRequest += 1
        case .viewerRefresh: viewer.refresh()
        case .viewerFind: if viewer.canFind { viewer.findOpen = true }
        case .viewerNextMatch: if viewer.canFind { viewer.findStep += 1 }
        case .viewerPreviousMatch: if viewer.canFind { viewer.findStep -= 1 }
        case .viewerNext: viewer.cycle(1)
        case .viewerPrevious: viewer.cycle(-1)
        case .viewerWrap: if viewer.canWrap { viewer.updateTab { $0.wrap.toggle() } }
        case .viewerAddPath: store.addViewerPath()
        default: break
        }
    }
}

struct UnitWorkspace: View {
    @Environment(AirshipStore.self) private var store
    let term: TermTarget
    var body: some View {
        ViewerWorkspaceView(term: term, session: SessionWorkspace(term: term))
    }
}
