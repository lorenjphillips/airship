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

/// What the Needs You inbox lists (app.md §6.3): every open decision, then every blocking dialog, oldest first.
@MainActor enum NeedsYou {
    /// Every open item, narrowed by the sidebar search (question, asker, unit or host) while it holds text.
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
}

/// A card in the inbox: a rounded, hairline-bordered surface with standard 16 pt padding. `current` marks the
/// item ⌘⏎ and the digit keys answer (an accent border).
struct InboxCard<Content: View>: View {
    var current = false
    var dimmed = false
    @ViewBuilder var content: Content
    var body: some View {
        content
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .strokeBorder(current ? AnyShapeStyle(Color.accentColor.opacity(0.7)) : AnyShapeStyle(Color(nsColor: .separatorColor)), lineWidth: current ? 1.5 : 1)
            }
            .opacity(dimmed ? 0.7 : 1)
    }
}

/// A decision (§6.3): the question, who asked and when, its Context, the recommendation, the answers as
/// buttons (Accept is the prominent one, ⌘⏎ on the current card) and a free answer. Moving decisions queue.
struct DecisionCard: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let decision: Decision
    var current = false
    @State private var text = ""
    @State private var busy = false
    @State private var contextOpen = false
    @State private var more = false

    static func meta(_ d: Decision, host: String, store: AirshipStore) -> String {
        let who = d.asker?.unit ?? d.asker?.label.map { "\($0) (external)" } ?? "operator"
        let age = Fmt.elapsed(since: d.created)
        return "\(who) · \(store.label(host))" + (age.isEmpty ? "" : " · \(age) ago")
    }

    var body: some View {
        let question = decision.question ?? "Decision"
        let alternatives = (decision.options ?? []).filter { !decision.isRecommended($0) }
        let queued = store.answers.items.contains { $0.id == decision.id }
        let recommended = decision.recommendation?.isEmpty == false
        InboxCard(current: current, dimmed: decision.isMoving) {
            VStack(alignment: .leading, spacing: 10) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(question).font(.headline).lineLimit(more ? nil : 4).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    if question.count > 200 { Button(more ? "Show Less" : "Show More") { more.toggle() }.buttonStyle(.link).controlSize(.small) }
                    Text(Self.meta(decision, host: host, store: store) + (decision.isMoving ? " · moving to \(decision.moving_to ?? "another host")" : ""))
                        .font(.subheadline).foregroundStyle(.secondary).lineLimit(1)
                        .help(decision.isMoving ? "Answers are queued until the move finishes" : "")
                }
                if let context = decision.context, !context.isEmpty {
                    DisclosureGroup("Context", isExpanded: $contextOpen) {
                        Text(context).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading).padding(.top, 4)
                    }
                    .font(.subheadline)
                }
                if let r = decision.recommendation, !r.isEmpty {
                    (Text("Recommended: ").foregroundStyle(.secondary) + Text(r))
                        .fixedSize(horizontal: false, vertical: true)
                        .help("The asker's recommendation; Accept sends it")
                }
                if recommended || !alternatives.isEmpty {
                    AFlow(spacing: 8) {
                        if recommended {
                            // Prominent on the current card only: that is where ⌘⏎ goes.
                            Button(decision.isMoving ? "Queue" : "Accept") { answer(accept: true) }
                                .buttonStyle(ProminentWhen(on: current))
                                .modifier(DefaultChord(enabled: current, key: .return, modifiers: .command))
                                .help(decision.isMoving ? "Queue the recommendation  ⌘⏎" : "Accept the recommendation  ⌘⏎")
                        }
                        ForEach(Array(alternatives.prefix(9).enumerated()), id: \.offset) { i, option in
                            Button(option) { answer(text: option) }
                                .buttonStyle(.bordered)
                                .help("Answer “\(option)”" + (current ? "  \(i + 1)" : ""))
                        }
                    }
                }
                HStack(spacing: 8) {
                    TextField(decision.isMoving ? "Answer after the move…" : "Answer…", text: $text)
                        .textFieldStyle(.roundedBorder)
                        .onSubmit { answer(text: text) }
                    if !text.isEmpty {
                        Button(decision.isMoving ? "Queue" : "Send") { answer(text: text) }.buttonStyle(.bordered).help("Send this answer  ⏎")
                    }
                }
                if queued {
                    Label("Queued · sent when the move finishes", systemImage: "clock").font(.subheadline).foregroundStyle(.orange)
                        .help("Kept across restarts")
                }
            }
        }
        .disabled(busy)
        .onKeyPress(characters: .decimalDigits, phases: .down) { press in
            guard current, press.modifiers.isEmpty, let n = Int(press.characters), (1...max(1, alternatives.count)).contains(n), n <= alternatives.count else { return .ignored }
            answer(text: alternatives[n - 1]); return .handled
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(question)
    }

    private func answer(text: String? = nil, accept: Bool = false) {
        guard accept || text?.isEmpty == false, !busy else { return }
        busy = true
        Task { await store.answer(decision, host: host, text: text, accept: accept); busy = false; if !accept { self.text = "" } }
    }
}

