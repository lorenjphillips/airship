import SwiftUI

enum NeedsItem: Identifiable {
    case decision(String, Decision)
    case dialog(host: String, target: String, blocked: Blocked, adoptFirst: Bool, canAnswer: Bool, owner: Unit? = nil)

    var id: String {
        switch self {
        case .decision(_, let d): return "decision-" + (d.id ?? d.question ?? "")
        case .dialog(let h, let t, _, _, _, _): return "dialog-\(h):\(t)"
        }
    }
    var host: String { switch self { case .decision(let h, _): return h; case .dialog(let h, _, _, _, _, _): return h } }
}

@MainActor enum NeedsYou {
    static func items(_ store: AirshipStore) -> [NeedsItem] {
        let decisions = store.decisions.map { NeedsItem.decision($0.0, $0.1) }
        let blocked = store.units.filter { $0.1.blocked != nil }.sorted { ($0.1.blocked?.since ?? 0) < ($1.1.blocked?.since ?? 0) }
            .map { NeedsItem.dialog(host: $0.0, target: $0.1.displayName, blocked: $0.1.blocked!, adoptFirst: false, canAnswer: true, owner: $0.1) }
        let others = store.hosts.flatMap { h in (store.frames[h]?.other ?? []).filter { $0.blocked != nil && $0.runtime != nil }.map { p in
            NeedsItem.dialog(host: h, target: p.paneRef, blocked: p.blocked!, adoptFirst: true, canAnswer: p.adoptable?.in_place == true) } }
        return (decisions + blocked + others).filter { matches($0, store) }
    }
    static func matches(_ item: NeedsItem, _ store: AirshipStore) -> Bool {
        switch item {
        case .decision(let host, let d): return store.matchesFilter(any: [d.question, d.asker?.unit.flatMap { store.unit(host, $0)?.visibleTitle }, d.asker?.unit, d.asker?.label, host, store.label(host)])
        case .dialog(let host, let target, let b, _, _, _): return store.matchesFilter(any: [store.unit(host, target)?.visibleTitle, target, b.kindLabel, b.text, host, store.label(host)])
        }
    }
}

struct InboxCard<Content: View>: View {
    var current = false
    var dimmed = false
    @ViewBuilder var content: Content
    var body: some View {
        content
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .modifier(ASurface(selected: current))
            .opacity(dimmed ? 0.7 : 1)
    }
}

