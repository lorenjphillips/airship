import AirshipMobileCore
import SwiftUI

@MainActor
struct NewThreadView: View {
    let store: MobileStore
    let open: (UnitReference) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                if let folder = store.threadSelection?.folder {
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
                } else { Text("No hosts reported") }
                Section {
                    TextField("First message (optional)", text: Binding(
                        get: { store.threadDraft.prompt }, set: { store.editThread(.prompt($0)) }), axis: .vertical)
                        .lineLimit(3...10)
                } footer: {
                    Text("Draft only. Your text stays in memory until you disconnect. Nothing is sent.")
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
            .scrollDismissesKeyboard(.interactively)
            .navigationTitle("New Thread")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
        }
        .onDisappear { store.cancelFolderRead() }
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
