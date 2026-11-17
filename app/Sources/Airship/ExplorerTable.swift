import AppKit
import SwiftUI

struct ExplorerTable: NSViewRepresentable {
    let rows: [ExplorerListings.Row]
    let revision: UInt
    let root: String
    let cwd: String?
    let unitTitle: String?
    let expanded: Set<String>
    let selected: Set<String>
    @Binding var selection: Set<String>
    let hidden: Bool
    let revealRequest: UUID
    let toggle: (String) -> Void
    let toggleHidden: () -> Void
    let reveal: () -> Void
    let disclose: (Bool) -> Void
    let menu: ([String], String) -> [AMenuItem]
    let command: (ShortcutID) -> Void
    var openFile: (String, Bool) -> Void = { _, _ in }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> ExplorerScrollView {
        let scroll = ExplorerScrollView()
        let table = ExplorerNativeTable()
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("files"))
        table.addTableColumn(column)
        table.autoresizingMask = [.width]
        table.style = .plain
        table.headerView = nil
        table.rowHeight = Space.rowH1
        table.intercellSpacing = .zero
        table.usesAutomaticRowHeights = false
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.selectionHighlightStyle = .none
        table.focusRingType = .none
        table.backgroundColor = .clear
        table.allowsMultipleSelection = true
        table.dataSource = context.coordinator
        table.delegate = context.coordinator
        table.target = context.coordinator
        table.doubleAction = #selector(Coordinator.openSelection)
        table.owner = context.coordinator
        table.setDraggingSourceOperationMask(.copy, forLocal: false)
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.scrollerStyle = .overlay
        scroll.autohidesScrollers = true
        scroll.hasHorizontalScroller = false
        scroll.drawsBackground = false
        scroll.automaticallyAdjustsContentInsets = false
        scroll.contentInsets = NSEdgeInsets(top: 8, left: 8, bottom: 0, right: 8)
        scroll.verticalScrollElasticity = .allowed
        scroll.horizontalScrollElasticity = .none
        context.coordinator.table = table
        scroll.settled = { [weak coordinator = context.coordinator] in coordinator?.applyPending() }
        context.coordinator.applyPending()
        return scroll
    }

    func updateNSView(_ scroll: ExplorerScrollView, context: Context) {
        context.coordinator.pending = self
        context.coordinator.pendingHeight = Space.rowH1
        context.coordinator.theme = ThemeState.shared.revision
        context.coordinator.focus = AFocus.shared.viaKeyboard && ShellState.shared.mainWindowIsKey && !ShellState.shared.terminalFocused && !ShellState.shared.fieldFocused
        context.coordinator.applyPending()
    }

    static func dismantleNSView(_ scroll: ExplorerScrollView, coordinator: Coordinator) {
        scroll.stop()
        coordinator.table?.delegate = nil
        coordinator.table?.dataSource = nil
    }

    @MainActor final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        var value: ExplorerTable
        var pending: ExplorerTable?
        weak var table: ExplorerNativeTable?
        var pendingHeight = Space.rowH1
        var theme = 0
        var appliedTheme = 0
        var focus = false
        var appliedFocus = false
        var style = ExplorerCell.Style()
        var appliedReveal: UUID?
        var applying = false

        init(_ value: ExplorerTable) { self.value = value; pending = value }

        func applyPending() {
            guard let table, let next = pending, (table.enclosingScrollView as? ExplorerScrollView)?.scrolling != true else { return }
            pending = nil
            applying = true
            defer { applying = false }
            let resized = table.rowHeight != pendingHeight
            let selectionChanged = value.selected != next.selected
            let changed = value.revision != next.revision || table.numberOfRows != next.rows.count + 1
            let appearance = focus != appliedFocus || theme != appliedTheme || resized || value.cwd != next.cwd || value.unitTitle != next.unitTitle || value.expanded != next.expanded || value.selected != next.selected || value.hidden != next.hidden || value.root != next.root
            let headerChanged = theme != appliedTheme || resized || value.root != next.root || value.hidden != next.hidden || (value.cwd == nil) != (next.cwd == nil)
            let first = table.rows(in: table.visibleRect).location
            let anchor = first > 0 && first <= value.rows.count ? value.rows[first - 1].id : nil
            let clip = table.enclosingScrollView?.contentView
            let offset = (clip?.bounds.minY ?? 0) - (first == NSNotFound ? 0 : table.rect(ofRow: first).minY)
            if theme != appliedTheme || resized { style = ExplorerCell.Style() }
            value = next
            appliedTheme = theme
            appliedFocus = focus
            if resized {
                table.rowHeight = pendingHeight
                table.noteHeightOfRows(withIndexesChanged: IndexSet(integersIn: 0..<table.numberOfRows))
            }
            if changed { table.noteNumberOfRowsChanged() }
            if changed || appearance {
                table.enumerateAvailableRowViews { row, index in
                    if let cell = row.view(atColumn: 0) as? ExplorerCell { self.configure(cell, row: index) }
                    else if headerChanged, let host = row.view(atColumn: 0) as? NSHostingView<AnyView> { host.rootView = self.header() }
                }
            }
            if changed || resized, let anchor, let index = value.rows.firstIndex(where: { $0.id == anchor }), let clip {
                clip.scroll(to: NSPoint(x: clip.bounds.minX, y: table.rect(ofRow: index + 1).minY + offset))
                table.enclosingScrollView?.reflectScrolledClipView(clip)
            }
            if changed || selectionChanged {
                let selected = IndexSet(value.rows.enumerated().compactMap { value.selected.contains($0.element.id) ? $0.offset + 1 : nil })
                if selected != table.selectedRowIndexes { table.selectRowIndexes(selected, byExtendingSelection: false) }
            }
            if appliedReveal != value.revealRequest, let cwd = value.cwd {
                if cwd == value.root { appliedReveal = value.revealRequest }
                else if let index = value.rows.firstIndex(where: { $0.id == cwd }) {
                    if let scroll = table.enclosingScrollView {
                        let clip = scroll.contentView
                        let bottom = max(-scroll.contentInsets.top, table.frame.maxY + scroll.contentInsets.bottom - clip.bounds.height)
                        let y = min(bottom, max(-scroll.contentInsets.top, table.rect(ofRow: index + 1).midY - clip.bounds.height / 2))
                        clip.scroll(to: NSPoint(x: clip.bounds.minX, y: y))
                        scroll.reflectScrolledClipView(clip)
                    }
                    appliedReveal = value.revealRequest
                }
            }
        }

        func numberOfRows(in tableView: NSTableView) -> Int { value.rows.count + 1 }
        func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { row > 0 }
        func tableView(_ tableView: NSTableView, isGroupRow row: Int) -> Bool { row == 0 }
        func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat { row == 0 ? 48 : tableView.rowHeight }
        func tableView(_ tableView: NSTableView, typeSelectStringFor tableColumn: NSTableColumn?, row: Int) -> String? {
            row > 0 && row <= value.rows.count ? value.rows[row - 1].entry.name : nil
        }

        func tableViewSelectionDidChange(_ notification: Notification) {
            guard !applying, let table else { return }
            let selection = Set(table.selectedRowIndexes.compactMap { $0 > 0 && $0 <= value.rows.count ? value.rows[$0 - 1].id : nil })
            value.selection = selection
        }

        func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
            if row == 0 {
                let identifier = NSUserInterfaceItemIdentifier("explorer-header")
                let host = tableView.makeView(withIdentifier: identifier, owner: nil) as? NSHostingView<AnyView> ?? NSHostingView(rootView: header())
                host.sizingOptions = []
                host.identifier = identifier
                host.rootView = header()
                return host
            }
            let identifier = NSUserInterfaceItemIdentifier("explorer-file")
            let cell = tableView.makeView(withIdentifier: identifier, owner: nil) as? ExplorerCell ?? ExplorerCell()
            cell.identifier = identifier
            configure(cell, row: row)
            return cell
        }

        func configure(_ cell: ExplorerCell, row: Int) {
            guard row > 0, row <= value.rows.count else { return }
            let item = value.rows[row - 1]
            cell.configure(item, cwd: value.cwd, unit: value.unitTitle, expanded: value.expanded.contains(item.id), selected: value.selected.contains(item.id), focused: focus, style: style)
            cell.toggle = { [weak self] in self?.value.toggle(item.id) }
        }

        func header() -> AnyView {
            AnyView(HStack(spacing: 6) {
                Text(FileEntry.abbreviated(value.root)).font(.appSystem(size: 11, weight: .semibold)).foregroundStyle(P.text2).lineLimit(1).truncationMode(.head)
                Spacer(minLength: 4)
                AIconMenu(help: "Explorer options") {
                    Button((value.hidden ? "✓ " : "") + "Show Hidden Files", action: value.toggleHidden).help(Shortcuts.help("Show hidden files", .explorerHidden))
                    Button("Reveal the Unit’s Folder", action: value.reveal).disabled(value.cwd == nil).help(Shortcuts.help("Reveal unit folder", .explorerOrigin))
                }
            }.padding(.horizontal, 8))
        }

        @objc func openSelection() {
            guard let table, table.clickedRow > 0, table.clickedRow <= value.rows.count else { return }
            let entry = value.rows[table.clickedRow - 1].entry
            if entry.isDir { value.toggle(entry.path) }
            else { value.openFile(entry.path, true) }
        }

        func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
            guard row > 0, row <= value.rows.count else { return nil }
            (tableView as? ExplorerNativeTable)?.draggedDuringClick = true
            return NSURL(fileURLWithPath: value.rows[row - 1].id)
        }
    }
}

