import SwiftUI
import AppKit
import Observation

struct ExplorerPane: View {
    @Environment(AirshipStore.self) private var store
    @AppStorage("explorerHidden") private var showHidden = false
    @State private var expanded: Set<String> = []
    @State private var listings: ExplorerListings
    @State private var pendingReveal: String?
    @State private var selection = Set<String>()
    @FocusState private var keyboardFocused: Bool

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
                Text("Folder unavailable on " + store.label(store.terminal?.host ?? ""))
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
        return ScrollViewReader { proxy in
            ExplorerList(rows: listings.rows, root: root, cwd: currentFolder, unitTitle: unitTitle,
                         expanded: openPaths, selected: selectedPaths, selection: $selection, hidden: showHidden,
                         toggle: toggle, toggleHidden: { showHidden.toggle() }, reveal: { reveal(proxy) })
                .equatable()
            .listStyle(.sidebar)
            .buttonStyle(.plain)
            .environment(\.defaultMinListRowHeight, 32)
            .scrollContentBackground(.hidden)
            .contentMargins(.horizontal, 0, for: .scrollContent)
            .contentMargins(.top, 8, for: .scrollContent)
            .modifier(ASidebarBackground())
            .background(AListChrome())
            .onKeyPress(.rightArrow) { discloseSelection(true); return .handled }
            .onKeyPress(.leftArrow) { discloseSelection(false); return .handled }
            .contextMenu(forSelectionType: String.self) { paths in
                if let path = paths.first { PanelMenuItems(items: items(for: paths.sorted(), primary: path)) }
            } primaryAction: { paths in
                guard let path = paths.first else { return }
                if isDir(path) { toggle(path) } else { NSWorkspace.shared.open(URL(fileURLWithPath: path)) }
            }
            .focused($keyboardFocused)
            .onChange(of: keyboardFocused) { _, focused in ShellState.shared.explorerFocused = focused }
            .onDisappear { ShellState.shared.explorerFocused = false; listings.stop() }
            .onChord(Shortcuts.key(.explorerOpen)!) { if let path = selection.sorted().first { if isDir(path) { toggle(path) } else { NSWorkspace.shared.open(URL(fileURLWithPath: path)) } } }
            .onChord(Shortcuts.key(.explorerInsert)!) { insertSelection() }
            .onChord(Shortcuts.key(.explorerCopy)!) { if !selection.isEmpty { copyText(selection.sorted().joined(separator: "\n")) } }
            .onChord(Shortcuts.key(.explorerReveal)!) { if !selection.isEmpty { NSWorkspace.shared.activateFileViewerSelecting(selection.sorted().map { URL(fileURLWithPath: $0) }) } }
            .onChord(Shortcuts.key(.explorerHidden)!) { showHidden.toggle() }
            .onChord(Shortcuts.key(.explorerOrigin)!) { reveal(proxy) }
            .onAppear { reveal(proxy) }
            .onChange(of: cwd) { reveal(proxy) }
            .onChange(of: showHidden) { syncListings() }
            .onChange(of: listings.revision) { scrollToRevealedFolder(proxy) }
        }
        .modifier(ASidePanelInsets())
        .safeAreaInset(edge: .bottom, spacing: 0) {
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
        else { out.append(AMenuItem("Open", key: Shortcuts.key(.explorerOpen)) { NSWorkspace.shared.open(url) }) }
        out.append(AMenuItem("Reveal in Finder", key: Shortcuts.key(.explorerReveal), separatorBefore: true) { NSWorkspace.shared.activateFileViewerSelecting([url]) })
        out.append(AMenuItem("Copy Path", key: Shortcuts.key(.explorerCopy)) { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(path, forType: .string) })
        return out
    }

    private func syncListings() {
        guard local else { listings.stop(); selection = []; pendingReveal = nil; return }
        listings.configure(listingContext, directories: [root] + expanded.sorted())
    }

    private func reveal(_ proxy: ScrollViewProxy) {
        pendingReveal = cwd
        if let cwd { selection = [cwd] }
        expandAncestors()
        syncListings()
        scrollToRevealedFolder(proxy)
    }