/// A runtime dialog blocking a unit or an unmanaged pane (§6.3): its kind, where it is, the dialog text, its
/// options as buttons and Open Terminal. Login and trust dialogs only offer the terminal.
struct DialogCard: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let target: String
    let blocked: Blocked
    var adoptFirst = false
    var canAnswer = true
    var current = false
    @State private var busy = false

    private var answerable: Bool { !blocked.terminalOnly && canAnswer && blocked.fingerprint != nil }
    private var options: [String] { answerable ? (blocked.options ?? []) : [] }

    var body: some View {
        InboxCard(current: current) {
            VStack(alignment: .leading, spacing: 10) {
                VStack(alignment: .leading, spacing: 3) {
                    Label(blocked.kindLabel, systemImage: "exclamationmark.bubble.fill")
                        .font(.headline).foregroundStyle(.orange)
                    Text("\(target) · \(store.label(host))" + (blocked.since.map { " · \(Fmt.elapsed(since: $0)) ago" } ?? "") + (adoptFirst ? " · adopts the pane first" : ""))
                        .font(.subheadline).foregroundStyle(.secondary).lineLimit(1)
                        .help(adoptFirst ? "Airship takes over the pane in place; nothing restarts" : "")
                }
                Text(blocked.text ?? "Open the terminal to continue").lineLimit(6).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                AFlow(spacing: 8) {
                    ForEach(Array(options.prefix(9).enumerated()), id: \.offset) { index, option in
                        let quiet = option.lowercased().contains("don't ask again")
                        Button(option) { choose(index + 1) }
                            .buttonStyle(.bordered)
                            .help(quiet ? "Changes this project's settings for the agent" : option + (current ? "  \(index + 1)" : ""))
                    }
                    Button("Open Terminal") {
                        let row: RowID = adoptFirst ? .pane(host: host, ref: target) : .unit(host: host, name: target)
                        ShellState.shared.activate(row.key, store, focusTerminal: true)
                    }
                        .buttonStyle(.bordered)
                        .help("Answer in the terminal")
                }
            }
        }
        .disabled(busy)
        .onKeyPress(characters: .decimalDigits, phases: .down) { press in
            guard current, press.modifiers.isEmpty, let n = Int(press.characters), n >= 1, n <= options.count else { return .ignored }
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

/// `.borderedProminent` when `on`, else `.bordered`.
struct ProminentWhen: PrimitiveButtonStyle {
    let on: Bool
    func makeBody(configuration: Configuration) -> some View {
        if on { Button(role: configuration.role, action: configuration.trigger) { configuration.label }.buttonStyle(.borderedProminent) }
        else { Button(role: configuration.role, action: configuration.trigger) { configuration.label }.buttonStyle(.bordered) }
    }
}

/// Binds a button's key equivalent only when `enabled`, so exactly one card answers ⌘⏎.
struct DefaultChord: ViewModifier {
    let enabled: Bool
    let key: KeyEquivalent
    let modifiers: EventModifiers
    func body(content: Content) -> some View {
        if enabled { content.keyboardShortcut(key, modifiers: modifiers) } else { content }
    }
}