final class ExplorerNativeTable: NSTableView {
    weak var owner: ExplorerTable.Coordinator?
    private var actions: [AMenuItem] = []
    var draggedDuringClick = false
    override func mouseDown(with event: NSEvent) {
        draggedDuringClick = false
        let row = self.row(at: convert(event.locationInWindow, from: nil))
        super.mouseDown(with: event)
        guard event.clickCount == 1, !draggedDuringClick, Mods(event.modifierFlags).isEmpty, NSEvent.pressedMouseButtons == 0,
              let owner, row > 0, row <= owner.value.rows.count else { return }
        let entry = owner.value.rows[row - 1].entry
        if !entry.isDir { owner.value.openFile(entry.path, false) }
    }


    override func becomeFirstResponder() -> Bool {
        let result = super.becomeFirstResponder()
        if result { ShellState.shared.explorerFocused = true }
        return result
    }

    override func resignFirstResponder() -> Bool {
        let result = super.resignFirstResponder()
        if result { ShellState.shared.explorerFocused = false }
        return result
    }

    private func handleCommand(_ event: NSEvent) -> Bool {
        guard window?.firstResponder === self else { return false }
        if let command = Shortcuts.scope(.explorer).first(where: { $0.chord?.match(event) != nil }) {
            owner?.value.command(command.id)
            return true
        }
        if event.keyCode == 36, Mods(event.modifierFlags).isEmpty {
            owner?.value.command(.explorerOpen)
            return true
        }
        return false
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        handleCommand(event) || super.performKeyEquivalent(with: event)
    }

