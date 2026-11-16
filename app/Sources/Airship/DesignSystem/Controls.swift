import SwiftUI
import AppKit

// Inputs and selection controls (§3.4–3.7). None of these wrap a stock macOS control style.

/// `AField("Name", text: $name, placeholder: "planner", mono: false, error: nil, info: "…")` (§3.4):
/// 28 h, `surface` fill, 1px `borderStrong`, label above in `captionMedium`. Errors appear beneath in `badFg`.
struct AField: View {
    var label: String? = nil
    @Binding var text: String
    var placeholder = ""
    var mono = false
    var error: String? = nil
    var info: String? = nil
    var leading: Glyph? = nil
    var clearable = false
    /// A `caption` `text3` note inside the field's trailing edge ("= 280K", "%").
    var trailing: String? = nil
    /// A prefilled value opens selected, so typing replaces it (the Rename sheet).
    var selectAllOnFocus = false
    /// Takes focus when it appears (the one field of a sheet).
    var autofocus = false
    var onSubmit: (() -> Void)? = nil
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool
    @Environment(\.isEnabled) private var enabled

    init(_ label: String? = nil, text: Binding<String>, placeholder: String = "", mono: Bool = false, error: String? = nil, info: String? = nil, leading: Glyph? = nil, clearable: Bool = false, trailing: String? = nil, selectAllOnFocus: Bool = false, autofocus: Bool = false, onSubmit: (() -> Void)? = nil) {
        self.label = label; _text = text; self.placeholder = placeholder; self.mono = mono; self.error = error; self.info = info; self.leading = leading; self.clearable = clearable; self.trailing = trailing; self.selectAllOnFocus = selectAllOnFocus; self.autofocus = autofocus; self.onSubmit = onSubmit
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x4) {
            if let label { ALabel(label, info: info) }
            HStack(spacing: Space.x6) {
                if let leading { GlyphView(glyph: leading, size: .sm, color: P.text3) }
                TextField("", text: $text, prompt: Text(placeholder).foregroundStyle(P.text3))
                    .textFieldStyle(.plain)
                    .textStyle(mono ? .mono : .body)
                    .foregroundStyle(P.text)
                    .focused($focused)
                    .onSubmit { onSubmit?() }
                    .onAppear { if autofocus { DispatchQueue.main.async { focused = true } } }
                    .onChange(of: focused) { _, on in
                        // The field editor is first responder once focus lands; select on the next turn.
                        guard on, selectAllOnFocus else { return }
                        DispatchQueue.main.async { (NSApp.keyWindow?.firstResponder as? NSTextView)?.selectAll(nil) }
                    }
                if let trailing, !trailing.isEmpty { Text(trailing).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).fixedSize() }
                if clearable, !text.isEmpty { AIconButton(.close, help: "Clear") { text = "" } }
            }
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(28))
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(error != nil ? P.badFg : (focused || preview == .focus) ? P.accent : P.border, radius: Radius.r2)
            .focusRing(focused || preview == .focus)
            .animation(Motion.hover, value: focused)
            if let error { Text(error).textStyle(.caption).foregroundStyle(P.badFg).lineLimit(2) }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(label ?? placeholder)
        .opacity(enabled ? 1 : 0.45)
    }
}

struct ASecretField: View {
    @Binding var text: String
    @FocusState private var focused: Bool
    @Environment(\.aPreviewState) private var preview
    var body: some View {
        SecureField("API key", text: $text)
            .textFieldStyle(.plain).textStyle(.body).foregroundStyle(P.text)
            .focused($focused)
            .padding(.horizontal, Space.x8).frame(height: Space.scaled(28))
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2))
            .stroked(focused || preview == .focus ? P.accent : P.borderStrong, radius: Radius.r2)
            .focusRing(focused || preview == .focus)
            .accessibilityLabel("API key")
    }
}

/// `ATextArea("Goal", text: $goal, placeholder: "…")` (§3.4): 2–6 lines, then scrolls; `mono` for arguments.
struct ATextArea: View {
    var label: String? = nil
    @Binding var text: String
    var placeholder = ""
    var mono = false
    var info: String? = nil
    var lines: ClosedRange<Int> = 2...6
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool
    @Environment(\.isEnabled) private var enabled

    init(_ label: String? = nil, text: Binding<String>, placeholder: String = "", mono: Bool = false, info: String? = nil, lines: ClosedRange<Int> = 2...6) {
        self.label = label; _text = text; self.placeholder = placeholder; self.mono = mono; self.info = info; self.lines = lines
    }

