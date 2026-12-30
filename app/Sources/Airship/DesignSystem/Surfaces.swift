import SwiftUI
import AppKit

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
    var body: some View { Text(title).textStyle(.captionMedium).foregroundStyle(P.text3).textCase(nil).frame(minHeight: Space.groupH, alignment: .leading) }
}

struct ASidebarRow: ViewModifier {
    let selected: Bool
    @State private var hover = false
    @Environment(\.aIncreasedContrast) private var increasedContrast
    @Environment(\.aPreviewState) private var preview
    func body(content: Content) -> some View {
        content.textStyle(.body).foregroundStyle(P.text)
            .frame(maxWidth: .infinity, minHeight: Space.sidebarRowHeight, alignment: .leading).padding(.horizontal, 8)
            .background(selected ? P.active : hover || preview == .hover ? P.hover : .clear,
                        in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(selected && increasedContrast ? P.borderStrong : .clear)
            .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .focusRing(selected && ShellState.shared.sidebarFocused)
            .onHover { hover = $0 }.animation(Motion.hover, value: hover)
            .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0)).listRowBackground(Color.clear)
    }
}

struct ACount: View {
    let count: Int
    var tone: Tone = .neutral
    var suffix = ""
    var body: some View {
        Text((count > 99 ? "99+" : String(count)) + suffix).font(.appSystem(size: 11, design: .monospaced))
            .foregroundStyle(tone == .neutral ? P.text3 : P.tone(tone).fg)
            .frame(width: Space.scaled(28), height: Space.scaled(18), alignment: .trailing)
    }
}

struct AListChrome: NSViewRepresentable {
    var sidebar = true
    var tableWidth: CGFloat? = nil
    var sidebarVisible = true
    func makeCoordinator() -> Coordinator { Coordinator() }
    func makeNSView(context: Context) -> NSView {
        let anchor = Anchor(); context.coordinator.anchor = anchor; context.coordinator.sidebar = sidebar
        if sidebar { anchor.coordinator = context.coordinator }
        context.coordinator.start(); return anchor
    }
    func updateNSView(_ view: NSView, context: Context) {
        context.coordinator.rowHeight = sidebar ? Space.sidebarRowHeight : Space.scaled(36)
        context.coordinator.headerFontSize = Space.scaled(11)
        context.coordinator.tableWidth = tableWidth
        context.coordinator.sidebarVisible = sidebarVisible
        context.coordinator.colors = [P.nsColor("sidebar"), P.nsColor("canvas"), P.nsColor("inset"), P.nsColor("text"), P.nsColor("accent"), P.nsColor("text3")]
        let coordinator = context.coordinator
        DispatchQueue.main.async { [weak coordinator] in coordinator?.polish() }
    }
    static func dismantleNSView(_ view: NSView, coordinator: Coordinator) {
        coordinator.timer?.invalidate()
        coordinator.anchor = nil
        coordinator.setSidebarTable(nil)
    }