    override func keyDown(with event: NSEvent) {
        if handleCommand(event) { return }
        if event.keyCode == 123 || event.keyCode == 124 { owner?.value.disclose(event.keyCode == 124) }
        else { super.keyDown(with: event) }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        guard let owner else { return nil }
        let row = row(at: convert(event.locationInWindow, from: nil))
        guard row > 0, row <= owner.value.rows.count else { return nil }
        if !selectedRowIndexes.contains(row) { selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false) }
        let paths = selectedRowIndexes.compactMap { $0 > 0 && $0 <= owner.value.rows.count ? owner.value.rows[$0 - 1].id : nil }.sorted()
        actions = owner.value.menu(paths, owner.value.rows[row - 1].id)
        let menu = NSMenu()
        for (index, action) in actions.enumerated() {
            if action.separatorBefore { menu.addItem(.separator()) }
            let item = NSMenuItem(title: action.title, action: #selector(invokeMenu(_:)), keyEquivalent: "")
            item.target = self; item.tag = index
            if let cap = action.key, let chord = KeyChord(cap) {
                item.keyEquivalent = String(chord.key.character)
                var flags: NSEvent.ModifierFlags = []
                if chord.modifiers.contains(.command) { flags.insert(.command) }
                if chord.modifiers.contains(.option) { flags.insert(.option) }
                if chord.modifiers.contains(.control) { flags.insert(.control) }
                if chord.modifiers.contains(.shift) { flags.insert(.shift) }
                item.keyEquivalentModifierMask = flags
            }
            menu.addItem(item)
        }
        return menu
    }

    @objc private func invokeMenu(_ sender: NSMenuItem) {
        guard actions.indices.contains(sender.tag) else { return }
        actions[sender.tag].action()
        actions.removeAll()
    }
}