    var body: some View {
        let lineH = AType.body.lineHeight
        VStack(alignment: .leading, spacing: Space.x4) {
            if let label { ALabel(label, info: info) }
            TextEditor(text: $text)
                .scrollContentBackground(.hidden)
                .textStyle(mono ? .mono : .body)
                .foregroundStyle(P.text)
                .focused($focused)
                .padding(.horizontal, Space.x4).padding(.vertical, Space.x6)
                .frame(minHeight: CGFloat(lines.lowerBound) * lineH + Space.x12, maxHeight: CGFloat(lines.upperBound) * lineH + Space.x12)
                .overlay(alignment: .topLeading) {
                    if text.isEmpty { Text(placeholder).textStyle(mono ? .mono : .body).foregroundStyle(P.text3).padding(.horizontal, Space.x8).padding(.vertical, Space.x6).allowsHitTesting(false) }
                }
                .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
                .stroked((focused || preview == .focus) ? P.accent : P.border, radius: Radius.r2)
                .focusRing(focused || preview == .focus)
        }
        .accessibilityLabel(label ?? placeholder)
        .opacity(enabled ? 1 : 0.45)
    }
}

/// `ASwitch("Open at login", isOn: $on, info: "…")` (§3.5): 26 × 16 track, the whole row is the hit target.
struct ASwitch: View {
    let label: String
    @Binding var isOn: Bool
    var info: String? = nil
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool
    @Environment(\.isEnabled) private var enabled

    init(_ label: String, isOn: Binding<Bool>, info: String? = nil) { self.label = label; _isOn = isOn; self.info = info }

    var body: some View {
        HStack(spacing: Space.x8) {
            ZStack(alignment: isOn ? .trailing : .leading) {
                Capsule(style: .continuous).fill(isOn ? P.accent : P.borderStrong).frame(width: Space.scaled(26), height: Space.scaled(16))
                Circle().fill(.white).frame(width: Space.scaled(12), height: Space.scaled(12)).padding(Space.x2).shadow(color: .black.opacity(0.15), radius: 1, y: 0.5)
            }
            .stroked(P.borderStrong, radius: 8)
            .focusRing(focused, radius: 8)
            Text(label).textStyle(.body).foregroundStyle(P.text).lineLimit(1)
            if let info, InfoPurpose.isRisk(info) { Info(info) }
        }
        .opacity(enabled ? 1 : 0.4)
        .contentShape(Rectangle())
        .onTapGesture { toggle() }
        .focusable().focused($focused).focusEffectDisabled()
        .onKeyPress(.space) { toggle(); return .handled }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
        .accessibilityValue(isOn ? "on" : "off")
        .accessibilityAddTraits(.isToggle)
        .accessibilityAction { toggle() }
    }
    private func toggle() { guard enabled else { return }; withAnimation(Motion.hover) { isOn.toggle() } }
}

/// `ACheck("New worktree", isOn: $on, info: "…")` (§3.5): 14 × 14 `r1` box, `accent` fill with the check glyph.
/// `code` adds a `monoCaption` block to the Info popover (a framework flag's raw name).
struct ACheck: View {
    let label: String
    @Binding var isOn: Bool
    var info: String? = nil
    var code: String? = nil
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool
    @Environment(\.isEnabled) private var enabled

    init(_ label: String, isOn: Binding<Bool>, info: String? = nil, code: String? = nil) { self.label = label; _isOn = isOn; self.info = info; self.code = code }

    var body: some View {
        HStack(spacing: Space.x8) {
            ZStack {
                RoundedRectangle(cornerRadius: Radius.r1, style: .continuous).fill(isOn ? P.accent : P.surface)
                    .stroked(isOn ? P.accent : P.borderStrong, radius: Radius.r1)
                if isOn { GlyphView(glyph: .check, size: .sm, color: P.onAccent, lineWidth: 1.75).frame(width: 10, height: 10) }
            }
            .frame(width: Space.scaled(14), height: Space.scaled(14))
            .focusRing(focused, radius: Radius.r1)
            Text(label).textStyle(.body).foregroundStyle(P.text).lineLimit(1)
            if let info, InfoPurpose.isRisk(info) { Info(info, code: code) }
        }
        .opacity(enabled ? 1 : 0.4)
        .contentShape(Rectangle())
        .onTapGesture { toggle() }
        .focusable().focused($focused).focusEffectDisabled()
        .onKeyPress(.space) { toggle(); return .handled }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
        .accessibilityValue(isOn ? "checked" : "unchecked")
        .accessibilityAddTraits(.isToggle)
        .accessibilityAction { toggle() }
    }
    private func toggle() { guard enabled else { return }; withAnimation(Motion.hover) { isOn.toggle() } }
}