struct DecisionCard: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let decision: Decision
    var current = false
    @State private var text = ""
    @State private var busy = false
    @State private var failure: Envelope?
    @State private var contextOpen = false
    @State private var more = false
    @State private var replyOpen = false
    @State private var selectedChoice = 0
    @FocusState private var focusedChoice: Int?

    static func meta(_ d: Decision, host: String, store: AirshipStore) -> String {
        let who = d.asker?.unit.map { store.unit(host, $0)?.visibleTitle ?? $0 } ?? d.asker?.label.map { "\($0) (external)" } ?? "operator"
        let age = Fmt.elapsed(since: d.created)
        return "\(who) · \(store.label(host))" + (age.isEmpty ? "" : " · \(age) ago")
    }

    var body: some View {
        let question = decision.question ?? "Decision"
        let alternatives = (decision.options ?? []).filter { !decision.isRecommended($0) }
        let queued = store.answers.items.contains { $0.id == decision.id }
        let recommended = decision.recommendation?.isEmpty == false
        InboxCard(current: current, dimmed: decision.isMoving) {
            VStack(alignment: .leading, spacing: decision.action == nil ? 12 : 8) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(question).textStyle(.heading).lineLimit(more ? nil : 4).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    if question.count > 200 { Button(more ? "Show Less" : "Show More") { more.toggle() }.buttonStyle(.airship(.link, size: .sm)).controlSize(.small) }
                    Text(Self.meta(decision, host: host, store: store) + (decision.isMoving ? " · moving to \(decision.moving_to.map { store.label($0) } ?? "another host")" : ""))
                        .textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
                        .help(decision.isMoving ? "Answers are queued until the move finishes" : "")
                }
                if decision.action?.kind == "host.add", let checks = decision.action?.check?.checks {
                    Text(checks.map { check in
                        check.heading + (check.detail?.isEmpty == false ? " · " + (check.detail ?? "") : "")
                    }.joined(separator: "  •  "))
                        .textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    Text("Installs Airship · Asks first").textStyle(.caption).foregroundStyle(P.text3)
                        .help("Your agent receives the deployment and health result.")
                }
                if decision.action?.kind == "settings.change", let change = decision.action?.summary {
                    if let runs = decision.action?.runs {
                        Label("Changes what runs on \(runs == "every host" ? runs : store.label(runs))", systemImage: "exclamationmark.triangle.fill")
                            .textStyle(.bodyMedium).foregroundStyle(P.warnFg)
                            .help("This setting changes which programs launch or how they are found. Check the path before you apply it.")
                    }
                    Text(change).textStyle(.mono).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    Text("Requested by \(decision.asker?.via_unit ?? decision.asker?.unit ?? "a shell") on \(store.label(decision.asker?.caller_host ?? host)) · Applies on the controller and pushes to every host")
                        .textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                        .help("Nothing changes unless you apply it. Any other answer leaves settings as they are.")
                }
                if decision.isDeliveryUnknown, let failure = failure?.error {
                    ErrorBlock(message: failure.message ?? "Could not resolve delivery", hint: failure.hint ?? "Check Terminal, then try again.", command: "airship " + Shell.join(CLIArgs.full(["decisions", "resolve", decision.id ?? "", "--operator"], host: host)))
                } else if let failure = (failure ?? decision.id.flatMap({ store.machineApprovalFailures[$0] }))?.error ?? decision.action?.error { ErrorBlock(message: failure.message ?? "Could not add machine", hint: failure.hint ?? "Fix the connection, then retry.", command: "airship " + Shell.join(["host", "approve", decision.id ?? "", "--operator"])) }
                if let id = decision.id, store.machineApprovals.contains(id) { Text("Adding and checking…").textStyle(.caption).foregroundStyle(P.text2) }
                if decision.action == nil, let context = decision.context, !context.isEmpty {
                    AButton("Context", kind: .quiet, size: .sm, glyph: contextOpen ? .chevronDown : .chevronRight) { contextOpen.toggle() }
                    if contextOpen {
                        Text(context).textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                if decision.isDeliveryUnknown && decision.delivery_pending == true {
                    Text("Confirming answer…").textStyle(.small).foregroundStyle(P.text2)
                } else if decision.isDeliveryUnknown {
                    Text("Answer delivery unknown").textStyle(.bodyMedium).foregroundStyle(P.warnFg)
                    Text("Check Terminal before continuing. This answer will never be sent again automatically.")
                        .textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
                    if let answer = decision.answer {
                        Text(answer).textStyle(.small).textSelection(.enabled).lineLimit(4)
                    }
                    HStack(spacing: 8) {
                        AButton("Mark resolved", kind: .quiet, size: .sm, help: "Close this record after checking Terminal; sends no input") {
                            guard let id = decision.id else { return }
                            busy = true
                            Task {
                                let result = await store.action(["decisions", "resolve", id, "--operator"], host: host)
                                failure = result.succeeded ? nil : result
                                busy = false
                            }
                        }.disabled(!store.canMutate(host))
                        if let unit = decision.asker?.unit {
                            AButton("Open Terminal", kind: .link, size: .sm, help: "Check whether the answer arrived") {
                                ShellState.shared.activate(RowID.unit(host: host, name: unit).key, store, focusTerminal: true)
                                if let t = store.terminal { store.terminalModes[t.id] = true }
                                NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
                            }
                        }
                    }
                } else {
                if recommended || !alternatives.isEmpty || !replyOpen {
                    VStack(alignment: .leading, spacing: 6) {
                        if recommended {
                            AChoiceRow(label: recommendedLabel, key: current ? "⌘⏎" : nil, primary: !AChoiceRow.isDestructive(recommendedLabel), destructive: AChoiceRow.isDestructive(recommendedLabel), focus: $focusedChoice, focusValue: 0) { answer(accept: true) }
                                .disabled(!store.canMutate(host))
                                .modifier(DefaultChord(enabled: current && store.canMutate(host), key: .return, modifiers: .command))
                                .help((decision.recommendation ?? "Accept recommendation") + (decision.isMoving ? " · queues until the move finishes" : "") + "  ⌘⏎")
                        }
                        ForEach(Array(alternatives.prefix(9).enumerated()), id: \.offset) { i, option in
                            AChoiceRow(label: option, number: i + 1, primary: !recommended && i == 0 && !AChoiceRow.isDestructive(option), destructive: AChoiceRow.isDestructive(option), focus: $focusedChoice, focusValue: i + (recommended ? 1 : 0)) { answer(text: option) }
                                .disabled(!store.canMutate(host))
                                .help("Answer “\(option)”" + (current ? "  \(i + 1)" : ""))
                        }
                        if !replyOpen {
                            AButton("Reply…", kind: .quiet, size: .sm, help: "Write a different answer") { replyOpen = true }
                        }
                    }
                }
                if replyOpen {
                HStack(spacing: 8) {
                    AField(text: $text, placeholder: decision.isMoving ? "Answer after the move…" : "Answer…", autofocus: true, onSubmit: { answer(text: text) })
                    if !text.isEmpty {
                        Button(decision.isMoving ? "Queue" : "Send") { answer(text: text) }.buttonStyle(.airship()).disabled(!store.canMutate(host)).help("Send this answer  ⏎")
                    }
                }
                }
                }
                if decision.action?.kind == "host.add" {
                    ADisclosure("Check details", inset: 0, isExpanded: $contextOpen) {
                        if let context = decision.context, !context.isEmpty { Text(context).textStyle(.small).foregroundStyle(P.text2).textSelection(.enabled) }
                        ForEach(Array((decision.action?.check?.checks ?? []).enumerated()), id: \.offset) { _, check in CheckRow(check: check) }
                    }
                }
                if queued && !decision.isDeliveryUnknown {
                    Label("Queued · sent when the move finishes", systemImage: "clock").font(AType.small.font).foregroundStyle(P.warnFg)
                        .help("Kept across restarts")
                }
            }
        }
        .disabled(busy || decision.id.map { store.machineApprovals.contains($0) } == true)
        .background(DialogKeys(active: current && !decision.isDeliveryUnknown, handle: { handleKey($0, alternatives: Array(alternatives.prefix(9)), recommended: recommended) }).frame(width: 0, height: 0))
        .onKeyPress(characters: .decimalDigits, phases: .down) { press in
            guard !decision.isDeliveryUnknown, current, press.modifiers.isEmpty, let n = Int(press.characters), (1...max(1, alternatives.count)).contains(n), n <= alternatives.count else { return .ignored }
            answer(text: alternatives[n - 1]); return .handled
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(question)
    }

    private func handleKey(_ event: NSEvent, alternatives: [String], recommended: Bool) -> Bool {
        if Shortcuts.find(.dialogComposer).chord?.match(event) != nil {
            NotificationCenter.default.post(name: .airshipFocusList, object: nil); return true
        }
        let count = alternatives.count + (recommended ? 1 : 0)
        guard count > 0 else { return false }
        if busy { return [.dialogChoice, .dialogNext, .dialogPrevious, .dialogConfirm].contains { Shortcuts.find($0).chord?.match(event) != nil } }
        if let n = Shortcuts.find(.dialogChoice).chord?.match(event), n <= alternatives.count { answer(text: alternatives[n - 1]); return true }
        for (key, delta): (ShortcutID, Int) in [(.dialogNext, 1), (.dialogPrevious, -1)] {
            if Shortcuts.find(key).chord?.match(event) != nil {
                selectedChoice = min(count - 1, max(0, (focusedChoice ?? selectedChoice) + delta))
                focusedChoice = selectedChoice; return true
            }
        }
        if Shortcuts.find(.dialogConfirm).chord?.match(event) != nil {
            let index = min(count - 1, focusedChoice ?? selectedChoice)
            if recommended && index == 0 { answer(accept: true) }
            else { answer(text: alternatives[index - (recommended ? 1 : 0)]) }
            return true
        }
        return false
    }

    private var recommendedLabel: String {
        let option = (decision.options ?? []).first { decision.isRecommended($0) } ?? decision.recommendation ?? "Accept"
        let label = option
        return decision.isMoving ? "Queue: " + label : label
    }

    private func answer(text: String? = nil, accept: Bool = false) {
        guard store.canMutate(host), !decision.isDeliveryUnknown, accept || text?.isEmpty == false, !busy else { return }
        busy = true
        Task {
            guard store.canMutate(host) else { busy = false; return }
            if decision.action?.kind == "host.add", accept || text == decision.recommendation {
                let result = await store.approveMachine(decision)
                failure = result.succeeded ? nil : result
            } else { await store.answer(decision, host: host, text: text, accept: accept) }
            busy = false; if !accept { self.text = "" }
        }
    }
}

