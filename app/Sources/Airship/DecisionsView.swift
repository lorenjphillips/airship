import SwiftUI

/// One thing that needs the operator: an open decision or a runtime dialog on a unit or an unmanaged pane.
enum NeedsItem: Identifiable {
    case decision(String, Decision)
    case dialog(host: String, target: String, blocked: Blocked, adoptFirst: Bool, canAnswer: Bool)

    var id: String {
        switch self {
        case .decision(_, let d): return "decision-" + (d.id ?? d.question ?? "")
        case .dialog(let h, let t, _, _, _): return "dialog-\(h):\(t)"
        }
    }
    var host: String { switch self { case .decision(let h, _): return h; case .dialog(let h, _, _, _, _): return h } }
}

/// NEEDS YOU (system.md §6.2): compact rows, one expanded card (the focused item), ⌥⌘J / ⌥⇧⌘J to move,
/// "Accept N" ⇧⌘A when two or more recommendations can be accepted.
struct DecisionsSection: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.panelWidth) private var width
    @Environment(\.panelHeight) private var height
    @State private var expanded: String?

    var body: some View {
        let items = Self.items(store)
        if !items.isEmpty {
            // The ⌘F filter narrows this section too; "Accept N" counts only what is shown.
            let shown = items.compactMap { item -> (String, Decision)? in if case .decision(let h, let d) = item { return (h, d) } else { return nil } }
            let recommendations = shown.filter { !$0.1.isMoving && $0.1.recommendation?.isEmpty == false }
            VStack(alignment: .leading, spacing: 0) {
                ASectionTitle("Needs you", count: items.count) {
                    if recommendations.count >= 2 {
                        AConfirm("Accept \(recommendations.count)", armedLabel: "Accept all \(recommendations.count)", size: .sm, key: "⇧⌘A", help: "Accept every recommendation  ⇧⌘A") {
                            for host in Set(recommendations.map(\.0)) { store.perform(["answer", "--accept-all", "--operator"], host: host) }
                        }
                    }
                }
                ForEach(items) { item in
                    Group {
                        if expanded == item.id {
                            Group {
                                switch item {
                                case .decision(let host, let decision): DecisionCard(host: host, decision: decision)
                                case .dialog(let host, let target, let blocked, let adoptFirst, let canAnswer): DialogCard(host: host, target: target, blocked: blocked, adoptFirst: adoptFirst, canAnswer: canAnswer)
                                }
                            }
                            .padding(.horizontal, Space.x8)
                            .padding(.bottom, Space.cardGap)
                        } else {
                            NeedsRow(item: item) { withAnimation(Motion.fast) { expanded = item.id } }
                        }
                    }
                    .id(item.id)
                    .reveal(when: expanded == item.id ? item.id : nil)
                }
            }
            .padding(.bottom, Space.sectionGap)
            .onChord(Shortcuts.key(.nextDecision) ?? "⌥⌘J") { step(1, in: items) }
            .onChord(Shortcuts.key(.previousDecision) ?? "⌥⇧⌘J") { step(-1, in: items) }
            .onAppear { if expanded == nil, height >= 560 { expanded = items.first?.id } }
            .onChange(of: items.map(\.id)) { _, ids in
                if let e = expanded, !ids.contains(e) { expanded = height >= 560 ? ids.first : nil }
            }
            .onChange(of: store.focusedDecision) { _, id in if let id { expanded = "decision-" + id } }
        }
    }

    /// Every open item, narrowed by the ⌘F filter (question, asker, unit or host) while one is typed.
    static func items(_ store: AirshipStore) -> [NeedsItem] {
        let decisions = store.decisions.map { NeedsItem.decision($0.0, $0.1) }
        let blocked = store.units.filter { $0.1.blocked != nil }.sorted { ($0.1.blocked?.since ?? 0) < ($1.1.blocked?.since ?? 0) }
            .map { NeedsItem.dialog(host: $0.0, target: $0.1.displayName, blocked: $0.1.blocked!, adoptFirst: false, canAnswer: true) }
        let others = store.hosts.flatMap { h in (store.frames[h]?.other ?? []).filter { $0.blocked != nil && $0.runtime != nil }.map { p in
            NeedsItem.dialog(host: h, target: p.paneRef, blocked: p.blocked!, adoptFirst: true, canAnswer: p.adoptable?.in_place == true) } }
        return (decisions + blocked + others).filter { matches($0, store) }
    }
    static func matches(_ item: NeedsItem, _ store: AirshipStore) -> Bool {
        switch item {
        case .decision(let host, let d): return store.matchesFilter(any: [d.question, d.asker?.unit, d.asker?.label, host, store.label(host)])
        case .dialog(let host, let target, let b, _, _): return store.matchesFilter(any: [target, b.kindLabel, b.text, host, store.label(host)])
        }
    }

    private func step(_ delta: Int, in items: [NeedsItem]) {
        guard !items.isEmpty else { return }
        let i = expanded.flatMap { e in items.firstIndex { $0.id == e } } ?? -1
        let j = (i + delta + items.count) % items.count
        withAnimation(Motion.fast) { expanded = items[j].id }
    }
}