/// A radio row (Permissions, Add machine): 36 h, 14 pt radio glyph, title `bodyMedium`, one `small` clause.
struct ARadioRow<Mark: View>: View {
    let title: String
    var detail: String? = nil
    var info: String? = nil
    var code: String? = nil
    let selected: Bool
    var tint: Color = P.text
    @ViewBuilder var mark: Mark
    let action: () -> Void
    @Environment(\.isEnabled) private var enabled
    @State private var hover = false
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool

    init(_ title: String, detail: String? = nil, info: String? = nil, code: String? = nil, selected: Bool, tint: Color = P.text, @ViewBuilder mark: () -> Mark, action: @escaping () -> Void) {
        self.title = title; self.detail = detail; self.info = info; self.code = code; self.selected = selected; self.tint = tint; self.mark = mark(); self.action = action
    }

    var body: some View {
        HStack(alignment: .top, spacing: Space.x8) {
            ZStack {
                Circle().stroke(selected ? P.accent : P.borderStrong, lineWidth: 1.25)
                if selected { Circle().fill(P.accent).frame(width: Space.x6, height: Space.x6) }
            }.frame(width: Space.scaled(14), height: Space.scaled(14)).padding(.top, Space.x2)
            VStack(alignment: .leading, spacing: Space.x2) {
                HStack(spacing: Space.x6) {
                    mark
                    Text(title).textStyle(.bodyMedium).foregroundStyle(tint).lineLimit(1)
                    if let info, InfoPurpose.isRisk(info) { Info(info, code: code) }
                }
                if let detail { Text(detail).textStyle(.small).foregroundStyle(P.text2).lineLimit(2) }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Space.x8).padding(.vertical, Space.x6).frame(minHeight: Space.scaled(36))
        .background(selected ? P.active : hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture { if enabled { action() } }
        .focusable().focused($focused).focusEffectDisabled().focusRing(focused || preview == .focus)
        .onKeyPress(.space) { guard enabled else { return .ignored }; action(); return .handled }
        .accessibilityElement(children: .ignore)
        .opacity(enabled ? 1 : 0.4)
        .accessibilityAction { if enabled { action() } }
        .accessibilityLabel(title)
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }
}

extension ARadioRow where Mark == EmptyView {
    init(_ title: String, detail: String? = nil, info: String? = nil, code: String? = nil, selected: Bool, tint: Color = P.text, action: @escaping () -> Void) {
        self.init(title, detail: detail, info: info, code: code, selected: selected, tint: tint, mark: { EmptyView() }, action: action)
    }
}

/// One entry of an `AMenu` / `APopup`.
struct AMenuItem: Identifiable {
    let id: String
    let title: String
    var subtitle: String? = nil
    var sectionTitle: String? = nil
    var modelDisplay: ModelDisplay? = nil
    var key: String? = nil
    var destructive = false
    var disabledReason: String? = nil
    var separatorBefore = false
    /// A toggle that is currently on: the check column in `AMenu`, the system check mark in a context menu.
    var checked = false
    let action: () -> Void
    init(_ title: String, id: String? = nil, subtitle: String? = nil, key: String? = nil, destructive: Bool = false, disabledReason: String? = nil, separatorBefore: Bool = false, checked: Bool = false, modelDisplay: ModelDisplay? = nil, sectionTitle: String? = nil, action: @escaping () -> Void) {
        self.id = id ?? title; self.title = title; self.modelDisplay = modelDisplay; self.sectionTitle = sectionTitle; self.subtitle = subtitle; self.key = key; self.destructive = destructive; self.disabledReason = disabledReason; self.separatorBefore = separatorBefore; self.checked = checked; self.action = action
    }
}

/// The custom menu (§3.7) for popups and the header's more-menu: `raised`, 6 pt padding, 28 h rows, key caps right.
struct AMenu: View {
    let items: [AMenuItem]
    var selected: String? = nil
    var onClose: () -> Void = {}
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(items) { item in
                if let title = item.sectionTitle { Text(title).textStyle(.captionMedium).foregroundStyle(P.text2).padding(Space.x8) }
                if item.separatorBefore { Hairline().padding(.vertical, Space.x4) }
                AMenuRow(item: item, selected: item.id == selected) { item.action(); onClose() }
            }
        }
        .padding(Space.x6)
        .frame(minWidth: Space.scaled(160), maxWidth: Space.scaled(320), alignment: .leading)
        .background(P.raised)
        .presentationBackground(P.raised)
    }
}