final class ExplorerScrollView: NSScrollView {
    private(set) var scrolling = false
    var settled: (() -> Void)?
    private var gesture = false
    private var quiet: Timer?
    private var observers: [NSObjectProtocol] = []
    private var liveScroll = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        contentView.postsBoundsChangedNotifications = true
        observers.append(NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification, object: contentView, queue: .main) { [weak self] _ in
            self?.scheduleSettlement()
        })
        observers.append(NotificationCenter.default.addObserver(forName: NSScrollView.willStartLiveScrollNotification, object: self, queue: .main) { [weak self] _ in
            self?.scrolling = true
            self?.liveScroll = true
        })
        observers.append(NotificationCenter.default.addObserver(forName: NSScrollView.didEndLiveScrollNotification, object: self, queue: .main) { [weak self] _ in
            self?.liveScroll = false
            self?.scheduleSettlement()
        })
    }

    required init?(coder: NSCoder) { nil }

    override func scrollWheel(with event: NSEvent) {
        scrolling = true
        if event.phase.contains(.began) || event.phase.contains(.changed) { gesture = true }
        if event.phase.contains(.ended) || event.phase.contains(.cancelled) { gesture = false }
        if event.momentumPhase.contains(.began) || event.momentumPhase.contains(.changed) { gesture = true }
        if event.momentumPhase.contains(.ended) { gesture = false }
        super.scrollWheel(with: event)
        scheduleSettlement()
    }

    private func scheduleSettlement() {
        guard scrolling else { return }
        quiet?.invalidate()
        let timer = Timer(timeInterval: 0.12, repeats: false) { [weak self] _ in
            guard let self, !self.gesture, !self.liveScroll else { return }
            let bounds = self.contentView.bounds
            let bottom = max(-self.contentInsets.top, (self.documentView?.frame.maxY ?? 0) + self.contentInsets.bottom - bounds.height)
            guard bounds.minY >= -self.contentInsets.top - 0.5, bounds.minY <= bottom + 0.5 else { return }
            self.scrolling = false
            self.settled?()
        }
        quiet = timer
        RunLoop.main.add(timer, forMode: .common)
    }

    func stop() {
        quiet?.invalidate(); quiet = nil
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
        observers.removeAll()
        settled = nil
    }

    deinit {
        quiet?.invalidate()
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
    }
}

