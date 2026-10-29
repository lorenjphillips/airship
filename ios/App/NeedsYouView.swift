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

    private var blocked: [(UnitReference, UnitStatus)] {
        store.hosts.flatMap { host in
            (host.units ?? []).compactMap { unit -> (UnitReference, UnitStatus)? in
                guard unit.activity == "needs_you", let ref = unit.reference(on: host.id ?? "") else { return nil }
                return (ref, unit)
            }
        }
    }

    var body: some View {
        NavigationSplitView {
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
                if !store.decisions.isEmpty {
                    Section("Decisions") {
                        ForEach(Array(store.decisions.enumerated()), id: \.offset) { _, decision in
                            if let reference = decision.reference {
                                NavigationLink(value: NeedsSelection.decision(reference)) {
                                    VStack(alignment: .leading, spacing: 6) {
                                        Text(decision.question ?? "Decision").font(.headline)
                                        Text("\(decision.asker?.displayName ?? "Unknown asker") · \(reference.host)")
                                            .font(.caption).foregroundStyle(MobilePalette.secondary)
                                        if !decision.isOpen {
                                            Text(decision.deliveryLabel)
                                                .font(.caption).foregroundStyle(MobilePalette.warning)
                                        }
                                    }.padding(.vertical, 6)
                                }
                            } else {
                                Text(decision.question ?? "Decision unavailable").foregroundStyle(MobilePalette.secondary)
                            }
                        }
                    }
                    .listRowBackground(MobilePalette.surface)
                }
                if !blocked.isEmpty {
                    Section("Sessions") {
                        ForEach(Array(blocked.enumerated()), id: \.offset) { _, item in
                            NavigationLink(value: NeedsSelection.session(item.0)) { SessionRow(unit: item.1, stale: store.host(item.0.host)?.isReachable != true) }
                        }
                    }
                    .listRowBackground(MobilePalette.surface)
                }
                if store.decisions.isEmpty, blocked.isEmpty, store.inboxError == nil, store.inboxHostErrors.isEmpty {
                    ContentUnavailableView("Nothing needs you", systemImage: "checkmark.circle", description: Text("Decisions appear here when your sessions need an answer."))
                }
            }
            .scrollContentBackground(.hidden).background(MobilePalette.sidebar)
            .navigationTitle("Needs you")
            .refreshable { await store.refresh() }
            .toolbar { ToolbarItem(placement: .topBarTrailing) { ConnectionButton(action: showConnection) } }
        } detail: {
            NavigationStack {
                switch selection {
                case .decision(let reference): DecisionDetail(store: store, target: reference).id(reference)
                case .session(let reference): SessionDetail(store: store, target: reference).id(reference)
                case nil: ContentUnavailableView("Choose an item", systemImage: "tray", description: Text("Review and answer one decision at a time."))
                }
            }
        }
        .navigationSplitViewStyle(.balanced)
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
                if let decision = store.decision(target) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(decision.question ?? "Decision").font(.title2.weight(.semibold)).accessibilityAddTraits(.isHeader)
                        Text("\(decision.asker?.displayName ?? "Unknown asker") · \(target.host)")
                            .font(.subheadline).foregroundStyle(MobilePalette.secondary)
                        PermissionLabel(permissions: store.host(target.host)?.permissions)
                        if let issue = store.inboxIssue(on: target.host) { IssueView(issue: issue) }
                        if store.host(target.host)?.isReachable != true {
                            Text("Host unavailable · answers paused").font(.subheadline).foregroundStyle(MobilePalette.warning)
                        }
                    }
                    if let context = decision.context, !context.isEmpty {
                        DisclosureGroup("Context") { Text(context).textSelection(.enabled).padding(.top, 8) }
                    }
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
                    if decision.status == "delivery_unknown" {
                        Text(decision.deliveryLabel).foregroundStyle(MobilePalette.warning)
                        if let hint = decision.delivery_hint { Text(hint).font(.subheadline).textSelection(.enabled) }
                    }
                    if decision.status == "moving" {
                        Text("Answer after the move finishes.").foregroundStyle(MobilePalette.warning)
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
                } else {
                    if case .succeeded(let message)? = store.writeStates[key] {
                        ContentUnavailableView(message, systemImage: "checkmark.circle")
                    } else {
                        ContentUnavailableView("No longer listed", systemImage: "tray", description: Text("Refresh to check this decision’s status."))
                        WriteFeedback(store: store, key: key)
                    }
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
}
