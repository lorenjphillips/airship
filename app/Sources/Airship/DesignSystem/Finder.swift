import SwiftUI
import AppKit

struct AFinder<Footer: View>: View {
    let placeholder: String
    var tabs: [String] = []
    var width: CGFloat = 320
    var listHeight: CGFloat = 300
    var initialQuery = ""
    var emptyText = "No matches"
    var loading = false
    let sections: (FinderState) -> [FinderSection]
    var onQuery: ((String) -> Void)? = nil
    var onState: ((FinderState) -> Void)? = nil
    var onStep: ((FinderItem, Int) -> Bool)? = nil
    var onComplete: ((FinderState, FinderItem?) -> String?)? = nil
    let onSelect: (FinderItem, FinderKeys) -> Void
    let onClose: () -> Void
    @ViewBuilder var footer: Footer
    @State private var state = FinderState()
    @State private var seeded = false

    var body: some View {
        let shown = sections(state)
        let items = FinderState.flatten(shown)
        VStack(spacing: 0) {
            HStack(spacing: Space.x8) {
                GlyphView(glyph: .search, size: .md, color: P.text3)
                FinderField(text: $state.query, placeholder: placeholder) { command in handle(command, items) }
                    .frame(height: Space.scaled(20))
                if loading { ASpinner(size: 10, color: P.text3) }
                if tabs.count > 1 {
                    HStack(spacing: Space.x4) {
                        Text(tabs[min(state.tab, tabs.count - 1)]).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                        KeyCap("⇥", dim: true)
                    }
                    .contentShape(Rectangle())
                    .onTapGesture { state.cycleTab(1, count: tabs.count) }
                    .help("Switch section")
                    .accessibilityLabel("Section: " + tabs[min(state.tab, tabs.count - 1)])
                    .accessibilityAddTraits(.isButton)
                }
            }
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(30))
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .padding(Space.x8)
            Hairline()
            if items.isEmpty {
                Text(emptyText).textStyle(.small).foregroundStyle(P.text3)
                    .frame(maxWidth: .infinity).frame(height: Space.scaled(64))
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(shown) { section in
                                if let title = section.title, !section.items.isEmpty {
                                    Text(title).textStyle(.captionMedium).foregroundStyle(P.text3)
                                        .padding(.horizontal, Space.x12).padding(.top, Space.x8).padding(.bottom, Space.x4)
                                }
                                ForEach(section.items) { item in
                                    FinderRowView(item: item, selected: state.current(items)?.id == item.id) {
                                        if let index = items.firstIndex(where: { $0.id == item.id }) { state.index = index }
                                    } choose: { choose(item, keys(NSApp.currentEvent)) }
                                    .id(item.id)
                                }
                            }
                        }
                        .padding(.vertical, Space.x4)
                    }
                    .frame(maxHeight: listHeight)
                    .fixedSize(horizontal: false, vertical: true)
                    .onChange(of: state.index) { _, index in if items.indices.contains(index) { proxy.scrollTo(items[index].id) } }
                }
            }
            footer
        }
        .frame(width: width)
        .modifier(APopoverChrome())
        .onAppear {
            guard !seeded else { return }
            seeded = true
            state.query = initialQuery
            state.settle(items)
            onState?(state)
        }
        .onChange(of: state.query) { _, value in
            state.index = 0
            onQuery?(value)
            onState?(state)
            state.settle(FinderState.flatten(sections(state)))
        }
        .onChange(of: state.tab) { _, _ in onState?(state); state.settle(FinderState.flatten(sections(state))) }
        .onChange(of: items.map(\.id)) { _, _ in state.settle(items) }
        .onExitCommand(perform: onClose)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(placeholder)
    }

    private func keys(_ event: NSEvent?) -> FinderKeys {
        var keys: FinderKeys = []
        let flags = event?.modifierFlags ?? []
        if flags.contains(.command) { keys.insert(.keepOpen) }
        if flags.contains(.option) { keys.insert(.alternate) }
        return keys
    }

    private func choose(_ item: FinderItem, _ keys: FinderKeys) {
        guard item.selectable else { return }
        onSelect(item, keys)
    }

    private func handle(_ command: FinderCommand, _ items: [FinderItem]) -> Bool {
        switch command {
        case .up: state.move(-1, in: items); return true
        case .down: state.move(1, in: items); return true
        case .close: onClose(); return true
        case .select(let keys):
            if let item = state.current(items) { choose(item, keys) }
            return true
        case .tab(let delta):
            if let completed = onComplete?(state, state.current(items)) { state.query = completed; return true }
            state.cycleTab(delta, count: tabs.count)
            return true
        case .step(let delta):
            guard state.query.isEmpty, let onStep, let item = state.current(items) else { return false }
            return onStep(item, delta)
        }
    }
}

extension AFinder where Footer == EmptyView {
    init(placeholder: String, tabs: [String] = [], width: CGFloat = 320, listHeight: CGFloat = 300, initialQuery: String = "", emptyText: String = "No matches", loading: Bool = false,
         sections: @escaping (FinderState) -> [FinderSection], onQuery: ((String) -> Void)? = nil, onStep: ((FinderItem, Int) -> Bool)? = nil,
         onComplete: ((FinderState, FinderItem?) -> String?)? = nil, onSelect: @escaping (FinderItem, FinderKeys) -> Void, onClose: @escaping () -> Void) {
        self.init(placeholder: placeholder, tabs: tabs, width: width, listHeight: listHeight, initialQuery: initialQuery, emptyText: emptyText, loading: loading,
                  sections: sections, onQuery: onQuery, onStep: onStep, onComplete: onComplete, onSelect: onSelect, onClose: onClose) { EmptyView() }
    }
}