/// A compact Needs-you row (36 h): mark, question or dialog kind, meta, and the single most likely action.
struct NeedsRow: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.panelWidth) private var width
    let item: NeedsItem
    let expand: () -> Void
    @State private var hover = false
    @State private var more = false
    @FocusState private var focused: Bool

    /// Meta yields before the title, then moves into the tooltip below 400 pt.
    private var showsMeta: Bool { width >= 400 }

    var body: some View {
        HStack(spacing: 0) {
            mark.frame(width: Space.x16, height: Space.x16).frame(width: Space.markCol, alignment: .leading)
                .padding(.trailing, Space.textEdge - Space.gutter - Space.markCol)
            Text(title).textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1).truncationMode(.tail).layoutPriority(1)
            Spacer(minLength: Space.x8)
            if showsMeta {
                Text(meta).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.tail)
                    .frame(maxWidth: width / 3, alignment: .trailing).layoutPriority(-1)
                    .padding(.trailing, Space.controlGap)
            }
            HStack(spacing: Space.controlGap) {
                if width >= 420, let (label, action) = quickAction {
                    AButton(label, kind: .secondary, size: .sm, help: label, action: action)
                }
                AIconButton(.more, help: "Actions") { more = true }
                    .popover(isPresented: $more, arrowEdge: .bottom) { AMenu(items: menuItems) { more = false } }
            }
            .fixedSize()
        }
        .padding(.leading, Space.gutter - Space.x8).padding(.trailing, Space.gutter - Space.x8)
        .frame(height: Space.hostH)
        .background(hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .overlay(alignment: .bottom) { Hairline().padding(.leading, Space.textEdge - Space.x8).padding(.trailing, Space.gutter - Space.x8) }
        .overlay(alignment: .leading) { if focused { RoundedRectangle(cornerRadius: Radius.r1).fill(P.accent).frame(width: Space.x2).padding(.vertical, Space.x2) } }
        .padding(.horizontal, Space.x8)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture(perform: expand)
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: "needs:\(item.id)")
        .panelRowKeys()
        .onChord("⏎", expand)
        .onChord("Space", expand)
        .help(showsMeta ? "Expand  ⏎" : "\(meta)\nExpand  ⏎")
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(title), \(meta)")
        .accessibilityAddTraits(.isButton)
    }

    @ViewBuilder private var mark: some View {
        switch item {
        case .decision: ZStack { ADot(color: P.warnDot); Circle().stroke(P.warnDot, lineWidth: P.hairline).frame(width: Space.x16, height: Space.x16) }
        case .dialog: ZStack { ADot(color: P.badDot); Circle().stroke(P.badDot, lineWidth: P.hairline).frame(width: Space.x16, height: Space.x16) }
        }
    }
    private var title: String {
        switch item {
        case .decision(_, let d): return d.question ?? "Decision"
        case .dialog(_, _, let b, _, _): return b.kindLabel + (b.text.map { " · \($0)" } ?? "")
        }
    }
    private var meta: String {
        switch item {
        case .decision(let host, let d): return DecisionCard.meta(d, host: host, store: store)
        case .dialog(let host, let target, let b, _, _): return "\(target) · \(store.label(host))" + (b.since.map { " · \(Fmt.elapsed(since: $0))" } ?? "")
        }
    }
    private var quickAction: (String, () -> Void)? {
        switch item {
        case .decision(let host, let d):
            if d.recommendation?.isEmpty == false {
                return (d.isMoving ? "Queue" : "Accept", { Task { await store.answer(d, host: host, accept: true) } })
            }
            return ("Answer…", expand)
        case .dialog(let host, let target, let b, let adoptFirst, let canAnswer):
            if !b.terminalOnly, canAnswer, b.fingerprint != nil, let first = b.options?.first {
                return (first, { Task { await store.chooseDialog(host: host, target: target, blocked: b, choice: 1, adoptFirst: adoptFirst) } })
            }
            return ("Terminal", { store.openTerminal(host, target) })
        }
    }
    private var menuItems: [AMenuItem] {
        var items = [AMenuItem("Expand", key: "⏎", action: expand)]
        if width < 420, let (label, action) = quickAction { items.append(AMenuItem(label, action: action)) }
        switch item {
        case .decision(let host, let d):
            let alternatives = (d.options ?? []).filter { !d.isRecommended($0) }
            for (index, option) in alternatives.enumerated() {
                items.append(AMenuItem(option, id: "answer-\(index)") { Task { await store.answer(d, host: host, text: option) } })
            }
        case .dialog(let host, let target, let b, let adoptFirst, let canAnswer):
            if !b.terminalOnly, canAnswer, b.fingerprint != nil {
                for (index, option) in (b.options ?? []).enumerated().dropFirst() {
                    items.append(AMenuItem(option, id: "choice-\(index)", subtitle: option.lowercased().contains("don't ask again") ? "Changes this project's settings for the agent" : nil) { Task { await store.chooseDialog(host: host, target: target, blocked: b, choice: index + 1, adoptFirst: adoptFirst) } })
                }
                items.append(AMenuItem("Terminal") { store.openTerminal(host, target) })
            }
        }
        return items
    }
}

