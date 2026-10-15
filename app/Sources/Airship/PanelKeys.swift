import SwiftUI

/// One chord written the way its key cap reads ("⌥⌘P", "⌘⏎", "⇧⌘A", "Space"), parsed once into a SwiftUI
/// `KeyboardShortcut` (menus) and a `KeyPress` matcher (focus-scoped handlers), so the cap a tooltip or
/// palette row shows and the key that fires cannot disagree (system.md §8.1).
struct KeyChord: Equatable {
    let cap: String
    let key: KeyEquivalent
    let modifiers: EventModifiers

    init?(_ cap: String) {
        var mods: EventModifiers = []
        var rest = Substring(cap)
        loop: while let c = rest.first {
            switch c {
            case "⌃": mods.insert(.control)
            case "⌥": mods.insert(.option)
            case "⇧": mods.insert(.shift)
            case "⌘": mods.insert(.command)
            default: break loop
            }
            rest = rest.dropFirst()
        }
        let special: [String: KeyEquivalent] = ["⏎": .return, "⎋": .escape, "⌫": .delete, "↑": .upArrow, "↓": .downArrow, "←": .leftArrow, "→": .rightArrow, "Space": .space, "Tab": .tab]
        if let k = special[String(rest)] { key = k }
        else if rest.count == 1, let ch = rest.first { key = KeyEquivalent(Character(String(ch).lowercased())) }
        else { return nil }
        modifiers = mods
        self.cap = cap
    }

    var shortcut: KeyboardShortcut { KeyboardShortcut(key, modifiers: modifiers) }

    func matches(_ press: KeyPress) -> Bool {
        guard press.modifiers.intersection([.command, .option, .shift, .control]) == modifiers else { return false }
        if press.key == key { return true }
        return String(press.key.character).lowercased() == String(key.character).lowercased()
    }
}

extension View {
    /// Runs `action` when the chord is pressed while this view or a descendant has focus. Nothing routes while a
    /// text field is first responder, because the field consumes its own keys first (§8.1 rule 4).
    func onChord(_ cap: String, _ action: @escaping () -> Void) -> some View {
        let chord = KeyChord(cap)
        return onKeyPress(phases: .down) { press in
            guard let chord, chord.matches(press) else { return .ignored }
            action(); return .handled
        }
    }

    /// A menu key equivalent from a cap; no-op for `nil` or an unparsable cap.
    @ViewBuilder func chord(_ cap: String?) -> some View {
        if let cap, let c = KeyChord(cap) { keyboardShortcut(c.shortcut) } else { self }
    }
}

/// Native context-menu entries built from the same `AMenuItem`s an `AMenu` popover shows, so the two surfaces
/// list identical actions and keys. A `checked` item is the system check-mark item (a `Toggle` inside a menu is
/// AppKit's own check mark, not a control style).
struct PanelMenuItems: View {
    let items: [AMenuItem]
    var body: some View {
        ForEach(items) { item in
            if item.separatorBefore { Divider() }
            if item.checked {
                Toggle(isOn: Binding(get: { true }, set: { _ in item.action() })) { Text(item.title) }
                    .chord(item.key)
                    .disabled(item.disabledReason != nil)
            } else {
                Button(role: item.destructive ? .destructive : nil) { item.action() } label: { Text(item.title) }
                    .chord(item.key)
                    .disabled(item.disabledReason != nil)
            }
        }
    }
}

/// The ⌘F filter (§8.2) over unit, pane and history names, Needs-you items and move rows; empty or closed
/// matches everything, so the first screenful after typing is all matches.
extension AirshipStore {
    var filterActive: Bool { ShellState.shared.filterOpen && !ShellState.shared.filterText.trimmingCharacters(in: .whitespaces).isEmpty }
    func matchesFilter(_ name: String) -> Bool {
        guard filterActive else { return true }
        return name.localizedCaseInsensitiveContains(ShellState.shared.filterText.trimmingCharacters(in: .whitespaces))
    }
    func hostMatchesFilter(_ host: String) -> Bool {
        let frame = frames[host]
        return (frame?.units ?? []).contains { matchesFilter($0.displayName) }
            || (frame?.other ?? []).contains { matchesFilter($0.title) }
            || (frame?.history ?? []).contains { matchesFilter($0.name ?? $0.id ?? "") }
    }

    /// True when any of the texts matches (a decision's question, asker or host).
    func matchesFilter(any texts: [String?]) -> Bool {
        guard filterActive else { return true }
        return texts.contains { $0.map(matchesFilter) ?? false }
    }
}

/// The main window's width, read by rows and cards to pick their width class (§5.2): narrow < 380,
/// regular 380–520, wide > 520.
private struct PanelWidthKey: EnvironmentKey { static let defaultValue: CGFloat = 440 }
private struct PanelHeightKey: EnvironmentKey { static let defaultValue: CGFloat = 760 }
extension EnvironmentValues {
    var panelWidth: CGFloat { get { self[PanelWidthKey.self] } set { self[PanelWidthKey.self] = newValue } }
    var panelHeight: CGFloat { get { self[PanelHeightKey.self] } set { self[PanelHeightKey.self] = newValue } }
}

