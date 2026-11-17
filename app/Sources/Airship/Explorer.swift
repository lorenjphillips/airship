import SwiftUI
import AppKit
import Observation

struct ExplorerPane: View {
    @Environment(AirshipStore.self) private var store
    @AppStorage("explorerHidden") private var showHidden = false
    @State private var expanded: Set<String> = []
    @State private var listings: ExplorerListings
    @State private var revealRequest = UUID()
    @State private var selection = Set<String>()

    init(listings: ExplorerListings? = nil, expanded: Set<String> = []) {
        _listings = State(initialValue: listings ?? ExplorerListings())
        _expanded = State(initialValue: expanded)
    }

    private let home = NSHomeDirectory()

    private var local: Bool { store.terminal == nil || store.inventory.contains(where: { $0.id == store.terminal?.host && $0.isLocal }) }
    private var cwd: String? { store.terminal.flatMap { store.unitForDisplay($0)?.dir } }
    private var root: String { cwd.map { $0 == home || $0.hasPrefix(home + "/") ? home : "/" } ?? home }

    private var listingContext: ExplorerListings.Context { .init(root: root, hidden: showHidden, cwd: cwd) }

    @ViewBuilder var body: some View {
        if local { localPane }
        else {
            List {
                Text("Remote file viewing unavailable on " + store.label(store.terminal?.host ?? ""))
                    .font(.appSystem(size: 12)).foregroundStyle(P.text3)
                    .accessibilityIdentifier("remote-folder-unavailable")
                if let cwd { Text(cwd).font(.appSystem(size: 11)).foregroundStyle(P.text3) }
            }
            .listStyle(.sidebar)
            .scrollContentBackground(.hidden)
            .modifier(ASidebarBackground())
            .onAppear { listings.stop() }
        }
    }

    private var localPane: some View {
        let currentFolder = cwd
        let unitTitle = store.terminal?.title
        let openPaths = expanded
        let selectedPaths = selection
        return ExplorerTable(rows: listings.rows, revision: listings.revision, root: root, cwd: currentFolder, unitTitle: unitTitle,
                             expanded: openPaths, selected: selectedPaths, selection: $selection, hidden: showHidden,
                             revealRequest: revealRequest, toggle: toggle, toggleHidden: { showHidden.toggle() },
                             reveal: reveal, disclose: discloseSelection, menu: items, command: command, openFile: { path, pinned in store.openViewer(path, pinned: pinned) })
            .modifier(ASidebarBackground())
            .onDisappear { ShellState.shared.explorerFocused = false; listings.stop() }
            .onAppear { reveal() }
            .onChange(of: cwd) { reveal() }
            .onChange(of: showHidden) { syncListings() }
        .overlay(alignment: .bottom) {
            if let term = store.terminal, store.fileTransfers[term.id] != nil {
                FileTransferFeedback(target: term).padding(.horizontal, 16).padding(.vertical, 8)
            }
        }
        .task(id: "\(store.explorerOpen)|\(local)|\(showHidden)|\(root)|\(cwd ?? "")") {
            guard !Task.isCancelled else { return }
            guard store.explorerOpen else { listings.stop(); return }
            syncListings()
        }
    }

    private func command(_ id: ShortcutID) {
        switch id {
        case .explorerOpen:
            if let path = selection.sorted().first {
                if isDir(path) { toggle(path) } else { store.openViewer(path, pinned: true, focus: true) }
            }
        case .explorerInsert: insertSelection()
        case .explorerCopy:
            if !selection.isEmpty { copyText(selection.sorted().joined(separator: "\n")) }
        case .explorerReveal:
            if !selection.isEmpty { NSWorkspace.shared.activateFileViewerSelecting(selection.sorted().map { URL(fileURLWithPath: $0) }) }
        case .explorerHidden: showHidden.toggle()
        case .explorerOrigin: reveal()
        default: break
        }
    }

    private func isDir(_ path: String) -> Bool {
        listings.rows.first(where: { $0.id == path })?.entry.isDir == true
    }

    private func discloseSelection(_ open: Bool) {
        let directories = selection.filter { isDir($0) }
        if open { expanded.formUnion(directories) } else { expanded.subtract(directories) }
        syncListings()
    }

    private func toggle(_ path: String) {
        if expanded.remove(path) == nil {
            expanded.insert(path)
        }
        syncListings()
    }