private struct AMenuRow: View {
    let item: AMenuItem
    let selected: Bool
    let action: () -> Void
    @State private var hover = false
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool
    var body: some View {
        let disabled = item.disabledReason != nil
        Button(action: action) { HStack(spacing: Space.x8) {
            GlyphView(glyph: .check, size: .sm, color: P.text2).opacity(selected || item.checked ? 1 : 0)
            if let display = item.modelDisplay { ProviderLogo(brand: display.brand) }
            VStack(alignment: .leading, spacing: 1) {
                Text(item.title).textStyle(.small).lineLimit(1)
                if let s = item.subtitle { Text(s).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1) }
            }
            Spacer(minLength: Space.x12)
            if let key = item.key { KeyCap(key) }
        }
        .foregroundStyle(disabled ? P.text4 : item.destructive ? P.badFg : P.text)
        .padding(.horizontal, Space.x8).frame(minHeight: Space.scaled(28))
        .background(hover && !disabled ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        }
        .buttonStyle(.plain).disabled(disabled)
        .focused($focused).focusEffectDisabled().focusRing(focused || preview == .focus)
        .help(item.disabledReason ?? item.modelDisplay?.help ?? KeyCap.help(item.title, item.key))
        .accessibilityAddTraits(.isButton)
    }
}

/// `APopup(label: "Host", value: "Studio", items: […])` (§3.6): a `secondary` button showing the value with a
/// trailing chevron; opens an `AMenu`, or the custom `popover` content a caller supplies (the Model row's
/// controls). The label sits above the control in `captionMedium` `text2` (the sheet form idiom, §3.4);
/// `stacked: false` puts it to the left for inline rows. `muted` draws an inherited value in `text2`, and
/// `badge` adds a neutral chip after it ("default").
struct APopup: View {
    var modelDisplay: ModelDisplay? = nil
    var label: String? = nil
    let value: String
    let items: [AMenuItem]
    var selected: String? = nil
    var size: AButtonSize = .md
    var info: String? = nil
    var help: String? = nil
    var stacked = true
    var muted = false
    var badge: String? = nil
    /// The control's widest point; the Model row widens it so a model id, effort, context and chip fit.
    var maxWidth: CGFloat = 240
    var custom: AnyView? = nil
    @Environment(\.isEnabled) private var enabled
    @Environment(\.aFormFill) private var fill
    @State private var open = false
    @State private var hover = false
    @Environment(\.aPreviewState) private var preview
    @FocusState private var focused: Bool

    init(label: String? = nil, value: String, items: [AMenuItem], selected: String? = nil, size: AButtonSize = .md, info: String? = nil, help: String? = nil, stacked: Bool = true, muted: Bool = false, badge: String? = nil, modelDisplay: ModelDisplay? = nil) {
        self.modelDisplay = modelDisplay; self.label = label; self.value = value; self.items = items; self.selected = selected; self.size = size; self.info = info; self.help = help; self.stacked = stacked; self.muted = muted; self.badge = badge
    }
    /// A popup whose popover is custom content instead of a menu.
    init<Popover: View>(label: String? = nil, value: String, size: AButtonSize = .md, info: String? = nil, help: String? = nil, stacked: Bool = true, muted: Bool = false, badge: String? = nil, maxWidth: CGFloat = 240, @ViewBuilder popover: () -> Popover) {
        self.label = label; self.value = value; self.items = []; self.size = size; self.info = info; self.help = help; self.stacked = stacked; self.muted = muted; self.badge = badge; self.maxWidth = maxWidth; self.custom = AnyView(popover())
    }

    var body: some View {
        if let label, stacked {
            VStack(alignment: .leading, spacing: Space.x4) { ALabel(label, info: info); control }
        } else {
            HStack(spacing: Space.x8) {
                if let label { ALabel(label, info: info) }
                control
            }
        }
    }

