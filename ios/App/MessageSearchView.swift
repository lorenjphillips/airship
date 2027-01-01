import AirshipMobileCore
import SwiftUI

struct OutputLines: View {
    let lines: [String]
    let finding: Bool

    var body: some View {
        if finding {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(lines.indices, id: \.self) { i in
                    Text(verbatim: lines[i]).id(String(i))
                }
            }.scrollTargetLayout()
        } else { Text(lines.joined(separator: "\n")) }
    }
}

struct MessageFindBar: View {
    @Binding var find: MessageFind
    @Binding var position: ScrollPosition
    let detail: SessionDetailState
    private var events: [TranscriptEvent]? { detail.timeline?.events }
    let lines: [String]?
    let close: () -> Void
    @FocusState private var focused: Bool

    @State private var input = ""
    @State private var settled = ""

    private func update(_ query: String) {
        find.update(query, events: events, lines: lines)
    }

    var body: some View {
        VStack(alignment: .leading) {
            HStack {
                TextField("Find in loaded text", text: $input)
                    .focused($focused).autocorrectionDisabled().textInputAutocapitalization(.never)
                    .onSubmit { find.step(backward: false) }
                Group {
                    Button("Previous match", systemImage: "chevron.up") { find.step(backward: true) }
                    Button("Next match", systemImage: "chevron.down") { find.step(backward: false) }
                }.disabled(input != find.query || find.current == nil)
                Button("Close find", systemImage: "xmark", action: close)
            }
            .buttonStyle(.bordered).labelStyle(.iconOnly)
            if input == find.query, !find.query.isEmpty {
                Text(find.countLabel).font(.caption)
                if let current = find.current { Text(current.excerpt).lineLimit(3) }
            }
        }
        .padding().background(.regularMaterial)
        .onAppear {
            focused = true
            input = find.query
        }
        .task(id: input) {
            if !input.isEmpty {
                do { try await Task.sleep(for: .milliseconds(180)) } catch { return }
            }
            guard !Task.isCancelled else { return }
            settled = input
        }
        .onChange(of: settled) { _, query in update(query) }
        .onChange(of: find.current) { _, match in
            detail.revealMatch(match)
            guard let match else { return }
            position.scrollTo(id: detail.rowID(match.id), anchor: .top)
        }
        .onChange(of: events, initial: true) { _, _ in update(find.query) }
        .onChange(of: lines) { _, _ in update(find.query) }
    }
}

struct MessageSearchButton: View {
    let store: MobileStore
    @State private var presented = false

    var body: some View {
        Button("Search conversations", systemImage: "text.magnifyingglass") { presented = true }
            .disabled(store.availability(of: .search) != .available)
            .sheet(isPresented: $presented, onDismiss: { store.closeSearch() }) {
                NavigationStack { MessageSearchView(store: store) }
                    .labelStyle(.titleAndIcon)
                    .onDisappear { store.closeSearch() }
            }
    }
}

private struct MessageSearchView: View {
    let store: MobileStore
    @Environment(\.dismiss) private var dismiss
    @FocusState private var focused: Bool
    private var search: MessageSearch { store.search }

    var body: some View {
        Group {
            if let context = search.context { conversation(context) }
            else { results }
        }
        .navigationTitle(search.context == nil ? "Search conversations" : "Read-only history")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if search.context != nil {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Results", systemImage: "chevron.backward") { store.backToResults() }
                }
            }
            ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
        }
        .onChange(of: store.availability(of: .search)) { _, value in
            if value != .available { dismiss() }
        }
    }

    private var results: some View {
        List {
            TextField("All hosts, including archives", text: Binding(get: { search.query }, set: store.editSearch))
                .focused($focused).autocorrectionDisabled().textInputAutocapitalization(.never)
                .submitLabel(.search).onSubmit { store.searchMessages() }
            Button(search.searched ? "Search again" : "Search") {
                focused = false
                store.searchMessages()
            }.disabled(store.searching || search.query.isEmpty)
            if let error = search.error { IssueView(issue: error) }
            ForEach(search.warnings, id: \.self) { Text($0).foregroundStyle(MobilePalette.warning) }
            if search.indexing { Text("Indexing history. Continue to check earlier messages.") }
            if !store.capabilities.contains(.transcript) { Text("Enable transcript access to open context.") }
            ForEach(search.results) { hit in
                Button { store.openHit(hit) } label: {
                    VStack(alignment: .leading, spacing: 6) {
                        if let title = hit.title { Text(title).font(.headline) }
                        Text(hit.label).font(.caption)
                        Text(hit.preview)
                    }.multilineTextAlignment(.leading)
                }.disabled(store.availability(of: .transcript, on: hit.host) != .available)
            }
            if store.searching { BusyLabel(text: "Searching…") }
            else if search.atLimit { Text("Showing the first 300 results. Refine your search to see other matches.") }
            else if search.hasMore {
                Button(search.indexing ? "Continue search" : "More results") { store.searchMessages(more: true) }
            } else if search.searched && search.results.isEmpty && search.error == nil {
                Text("No matches in searched history")
            }
        }
        .onAppear { focused = !search.searched }
    }

    private func conversation(_ context: SearchContext) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    Text(context.hit.label).font(.caption)
                    if store.searching { BusyLabel(text: "Loading context…") }
                    if let issue = context.error {
                        IssueView(issue: issue)
                        Button("Retry") { store.openHit(context.hit, latest: context.latest) }
                    }
                    ForEach(context.events) { event in
                        TurnRow(event: event, detail: nil, expanded: true, failed: false)
                            .padding(8)
                            .background(event.id == context.hit.event_id ? MobilePalette.accent.opacity(0.15) : Color.clear)
                            .id(event.id)
                    }
                }.padding()
            }
            .onChange(of: context.events, initial: true) { _, _ in
                if let anchor = context.anchor { proxy.scrollTo(anchor, anchor: context.latest ? .bottom : .top) }
            }
        }
        .safeAreaInset(edge: .bottom) {
            if store.canReturnToLatest {
                Button("Return to latest") {
                    store.returnToLatest()
                    dismiss()
                }
                    .buttonStyle(.borderedProminent)
            } else if !context.latest {
                Button("Latest in this session") { store.openHit(context.hit, latest: true) }
                    .buttonStyle(.bordered)
            }
        }
    }
}