private struct FinderRowView: View {
    let item: FinderItem
    let selected: Bool
    let hover: () -> Void
    let choose: () -> Void

    var body: some View {
        let disabled = !item.selectable
        HStack(spacing: Space.x8) {
            Group {
                switch item.icon {
                case .symbol(let name): Image(systemName: name).font(.system(size: Space.scaled(12))).foregroundStyle(P.text3)
                case .brand(let brand): ProviderLogo(brand: brand)
                case nil: Color.clear
                }
            }.frame(width: Space.scaled(16), height: Space.scaled(16))
            Text(item.title).textStyle(.small).foregroundStyle(disabled ? P.text4 : item.destructive ? P.badFg : P.text).lineLimit(1).truncationMode(.middle).layoutPriority(2)
            if let badge = item.badge {
                Text(badge).textStyle(.caption).foregroundStyle(disabled ? P.text4 : P.text2).lineLimit(1)
                    .padding(.horizontal, Space.x6).frame(height: Space.scaled(16))
                    .background(P.inset, in: Capsule()).overlay { Capsule().strokeBorder(P.border, lineWidth: 1) }.layoutPriority(1)
            }
            if let subtitle = item.subtitle, !subtitle.isEmpty {
                Text(subtitle).textStyle(item.monoSubtitle ? .monoCaption : .caption).foregroundStyle(disabled ? P.text4 : P.text3).lineLimit(1).truncationMode(item.monoSubtitle ? .head : .tail)
            }
            Spacer(minLength: Space.x8)
            if let meter = item.meter { FinderMeter(value: meter) }
            if let reason = item.disabledReason, !reason.isEmpty {
                Text(reason).textStyle(.caption).foregroundStyle(P.text4).lineLimit(1)
            } else if let detail = item.detail {
                Text(detail).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
            }
            if item.checked { GlyphView(glyph: .check, size: .sm, color: P.text2) }
        }
        .padding(.horizontal, Space.x8).frame(height: Space.scaled(30))
        .background(selected && !disabled ? P.active : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .padding(.horizontal, Space.x4)
        .contentShape(Rectangle())
        .onHover { if $0, !disabled { hover() } }
        .onTapGesture { if !disabled { choose() } }
        .help(item.disabledReason ?? item.title)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel([item.title, item.badge, item.subtitle, item.disabledReason ?? item.detail].compactMap { $0 }.joined(separator: ", "))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }
}

struct FinderMeter: View {
    let value: Double
    var body: some View {
        let share = min(max(value / 100, 0), 1)
        ZStack(alignment: .leading) {
            Capsule().fill(P.borderStrong)
            Capsule().fill(share >= 0.9 ? P.badDot : share >= 0.7 ? P.warnDot : P.okDot).frame(width: max(Space.scaled(4), Space.scaled(36) * share))
        }
        .frame(width: Space.scaled(36), height: Space.scaled(4))
        .accessibilityLabel("\(Int(value.rounded())) percent used")
    }
}

enum FinderCommand {
    case up, down, close
    case select(FinderKeys)
    case tab(Int)
    case step(Int)
}

struct FinderField: NSViewRepresentable {
    @Binding var text: String
    let placeholder: String
    let command: (FinderCommand) -> Bool

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> NSTextField {
        let field = FinderTextField()
        field.isBordered = false; field.drawsBackground = false; field.focusRingType = .none
        field.font = .systemFont(ofSize: Space.scaled(13))
        field.placeholderString = placeholder
        field.delegate = context.coordinator
        field.lineBreakMode = .byTruncatingHead
        field.cell?.usesSingleLineMode = true
        field.setAccessibilityLabel(placeholder)
        return field
    }

    func updateNSView(_ field: NSTextField, context: Context) {
        context.coordinator.parent = self
        if field.stringValue != text {
            field.stringValue = text
            field.currentEditor()?.selectedRange = NSRange(location: text.count, length: 0)
        }
    }

    final class FinderTextField: NSTextField {
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard window != nil else { return }
            DispatchQueue.main.async { [weak self] in
                guard let self, let window = self.window else { return }
                window.makeFirstResponder(self)
                self.currentEditor()?.selectedRange = NSRange(location: self.stringValue.count, length: 0)
            }
        }
    }

    final class Coordinator: NSObject, NSTextFieldDelegate {
        var parent: FinderField
        init(_ parent: FinderField) { self.parent = parent }

        func controlTextDidChange(_ notification: Notification) {
            guard let field = notification.object as? NSTextField else { return }
            parent.text = field.stringValue
        }

        func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
            let flags = NSApp.currentEvent?.modifierFlags ?? []
            var keys: FinderKeys = []
            if flags.contains(.command) { keys.insert(.keepOpen) }
            if flags.contains(.option) { keys.insert(.alternate) }
            switch selector {
            case #selector(NSResponder.moveUp(_:)): return parent.command(.up)
            case #selector(NSResponder.moveDown(_:)): return parent.command(.down)
            case #selector(NSResponder.cancelOperation(_:)): return parent.command(.close)
            case #selector(NSResponder.insertNewline(_:)): return parent.command(.select(keys))
            case #selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)): return parent.command(.select(keys.union(.alternate)))
            case #selector(NSResponder.insertTab(_:)): return parent.command(.tab(1))
            case #selector(NSResponder.insertBacktab(_:)): return parent.command(.tab(-1))
            case #selector(NSResponder.moveLeft(_:)): return parent.command(.step(-1))
            case #selector(NSResponder.moveRight(_:)): return parent.command(.step(1))
            default:
                if NSApp.currentEvent?.keyCode == 36, !keys.isEmpty { return parent.command(.select(keys)) }
                return false
            }
        }
    }
}
