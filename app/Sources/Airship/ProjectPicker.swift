import SwiftUI
import AppKit

struct ProjectPicker: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let current: String
    var projects: [ProjectFolder] = []
    var preview: String?
    let choose: (String, String) -> Void
    @State private var folders = ProjectFolders()
    @State private var path = ""
    @State private var enterPath = false
    @State private var panel: NSOpenPanel?

    private var local: Bool { ProjectFolderPath.local(host, inventory: store.inventory) }
    private var recents: [String] {
        RecentFolders.list(host: host, defaults: store.sessionPreferences).filter { path in
            store.folderAllowed(path, host: host) && !projects.contains(where: { $0.path == path })
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            HStack {
                Text("Folder on " + store.label(host)).textStyle(.heading).foregroundStyle(P.text).lineLimit(1).help(store.label(host))
                Spacer(minLength: 4)
                AIconButton("arrow.clockwise", size: .sm, help: "Refresh folders on " + store.label(host)) { browse(folders.page?.path ?? folders.requestedPath) }
                    .disabled(folders.loading)
            }
            Text(local ? "This Mac" : "Remote machine").textStyle(.caption).foregroundStyle(P.text3)
            VStack(alignment: .leading, spacing: Space.x4) {
                Text("Current folder").textStyle(.captionMedium).foregroundStyle(P.text2)
                Text(ProjectFolderPath.label(current, home: folders.page?.home)).textStyle(.monoCaption).foregroundStyle(P.text)
                    .lineLimit(2).truncationMode(.middle).textSelection(.enabled).help(current.isEmpty ? "Home on " + store.label(host) : current)
            }
            if local {
                AButton("Choose on This Mac…", kind: .secondary, size: .sm, help: "Open the native folder picker on this Mac") { nativePicker() }
            }
            HStack(spacing: Space.x8) {
                AButton("Home", kind: .secondary, size: .sm, help: "Browse this machine’s home folder") { browse("~") }
                AButton("Up", kind: .quiet, size: .sm, help: "Browse the parent folder") { if let parent = folders.page?.parent { browse(parent) } }
                    .disabled(folders.page?.parent == nil || folders.loading)
                Spacer(minLength: 0)
                AButton(enterPath ? "Hide path" : "Enter path…", kind: .quiet, size: .sm, help: "Enter an optional path on this machine") { enterPath.toggle() }
            }
            if enterPath {
                HStack(alignment: .bottom, spacing: Space.x6) {
                    AField("Path on " + store.label(host), text: $path, placeholder: "~/Projects", mono: true, onSubmit: { browse(path) })
                    AButton("Go", kind: .secondary, size: .sm, help: "Browse this path on " + store.label(host)) { browse(path) }
                }
            }
            ScrollView {
                VStack(alignment: .leading, spacing: Space.x6) {
                    if !projects.isEmpty {
                        Text("Registered projects").textStyle(.captionMedium).foregroundStyle(P.text2)
                        ForEach(projects) { row in folderRow(row, detail: ProjectFolderPath.label(row.path, home: folders.page?.home)) }
                    }
                    if !recents.isEmpty {
                        Text("Recent on this machine").textStyle(.captionMedium).foregroundStyle(P.text2)
                        ForEach(recents, id: \.self) { recent in
                            folderRow(ProjectFolder(name: (recent as NSString).lastPathComponent, path: recent), detail: ProjectFolderPath.label(recent, home: folders.page?.home))
                        }
                    }
                    Hairline().padding(.vertical, Space.x4)
                    if let failure = folders.failure {
                        ErrorBlock(message: failure.error?.message ?? "Could not browse folders", hint: failure.error?.hint,
                                   command: "airship " + Shell.join(folders.command))
                    }
                    if let page = folders.page {
                        Text(ProjectFolderPath.label(page.path, home: page.home)).textStyle(.monoCaption).foregroundStyle(P.text2)
                            .lineLimit(2).truncationMode(.middle).textSelection(.enabled).help(page.path)
                        if page.entries.isEmpty { Text("No subfolders. You can use this folder.").textStyle(.small).foregroundStyle(P.text3) }
                        ForEach(page.entries) { row in folderRow(row) }
                        if page.next_cursor != nil {
                            AButton("Load more folders", kind: .quiet, size: .sm, help: "Load the next page from this machine") { browse(page.path, more: true) }.disabled(folders.loading)
                        }
                    }
                    if folders.loading {
                        HStack(spacing: Space.x6) { ASpinner(size: 10, color: P.text3); Text("Loading folders…").textStyle(.small).foregroundStyle(P.text3) }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 200)
            AButton("Use this folder", kind: .primary, size: .sm, help: "Choose this folder for the draft; no session starts") {
                guard let page = folders.page, !folders.loading, folders.failure == nil else { return }
                choose(page.path, host)
            }.disabled(folders.page == nil || folders.loading || folders.failure != nil)
        }
        .padding(Space.x12).frame(width: 340).background(P.raised)
        .task(id: host) {
            folders.invalidate(); path = current
            if let preview { folders.preview(preview, host: host) }
            else { await folders.browse(host: host, path: current, runner: store.cli, mock: store.mock) }
        }
        .onChange(of: host) { _, _ in panel?.cancel(nil); panel = nil }
        .onDisappear { panel?.cancel(nil); panel = nil; folders.invalidate() }
    }

    private func folderRow(_ folder: ProjectFolder, detail: String? = nil) -> some View {
        ProjectFolderRow(folder: folder, detail: detail) { browse(folder.path) }
    }

    private func browse(_ value: String, more: Bool = false) {
        path = value
        Task { await folders.browse(host: host, path: value, runner: store.cli, mock: store.mock, more: more) }
    }

    private func nativePicker() {
        guard local, !store.mock, panel == nil else { return }
        let selectedHost = host
        let picker = NSOpenPanel()
        picker.canChooseDirectories = true; picker.canChooseFiles = false
        picker.allowsMultipleSelection = false; picker.canCreateDirectories = false
        picker.prompt = "Browse folder"; picker.message = "Choose a folder on this Mac"
        if let selected = folders.page?.path { picker.directoryURL = URL(fileURLWithPath: selected) }
        panel = picker
        picker.begin { response in
            Task { @MainActor in
                guard panel === picker else { return }
                panel = nil
                guard response == .OK, selectedHost == host, let url = picker.url else { return }
                browse(url.path)
            }
        }
    }
}

struct ProjectFolderRow: View {
    let folder: ProjectFolder
    var detail: String?
    let action: () -> Void
    @FocusState private var focused: Bool
    @Environment(\.aPreviewState) private var preview
    var body: some View {
        Button(action: action) {
            HStack(spacing: Space.x8) {
                Image(systemName: folder.repository ? "folder.badge.gearshape" : folder.symlink ? "folder.badge.questionmark" : "folder")
                    .foregroundStyle(P.text3).frame(width: 18)
                VStack(alignment: .leading, spacing: 2) {
                    Text(folder.name).textStyle(.small).lineLimit(1).truncationMode(.middle)
                    if let detail { Text(detail).textStyle(.monoCaption).foregroundStyle(P.text3).lineLimit(1).truncationMode(.middle) }
                }.frame(maxWidth: .infinity, alignment: .leading)
                if folder.symlink { Text("Link").textStyle(.caption).foregroundStyle(P.text3) }
                Image(systemName: "chevron.right").font(.system(size: 9)).foregroundStyle(P.text3)
            }.padding(.horizontal, Space.x8).padding(.vertical, Space.x6).frame(minHeight: 32)
        }.buttonStyle(AChoiceStyle()).focusable().focused($focused).focusEffectDisabled()
            .focusRing(focused || preview == .focus, radius: Radius.r2)
            .help(folder.path + (folder.symlink ? " · Opens the link’s destination on this machine" : folder.repository ? " · Git checkout" : ""))
            .accessibilityLabel(folder.name + (folder.repository ? ", project" : ", folder") + (folder.symlink ? ", symbolic link" : ""))
    }
}