    final class Anchor: NSView {
        weak var coordinator: Coordinator?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            DispatchQueue.main.async { [weak self] in self?.coordinator?.polish() }
        }
        override func setFrameSize(_ newSize: NSSize) {
            let changed = newSize != frame.size
            super.setFrameSize(newSize)
            if changed, coordinator != nil { DispatchQueue.main.async { [weak self] in self?.coordinator?.polish() } }
        }
    }

    @MainActor
    final class Coordinator {
        weak var anchor: NSView?
        var sidebar = true
        var sidebarVisible = true
        private weak var sidebarTable: NSTableView?
        var rowHeight = Space.sidebarRowHeight
        var headerFontSize: CGFloat = 11
        var tableWidth: CGFloat?
        var colors: [NSColor] = []
        var timer: Timer?
        var passes = 0
        var widths: [ObjectIdentifier: CGFloat] = [:]
        var observers: [NSObjectProtocol] = []
        let tables = NSHashTable<NSTableView>.weakObjects()
        deinit { for o in observers { NotificationCenter.default.removeObserver(o) } }
        func start() {
            timer = Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { [weak self] timer in
                MainActor.assumeIsolated {
                    guard let self else { timer.invalidate(); return }
                    self.polish(); self.passes += 1
                    if self.passes >= 8 { timer.invalidate() }
                }
            }
            for name in [NSText.didBeginEditingNotification, NSText.didEndEditingNotification, NSTableView.selectionDidChangeNotification, NSWindow.didResizeNotification] {
                observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                    DispatchQueue.main.async { self?.polish() }
                })
            }
        }
        func polish() {
            if sidebar {
                setSidebarTable(sidebarVisible ? anchor.flatMap(tableInSidebarColumn) : nil)
            }
            guard let anchor, let window = anchor.window, colors.count == 6 else { return }
            let area = anchor.convert(anchor.bounds, to: nil)
            func style(_ table: NSTableView, _ frame: NSRect) {
                if !sidebar { tables.add(table) }
                let background = sidebar && AWindowChrome.usesNativeSurfaces ? NSColor.clear : colors[sidebar ? 0 : 1]
                if table.backgroundColor != background { table.backgroundColor = background }
                if table.usesAlternatingRowBackgroundColors { table.usesAlternatingRowBackgroundColors = false }
                if table.rowHeight != rowHeight { table.rowHeight = rowHeight }
                if sidebar {
                    if table.selectionHighlightStyle != .none { table.selectionHighlightStyle = .none }
                    if table.intercellSpacing != .zero { table.intercellSpacing = .zero }
                    if let outline = table as? NSOutlineView, outline.indentationPerLevel != 0 { outline.indentationPerLevel = 0 }
                    if table.focusRingType != .none { table.focusRingType = .none }
                }
                else {
                    for column in table.tableColumns {
                        column.headerCell.font = .systemFont(ofSize: headerFontSize, weight: .medium)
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
                            let contentWidth = max(240, width - 32 - CGFloat(fractions.count - 1) * 16)
                            for (column, fraction) in zip(table.tableColumns, fractions) {
                                column.minWidth = 32; column.maxWidth = 10000; column.width = floor(contentWidth * fraction)
                            }
                        }
                    }
                }
            }
            if sidebar {
                if let sidebarTable { style(sidebarTable, area) }
                return
            }
            let known = tables.allObjects.filter { $0.window === window }
            if passes >= 8, !known.isEmpty {
                for table in known { style(table, table.convert(table.bounds, to: nil)) }
                return
            }
            func walk(_ view: NSView) {
                let frame = view.convert(view.bounds, to: nil)
                if let table = view as? NSTableView, abs(frame.minX - area.minX) < 40 || area.intersects(frame) { style(table, frame) }
                for child in view.subviews { walk(child) }
            }
            if let root = window.contentView { walk(root) }
        }

        func setSidebarTable(_ table: NSTableView?) {
            if let previous = sidebarTable, previous !== table { ShellState.shared.unmountSidebarTable(previous) }
            sidebarTable = table
            if let table { ShellState.shared.mountSidebarTable(table) }
        }

        private func tableInSidebarColumn(_ anchor: NSView) -> NSTableView? {
            guard anchor.window != nil, !anchor.isHiddenOrHasHiddenAncestor, !anchor.visibleRect.isEmpty else { return nil }
            func find(_ view: NSView) -> NSTableView? {
                guard !view.isHidden else { return nil }
                if let table = view as? NSTableView, !table.visibleRect.isEmpty { return table }
                for child in view.subviews {
                    if let table = find(child) { return table }
                }
                return nil
            }
            var column = anchor
            while let parent = column.superview {
                if parent is NSSplitView {
                    if let sidebarTable, sidebarTable.isDescendant(of: column),
                       !sidebarTable.isHiddenOrHasHiddenAncestor, !sidebarTable.visibleRect.isEmpty { return sidebarTable }
                    return find(column)
                }
                column = parent
            }
            return nil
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

struct AToolbarMenuLabel: View {
    let symbol: String
    var width: CGFloat = 28
    @Environment(\.aIncreasedContrast) private var increasedContrast
    @State private var hover = false
    @Environment(\.isEnabled) private var enabled
    var body: some View {
        Image(systemName: symbol).font(.appSystem(size: width == 20 ? 10 : 14))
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