struct DialogCard: View {
    @Environment(AirshipStore.self) var store
    let host: String
    let target: String
    let blocked: Blocked
    var owner: Unit? = nil
    var restartTarget: String { owner?.commandTarget ?? target }
    var terminalOutput: String? = nil
    @State private var firstBlockedSince: Double?
    @State private var showOutput = false
    @State private var fetchedOutput: String?
    @State private var outputFailure: Envelope?
    var adoptFirst = false
    var canAnswer = true
    var current = false
    var conversation = false
    @State private var busy = false
    @State private var selected = 0
    @FocusState private var focusedOption: Int?

    private var runtime: String? {
        owner?.runtime ?? store.frames[host]?.units?.first(where: { $0.name == target })?.runtime
        ?? store.frames[host]?.other?.first(where: { $0.id == target || $0.paneRef == target })?.runtime
    }
    private var account: String? { blocked.account ?? (owner ?? store.frames[host]?.units?.first { $0.name == target })?.account }
    private var runtimeLabel: String { runtime == "claude" ? "Claude Code" : runtime?.capitalized ?? "Runtime" }
    private var recovered: Bool {
        guard blocked.kind == "login", let runtime else { return false }
        return store.runtimeSignIn(host: host, runtime: runtime, account: account).recoveredLogin(since: firstBlockedSince ?? blocked.since)
    }
    private var title: String {
        recovered ? "Sign-in completed on \(store.label(host))" : blocked.recoveryTitle(runtime: runtimeLabel, host: store.label(host))
    }