/// The expanded decision card (§6.2): question, meta, Context, the recommendation as a quote, Accept ⌘⏎ plus
/// alternatives with digit caps, and an answer field that sends on ⏎. Moving decisions queue instead.
struct DecisionCard: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let decision: Decision
    @State private var text = ""
    @State private var busy = false
    @State private var contextOpen = false
    @State private var more = false
    @FocusState private var focused: Bool

    static func meta(_ d: Decision, host: String, store: AirshipStore) -> String {
        let who = d.asker?.unit ?? d.asker?.label.map { "\($0) (external)" } ?? "operator"
        return "\(who) · \(store.label(host)) · \(Fmt.elapsed(since: d.created))"
    }

    var body: some View {
        let question = decision.question ?? "Decision"
        let alternatives = (decision.options ?? []).filter { !decision.isRecommended($0) }
        let queued = store.answers.items.contains { $0.id == decision.id }
        ACard(selected: focused, dimmed: decision.isMoving) {
            VStack(alignment: .leading, spacing: Space.x8) {
                Text(question).textStyle(.heading).foregroundStyle(P.text).lineLimit(more ? nil : 3).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                if question.count > 160 { AButton(more ? "less" : "more", kind: .link, size: .sm) { more.toggle() } }
                HStack(spacing: Space.x6) {
                    Text(Self.meta(decision, host: host, store: store)).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                    if decision.isMoving { AChip("moving → \(decision.moving_to ?? "…")", hint: "Answers are queued until the move finishes") }
                }
                if let context = decision.context, !context.isEmpty {
                    PanelDisclosure("Context", isExpanded: $contextOpen) {
                        Text(context).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    }
                }
                if let r = decision.recommendation, !r.isEmpty { AQuote(r) }
                if decision.recommendation?.isEmpty == false || !alternatives.isEmpty {
                    AFlow(spacing: Space.controlGap) {
                        if decision.recommendation?.isEmpty == false {
                            AButton(decision.isMoving ? "Queue" : "Accept", kind: .primary, key: "⌘⏎", loading: busy, help: decision.isMoving ? "Queue the recommendation  ⌘⏎" : "Accept the recommendation  ⌘⏎") { answer(accept: true) }
                        }
                        ForEach(Array(alternatives.prefix(9).enumerated()), id: \.offset) { i, option in
                            AButton(option, kind: .secondary, key: "\(i + 1)", help: "Answer “\(option)”  \(i + 1)") { answer(text: option) }
                        }
                    }
                }
                HStack(spacing: Space.controlGap) {
                    AField(nil, text: $text, placeholder: decision.isMoving ? "Answer after the move…" : "Answer…", onSubmit: { answer(text: text) })
                    if !text.isEmpty { AButton(decision.isMoving ? "Queue" : "Send", kind: .secondary, size: .sm, key: "⏎", help: "Send this answer  ⏎") { answer(text: text) } }
                }
                if queued { AChip("queued", tone: .warn, hint: "Sent when the move finishes · kept across restarts") }
            }
            .padding(.leading, Space.textEdge - Space.x8 - Space.cardPad)
        }
        .disabled(busy)
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: "decision-card:\(decision.id ?? "")")
        .panelRowKeys()
        .onChord("⌘⏎") { if decision.recommendation?.isEmpty == false { answer(accept: true) } }
        // ← → collapse / expand the Context while the card itself is focused (§8.3); inside the answer field
        // the arrows stay with the text.
        .onKeyPress(.leftArrow) { setContext(false) }
        .onKeyPress(.rightArrow) { setContext(true) }
        .onKeyPress(characters: .decimalDigits, phases: .down) { press in
            guard press.modifiers.isEmpty, let n = Int(press.characters), (1...alternatives.count).contains(n) else { return .ignored }
            answer(text: alternatives[n - 1]); return .handled
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(question)
    }

    private var hasContext: Bool { decision.context?.isEmpty == false }
    private func setContext(_ open: Bool) -> KeyPress.Result {
        guard focused, hasContext, contextOpen != open else { return .ignored }
        withAnimation(Motion.fast) { contextOpen = open }
        return .handled
    }

    private func answer(text: String? = nil, accept: Bool = false) {
        guard accept || text?.isEmpty == false, !busy else { return }
        busy = true
        Task { await store.answer(decision, host: host, text: text, accept: accept); busy = false; if !accept { self.text = "" } }
    }
}

