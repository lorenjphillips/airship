import AirshipMobileCore
import SwiftUI

@MainActor
struct NewThreadView: View {
    let store: MobileStore
    let open: (UnitReference) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            content
                .scrollDismissesKeyboard(.interactively)
                .navigationTitle("New Thread")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("Close") { dismiss() }.disabled(store.startingThread)
                    }
                }
        }
        .interactiveDismissDisabled(store.startingThread)
        .onChange(of: store.startedThread) { _, _ in
            if let target = store.takeStartedThread() { open(target) }
        }
        .onDisappear {
            store.cancelFolderRead()
            store.cancelStart()
        }
    }

    @ViewBuilder private var content: some View {
        if let review = store.startReview {
            Form { StartConfirmation(store: store, review: review) }
        } else {
            Form {
                if let selection = store.threadSelection {
                    let folder = selection.folder
                    Section("Destination") {
                        Picker("Host", selection: Binding(get: { folder.host }, set: { store.editThread(.host($0)) })) {
                            ForEach(store.threadHosts, id: \.self) { id in Text(store.threadHostLabel(id)).tag(id) }
                        }
                        NavigationLink {
                            FolderPicker(store: store)
                        } label: {
                            Label(folder.path.isEmpty ? "Choose a folder" : folder.path, systemImage: "folder")
                        }
                        Toggle("Use a new Git worktree", isOn: Binding(
                            get: { store.threadDraft.worktree }, set: { store.editThread(.worktree($0)) }))
                        if !folder.validPath { Text("Enter a valid remote path.").foregroundStyle(MobilePalette.warning) }
                        if store.warmingCatalog { ProgressView("Updating suggestions…") }
                        if store.launchCatalog.machines[folder.host]?.isCurrent != true {
                            Text("Host or catalog unavailable. Suggestions may be out of date.").font(.footnote)
                        }
                    }
                    ThreadOptions(store: store, picker: selection.picker)
                } else { Text("No hosts reported") }
                Section {
                    TextField("First message (optional)", text: Binding(
                        get: { store.threadDraft.prompt }, set: { store.editThread(.prompt($0)) }), axis: .vertical)
                        .lineLimit(3...10)
                } footer: {
                    Text("Leave the message empty to start idle. Review before starting.")
                }
                Section {
                    if let inspection = store.startInspection {
                        Text(inspection).textSelection(.enabled)
                        Button("Refresh status") { Task { await store.refresh() } }
                    }
                    WriteFeedback(store: store, key: .start)
                    Button(store.threadDraft.prompt.isEmpty ? "Review idle start" : "Review start") {
                        store.reviewStart()
                    }
                    .disabled(!store.maySubmit(.start) || store.warmingCatalog)
                }
                let sessions = store.threadSuggestions
                if !sessions.isEmpty {
                    Section("Switch to a thread") {
                        ForEach(sessions) { row in
                            if case .live(let target) = row.id {
                                Button { open(target) } label: {
                                    VStack(alignment: .leading) {
                                        Text(row.title)
                                        Text(target.id).font(.caption).foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                    }
                }
            }
            .disabled(store.startingThread)
        }
    }
}

@MainActor
private struct StartConfirmation: View {
    let store: MobileStore
    let review: StartReview

    var body: some View {
        Section("Review start") {
            LabeledContent("Host", value: review.hostLabel)
            PermissionLabel(permissions: review.permissions)
            Text(review.folder.path).textSelection(.enabled)
            Text(review.worktree ? "Create a new Git worktree" : "Use this folder directly")
            Text(review.summary)
            Text(review.hints).font(.footnote).foregroundStyle(.secondary)
            Text(review.name).font(.caption).textSelection(.enabled)
        }
        Section("First message") {
            Text(verbatim: review.prompt ?? "Start idle").textSelection(.enabled)
        }
        Section {
            Button("Start thread") { Task { await store.confirmStart(review) } }
            Button("Cancel", role: .cancel) { store.cancelStart() }
        }
    }
}

@MainActor
private struct FolderPicker: View {
    let store: MobileStore
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        List {
            if let folder = store.threadSelection?.folder {
                Section(store.threadHostLabel(folder.host)) {
                    TextField("Remote path", text: Binding(get: { folder.path }, set: {
                        store.editThread(.folder(LaunchFolder(host: folder.host, path: $0)))
                    })).onSubmit { store.browseFolder() }
                    if !folder.validPath {
                        Text("Use ~, ~/folder or /folder, up to 512 UTF-8 bytes.").foregroundStyle(MobilePalette.warning)
                    }
                    Button("Home", systemImage: "house") { store.browseFolder("~") }
                    if let parent = store.folders.page?.parent {
                        Button("Up to \(parent)", systemImage: "arrow.up") { store.browseFolder(parent) }
                    }
                    TextField("Search projects or folder prefix", text: Binding(
                        get: { store.folders.search }, set: { store.searchFolders($0) }))
                        .submitLabel(.search).onSubmit { store.browseFolder() }
                    Button("Browse on host", systemImage: "magnifyingglass") { store.browseFolder() }
                        .disabled(!store.canBrowse)
                    feedback
                }
                if let page = store.folders.page {
                    Section("Inside \(page.path)") {
                        if store.folders.incomplete { Text("Partial list. Browse with a narrower prefix.").font(.footnote) }
                        if store.folders.entries.isEmpty { Text("No matching folders in this list") }
                        ForEach(store.folders.entries) { entry in
                            Button { store.browseFolder(entry.path) } label: {
                                Label(entry.name, systemImage: entry.symlink ? "link" : "folder")
                            }
                            .accessibilityLabel("Open \(entry.path) on \(folder.host)")
                        }
                    }
                }
                choices("Recent folders", store.recentFolders)
                choices("Projects", store.projectFolders)
            }
        }
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .scrollDismissesKeyboard(.interactively)
        .navigationTitle("Project folder")
        .toolbar {
            ToolbarItem(placement: .confirmationAction) {
                Button("Done") { dismiss() }.disabled(store.threadSelection?.folder.validPath != true)
            }
        }
    }

    @ViewBuilder private var feedback: some View {
        switch store.folderAvailability {
        case .loading: ProgressView("Reading folders…")
        case .stale: Text("Host offline. You can still choose a saved folder or type a path.")
        case .unsupported: Text("Browsing requires folders-read on the controller.")
        default:
            if let error = store.folders.error { Text(error).foregroundStyle(MobilePalette.warning) }
            else if !store.canBrowse { Text("Use a valid path and a prefix without slashes, up to 128 UTF-8 bytes.") }
        }
    }

    @ViewBuilder private func choices(_ title: String, _ folders: [LaunchFolder]) -> some View {
        if !folders.isEmpty {
            Section(title) {
                ForEach(folders, id: \.self) { folder in
                    Button {
                        store.editThread(.folder(folder))
                        dismiss()
                    } label: {
                        VStack(alignment: .leading) {
                            Text(folder.name)
                            Text(folder.path).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityLabel("Choose \(folder.path) on \(folder.host)")
                }
            }
        }
    }
}

@MainActor
private struct ThreadOptions: View {
    let store: MobileStore
    let picker: LaunchPicker
    private var choice: LaunchChoices { store.threadDraft.choices }

    var body: some View {
        Section("Launch options") {
            if !picker.role.isEmpty {
                menu("Role", picker.roles, picker.role, nil, NewThreadDraft.Edit.role)
            }
            if !picker.tiers.isEmpty || !choice.tier.isEmpty {
                menu("Tier", picker.tiers, choice.tier, picker.tierLabel, NewThreadDraft.Edit.tier)
            }
            menu("Runtime", picker.runtimes, choice.runtime, "Automatic", NewThreadDraft.Edit.runtime)
            if !choice.runtime.isEmpty {
                menu("Account", picker.accounts, store.threadDraft.account ?? "", "Default", NewThreadDraft.Edit.account)
                NavigationLink {
                    ThreadModels(store: store)
                } label: {
                    LabeledContent("Model", value: picker.selectionLabel(choice.model))
                }
                if choice.model == .custom {
                    TextField("Custom model ID", text: Binding(
                        get: { choice.custom }, set: { store.editThread(.custom($0)) }))
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    menu("Provider", picker.providers, choice.provider, "Native", NewThreadDraft.Edit.provider)
                }
                if !picker.efforts.isEmpty || !choice.effort.isEmpty {
                    menu("Effort", picker.efforts, choice.effort, "Default", NewThreadDraft.Edit.effort)
                }
            }
            Text(picker.hints).font(.footnote).foregroundStyle(.secondary)
            if let problem = picker.problem {
                Text(problem).foregroundStyle(MobilePalette.warning)
            } else {
                DisclosureGroup("Review selection") { Text(picker.summary).textSelection(.enabled) }
            }
            Button("Refresh options") { store.warmLaunchCatalog() }.disabled(store.warmingCatalog)
        }
    }

    private func menu(_ title: String, _ items: [String], _ value: String, _ automatic: String?,
                      _ edit: @escaping (String) -> NewThreadDraft.Edit) -> some View {
        Picker(title, selection: Binding(get: { value }, set: { store.editThread(edit($0)) })) {
            if let automatic { Text(automatic).tag("") }
            if !value.isEmpty && !items.contains(value) {
                Text("Unavailable · \(value)").tag(value).disabled(true)
            }
            ForEach(items, id: \.self) { item in Text(item).tag(item) }
        }
    }
}

@MainActor
private struct ThreadModels: View {
    let store: MobileStore
    @Environment(\.dismiss) private var dismiss
    @State private var search = ""

    var body: some View {
        List {
            if let picker = store.threadSelection?.picker {
                option(.automatic, picker)
                option(.custom, picker)
                ForEach(picker.matching(search), id: \.self) { item in option(.listed(item), picker) }
            }
        }
        .navigationTitle("Model and provider")
        .searchable(text: $search, prompt: "Model or provider")
    }

    private func option(_ value: ThreadModel, _ picker: LaunchPicker) -> some View {
        Button {
            store.editThread(.model(value))
            dismiss()
        } label: {
            HStack {
                Text(picker.selectionLabel(value))
                if store.threadDraft.choices.model == value { Image(systemName: "checkmark") }
            }
        }
        .accessibilityAddTraits(store.threadDraft.choices.model == value ? .isSelected : [])
    }
}