    private func insertSelection() {
        guard !selection.isEmpty, let target = store.terminal else { return }
        store.dropFiles(DroppedFiles(urls: selection.sorted().map { URL(fileURLWithPath: $0) }), on: target)
    }

    private func items(for paths: [String], primary path: String) -> [AMenuItem] {
        let url = URL(fileURLWithPath: path)
        var out: [AMenuItem] = []
        if store.terminal != nil { out.append(AMenuItem("Insert Path in Session", key: Shortcuts.key(.explorerInsert)) { guard let target = store.terminal else { return }
            store.dropFiles(DroppedFiles(urls: paths.map { URL(fileURLWithPath: $0) }), on: target) }) }
        if isDir(path) { out.append(AMenuItem("New Thread Here…") { store.newAgent(in: path) }) }
        else { out.append(AMenuItem("Open in Airship", key: Shortcuts.key(.explorerOpen)) { store.openViewer(path, pinned: true, focus: true) }) }
        out.append(AMenuItem("Reveal in Finder", key: Shortcuts.key(.explorerReveal), separatorBefore: true) { NSWorkspace.shared.activateFileViewerSelecting([url]) })
        out.append(AMenuItem("Copy Path", key: Shortcuts.key(.explorerCopy)) { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(path, forType: .string) })
        return out
    }

    private func syncListings() {
        guard local else { listings.stop(); selection = []; return }
        listings.configure(listingContext, directories: [root] + expanded.sorted())
    }

    private func reveal() {
        revealRequest = UUID()
        if let cwd { selection = [cwd] }
        expandAncestors()
        syncListings()
    }

    private func expandAncestors() {
        guard let cwd else { return }
        expanded.formUnion(FileEntry.ancestors(of: cwd, below: root))
    }
}

@MainActor @Observable
final class ExplorerListings {
    struct Context: Equatable, Hashable, Sendable {
        let root: String
        let hidden: Bool
        let cwd: String?
    }
    struct Row: Identifiable, Equatable {
        let entry: FileEntry
        let depth: Int
        var id: String { entry.path }
    }
    typealias Listing = @Sendable (String, Bool, String?) -> [FileEntry]

    private(set) var rows: [Row] = []
    private(set) var children: [String: [FileEntry]] = [:]
    private(set) var revision: UInt = 0
    private var context: Context?
    private var wanted: [String: UUID] = [:]
    private var pending: [String] = []
    private var running: (path: String, token: UUID)?
    private let list: Listing
    private var watchLease: UUID?
    private let watchesFiles: Bool

    init(watchFiles: Bool? = nil, list: Listing? = nil) {
        self.list = list ?? { FileEntry.list($0, hidden: $1, keep: $2) }
        watchesFiles = watchFiles ?? (list == nil)
    }

    func configure(_ context: Context, directories: [String]) {
        let changed = self.context != context || Set(directories) != Set(wanted.keys)
        if self.context != context {
            if self.context?.root != context.root { children.removeAll() }
            self.context = context
            wanted.removeAll()
            pending.removeAll()
        }
        let paths = Set(directories)
        if children.keys.contains(where: { !paths.contains($0) }) {
            children = children.filter { paths.contains($0.key) }
        }
        wanted = wanted.filter { paths.contains($0.key) }
        pending.removeAll { !paths.contains($0) }
        for path in directories where wanted[path] == nil {
            wanted[path] = UUID()
            if !pending.contains(path) { pending.append(path) }
        }
        if watchesFiles {
            if let watchLease { FileWatchBroker.shared.release(watchLease) }
            watchLease = FileWatchBroker.shared.lease(paths) { [weak self] in
                guard let self else { return }
                self.refresh(Set(self.wanted.keys), rescanRunning: true)
            }
        }
        if changed { rebuildRows() }
        startNext()
    }

    func refresh() { refresh(Set(wanted.keys)) }

    private func refresh(_ paths: Set<String>, rescanRunning: Bool = false) {
        for path in paths.sorted() where wanted[path] != nil && !pending.contains(path) {
            if !rescanRunning, let running, running.path == path, running.token == wanted[path] { continue }
            pending.append(path)
        }
        startNext()
    }

    func stop() {
        if let watchLease { FileWatchBroker.shared.release(watchLease); self.watchLease = nil }
        wanted.removeAll()
        pending.removeAll()
    }