final class ExplorerCell: NSTableCellView {
    final class Style {
        let text = P.nsColor("text")
        let secondary = P.nsColor("text2")
        let tertiary = P.nsColor("text3")
        let active = P.nsColor("active")
        let hover = P.nsColor("hover")
        let border = P.nsColor("borderStrong")
        let accent = P.nsColor("accent")
        let font = NSFont.systemFont(ofSize: Space.scaled(13))
        let currentFont = NSFont.systemFont(ofSize: Space.scaled(13), weight: .semibold)
        let unitFont = NSFont.systemFont(ofSize: Space.scaled(11))
        let folder = NSImage(systemSymbolName: "folder", accessibilityDescription: nil)?.withSymbolConfiguration(.init(pointSize: Space.scaled(13), weight: .regular))
        let document = NSImage(systemSymbolName: "doc", accessibilityDescription: nil)?.withSymbolConfiguration(.init(pointSize: Space.scaled(13), weight: .regular))
        let open = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: nil)?.withSymbolConfiguration(.init(pointSize: Space.scaled(9), weight: .medium))
        let closed = NSImage(systemSymbolName: "chevron.right", accessibilityDescription: nil)?.withSymbolConfiguration(.init(pointSize: Space.scaled(9), weight: .medium))
    }
    private let name = NSTextField(labelWithString: "")
    private let unit = NSTextField(labelWithString: "")
    private let icon = NSImageView()
    private let disclosure = ExplorerDisclosure()
    private var depth = 0
    private var previousRow: ExplorerListings.Row?
    private var currentFolder = false
    private weak var renderedStyle: Style?
    private var selected = false
    private var focused = false
    private var hover = false
    private var tracking: NSTrackingArea?
    private var activeColor = NSColor.clear
    private var hoverColor = NSColor.clear
    private var borderColor = NSColor.clear
    private var accentColor = NSColor.clear
    var toggle: (() -> Void)?

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        textField = name
        imageView = icon
        for label in [name, unit] {
            label.maximumNumberOfLines = 1
            label.lineBreakMode = .byTruncatingMiddle
            addSubview(label)
        }
        icon.imageScaling = .scaleProportionallyDown
        icon.setAccessibilityElement(false)
        addSubview(icon)
        disclosure.isBordered = false
        disclosure.imagePosition = .imageOnly
        disclosure.target = self
        disclosure.action = #selector(disclose)
        disclosure.focusRingType = .none
        addSubview(disclosure)
    }

    required init?(coder: NSCoder) { nil }

    func configure(_ row: ExplorerListings.Row, cwd: String?, unit title: String?, expanded: Bool, selected: Bool, focused: Bool, style: Style) {
        let entry = row.entry
        let current = row.id == cwd
        let newUnit = current ? title ?? "" : ""
        let styleChanged = renderedStyle !== style
        let structureChanged = previousRow?.depth != row.depth || previousRow?.entry.isDir != entry.isDir
        let currentChanged = currentFolder != current
        let nameChanged = name.stringValue != entry.name
        let unitChanged = unit.stringValue != newUnit
        if selected != self.selected || focused != self.focused || styleChanged { needsDisplay = true }
        if previousRow?.id != row.id {
            hover = false
            needsDisplay = true
        }
        if nameChanged {
            name.stringValue = entry.name
            setAccessibilityLabel(entry.name)
        }
        if unitChanged { unit.stringValue = newUnit }
        if styleChanged || structureChanged || currentChanged {
            name.font = current ? style.currentFont : style.font
            name.textColor = entry.isDir || current ? style.text : style.secondary
        }
        if styleChanged || structureChanged {
            icon.image = entry.isDir ? style.folder : style.document
            disclosure.isHidden = !entry.isDir
        }
        if entry.isDir && (disclosure.expanded != expanded || nameChanged || structureChanged || styleChanged) {
            disclosure.image = expanded ? style.open : style.closed
            let action = (expanded ? "Collapse " : "Expand ") + entry.name
            disclosure.setAccessibilityLabel(action)
            disclosure.toolTip = action
        }
        if styleChanged {
            unit.font = style.unitFont
            unit.textColor = style.secondary
            icon.contentTintColor = style.secondary
            disclosure.contentTintColor = style.tertiary
            activeColor = style.active
            hoverColor = style.hover
            borderColor = style.border
            accentColor = style.accent
        }
        if previousRow?.id != row.id || currentChanged || unitChanged {
            toolTip = FileEntry.abbreviated(row.id) + (current ? " · " + (title ?? "Open unit") : "")
        }
        if styleChanged || structureChanged || currentChanged || unitChanged || (current && nameChanged) { needsLayout = true }
        depth = row.depth
        previousRow = row
        currentFolder = current
        renderedStyle = style
        self.selected = selected
        self.focused = focused
        disclosure.expanded = expanded
    }

    override func layout() {
        super.layout()
        let start = 8 + CGFloat(depth) * 16
        icon.frame = NSRect(x: start, y: (bounds.height - 16) / 2, width: 16, height: 16)
        let end = bounds.width - 8 - (disclosure.isHidden ? 0 : 28)
        let x = start + 24
        let unitSize = unit.intrinsicContentSize
        let nameSize = name.intrinsicContentSize
        unit.isHidden = unit.stringValue.isEmpty || nameSize.width + unitSize.width + 10 > end - x
        let nameWidth = max(0, end - x - (unit.isHidden ? 0 : unitSize.width + 10))
        name.frame = NSRect(x: x, y: (bounds.height - nameSize.height) / 2, width: nameWidth, height: nameSize.height)
        unit.frame = NSRect(x: end - unitSize.width, y: (bounds.height - unitSize.height) / 2, width: unitSize.width, height: unitSize.height)
        disclosure.frame = NSRect(x: bounds.width - 28, y: (bounds.height - Space.scaled(24)) / 2, width: 20, height: Space.scaled(24))
    }

    override func draw(_ dirtyRect: NSRect) {
        guard selected || hover else { return }
        let path = NSBezierPath(roundedRect: bounds, xRadius: Radius.r2, yRadius: Radius.r2)
        (selected ? activeColor : hover ? hoverColor : .clear).setFill()
        path.fill()
        if selected && NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast {
            borderColor.setStroke()
            path.lineWidth = 1
            path.stroke()
        }
        if selected && focused {
            accentColor.setStroke()
            let focus = NSBezierPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), xRadius: Radius.r2, yRadius: Radius.r2)
            focus.lineWidth = 2
            focus.stroke()
        }
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.activeInKeyWindow, .mouseEnteredAndExited, .inVisibleRect], owner: self)
        addTrackingArea(area)
        tracking = area
    }

    override func mouseEntered(with event: NSEvent) { hover = true; needsDisplay = true }
    override func mouseExited(with event: NSEvent) { hover = false; needsDisplay = true }
    @objc private func disclose() { toggle?() }
}

private final class ExplorerDisclosure: NSButton {
    var expanded = false
    override func keyDown(with event: NSEvent) {
        if event.keyCode == 123 { if expanded { performClick(nil) } }
        else if event.keyCode == 124 { if !expanded { performClick(nil) } }
        else { super.keyDown(with: event) }
    }
}
