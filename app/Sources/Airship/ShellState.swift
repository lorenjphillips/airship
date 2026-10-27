import SwiftUI
import AppKit

// MARK: Shell state (selection, focus, two-step confirms)

/// A row the keyboard can select (§10): units, other panes, history entries, decisions and host headers in
/// visual order. `key` is the string id the list's rows carry (`PanelSelection`), so the menu bar, the router
/// and the rows share one selection.
enum RowID: Hashable {
    case unit(host: String, name: String)
    case pane(host: String, ref: String)
    case history(host: String, id: String)
    case decision(id: String)
    case host(String)

    var key: String {
        switch self {
        case .unit(let h, let n): return "unit:\(h):\(n)"
        case .pane(let h, let r): return "pane:\(h):\(r)"
        case .history(let h, let i): return "history:\(h):\(i)"
        case .decision(let id): return "decision:\(id)"
        case .host(let h): return "host:\(h)"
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
        default: return nil
        }
    }
    var host: String? {
        switch self {
        case .unit(let h, _), .pane(let h, _), .history(let h, _), .host(let h): return h
        case .decision: return nil
        }
    }
}

/// Process-wide state the shortcut layer needs that the store does not carry: the keyboard selection (shared
/// with the list's rows through `panel`), what is first responder (updated after every key and click), the main
/// window, the list filter, the live permission undo and the armed two-step action.
@MainActor @Observable final class ShellState {
    static let shared = ShellState()
    /// The one selection model: rows render it, the router and the menus move it.
    let panel = PanelSelection()
    var selection: RowID? {
        get { panel.id.flatMap(RowID.init(key:)) }
        set { if let key = newValue?.key { panel.select(key) } else { panel.id = nil } }
    }
    var fieldFocused = false
    var terminalFocused = false
    var mainWindowIsKey = true
    var listOverTerminal = false
    var lastTerminal: TermTarget?
    var armed: (id: ShortcutID, key: String, at: Date)?
    /// ⌘F: the filter field under the header and its text (§8.2).
    var filterOpen = false
    var filterText = ""
    /// The Unit › Details menu item asks the selected row to open its popover.
    var detailsRequest: RowID?
    /// The row that has SwiftUI focus, if any: it owns the list keys (⏎ ⎋ ↑ ↓ Space …) and the router stands back.
    var focusedRow: String?
    func rowFocus(_ id: String, _ focused: Bool) { if focused { focusedRow = id } else if focusedRow == id { focusedRow = nil } }
    /// The last permission change, undoable for 30 s through Edit › Undo (⌘Z) while no field is focused.
    var permissionUndo: (label: String, expires: Date, action: () -> Void)?
    weak var mainWindow: NSWindow?

    /// Window width from which the shell splits into sidebar | content (below it: list only, terminal overlays).
    static let splitFrom: CGFloat = 820
    private static var isPreview: Bool { ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1" }
    /// The sidebar is hidden (⌃⌘S): in split mode the content fills the window. Ignored in list mode. Previews
    /// ignore the stored value unless AIRSHIP_SIDEBAR_HIDDEN=1 (UserDefaults are not isolated by HOME).
    var sidebarHidden: Bool {
        didSet { if !Self.isPreview { UserDefaults.standard.set(sidebarHidden, forKey: "sidebarHidden") } }
    }
    init() {
        if Self.isPreview { sidebarHidden = ProcessInfo.processInfo.environment["AIRSHIP_SIDEBAR_HIDDEN"] == "1" }
        else { sidebarHidden = UserDefaults.standard.bool(forKey: "sidebarHidden") }
    }
    func toggleSidebar() { withAnimation(Motion.reduced ? nil : Motion.panel) { sidebarHidden.toggle() } }
    /// Whether the main window is wide enough for the split shell.
    var isSplit: Bool {
        let preview = Self.isPreview ? PreviewWindow.window : nil
        return ((mainWindow ?? preview)?.contentView?.bounds.width ?? 0) >= Self.splitFrom
    }

    var undoLive: Bool { permissionUndo.map { $0.expires > Date() } ?? false }

    /// The list owns the keyboard: the main window is key, no sheet, palette or field has it.
    func listFocused(_ s: AirshipStore) -> Bool {
        mainWindowIsKey && s.sheet == nil && !s.settingsOpen && !s.paletteOpen && !fieldFocused
    }

    func refreshFocus() {
        // Preview windows participate in the same responder checks as the live window.
        let preview = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW"] == "1" ? PreviewWindow.window : nil
        let window = NSApp.keyWindow ?? preview
        let r = window?.firstResponder
        mainWindowIsKey = window != nil && (mainWindow == nil || window === mainWindow || window === preview)
        fieldFocused = r is NSTextView || r is NSTextField
        terminalFocused = r is AirshipGhosttyView
    }
}