/// The expanded dialog card (§6.2): a `bad` kind chip, the dialog text, options with digit caps, and Terminal ⏎.
struct DialogCard: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let target: String
    let blocked: Blocked
    var adoptFirst = false
    var canAnswer = true
    @State private var busy = false
    @FocusState private var focused: Bool

    private var answerable: Bool { !blocked.terminalOnly && canAnswer && blocked.fingerprint != nil }
    private var options: [String] { answerable ? (blocked.options ?? []) : [] }

    var body: some View {
        ACard(attention: true, selected: focused) {
            VStack(alignment: .leading, spacing: Space.x8) {
                HStack(spacing: Space.x8) {
                    AChip(blocked.kindLabel, tone: .bad)
                    Text("\(target) · \(store.label(host))").textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
                    if adoptFirst {
                        AChip("adopts first", hint: "Airship takes over the pane in place; nothing restarts")
                        Info("Airship takes over the pane in place; nothing restarts", size: .sm)
                    }
                    Spacer(minLength: 0)
                }
                Text(blocked.text ?? "Open the terminal to continue").textStyle(.body).foregroundStyle(P.text).lineLimit(4).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                AFlow(spacing: Space.controlGap) {
                    ForEach(Array(options.prefix(9).enumerated()), id: \.offset) { index, option in
                        let quiet = option.lowercased().contains("don't ask again")
                        AButton(option, kind: quiet ? .quiet : .secondary, key: "\(index + 1)", loading: busy && !quiet,
                                help: quiet ? "Changes this project's settings for the agent  \(index + 1)" : "\(option)  \(index + 1)") { choose(index + 1) }
                    }
                    AButton("Terminal", kind: .quiet, key: "⏎", help: "Open the terminal  ⏎") { store.openTerminal(host, target) }
                }
            }
            .padding(.leading, Space.textEdge - Space.x8 - Space.cardPad)
        }
        .disabled(busy)
        .focusable().focused($focused).focusEffectDisabled()
        .reportsRowFocus(focused, id: "dialog-card:\(host):\(target)")
        .panelRowKeys()
        .onChord("⏎") { store.openTerminal(host, target) }
        .onChord("⌘⏎") { if !options.isEmpty { choose(1) } }
        .onKeyPress(characters: .decimalDigits, phases: .down) { press in
            guard press.modifiers.isEmpty, let n = Int(press.characters), (1...options.count).contains(n) else { return .ignored }
            choose(n); return .handled
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(blocked.kindLabel) on \(target)")
    }

    private func choose(_ n: Int) {
        guard !busy else { return }
        Task { busy = true; await store.chooseDialog(host: host, target: target, blocked: blocked, choice: n, adoptFirst: adoptFirst); busy = false }
    }
}

