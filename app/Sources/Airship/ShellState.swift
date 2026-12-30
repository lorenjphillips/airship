import SwiftUI
import AppKit

enum SidebarPage: String, CaseIterable, Identifiable {
    case needsYou = "needs-you", moves, history
    var id: String { rawValue }
    var title: String {
        switch self { case .needsYou: return "Needs You"; case .moves: return "Moves"; case .history: return "History" }
    }
}

struct HistoryFocus: Equatable { let host: String; let unit: String }

enum RowID: Hashable {
    case unit(host: String, name: String)
    case pane(host: String, ref: String)
    case history(host: String, id: String)
    case decision(id: String)
    case host(String)
    case page(SidebarPage)

    var key: String {
        switch self {
        case .unit(let h, let n): return "unit:\(h):\(n)"
        case .pane(let h, let r): return "pane:\(h):\(r)"
        case .history(let h, let i): return "history:\(h):\(i)"
        case .decision(let id): return "decision:\(id)"
        case .host(let h): return "host:\(h)"
        case .page(let p): return "page:\(p.rawValue)"
        }
    }
    init?(key: String) {
        let parts = key.split(separator: ":", maxSplits: 2, omittingEmptySubsequences: false).map(String.init)
        switch (parts.first, parts.count) {
        case ("unit", 3): self = .unit(host: parts[1], name: parts[2])
        case ("pane", 3): self = .pane(host: parts[1], ref: parts[2])
        case ("history", 3): self = .history(host: parts[1], id: parts[2])
        case ("decision", 2): self = .decision(id: parts[1])
        case ("host", 2): self = .host(parts[1])
        case ("page", 2): if let p = SidebarPage(rawValue: parts[1]) { self = .page(p) } else { return nil }
        default: return nil
        }
    }
    var host: String? {
        switch self {
        case .unit(let h, _), .pane(let h, _), .history(let h, _), .host(let h): return h
        case .decision, .page: return nil
        }
    }
}

@MainActor @Observable final class ShellState {
    static let shared = ShellState()
    let panel = PanelSelection()
    var selection: RowID? {
        get { panel.id.flatMap(RowID.init(key:)) }
        set { if let key = newValue?.key { panel.select(key) } else { panel.id = nil } }
    }
    var page: SidebarPage = .needsYou
    var filterFocused = false
    var fieldFocused = false
    var explorerFocused = false
    private(set) var sidebarFocused = false
    var chatToolFocused = false
    var terminalFocused = false
    var mainWindowIsKey = true
    var lastTerminal: TermTarget?
    var historyFocus: HistoryFocus?
    var armed: (id: ShortcutID, key: String, at: Date)?
    var filterText = ""
    var detailsRequest: RowID?
    var terminalAutofocus = true
    var collapsedHosts: Set<String> = []
    var expandedParents: Set<String> = []
    var openPanes: Set<String> = []
    weak var mainWindow: NSWindow?
    private(set) weak var sidebarTable: NSTableView?
    @ObservationIgnored private weak var sidebarFocusRequest: NSWindow?

    private static let isPreview = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1"
    var columns: NavigationSplitViewVisibility {
        didSet {
            if sidebarHidden { sidebarFocusRequest = nil; sidebarFocused = false }
            if !Self.isPreview { UserDefaults.standard.set(sidebarHidden, forKey: "sidebarHidden") }
        }
    }
    var sidebarHidden: Bool { columns == .detailOnly }
    init() {
        let hidden = Self.isPreview ? ProcessInfo.processInfo.environment["AIRSHIP_SIDEBAR_HIDDEN"] == "1" : UserDefaults.standard.bool(forKey: "sidebarHidden")
        columns = hidden ? .detailOnly : .all
    }
    func toggleSidebar() { withAnimation(Motion.reduced ? nil : Motion.panel) { columns = sidebarHidden ? .all : .detailOnly } }

    func listFocused(_ s: AirshipStore) -> Bool {
        mainWindowIsKey && s.sheet == nil && !s.settingsOpen && !s.paletteOpen && !fieldFocused
    }

    func shownKey(_ s: AirshipStore) -> String {
        if s.pendingSession != nil { return "draft" }
        guard let t = s.terminal else { return RowID.page(page).key }
        if s.historyHit?.host == t.host, s.historyHit?.unit == t.target { return RowID.page(.history).key }
        return (t.isPane ? RowID.pane(host: t.host, ref: t.target) : RowID.unit(host: t.host, name: t.target)).key
    }

    func activate(_ key: String?, _ s: AirshipStore, focusTerminal: Bool? = nil) {
        guard let key else { return }
        terminalAutofocus = focusTerminal ?? ((NSApp as NSApplication?)?.currentEvent?.type != .keyDown)
        panel.select(key)
        show(s)
    }

    func show(_ s: AirshipStore) {
        switch selection {
        case .unit(let h, let n)?:
            if s.terminal?.host != h || s.terminal?.target != n { s.openTerminal(h, n) }
        case .pane(let h, let ref)?:
            s.terminalModes[h + "|" + ref] = true
            if s.terminal?.host != h || s.terminal?.target != ref {
                s.openTerminal(h, ref, title: s.frames[h]?.other?.first { $0.paneRef == ref }?.title)
            }
        case .page(let p)?:
            page = p
            if s.pendingSession != nil || s.terminal.map({ target in
                p != .history || s.historyHit?.host != target.host || s.historyHit?.unit != target.target
            }) == true { s.closeTerminal() }
        case .decision?:
            page = .needsYou
            if s.terminal != nil { s.closeTerminal() }
        default: break
        }
    }

    private var focusWindow: NSWindow? {
        (NSApp as NSApplication?)?.keyWindow ?? (Self.isPreview ? PreviewWindow.window : nil)
    }

    func requestSidebarFocus(in window: NSWindow) {
        guard window === focusWindow else { return }
        sidebarFocusRequest = window
        if sidebarHidden { columns = .all }
        else { focusSidebarIfReady() }
    }

    func mountSidebarTable(_ table: NSTableView) {
        if sidebarTable !== table { sidebarTable = table }
        focusSidebarIfReady()
        refreshSidebarFocus()
    }

    func unmountSidebarTable(_ table: NSTableView) {
        guard sidebarTable === table else { return }
        sidebarTable = nil
        refreshSidebarFocus()
    }

    private func focusSidebarIfReady() {
        guard !sidebarHidden, let window = sidebarFocusRequest, window === focusWindow,
              let table = sidebarTable, table.window === window,
              !table.isHiddenOrHasHiddenAncestor, !table.visibleRect.isEmpty,
              window.makeFirstResponder(table), window.firstResponder === table else { return }
        sidebarFocusRequest = nil
        AFocus.keyboard = true
        refreshFocus()
    }

    func refreshSidebarFocus() {
        let focused = !sidebarHidden && sidebarTable.map { focusWindow?.firstResponder === $0 } == true
        if sidebarFocused != focused { sidebarFocused = focused }
    }

    func refreshFocus() {
        let preview = Self.isPreview ? PreviewWindow.window : nil
        let window = focusWindow
        let r = window?.firstResponder
        let key = window != nil && (mainWindow == nil || window === mainWindow || window === preview)
        let field = r is NSTextView || r is NSTextField, terminal = r is AirshipGhosttyView
        if mainWindowIsKey != key { mainWindowIsKey = key }
        if fieldFocused != field { fieldFocused = field }
        if terminalFocused != terminal { terminalFocused = terminal }
        if let request = sidebarFocusRequest, request !== window { sidebarFocusRequest = nil }
        refreshSidebarFocus()
    }
}
