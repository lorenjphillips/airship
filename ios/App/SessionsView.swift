import AirshipMobileCore
import SwiftUI

@MainActor
struct SessionsView: View {
    let store: MobileStore
    let showConnection: () -> Void
    @State private var review: SessionReview?
    @State private var selection: UnitReference?
    @State private var composing = false
    @State private var compactColumn = NavigationSplitViewColumn.sidebar
    @State private var list = SessionListState()

    var body: some View {
        let sections = list.sections(in: store.directory)
        NavigationSplitView(preferredCompactColumn: $compactColumn) {
            List(selection: $selection) {
                Section {
                    HStack {
                        AirshipLockup()
                        Spacer(minLength: 12)
                        Text(store.isDemo ? "Demo" : store.phase.label)
                            .font(.caption).foregroundStyle(MobilePalette.secondary)
                    }
                    if let target = store.lastSessionChange {
                        WriteFeedback(store: store, key: .session(target))
                    }
                    DraftRecovery(store: store, destination: nil)
                    if let issue = store.statusError { IssueView(issue: issue) }
                    if !store.notices.isEmpty {
                        DisclosureGroup("Server notices") {
                            ForEach(Array(store.notices.enumerated()), id: \.offset) { _, notice in
                                Text(notice).font(.subheadline).textSelection(.enabled)
                            }
                        }
                    }
                }
                .listRowBackground(MobilePalette.surface)

                ForEach(sections) { section in
                    let host = section.host
                    Section {
                        if !host.acceptsWrites {
                            Text(host.error?.message ?? "Host unavailable")
                                .font(.subheadline).foregroundStyle(MobilePalette.warning)
                        }
                        if case .host(let id) = section.id, store.launchCatalog.machines[id] != nil {
                            Button {
                                store.openThreadDraft(on: id)
                                composing = true
                            } label: { Label("New Thread", systemImage: "square.and.pencil") }
                            .accessibilityLabel("New thread on \(store.threadHostLabel(id))")
                        }
                        rows(section.sessions, host: host)
                        if !section.lanes.isEmpty {
                            let group = SessionListState.Group.lanes(section.id)
                            HStack {
                                disclosure(group, label: "Lanes")
                                Text("Lanes").font(.headline).accessibilityAddTraits(.isHeader)
                            }
                            if list.expanded(group) { rows(section.lanes, host: host) }
                        }
                        ForEach(Array(section.unavailable.enumerated()), id: \.offset) { _, unit in
                            SessionRow(unit: unit, stale: true)
                        }
                        if host.acceptsWrites, host.units?.isEmpty == true { Text("No sessions").foregroundStyle(MobilePalette.secondary) }
                    } header: {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(host.displayName).font(.headline).foregroundStyle(MobilePalette.text)
                            PermissionLabel(permissions: host.permissions)
                            if let used = host.capacity?.used, let slots = host.capacity?.slots {
                                Text("\(used) of \(slots) slots").font(.caption).monospacedDigit()
                            }
                        }
                        .padding(.vertical, 4)
                        .textCase(nil)
                    }
                    .listRowBackground(MobilePalette.surface)
                }
                if store.hosts.isEmpty {
                    ContentUnavailableView("No hosts reported", systemImage: "square.stack.3d.up", description: Text("Refresh when the server is ready."))
                } else if sections.isEmpty {
                    ContentUnavailableView.search(text: list.query)
                }
            }
            .scrollContentBackground(.hidden)
            .background(MobilePalette.sidebar)
            .navigationTitle("Sessions")
            .searchable(text: $list.query, prompt: "Host, session, or role")
            .onChange(of: store.hosts) { _, _ in
                list.reconcile(with: store.directory)
                selection = store.repairedSelection(selection)
            }
            .refreshable { await store.refresh() }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("New Thread", systemImage: "square.and.pencil") {
                        store.openThreadDraft()
                        composing = true
                    }
                }
                ToolbarItem(placement: .topBarTrailing) { ConnectionButton(action: showConnection) }
            }
        } detail: {
            NavigationStack {
                if let selection { SessionDetail(store: store, target: selection).id(selection) }
                else { ContentUnavailableView("Choose a session", systemImage: "text.bubble", description: Text("Recent output and messages appear here.")) }
            }
        }
        .navigationSplitViewStyle(.balanced)
        .sheet(isPresented: $composing) {
            NewThreadView(store: store) { target in
                list.query = ""
                selection = target
                compactColumn = .detail
                composing = false
            }
        }
        .sheet(item: $review) { SessionConfirmation(store: store, review: $0) }
    }

    private func rows(_ items: [SessionItem], host: HostStatus) -> some View {
        ForEach(list.visible(items)) { item in
            HStack(spacing: 4) {
                if item.childCount > 0 {
                    disclosure(.session(item.id), label: item.unit.visibleTitle)
                }
                NavigationLink(value: item.id) {
                    SessionRow(unit: item.unit, stale: store.phase != .online || !host.acceptsWrites)
                }
            }
            .padding(.leading, CGFloat(min(item.depth, 4)) * 16)
            .contextMenu { SessionButtons(store: store, target: item.id, review: $review) }
        }
    }

    private func disclosure(_ group: SessionListState.Group, label: String) -> some View {
        let expanded = list.expanded(group)
        return Button { list.toggle(group) } label: {
            Image(systemName: expanded ? "chevron.down" : "chevron.forward")
                .font(.subheadline.weight(.semibold))
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .disabled(list.isFiltering)
        .accessibilityLabel(expanded ? "Collapse \(label)" : "Expand \(label)")
    }
}

