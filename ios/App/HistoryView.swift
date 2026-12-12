import AirshipMobileCore
import SwiftUI

@MainActor
struct HistoryView: View {
    let store: MobileStore
    @State private var host = ""
    @State private var query = ""
    @State private var selected: HistoryRow?
    @State private var chat: UnitReference?
    @State private var notice: String?

    var body: some View {
        let hosts = store.reportHosts
        let current = hosts.contains(host) ? host : hosts.first ?? ""
        let rows = store.history(on: current, matching: query)
        NavigationStack {
            List {
                if !hosts.isEmpty {
                    Picker("Host", selection: Binding(get: { current }, set: { host = $0; notice = nil })) {
                        ForEach(hosts, id: \.self) { id in
                            Text(store.host(id)?.label.map { "\($0) (\(id))" } ?? id).tag(id)
                        }
                    }
                    if store.host(current)?.acceptsWrites != true { Text("Host unavailable · last known history") }
                    if store.availability(of: .historyRead, on: current) == .available {
                        Button(store.loadingHistory(on: current) ? "Loading…" : "Load up to 100 recent threads") {
                            Task { await store.loadHistory(on: current) }
                        }
                        .disabled(store.loadingHistory(on: current))
                    }
                    if let issue = store.historyError(on: current) { IssueView(issue: issue) }
                }
                if let notice { Text(notice).foregroundStyle(MobilePalette.warning) }
                if rows.isEmpty {
                    ContentUnavailableView(query.isEmpty ? "No recent threads" : "No matching threads", systemImage: "clock")
                }
                ForEach(rows) { row in
                    Button { open(row) } label: {
                        VStack(alignment: .leading, spacing: 6) {
                            ArchiveSummary(row: row)
                            Text(store.historyAction(row)).font(.subheadline).foregroundStyle(MobilePalette.accent)
                        }
                    }
                    .buttonStyle(.plain)
                }
            }
            .navigationTitle("History")
            .searchable(text: $query, prompt: "Title, name, folder or archive ID")
            .refreshable { await store.refresh() }
            .navigationDestination(item: $chat) { SessionDetail(store: store, target: $0) }
            .sheet(item: $selected) { row in
                ResumeSheet(store: store, row: row, name: row.record.name ?? "") {
                    selected = nil
                    chat = $0
                }
            }
        }
        .onChange(of: store.pendingRoute, initial: true) { _, _ in
            guard let route = store.takeRoute(for: .history) else { return }
            chat = nil
            notice = nil
            query = ""
            if case .archive(let id, let archive) = route {
                host = id
                if let row = store.history(on: id).first(where: { $0.record.id == archive }) { open(row) }
            }
        }
    }

    private func open(_ row: HistoryRow) {
        notice = nil
        switch store.destination(for: row) {
        case .chat(let target): chat = target
        case .review(let archive): selected = archive
        case .unavailable(let message): notice = message
        }
    }
}

private struct ArchiveSummary: View {
    let row: HistoryRow

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(row.title).font(.headline)
            Text("\(row.host) · \(row.record.name ?? row.record.id)")
            if let folder = row.record.cwd { Text(folder) }
            if let started = row.started { Text("Started \(started.formatted())") }
            if let closed = row.closed { Text("Closed \(closed.formatted())") }
            if let moved = row.record.moved_to { Text("Moved to \(moved)") }
        }
        .font(.caption)
    }
}

@MainActor
private struct ResumeSheet: View {
    let store: MobileStore
    let row: HistoryRow
    @State var name: String
    let open: (UnitReference) -> Void
    @State private var review: ResumeReview?
    @State private var confirming = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let issue = store.resumeIssue(row, name: name)
        NavigationStack {
            Form {
                ArchiveSummary(row: row)
                Section("Resume as") {
                    TextField("Unit name", text: $name)
                        .autocorrectionDisabled().textInputAutocapitalization(.never)
                        .disabled(store.isWriting)
                    if let issue { Text(issue).foregroundStyle(MobilePalette.warning) }
                    WriteFeedback(store: store, key: row.key)
                    if case .chat(let target) = store.destination(for: row) {
                        Button("Open session") { open(target) }.disabled(store.isWriting)
                    } else {
                        Button("Review resume") {
                            review = store.reviewResume(row, name: name)
                            confirming = review != nil
                        }
                        .disabled(issue != nil)
                    }
                }
            }
            .navigationTitle("Resume thread")
            .toolbar { Button("Cancel") { dismiss() }.disabled(store.isWriting) }
            .alert("Start a session?", isPresented: $confirming, presenting: review) { choice in
                Button("Resume") { Task { await store.confirmResume(choice) } }
                Button("Cancel", role: .cancel) { store.cancelResume(choice) }
            } message: { choice in
                Text("Resume \(row.title) from \(row.record.id) as \(choice.name) on \(row.host) using the saved launch settings.")
            }
            .onChange(of: store.resumedThread) { _, _ in
                if let review, let target = store.takeResumedThread(review) { open(target) }
            }
            .onDisappear { if let review { store.cancelResume(review) } }
        }
        .interactiveDismissDisabled(store.isWriting)
    }
}