/// Keyboard selection over the list (§10 "selection model"): one id over unit, pane and history rows in visual
/// order, owned by `ShellState.shared.panel` so the router, the menu bar and the rows share it. Rows focus
/// themselves when it names them; ↑ ↓ ⌘↑ ⌘↓ move it, ⎋ clears it. Ids are `RowID.key` strings.
@MainActor @Observable final class PanelSelection {
    var id: String?
    var order: [String] = []
    /// Every live list registers its scroll proxy; multiple windows can share the selection.
    var scrollers: [UUID: (String) -> Void] = [:]
    var scroll: ((String) -> Void)? {
        scrollers.isEmpty ? nil : { [scrollers] id in scrollers.values.forEach { $0(id) } }
    }
    /// Every live list registers how it scrolls a rect of its content into view (`PanelView`, through
    /// `ScrollPosition`), keyed by its scroll view; a row hands in its rect and the scroll view it sits in, so
    /// only its own list moves.
    var revealers: [ObjectIdentifier: (CGRect) -> Void] = [:]
    func reveal(rect: CGRect, in scrollView: NSScrollView) { revealers[ObjectIdentifier(scrollView)]?(rect) }
    /// Changes on every keyboard selection; the selected row reveals itself when it sees a new value, so
    /// selecting the same row twice (⌘↓ at the end) still scrolls, while a click never scrolls.
    private(set) var revealToken = 0
    var revealKey: String { "\(revealToken)" }

    func move(_ delta: Int) {
        guard !order.isEmpty else { return }
        let i = id.flatMap { order.firstIndex(of: $0) }
        let j = i.map { min(max($0 + delta, 0), order.count - 1) } ?? (delta > 0 ? 0 : order.count - 1)
        select(order[j])
    }
    func first() { if let f = order.first { select(f) } }
    func last() { if let l = order.last { select(l) } }
    func select(_ target: String) {
        if KeyRouter.debug { NSLog("Airship keys: select %@ (scroll %@)", target, scroll == nil ? "unset" : "set") }
        revealToken += 1
        scroll?(target); id = target
    }
}

/// Scrolls the view into its list whenever `key` changes to a value: the keyboard selection landing on a row,
/// or a Needs-you item expanding. `ScrollViewProxy.scrollTo` cannot reach a row nested inside a lazy section's
/// content (only the section header's id resolves, §10), so the row measures its own rect in the scroll
/// content through its AppKit backing view and the list scrolls to it with `ScrollPosition`, the minimal
/// scroll a list makes for keyboard navigation. `id` is the row's selection key, for the key log.
struct RevealOnKey: ViewModifier {
    let key: String?
    var id: String? = nil
    func body(content: Content) -> some View { content.background(RevealProbe(key: key, id: id)) }
}

private struct RevealProbe: NSViewRepresentable {
    let key: String?
    let id: String?
    func makeNSView(context: Context) -> NSView { NSView(frame: .zero) }
    func updateNSView(_ view: NSView, context: Context) {
        guard let key, key != context.coordinator.last else { return }
        context.coordinator.last = key
        // After the current layout pass, so a row that just appeared has its frame; the rect is in the scroll
        // content's coordinates, y down.
        DispatchQueue.main.async {
            guard let scrollView = view.enclosingScrollView, let document = scrollView.documentView else { return }
            var rect = view.convert(view.bounds, to: document)
            if !document.isFlipped { rect.origin.y = document.bounds.height - rect.maxY }
            if KeyRouter.debug { NSLog("Airship keys: reveal %@ rect=%@", id ?? "-", NSStringFromRect(rect)) }
            ShellState.shared.panel.reveal(rect: rect.insetBy(dx: 0, dy: -Space.x8), in: scrollView)
        }
    }
    func makeCoordinator() -> Coordinator { Coordinator() }
    final class Coordinator { var last: String? }
}

/// Sits in a list's scroll content and hands the list its own `NSScrollView` once it is in a window, so the
/// list can register its revealer under that key (`PanelSelection.revealers`).
struct ListScrollViewProbe: NSViewRepresentable {
    let register: (NSScrollView) -> Void
    let unregister: (NSScrollView) -> Void
    func makeNSView(context: Context) -> Probe { let v = Probe(); v.register = register; v.unregister = unregister; return v }
    func updateNSView(_ nsView: Probe, context: Context) {}
    final class Probe: NSView {
        var register: ((NSScrollView) -> Void)?
        var unregister: ((NSScrollView) -> Void)?
        private weak var registered: NSScrollView?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                if let old = registered, old !== enclosingScrollView { unregister?(old); registered = nil }
                if let sv = enclosingScrollView, registered == nil { registered = sv; register?(sv) }
            }
        }
        deinit { if let old = registered { let f = unregister; DispatchQueue.main.async { f?(old) } } }
    }
}

extension View {
    /// Reveals this row when `key` changes to a value (see `RevealOnKey`); `id` registers it as a built row.
    func reveal(when key: String?, id: String? = nil) -> some View { modifier(RevealOnKey(key: key, id: id)) }
}

/// The key every selectable row shares: ⎋ clears the selection (§8.3). ↑ ↓ ⌘↑ ⌘↓ belong to `KeyRouter`, which
/// moves the one selection whether or not a row has focus; rows never handle them, so nothing moves twice.
struct PanelRowKeys: ViewModifier {
    @Environment(PanelSelection.self) private var selection
    func body(content: Content) -> some View {
        content.onChord("⎋") { selection.id = nil }
    }
}

extension View {
    func panelRowKeys() -> some View { modifier(PanelRowKeys()) }
    /// Tells the router which row owns the keyboard (§8.1 rule 6): while a row has focus it handles its own keys.
    func reportsRowFocus(_ focused: Bool, id: String) -> some View {
        onChange(of: focused) { _, f in ShellState.shared.rowFocus(id, f) }
            .onDisappear { ShellState.shared.rowFocus(id, false) }
    }
}
