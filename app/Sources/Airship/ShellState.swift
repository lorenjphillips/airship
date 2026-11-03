import SwiftUI
import AppKit

// MARK: Shell state (selection, focus, two-step confirms)

/// The sidebar's fixed items above the hosts (app.md §3): the Needs-you inbox, the Moves table and History.
enum SidebarPage: String, CaseIterable, Identifiable {
    case needsYou = "needs-you", moves, history
    var id: String { rawValue }
    var title: String {
        switch self { case .needsYou: return "Needs You"; case .moves: return "Moves"; case .history: return "History" }
    }
}

/// A row the keyboard can select (§10): pages, units, other panes, history entries, decisions and hosts. `key`
/// is the string the sidebar's rows are tagged with (`PanelSelection`), so the menu bar, the router and the
/// sidebar share one selection.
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

/// Process-wide state the shell needs that the store does not carry: the selection (shared with the sidebar
/// through `panel`), the page the detail shows when no terminal is open, what is first responder (updated after
/// every key and click), the main window, the sidebar search, the live permission undo and the armed two-step action.
@MainActor @Observable final class ShellState {
    static let shared = ShellState()
    /// The one selection model: the sidebar renders it, the router and the menus move it.
    let panel = PanelSelection()
    var selection: RowID? {
        get { panel.id.flatMap(RowID.init(key:)) }
        set { if let key = newValue?.key { panel.select(key) } else { panel.id = nil } }
    }
    /// What the detail shows while no terminal is open.
    var page: SidebarPage = .needsYou
    var filterFocused = false
    var fieldFocused = false
    var explorerFocused = false
    var chatToolFocused = false
    var terminalFocused = false
    var mainWindowIsKey = true
    var lastTerminal: TermTarget?
    var armed: (id: ShortcutID, key: String, at: Date)?
    /// The sidebar's search field (⌘F); it narrows rows, Needs-you items and moves while it holds text.
    var filterText = ""
    /// Unit › Details (⌘I, Space) asks the selected row to open its popover.
    var detailsRequest: RowID?
    /// Whether the next terminal to open takes the keyboard: a click does, arrowing through the sidebar does not.
    var terminalAutofocus = true
    /// Collapsed host sections, collapsed orchestrators and expanded "Other Terminals" groups in the sidebar.
    var collapsedHosts: Set<String> = []
    var expandedParents: Set<String> = []
    var openPanes: Set<String> = []
    weak var mainWindow: NSWindow?

    private static var isPreview: Bool { ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1" }
    /// The sidebar column (View › Hide Sidebar, ⌃⌘S). Previews ignore the stored value unless
    /// AIRSHIP_SIDEBAR_HIDDEN=1 (UserDefaults are not isolated by HOME).
    var columns: NavigationSplitViewVisibility {
        didSet { if !Self.isPreview { UserDefaults.standard.set(columns == .detailOnly, forKey: "sidebarHidden") } }
    }
    var sidebarHidden: Bool { columns == .detailOnly }
    init() {
        let hidden = Self.isPreview ? ProcessInfo.processInfo.environment["AIRSHIP_SIDEBAR_HIDDEN"] == "1" : UserDefaults.standard.bool(forKey: "sidebarHidden")
        columns = hidden ? .detailOnly : .all
    }
    func toggleSidebar() { withAnimation(Motion.reduced ? nil : Motion.panel) { columns = sidebarHidden ? .all : .detailOnly } }


    /// The shell owns the keyboard: the main window is key, no sheet, palette or field has it.
    func listFocused(_ s: AirshipStore) -> Bool {
        mainWindowIsKey && s.sheet == nil && !s.settingsOpen && !s.paletteOpen && !fieldFocused
    }

    /// The sidebar row the detail is showing: the open terminal's unit or pane, else the current page.
    func shownKey(_ s: AirshipStore) -> String {
        if s.pendingSession != nil { return "draft" }
        guard let t = s.terminal else { return RowID.page(page).key }
        if s.historyHit?.host == t.host, s.historyHit?.unit == t.target { return RowID.page(.history).key }
        return (t.isPane ? RowID.pane(host: t.host, ref: t.target) : RowID.unit(host: t.host, name: t.target)).key
    }

    /// Selects `key` and shows it: a unit or pane opens its terminal, a page or decision shows that page.
    func activate(_ key: String?, _ s: AirshipStore, focusTerminal: Bool? = nil) {
        guard let key else { return }
        if TimingLog.enabled, let event = (NSApp as NSApplication?)?.currentEvent {
            TimingLog.write(String(format: "activate %@ event=%lu age=%.2fs", key, event.type.rawValue, ProcessInfo.processInfo.systemUptime - event.timestamp))
        }
        terminalAutofocus = focusTerminal ?? ((NSApp as NSApplication?)?.currentEvent?.type != .keyDown)
        panel.select(key)
        show(s)
    }

    /// Makes the detail follow the selection (after a click, ↑ ↓ or ⌘1–9).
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
            if let target = s.terminal,
               p != .history || s.historyHit?.host != target.host || s.historyHit?.unit != target.target { s.closeTerminal() }
        case .decision?:
            page = .needsYou
            if s.terminal != nil { s.closeTerminal() }
        default: break
        }
    }

    func refreshFocus() {
        // Preview windows participate in the same responder checks as the live window.
        let preview = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1" ? PreviewWindow.window : nil
        // NSApp is nil outside a running app (unit tests); treat that as no key window.
        let window = (NSApp as NSApplication?)?.keyWindow ?? preview
        let r = window?.firstResponder
        mainWindowIsKey = window != nil && (mainWindow == nil || window === mainWindow || window === preview)
        fieldFocused = r is NSTextView || r is NSTextField
        terminalFocused = r is AirshipGhosttyView
    }

    /// The sidebar's outline view has the keyboard: it moves its own selection with ↑ ↓.
    var sidebarFocused: Bool {
        let preview = Self.isPreview ? PreviewWindow.window : nil
        return ((NSApp as NSApplication?)?.keyWindow ?? preview)?.firstResponder is NSTableView
    }
}