    private func rebuildRows() {
        guard let context else { return }
        var next: [Row] = []
        func append(_ directory: String, depth: Int) {
            for entry in children[directory] ?? [] {
                next.append(Row(entry: entry, depth: depth))
                if entry.isDir, wanted[entry.path] != nil { append(entry.path, depth: depth + 1) }
            }
        }
        append(context.root, depth: 0)
        if rows != next { rows = next; revision &+= 1 }
    }

    private func startNext() {
        guard running == nil, let context, !pending.isEmpty else { return }
        let path = pending.removeFirst()
        guard let token = wanted[path] else { startNext(); return }
        running = (path, token)
        let list = list
        Task {
            let entries = await Task.detached(priority: .utility) {
                list(path, context.hidden, context.cwd)
            }.value
            if self.context == context, self.wanted[path] == token, self.children[path] != entries {
                self.children[path] = entries
                self.rebuildRows()
            }
            self.running = nil
            self.startNext()
        }
    }
}


struct FileEntry: Identifiable, Equatable, Sendable {
    let name: String
    let path: String
    let isDir: Bool
    var id: String { path }

    static func list(_ dir: String, hidden: Bool, keep: String? = nil) -> [FileEntry] {
        let keys: [URLResourceKey] = [.isDirectoryKey, .isPackageKey, .isHiddenKey]
        let items = (try? FileManager.default.contentsOfDirectory(at: URL(fileURLWithPath: dir), includingPropertiesForKeys: keys)) ?? []
        return items.compactMap { u in
            let name = u.lastPathComponent
            if name == ".git" || name == ".DS_Store" { return nil }
            let v = try? u.resourceValues(forKeys: Set(keys))
            let path = (dir as NSString).appendingPathComponent(name)
            let onPath = keep.map { $0 == path || $0.hasPrefix(path + "/") } ?? false
            if !hidden, v?.isHidden ?? name.hasPrefix("."), !onPath { return nil }
            return FileEntry(name: name, path: path, isDir: (v?.isDirectory ?? false) && !(v?.isPackage ?? false))
        }
        .sorted { $0.isDir != $1.isDir ? $0.isDir : $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    static func ancestors(of path: String, below root: String) -> [String] {
        var out: [String] = []
        var p = (path as NSString).deletingLastPathComponent
        while p != root && p.count > root.count && p != "/" {
            out.insert(p, at: 0)
            p = (p as NSString).deletingLastPathComponent
        }
        return out
    }

    static func abbreviated(_ path: String) -> String {
        let home = NSHomeDirectory()
        return path == home ? "~" : path.hasPrefix(home + "/") ? "~" + path.dropFirst(home.count) : path
    }
}

enum DropPaths {
    static func escape(_ path: String) -> String {
        let special = Set(" \t\\'\"()[]{}&;|<>*?$`!#~")
        return String(path.flatMap { special.contains($0) ? ["\\", $0] : [$0] })
    }

    static func typed(_ paths: [String]) -> String { paths.map(escape).joined(separator: " ") + " " }
}

struct ExplorerPresentation: ViewModifier {
    @Environment(AirshipStore.self) private var store
    let fullHeight: Bool
    @ViewBuilder func body(content: Content) -> some View {
        if fullHeight == AWindowChrome.usesNativeSurfaces {
            content.inspector(isPresented: Binding(
                get: { store.explorerOpen && store.terminal != nil && store.pendingSession == nil },
                set: { if store.terminal != nil && store.pendingSession == nil && $0 != store.explorerOpen { store.toggleExplorer() } }
            )) {
                ExplorerPane().inspectorColumnWidth(min: 200, ideal: 260, max: 420)
                    .toolbar {
                        if fullHeight && store.explorerOpen {
                            ToolbarItem(placement: .primaryAction) { ExplorerToggle() }.airshipToolbarChrome()
                        }
                    }
            }
        } else { content }
    }
}

struct ExplorerToggle: View {
    @Environment(AirshipStore.self) private var store
    var body: some View {
        AIconButton("sidebar.right", active: store.explorerOpen, help: Shortcuts.help("Explorer", .toggleExplorer)) { store.toggleExplorer() }
            .accessibilityLabel(store.explorerOpen ? "Hide Explorer" : "Show Explorer")
            .accessibilityValue(store.explorerOpen ? "Expanded" : "Collapsed")
    }
}
