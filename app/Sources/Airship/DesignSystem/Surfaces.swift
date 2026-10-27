import SwiftUI
import AppKit

/// Deterministic interaction states for mock previews; never changes application actions.
enum APreviewState { case normal, hover, pressed, focus }
private struct APreviewStateKey: EnvironmentKey { static let defaultValue = APreviewState.normal }
extension EnvironmentValues {
    var aPreviewState: APreviewState { get { self[APreviewStateKey.self] } set { self[APreviewStateKey.self] = newValue } }
}

struct ASurface: ViewModifier {
    var selected = false
    var floating = false
    func body(content: Content) -> some View {
        content.background(floating ? P.raised : P.surface, in: RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
            .stroked(selected ? P.borderStrong : P.border, radius: Radius.r3)
    }
}

struct ASectionHeader: View {
    let title: String
    var body: some View { Text(title).textStyle(.captionMedium).foregroundStyle(P.text3).textCase(nil).frame(minHeight: 24, alignment: .leading) }
}

struct ASidebarRow: ViewModifier {
    let selected: Bool
    @State private var hover = false
    @Environment(\.aIncreasedContrast) private var increasedContrast
    @Environment(\.aPreviewState) private var preview
    func body(content: Content) -> some View {
        content.textStyle(.body).foregroundStyle(P.text)
            .frame(maxWidth: .infinity, minHeight: 32, alignment: .leading).padding(.horizontal, 8)
            .background(selected ? P.active : hover || preview == .hover ? P.hover : .clear,
                        in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(selected && increasedContrast ? P.borderStrong : .clear)
            .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .focusRing(selected && ShellState.shared.mainWindowIsKey && !ShellState.shared.terminalFocused && !ShellState.shared.fieldFocused)
            .onHover { hover = $0 }.animation(Motion.hover, value: hover)
            .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0)).listRowBackground(Color.clear)
    }
}

/// A quiet count, shared by navigation, disclosure rows and attention indicators.
struct ACount: View {
    let count: Int
    var tone: Tone = .neutral
    var suffix = ""
    var body: some View {
        Text((count > 99 ? "99+" : String(count)) + suffix).font(.system(size: 11, design: .monospaced))
            .foregroundStyle(tone == .neutral ? P.text3 : P.tone(tone).fg)
            .frame(width: 28, height: 18, alignment: .trailing)
    }
}