/// An inline disclosure for card content ("Context"): chevron + `small` `text2` label, no indent. Focusable like
/// `ADisclosure`: ← collapses, → expands, Space toggles (§3.11, §8.3).
struct PanelDisclosure<Content: View>: View {
    let title: String
    @Binding var isExpanded: Bool
    @ViewBuilder var content: Content
    @State private var hover = false
    @FocusState private var focused: Bool
    init(_ title: String, isExpanded: Binding<Bool>, @ViewBuilder content: () -> Content) { self.title = title; _isExpanded = isExpanded; self.content = content() }
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            HStack(spacing: Space.x4) {
                GlyphView(glyph: .chevronRight, size: .sm, color: hover ? P.text : P.text2).rotationEffect(.degrees(isExpanded ? 90 : 0)).frame(width: 10, height: 10)
                Text(title).textStyle(.small).foregroundStyle(hover ? P.text : P.text2)
            }
            .padding(.horizontal, Space.x4).padding(.vertical, Space.x2).padding(.leading, -Space.x4)
            .contentShape(Rectangle())
            .onHover { hover = $0 }
            .onTapGesture { toggle() }
            .focusable().focused($focused).focusEffectDisabled().focusRing(focused, radius: Radius.r1)
            .onKeyPress(.leftArrow) { guard isExpanded else { return .ignored }; toggle(); return .handled }
            .onKeyPress(.rightArrow) { guard !isExpanded else { return .ignored }; toggle(); return .handled }
            .onKeyPress(.space) { toggle(); return .handled }
            .help(isExpanded ? "Hide \(title.lowercased())  ←" : "Show \(title.lowercased())  →")
            .accessibilityAddTraits(.isButton)
            .accessibilityValue(isExpanded ? "expanded" : "collapsed")
            if isExpanded { content.transition(Motion.row) }
        }
    }
    private func toggle() { withAnimation(Motion.fast) { isExpanded.toggle() } }
}