    private var answerable: Bool { !blocked.terminalOnly && canAnswer && blocked.fingerprint != nil }
    private var options: [String] { answerable ? Array((blocked.options ?? []).prefix(9)) : [] }
    private var primary: Int { options.firstIndex { $0.localizedCaseInsensitiveContains("(recommended)") } ?? 0 }

    var body: some View {
        InboxCard(current: current) {
            VStack(alignment: .leading, spacing: 6) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(title).textStyle(.heading)
                        .lineLimit(3).help(title)
                        .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    Text("\(owner?.visibleTitle ?? target) · \(store.label(host))" + (blocked.since.map { " · \(Fmt.elapsed(since: $0)) ago" } ?? "") + (adoptFirst ? " · adopts the pane first" : ""))
                        .textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
                        .help(adoptFirst ? "Airship takes over the pane in place; nothing restarts" : "\(target) · \(store.label(host))")
                }
                if let hint = blocked.recoveryHint {
                    Text(recovered ? "Restart the session to resume the same conversation with the signed-in account." : hint).textStyle(.small).foregroundStyle(P.text2)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if blocked.kind == "login" {
                    if let runtime {
                        RuntimeSignInView(host: host, runtime: runtime, account: account, target: adoptFirst ? nil : restartTarget,
                                          loginBlocked: true, blockedSince: firstBlockedSince ?? blocked.since, blockedFingerprint: blocked.fingerprint)
                    } else {
                        HostRuntimeSignIns(host: host, loginBlocked: true)
                    }
                }
                if !options.isEmpty {
                    choices
                }
                HStack(spacing: 8) {
                    AButton(showOutput ? "Hide terminal output" : "Show terminal output", kind: .quiet, size: .sm, glyph: showOutput ? .chevronDown : .chevronRight) { showOutput.toggle() }
                    Spacer(minLength: 0)
                    AButton("Open Terminal", kind: blocked.kind != "login" && options.isEmpty ? .primary : .link, size: .sm, help: "Continue in the terminal") {
                        let row: RowID = adoptFirst ? .pane(host: host, ref: target) : .unit(host: host, name: target)
                        ShellState.shared.activate(row.key, store, focusTerminal: true)
                        if let t = store.terminal { store.terminalModes[t.id] = true }
                        NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
                    }
                }
                if showOutput {
                    if let failure = outputFailure {
                        ErrorBlock(message: failure.error?.message ?? "Could not read terminal output",
                                   hint: failure.error?.hint ?? "Open Terminal to inspect this session.",
                                   command: "airship " + Shell.join(CLIArgs.full(["dialog", target], host: host)))
                    }
                    ScrollView {
                        Text(terminalOutput ?? fetchedOutput ?? blocked.text ?? "No terminal output available.")
                            .textStyle(.monoCaption).foregroundStyle(P.text2)
                            .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                    }.frame(maxHeight: 160)
                }

            }
        }
        .task(id: showOutput) {
            guard showOutput, terminalOutput == nil, fetchedOutput == nil else { return }
            let result = await store.cli.run(["dialog", target], host: host)
            guard !Task.isCancelled else { return }
            if result.succeeded { fetchedOutput = result.data?["screen_tail"]?.string; outputFailure = nil }
            else { outputFailure = result }
        }
        .disabled(busy)
        .background(DialogKeys(active: current || conversation, handle: handleKey).frame(width: 0, height: 0))
        .onChange(of: "\(host)|\(target)|\(blocked.fingerprint ?? "")") { _, _ in
            selected = primary; focusedOption = nil
            firstBlockedSince = blocked.since ?? Date().timeIntervalSince1970
            showOutput = false; fetchedOutput = nil; outputFailure = nil
        }
        .onAppear {
            selected = primary
            if firstBlockedSince == nil { firstBlockedSince = blocked.since ?? Date().timeIntervalSince1970 }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(blocked.kindLabel) on \(target)")
    }