/// Styles the existing list/table and `.searchable` editor without replacing delegates, selection,
/// the field editor, accessibility or keyboard handling. The window structure stays native.
struct AListChrome: NSViewRepresentable {
    var sidebar = true
    var tableWidth: CGFloat? = nil
    func makeCoordinator() -> Coordinator { Coordinator() }
    func makeNSView(context: Context) -> NSView {
        let anchor = NSView(); context.coordinator.anchor = anchor; context.coordinator.sidebar = sidebar
        context.coordinator.start(); return anchor
    }
    func updateNSView(_ view: NSView, context: Context) {
        context.coordinator.tableWidth = tableWidth
        context.coordinator.colors = [P.nsColor("sidebar"), P.nsColor("canvas"), P.nsColor("inset"), P.nsColor("text"), P.nsColor("accent"), P.nsColor("text3")]
        let coordinator = context.coordinator
        DispatchQueue.main.async { [weak coordinator] in coordinator?.polish() }
    }
    static func dismantleNSView(_ view: NSView, coordinator: Coordinator) { coordinator.timer?.invalidate() }
    final class Coordinator {
        weak var anchor: NSView?
        var sidebar = true
        var tableWidth: CGFloat?
        var colors: [NSColor] = []
        var timer: Timer?
        var passes = 0
        var widths: [ObjectIdentifier: CGFloat] = [:]
        var observers: [NSObjectProtocol] = []
        static let emptySearchImage = NSImage(size: NSSize(width: 16, height: 16))
        deinit { for o in observers { NotificationCenter.default.removeObserver(o) } }
        func start() {
            // SwiftUI installs search and table views after the first hosting-view layout.
            timer = Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { [weak self] timer in
                guard let self else { timer.invalidate(); return }
                self.polish(); self.passes += 1
                if self.passes >= 8 { timer.invalidate() }
            }
            for name in [NSText.didBeginEditingNotification, NSText.didEndEditingNotification, NSTableView.selectionDidChangeNotification, NSWindow.didResizeNotification] {
                observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                    DispatchQueue.main.async { self?.polish() }
                })
            }
        }
        func polish() {
            guard let anchor, let window = anchor.window, colors.count == 6 else { return }
            let area = anchor.convert(anchor.bounds, to: nil)
            func walk(_ view: NSView) {
                let frame = view.convert(view.bounds, to: nil)
                if let table = view as? NSTableView, abs(frame.minX - area.minX) < 40 || area.intersects(frame) {
                    table.backgroundColor = colors[sidebar ? 0 : 1]
                    if table.usesAlternatingRowBackgroundColors { table.usesAlternatingRowBackgroundColors = false }
                    if table.rowHeight != (sidebar ? 32 : 36) { table.rowHeight = sidebar ? 32 : 36 }
                    if sidebar {
                        if table.selectionHighlightStyle != .none { table.selectionHighlightStyle = .none }
                        if table.intercellSpacing != .zero { table.intercellSpacing = .zero }
                        if let outline = table as? NSOutlineView, outline.indentationPerLevel != 0 { outline.indentationPerLevel = 0 }
                        table.focusRingType = .none
                    }
                    else {
                        for column in table.tableColumns {
                            column.headerCell.font = .systemFont(ofSize: 11, weight: .medium)
                            column.headerCell.textColor = colors[5]
                        }
                        for row in 0..<table.numberOfRows { table.rowView(atRow: row, makeIfNecessary: false)?.isEmphasized = false }
                        let width = tableWidth ?? table.enclosingScrollView?.contentSize.width ?? frame.width
                        let id = ObjectIdentifier(table)
                        if width > 0, widths[id] != width || passes < 8 {
                            widths[id] = width
                            let fractions: [CGFloat] = table.tableColumns.count == 5 ? [0.23, 0.19, 0.26, 0.12, 0.20] : [0.30, 0.17, 0.17, 0.36]
                            if table.tableColumns.count == fractions.count {
                                table.columnAutoresizingStyle = .noColumnAutoresizing
                                // The inset table adds 16 pt between content columns and 16 pt at each edge.
                                let contentWidth = max(240, width - 32 - CGFloat(fractions.count - 1) * 16)
                                for (column, fraction) in zip(table.tableColumns, fractions) {
                                    column.minWidth = 32; column.maxWidth = 10000; column.width = floor(contentWidth * fraction)
                                }
                            }
                        }
                    }
                }
                if sidebar, let field = view as? NSSearchField {
                    // Keep SwiftUI's native search field AND cell, including its keyboard/focus routing.
                    // Its editor frame outsets the native row slot; clip only the custom chrome to that slot.
                    field.isBezeled = false; field.isBordered = false; field.drawsBackground = false
                    field.focusRingType = .none; field.font = .systemFont(ofSize: 13); field.textColor = colors[3]
                    field.placeholderAttributedString = NSAttributedString(string: field.placeholderString ?? "Filter", attributes: [
                        .foregroundColor: colors[5], .font: NSFont.systemFont(ofSize: 13),
                    ])
                    field.wantsLayer = true
                    let areaInField = anchor.convert(anchor.bounds, to: field)
                    let slot = NSRect(x: max(0, areaInField.minX + 16), y: 0,
                                      width: max(0, areaInField.width - 32), height: field.bounds.height)
                    let mask = CAShapeLayer()
                    mask.path = CGPath(roundedRect: slot, cornerWidth: 7, cornerHeight: 7, transform: nil)
                    field.layer?.mask = mask
                    field.layer?.backgroundColor = colors[2].cgColor
                    field.layer?.borderWidth = 0
                    let border = (field.layer?.sublayers?.first { $0.name == "airship-search-border" } as? CAShapeLayer) ?? CAShapeLayer()
                    if border.superlayer == nil { border.name = "airship-search-border"; field.layer?.addSublayer(border) }
                    let increased = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast || ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_CONTRAST"] == "high"
                    let width: CGFloat = field.currentEditor() != nil ? 1.5 : increased ? 1 : 1 / window.backingScaleFactor
                    border.path = CGPath(roundedRect: slot.insetBy(dx: width / 2, dy: width / 2), cornerWidth: 7, cornerHeight: 7, transform: nil)
                    border.fillColor = nil; border.lineWidth = width
                    border.strokeColor = (field.currentEditor() != nil ? colors[4] : P.nsColor("borderStrong")).cgColor
                    // A transparent image preserves the native search cell's text/clear-button layout.
                    // The filter needs no decorative magnifier; the toolbar owns the search action.
                    if let cell = field.cell as? NSSearchFieldCell {
                        cell.searchButtonCell?.image = Self.emptySearchImage
                    }

                }
                for child in view.subviews { walk(child) }
            }
            if let root = window.contentView { walk(root) }
        }
    }
}

struct ATableFinish: ViewModifier {
    func body(content: Content) -> some View {
        GeometryReader { geometry in
            content.textStyle(.body).foregroundStyle(P.text)
                .frame(width: geometry.size.width, height: geometry.size.height)
                .scrollContentBackground(.hidden).background(P.surface)
                .background(AListChrome(sidebar: false, tableWidth: geometry.size.width))
                .clipShape(RoundedRectangle(cornerRadius: Radius.r3, style: .continuous))
                .stroked(P.border, radius: Radius.r3)
        }
        .padding(20)
    }
}

/// Borderless menu trigger sized to the toolbar's custom icon buttons.
struct AToolbarMenuLabel: View {
    let symbol: String
    var width: CGFloat = 28
    @Environment(\.aIncreasedContrast) private var increasedContrast
    @State private var hover = false
    @Environment(\.isEnabled) private var enabled
    var body: some View {
        Image(systemName: symbol).font(.system(size: width == 20 ? 10 : 14))
            .foregroundStyle(hover ? P.text : P.text2).frame(width: width, height: 28)
            .background(hover && enabled ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(increasedContrast ? P.borderStrong : .clear)
            .opacity(enabled ? 1 : 0.4).onHover { hover = $0 }
    }
}

struct AIconMenu<Content: View>: View {
    var symbol = "ellipsis"
    var width: CGFloat = 28
    @FocusState private var focused: Bool
    let help: String
    @ViewBuilder var content: Content
    var body: some View {
        AToolbarMenuLabel(symbol: symbol, width: width)
            .overlay {
                Menu { content } label: { Label(help, systemImage: symbol) }
                    .menuStyle(.borderlessButton).menuIndicator(.hidden)
                    .frame(width: width, height: 28).opacity(0.01)
                    .focused($focused).focusEffectDisabled()
                    .accessibilityLabel(help)
            }
            .focusRing(focused).help(help)
    }
}