struct SessionRow: View {
    let unit: UnitStatus
    var host: String?
    var stale = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(unit.visibleTitle).font(.headline).foregroundStyle(stale ? MobilePalette.secondary : MobilePalette.text)
            Text(unit.subtitle(on: host))
                .font(.caption).foregroundStyle(MobilePalette.secondary)
            ActivityLabel(unit: unit)
            if let message = unit.summary {
                Text(message).font(.subheadline).foregroundStyle(MobilePalette.secondary).lineLimit(2)
            }
            if stale { Text("Last known state").font(.caption).foregroundStyle(MobilePalette.warning) }
        }
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

struct SessionButtons: View {
    let store: MobileStore
    let target: UnitReference
    @Binding var review: SessionReview?

    var body: some View {
        if let source = store.conversation(for: target) {
            ForEach(store.sessionActions(for: target), id: \.self) { action in
                let undo = action == .restart && store.canUndoStop(source)
                Button(undo ? "Undo stop by restarting…" : action.label + "…") {
                    review = store.reviewSession(action, for: source)
                }
            }
        }
    }
}

struct SessionConfirmation: View {
    let store: MobileStore
    let review: SessionReview
    @State private var title = ""
    @State private var submitting = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                Section(review.source.label) {
                    Text(review.impact)
                    if review.action == .title {
                        TextField("Conversation title", text: $title).disabled(submitting)
                    }
                }
                if submitting {
                    ProgressView("Submitting change…")
                } else if store.sessionReviewIsCurrent(review) {
                    Button(review.action == .title ? "Save title" : review.action.label,
                           role: review.action == .stop || review.action == .close ? .destructive : nil) {
                        submitting = true
                        Task {
                            await store.confirmSession(review, title: title)
                            dismiss()
                        }
                    }
                    .disabled(!store.canConfirm(review, title: title))
                } else {
                    Text("Review expired or session changed. Reopen the menu to review again.")
                }
            }
            .navigationTitle(review.action.label)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { store.cancelSession(review); dismiss() }.disabled(submitting)
                }
            }
        }
        .onAppear { title = review.title }
        .interactiveDismissDisabled(submitting)
        .onDisappear { store.cancelSession(review) }
    }
}