    private var choices: some View {
        VStack(spacing: 4) {
            ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                AChoiceRow(label: option, number: index + 1, primary: index == primary && !AChoiceRow.isDestructive(option), destructive: AChoiceRow.isDestructive(option), focus: $focusedOption, focusValue: index) { choose(index + 1) }
                    .id(index)
            }
        }.padding(3).disabled(!store.canMutate(host))
    }

    private func handleKey(_ event: NSEvent) -> Bool {
        if Shortcuts.find(.dialogComposer).chord?.match(event) != nil {
            NotificationCenter.default.post(name: conversation ? .airshipFocusTerminal : .airshipFocusList, object: nil)
            return true
        }
        if busy {
            return [.dialogChoice, .dialogNext, .dialogPrevious, .dialogConfirm].contains { Shortcuts.find($0).chord?.match(event) != nil }
        }
        guard !options.isEmpty else { return false }
        if let n = Shortcuts.find(.dialogChoice).chord?.match(event), n <= options.count { choose(n); return true }
        if Shortcuts.find(.dialogNext).chord?.match(event) != nil { step(1); return true }
        if Shortcuts.find(.dialogPrevious).chord?.match(event) != nil { step(-1); return true }
        if Shortcuts.find(.dialogConfirm).chord?.match(event) != nil { choose((focusedOption ?? selected) + 1); return true }
        return false
    }
    private func step(_ delta: Int) {
        selected = min(options.count - 1, max(0, (focusedOption ?? selected) + delta))
        focusedOption = selected
    }
    private func choose(_ n: Int) {
        guard store.canMutate(host), !busy, (1...max(1, options.count)).contains(n), n <= options.count else { return }
        busy = true
        Task { await store.chooseDialog(host: host, target: target, blocked: blocked, choice: n, adoptFirst: adoptFirst); busy = false }
    }
}

struct DefaultChord: ViewModifier {
    let enabled: Bool
    let key: KeyEquivalent
    let modifiers: EventModifiers
    func body(content: Content) -> some View {
        if enabled { content.keyboardShortcut(key, modifiers: modifiers) } else { content }
    }
}
