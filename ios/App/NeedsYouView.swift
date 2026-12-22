import AirshipMobileCore
import SwiftUI

private enum NeedsSelection: Hashable {
    case decision(DecisionReference), session(UnitReference)
}

@MainActor
struct NeedsYouView: View {
    let store: MobileStore
    let showConnection: () -> Void
    @State private var selection: NeedsSelection?
    @State private var compactColumn = NavigationSplitViewColumn.sidebar
    @State private var detailID = UUID()
    @State private var query = ""

    var body: some View {
        let inbox = store.inbox(matching: query)
        NavigationSplitView(preferredCompactColumn: $compactColumn) {
            List(selection: $selection) {
                if let issue = store.inboxError {
                    Section { IssueView(issue: issue) }
                }
                if !store.inboxHostErrors.isEmpty {
                    Section {
                        ForEach(store.inboxHostErrors.keys.sorted(), id: \.self) { host in
                            Text("\(host) · inbox unavailable · answers paused")
                                .font(.subheadline).foregroundStyle(MobilePalette.warning)
                        }
                    }
                }
                cards(inbox.asks, title: "Operator asks")
                cards(inbox.proposals, title: "Proposals · Review on Mac")
                if !inbox.blocked.isEmpty {
                    Section("Runtime blockers") {
                        ForEach(inbox.blocked) { item in
                            NavigationLink(value: NeedsSelection.session(item.id)) {
                                VStack(alignment: .leading) {
                                    SessionRow(unit: item.unit, host: item.id.host, stale: store.phase != .online || store.host(item.id.host)?.acceptsWrites != true)
                                    if let blocked = item.unit.blocked {
                                        Text(blocked.title).font(.subheadline).foregroundStyle(MobilePalette.warning)
                                        TimelineView(.periodic(from: .now, by: 30)) { clock in
                                            if let age = store.age(of: blocked, at: clock.date) { Text(age).font(.caption) }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    .listRowBackground(MobilePalette.surface)
                }
                if inbox.isEmpty, store.needsCount > 0 {
                    ContentUnavailableView.search(text: query)
                } else if store.needsCount == 0, store.inboxError == nil, store.inboxHostErrors.isEmpty {
                    ContentUnavailableView("Nothing needs you", systemImage: "checkmark.circle", description: Text("Decisions appear here when your sessions need an answer."))
                }
            }
            .scrollContentBackground(.hidden).background(MobilePalette.sidebar)
            .navigationTitle("Needs you")
            .searchable(text: $query, prompt: "Search Needs you")
            .refreshable { await store.refresh() }
            .toolbar { ToolbarItem(placement: .topBarTrailing) { ConnectionButton(action: showConnection) } }
        } detail: {
            NavigationStack {
                switch selection {
                case .decision(let reference): DecisionDetail(store: store, target: reference).id(reference)
                case .session(let reference): SessionDetail(store: store, target: reference).id(reference)
                case nil: ContentUnavailableView("Choose an item", systemImage: "tray", description: Text("Review and answer one decision at a time."))
                }
            }.id(detailID)
        }
        .navigationSplitViewStyle(.balanced)
        .onChange(of: store.pendingRoute, initial: true) { _, _ in
            guard let route = store.takeRoute(for: .needs) else { return }
            query = ""
            detailID = UUID()
            switch route {
            case .decision(let ref): selection = .decision(ref)
            case .blocker(let link): selection = .session(link.target)
            default: selection = nil
            }
            compactColumn = selection == nil ? .sidebar : .detail
        }
    }

    @ViewBuilder
    private func cards(_ items: [DecisionCard], title: String) -> some View {
        if !items.isEmpty {
            Section {
                ForEach(items) { card in
                    let decision = card.decision
                    if let reference = card.reference {
                        NavigationLink(value: NeedsSelection.decision(reference)) {
                            VStack(alignment: .leading, spacing: 6) {
                                Text(decision.question ?? decision.action?.title ?? "Decision").font(.headline)
                                TimelineView(.periodic(from: .now, by: 30)) { clock in
                                    Text(card.attribution(at: clock.date)).font(.caption).foregroundStyle(MobilePalette.secondary)
                                }
                                if !decision.isOpen {
                                    Text(decision.deliveryLabel).font(.caption).foregroundStyle(MobilePalette.warning)
                                } else if store.writeStates[.answer(reference)]?.isUncertain == true {
                                    Text("Check delivery").font(.caption).foregroundStyle(MobilePalette.warning)
                                }
                            }.padding(.vertical, 6)
                        }
                    } else {
                        Text(decision.question ?? "Decision unavailable").foregroundStyle(MobilePalette.secondary)
                    }
                }
            } header: { Text(title) }
            .listRowBackground(MobilePalette.surface)
        }
    }
}

@MainActor
private struct DecisionDetail: View {
    let store: MobileStore
    let target: DecisionReference
    @FocusState private var composing: Bool
    private var key: WriteKey { .answer(target) }
    private var draft: Binding<String> {
        Binding(get: { store.draft(for: key) }, set: { store.setDraft($0, for: key) })
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                if let card = store.card(for: target) {
                    let decision = card.decision
                    VStack(alignment: .leading, spacing: 8) {
                        Text(decision.question ?? "Decision").font(.title2.weight(.semibold))
                            .accessibilityAddTraits(.isHeader).textSelection(.enabled)
                        TimelineView(.periodic(from: .now, by: 30)) { clock in
                            Text(card.attribution(at: clock.date)).font(.subheadline).foregroundStyle(MobilePalette.secondary)
                        }
                        Text(target.id).font(.caption).textSelection(.enabled)
                        if let session = card.session {
                            NavigationLink("Open session · \(session.host):\(session.unit)") {
                                SessionDetail(store: store, target: session).id(session)
                            }.frame(minHeight: 44)
                        }
                        PermissionLabel(permissions: store.host(target.host)?.permissions)
                        if let issue = store.inboxIssue(on: target.host) { IssueView(issue: issue) }
                        if store.host(target.host)?.acceptsWrites != true {
                            Text("Host unavailable · answers paused").font(.subheadline).foregroundStyle(MobilePalette.warning)
                        }
                    }
                    if let context = decision.context, !context.isEmpty {
                        DisclosureGroup("Context") { Text(context).textSelection(.enabled).padding(.top, 8) }
                    }
                    if let action = decision.action { proposal(action) }
                    if let inspection = card.inspection {
                        Text(inspection).foregroundStyle(MobilePalette.warning).textSelection(.enabled)
                        if let answer = decision.answer {
                            Text("Previous answer").font(.headline)
                            Text(answer).textSelection(.enabled)
                        }
                        if !store.draft(for: key).isEmpty {
                            Text("Saved draft").font(.headline)
                            Text(store.draft(for: key)).textSelection(.enabled)
                        }
                    }
                    if decision.acceptsText { answerForm(decision) }
                } else if case .succeeded(let message)? = store.writeStates[key] {
                    ContentUnavailableView(message, systemImage: "checkmark.circle")
                } else {
                    ContentUnavailableView("No longer listed", systemImage: "tray", description: Text("Refresh to check this decision’s status."))
                    WriteFeedback(store: store, key: key)
                }
            }
            .padding(20).frame(maxWidth: 680, alignment: .leading).frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .background(MobilePalette.canvas)
        .navigationTitle("Decision").navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button("Refresh decisions", systemImage: "arrow.clockwise") { Task { await store.refresh() } }
                    .frame(minWidth: 44, minHeight: 44).disabled(store.isRefreshing)
            }
        }
        .refreshable { await store.refresh() }
    }

    private func proposal(_ action: DecisionAction) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(action.title).font(.headline).accessibilityAddTraits(.isHeader)
            Text(action.scope)
            if let summary = action.summary { Text(summary).font(.body.monospaced()) }
            Text(action.warning).foregroundStyle(MobilePalette.warning)
            ForEach(Array(action.checks.enumerated()), id: \.offset) { _, check in Text(check) }
            if let issue = action.error {
                Text(issue.message ?? issue.code ?? "Proposal failed").foregroundStyle(MobilePalette.bad)
                if let hint = issue.hint { Text(hint) }
            }
            Label("Review this proposal in Needs you on the Mac.", systemImage: "desktopcomputer")
                .font(.subheadline)
        }
        .textSelection(.enabled)
    }

    @ViewBuilder
    private func answerForm(_ decision: Decision) -> some View {
        if let recommendation = decision.recommendation, !recommendation.isEmpty {
            VStack(alignment: .leading, spacing: 12) {
                Text("Recommendation").font(.subheadline).foregroundStyle(MobilePalette.secondary)
                Text(recommendation).textSelection(.enabled)
                Button("Use recommendation") { store.setDraft(recommendation, for: key); composing = true }
                    .frame(minHeight: 44).disabled(!store.canAnswer(target) || store.isWriting)
            }
            .padding(16).frame(maxWidth: .infinity, alignment: .leading)
            .background(MobilePalette.inset, in: RoundedRectangle(cornerRadius: 12))
        }
        if let options = decision.options, !options.isEmpty {
            DisclosureGroup("Other answers") {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(Array(options.enumerated()), id: \.offset) { _, option in
                        Button { store.setDraft(option, for: key); composing = true } label: {
                            Text(option).multilineTextAlignment(.leading).frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        }
                        .disabled(!store.canAnswer(target) || store.isWriting)
                    }
                }
                .padding(.top, 8)
            }
        }
        VStack(alignment: .leading, spacing: 12) {
            Text("Your answer").font(.headline)
            TextField("Answer…", text: draft, axis: .vertical)
                .lineLimit(3...8).textFieldStyle(.roundedBorder).focused($composing)
                .accessibilityLabel("Your answer")
                .disabled(store.writeStates[key] == .sending)
            WriteFeedback(store: store, key: key)
            Button {
                let text = store.draft(for: key), generation = store.generation
                Task {
                    guard store.generation == generation else { return }
                    if await store.answer(target, text: text), store.generation == generation {
                        if store.draft(for: key).isEmpty { composing = false }
                    }
                }
            } label: {
                Text("Send answer").frame(maxWidth: .infinity, minHeight: 44)
            }
            .buttonStyle(.borderedProminent).foregroundStyle(MobilePalette.onAccent)
            .disabled(!store.canAnswer(target) || !store.maySubmit(key) || store.draft(for: key).trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }
}