    private func scrollToRevealedFolder(_ proxy: ScrollViewProxy) {
        guard let path = pendingReveal, path == cwd,
              listings.children.values.contains(where: { $0.contains(where: { $0.path == path }) }) else { return }
        pendingReveal = nil
        DispatchQueue.main.async { withAnimation(Motion.fast) { proxy.scrollTo(path, anchor: .center) } }
    }

    private func expandAncestors() {
        guard let cwd else { return }
        expanded.formUnion(FileEntry.ancestors(of: cwd, below: root))
    }
}

private struct ExplorerList: View, Equatable {
    let rows: [ExplorerListings.Row]
    let root: String
    let cwd: String?
    let unitTitle: String?
    let expanded: Set<String>
    let selected: Set<String>
    @Binding var selection: Set<String>
    let hidden: Bool
    let toggle: (String) -> Void
    let toggleHidden: () -> Void
    let reveal: () -> Void

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.rows == rhs.rows && lhs.root == rhs.root && lhs.cwd == rhs.cwd && lhs.unitTitle == rhs.unitTitle
            && lhs.expanded == rhs.expanded && lhs.selected == rhs.selected && lhs.hidden == rhs.hidden
    }

    var body: some View {
        List(selection: $selection) {
            Section {
                ForEach(rows) { row in entryRow(row.entry, depth: row.depth) }
            } header: {
                HStack(spacing: 6) {
                    Text(FileEntry.abbreviated(root)).font(.appSystem(size: 11, weight: .semibold)).foregroundStyle(P.text2).textCase(nil).lineLimit(1).truncationMode(.head)
                    Spacer(minLength: 4)
                    AIconMenu(help: "Explorer options") {
                        Button((hidden ? "✓ " : "") + "Show Hidden Files", action: toggleHidden).help(Shortcuts.help("Show hidden files", .explorerHidden))
                        Button("Reveal the Unit’s Folder", action: reveal)
                            .disabled(cwd == nil).help(Shortcuts.help("Reveal unit folder", .explorerOrigin))
                    }
                }
            }
        }
    }

    private func entryRow(_ entry: FileEntry, depth: Int) -> some View {
        HStack(spacing: 8) {
            ExplorerRow(entry: entry, isCwd: entry.path == cwd, unit: unitTitle)
            if entry.isDir {
                SidebarDisclosure(open: expanded.contains(entry.path), label: entry.name) { toggle(entry.path) }
            }
        }
        .padding(.leading, CGFloat(depth) * 16)
        .modifier(ASidebarRow(selected: selected.contains(entry.path))).tag(entry.path)
        .itemProvider { FileDropDecoder.provider(path: entry.path, selection: selected) }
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
    private var watcher: ExplorerWatcher?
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
            if watcher == nil {
                watcher = ExplorerWatcher { [weak self] paths in
                    Task { @MainActor in self?.refresh(paths, rescanRunning: true) }
                }
            }
            watcher?.configure(paths)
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
        watcher?.configure([])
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
        if rows != next { rows = next }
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
                self.revision &+= 1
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

private struct ExplorerRow: View {
    let entry: FileEntry
    let isCwd: Bool
    let unit: String?

    var body: some View {
        Label {
            ViewThatFits(in: .horizontal) {
                if isCwd, let unit {
                    HStack(spacing: 6) {
                        name.fixedSize()
                        Spacer(minLength: 4)
                        Text(unit).font(.appSystem(size: 11)).foregroundStyle(P.text2).fixedSize()
                    }
                }
                name.frame(maxWidth: .infinity, alignment: .leading)
            }
        } icon: {
            Image(systemName: entry.isDir ? "folder" : "doc").font(.appSystem(size: 13)).foregroundStyle(P.text2).frame(width: 16)
        }
        .help(FileEntry.abbreviated(entry.path) + (isCwd ? " · " + (unit ?? "Open unit") : ""))
    }
    private var name: some View {
        Text(entry.name).lineLimit(1).truncationMode(.middle)
            .fontWeight(isCwd ? .semibold : .regular)
            .foregroundStyle(entry.isDir || isCwd ? P.text : P.text2)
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