    @ViewBuilder private var control: some View {
        Group {
            if let custom {
                Button { open.toggle() } label: { trigger }
                    .buttonStyle(.plain)
                    .popover(isPresented: $open, arrowEdge: .bottom) { custom }
            } else {
                Button { open.toggle() } label: { trigger }
                    .buttonStyle(.plain)
                    .popover(isPresented: $open, arrowEdge: .bottom) {
                        AFinder(placeholder: label ?? "Choose", width: Space.scaled(280), listHeight: Space.scaled(280), sections: { state in
                            APopup.sections(items, selected: selected, query: state.query)
                        }, onSelect: { item, _ in
                            open = false
                            items.first { $0.id == item.id }?.action()
                        }, onClose: { open = false })
                    }
            }
        }
        .fixedSize(horizontal: !fill, vertical: true)
        .focused($focused).focusEffectDisabled().focusRing(focused || preview == .focus)
        .onHover { hover = $0 }
        .opacity(enabled ? 1 : 0.4)
        .help(help ?? Shortcuts.help(label ?? value, .controlActivate))
        .accessibilityLabel(label ?? "Choose").accessibilityValue(value)
    }

    static func sections(_ items: [AMenuItem], selected: String?, query: String) -> [FinderSection] {
        var sections: [FinderSection] = []
        for item in items {
            let row = FinderItem(id: item.id, title: item.title, subtitle: item.subtitle, detail: item.key, icon: item.modelDisplay.map { .brand($0.brand) },
                                 checked: item.checked || item.id == selected, disabledReason: item.disabledReason, destructive: item.destructive)
            if sections.isEmpty || item.sectionTitle != nil || item.separatorBefore {
                sections.append(FinderSection(id: "section-\(sections.count)", title: item.sectionTitle, items: [row]))
            } else {
                sections[sections.count - 1].items.append(row)
            }
        }
        guard !query.trimmingCharacters(in: .whitespaces).isEmpty else { return sections }
        return [FinderSection(id: "matches", items: FinderState.filter(sections.flatMap(\.items), query: query))]
    }

    private var trigger: some View {
        HStack(spacing: Space.x6) {
            if let modelDisplay { ProviderLogo(brand: modelDisplay.brand) }
            Text(value).textStyle(size.type).lineLimit(1).truncationMode(.middle)
            if let badge { AChip(badge) }
            Spacer(minLength: 0)
            GlyphView(glyph: .chevronDown, size: .sm, color: P.text2)
        }
        .foregroundStyle(muted ? P.text2 : P.text)
        .padding(.horizontal, size.pad).frame(height: size.height)
        .frame(minWidth: Space.scaled(96), maxWidth: fill ? .infinity : maxWidth)
        .background(open ? P.active : hover ? P.hover : P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .stroked(P.border, radius: Radius.r2)
        .contentShape(RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
    }

}

/// A compact numeric stepper (terminal font size): `mono` value with −/+ icon buttons.
struct AStepper: View {
    var label: String? = nil
    @Binding var value: Double
    var range: ClosedRange<Double>
    var step: Double = 1
    var format: (Double) -> String = { String(Int($0)) }
    var body: some View {
        HStack(spacing: Space.x8) {
            if let label { ALabel(label) }
            HStack(spacing: 0) {
                AIconButton(.minus, help: "Smaller") { value = max(range.lowerBound, value - step) }.disabled(value <= range.lowerBound)
                Text(format(value)).textStyle(.mono).foregroundStyle(P.text).frame(minWidth: Space.scaled(40))
                AIconButton(.plus, help: "Bigger") { value = min(range.upperBound, value + step) }.disabled(value >= range.upperBound)
            }
            .padding(.horizontal, Space.x2).frame(height: Space.scaled(28))
            .background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
            .stroked(P.borderStrong, radius: Radius.r2)
        }
    }
}

// MARK: Form column

/// Set inside a sheet body: popups fill the field column so every control shares both edges.
private struct AFormFillKey: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    var aFormFill: Bool { get { self[AFormFillKey.self] } set { self[AFormFillKey.self] = newValue } }
}

/// One form row: the label with an optional accessory (permission mark, info) immediately after it, then the
/// control filling the field column.
struct AFormRow<Content: View, Accessory: View>: View {
    let label: String
    var info: String? = nil
    @ViewBuilder var accessory: Accessory
    @ViewBuilder var content: Content
    init(_ label: String, info: String? = nil, @ViewBuilder accessory: () -> Accessory = { EmptyView() }, @ViewBuilder content: () -> Content) {
        self.label = label; self.info = info; self.accessory = accessory(); self.content = content()
    }
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x4) {
            HStack(spacing: Space.x6) { ALabel(label, info: info); accessory }
            content.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}
