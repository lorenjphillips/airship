import SwiftUI
import AppKit
import Observation

/// A local file source for the selected unit, hosted by the window's native trailing inspector.
/// The CLI uploads local files before paths are inserted into a remote session.
struct ExplorerPane: View {
    @Environment(AirshipStore.self) private var store
    @AppStorage("explorerHidden") private var showHidden = false
    @State private var expanded: Set<String> = []
    @State private var listings = ExplorerListings()
    @State private var pendingReveal: String?
    @State private var selection = Set<String>()
    @FocusState private var keyboardFocused: Bool

    private let home = NSHomeDirectory()

    private var cwd: String? { store.terminalFolder }
    private var root: String { cwd.map { $0 == home || $0.hasPrefix(home + "/") ? home : "/" } ?? home }

    private var listingContext: ExplorerListings.Context { .init(root: root, hidden: showHidden, cwd: cwd) }

    var body: some View {
        ScrollViewReader { proxy in
            List(selection: $selection) {
                Section {
                    rows(of: root)
                } header: {
                    HStack(spacing: 6) {
                        Text(FileEntry.abbreviated(root)).font(.appSystem(size: 11, weight: .semibold)).foregroundStyle(P.text2).textCase(nil).lineLimit(1).truncationMode(.head)
                        Spacer(minLength: 4)
                        AIconMenu(help: "Explorer options") {
                            Button((showHidden ? "✓ " : "") + "Show Hidden Files") { showHidden.toggle() }.help(Shortcuts.help("Show hidden files", .explorerHidden))
                            Button("Reveal the Unit’s Folder") { reveal(proxy) }
                                .disabled(cwd == nil).help(Shortcuts.help("Reveal unit folder", .explorerOrigin))
                        }
                    }
                }
            }
            .listStyle(.sidebar)
            .buttonStyle(.plain)
            .environment(\.defaultMinListRowHeight, 32)
            .scrollContentBackground(.hidden)
            .contentMargins(.horizontal, 0, for: .scrollContent)
            .contentMargins(.top, 8, for: .scrollContent)
            .modifier(ASidebarBackground())
            .background(AListChrome())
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
            if let term = store.terminal {
                VStack(alignment: .leading, spacing: 8) {
                    ExplorerDropTip(target: term.title + (cwd == nil ? " on " + store.label(term.host) : ""))
                    FileTransferFeedback(target: term)
                }.padding(.horizontal, 16).padding(.vertical, 8)
            }
        }
        .modifier(ExplorerDropZone())
        .task(id: listingContext) {
            guard !Task.isCancelled else { return }
            syncListings()
            // Refreshes coalesce with expansion/reveal work; only one directory scan runs at a time.
            while !Task.isCancelled {
                listings.refresh()
                do { try await Task.sleep(nanoseconds: 3_000_000_000) }
                catch { return }
            }
        }
    }

    private func rows(of dir: String, depth: Int = 0) -> AnyView {
        AnyView(ForEach(listings.children[dir] ?? []) { entry in
            HStack(spacing: 8) {
                ExplorerRow(entry: entry, isCwd: entry.path == cwd, unit: store.terminal?.title)
                if entry.isDir {
                    SidebarDisclosure(open: expanded.contains(entry.path), label: entry.name) { toggle(entry.path) }
                }
            }
            .padding(.leading, CGFloat(depth) * 16)
            .modifier(ASidebarRow(selected: selection.contains(entry.path))).tag(entry.path).id(entry.path)
            .onDrag { FileDropProviders.provider(path: entry.path, selection: selection) }
            .onKeyPress(.rightArrow) { if entry.isDir && !expanded.contains(entry.path) { toggle(entry.path) }; return .handled }
            .onKeyPress(.leftArrow) { if expanded.contains(entry.path) { toggle(entry.path) }; return .handled }
            if entry.isDir && expanded.contains(entry.path) { rows(of: entry.path, depth: depth + 1) }
        })
    }

    private func isDir(_ path: String) -> Bool {
        var dir: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &dir) && dir.boolValue && !NSWorkspace.shared.isFilePackage(atPath: path)
    }

    private func toggle(_ path: String) {
        if expanded.remove(path) == nil {
            expanded.insert(path)
        }
        syncListings()
    }

    /// Inserts every selected path into the open unit, in the mode it is showing (the ⌘-key twin of the menu item).
    private func insertSelection() {
        guard !selection.isEmpty, let target = store.terminal else { return }
        let destination: FileDestination = store.terminalModes[target.id] == true ? .terminal : .chat
        Task { await store.insertFiles(selection.sorted().map { URL(fileURLWithPath: $0) }, target: target, destination: destination) }
    }

    private func items(for paths: [String], primary path: String) -> [AMenuItem] {
        let url = URL(fileURLWithPath: path)
        var out: [AMenuItem] = []
        if store.terminal != nil { out.append(AMenuItem("Insert Path in Session", key: Shortcuts.key(.explorerInsert)) { guard let target = store.terminal else { return }
            let destination: FileDestination = store.terminalModes[target.id] == true ? .terminal : .chat
            Task { await store.insertFiles(paths.map { URL(fileURLWithPath: $0) }, target: target, destination: destination) } }) }
        if isDir(path) { out.append(AMenuItem("New Agent Here…") { store.newAgent(in: path) }) }
        else { out.append(AMenuItem("Open", key: Shortcuts.key(.explorerOpen)) { NSWorkspace.shared.open(url) }) }
        out.append(AMenuItem("Reveal in Finder", key: Shortcuts.key(.explorerReveal), separatorBefore: true) { NSWorkspace.shared.activateFileViewerSelecting([url]) })
        out.append(AMenuItem("Copy Path", key: Shortcuts.key(.explorerCopy)) { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(path, forType: .string) })
        return out
    }

    private func syncListings() {
        listings.configure(listingContext, directories: [root] + expanded.sorted())
    }

    /// Keep disclosure state while loading ancestors, then scroll once the target row exists.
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

/// Single-flight directory loader. Blocking enumeration and Finder sorting never run on the main actor.
/// Invalidating a request does not release its slot until the blocking call returns: repeated context
/// changes cannot create a growing set of detached scans. Pending work is bounded by wanted folders.
@MainActor @Observable
final class ExplorerListings {
    struct Context: Equatable, Hashable, Sendable {
        let root: String
        let hidden: Bool
        let cwd: String?
    }
    typealias Listing = @Sendable (String, Bool, String?) -> [FileEntry]

    private(set) var children: [String: [FileEntry]] = [:]
    private(set) var revision: UInt = 0
    private var context: Context?
    private var wanted: [String: UUID] = [:]
    private var pending: [String] = []
    private var running: (path: String, token: UUID)?
    private let list: Listing

    init(list: @escaping Listing = { FileEntry.list($0, hidden: $1, keep: $2) }) {
        self.list = list
    }

    func configure(_ context: Context, directories: [String]) {
        if self.context != context {
            self.context = context
            wanted.removeAll()
            pending.removeAll()
            children.removeAll()
        }
        let paths = Set(directories)
        wanted = wanted.filter { paths.contains($0.key) }
        pending.removeAll { !paths.contains($0) }
        for path in directories where wanted[path] == nil {
            wanted[path] = UUID()
            if !pending.contains(path) { pending.append(path) }
        }
        startNext()
    }

    func refresh() {
        for path in wanted.keys.sorted() where !pending.contains(path) {
            if let running, running.path == path, running.token == wanted[path] { continue }
            pending.append(path)
        }
        startNext()
    }

    func stop() {
        context = nil
        wanted.removeAll()
        pending.removeAll()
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
            if self.context == context, self.wanted[path] == token {
                self.children[path] = entries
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

    /// Folders first, then files, in Finder order. `.git` and `.DS_Store` never show; other hidden items on
    /// request, or when they lead to `keep` (the unit's folder, e.g. under the hidden `/private`).
    static func list(_ dir: String, hidden: Bool, keep: String? = nil) -> [FileEntry] {
        let keys: [URLResourceKey] = [.isDirectoryKey, .isPackageKey, .isHiddenKey]
        let items = (try? FileManager.default.contentsOfDirectory(at: URL(fileURLWithPath: dir), includingPropertiesForKeys: keys)) ?? []
        return items.compactMap { u in
            let name = u.lastPathComponent
            if name == ".git" || name == ".DS_Store" { return nil }
            let v = try? u.resourceValues(forKeys: Set(keys))
            // Built from `dir`, not `u.path`: Foundation resolves symlinks there (/var → /private/var).
            let path = (dir as NSString).appendingPathComponent(name)
            let onPath = keep.map { $0 == path || $0.hasPrefix(path + "/") } ?? false
            if !hidden, v?.isHidden ?? name.hasPrefix("."), !onPath { return nil }
            return FileEntry(name: name, path: path, isDir: (v?.isDirectory ?? false) && !(v?.isPackage ?? false))
        }
        .sorted { $0.isDir != $1.isDir ? $0.isDir : $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// The folders strictly between `root` and `path`, outermost first.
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

/// One file or folder: its icon and name, middle-truncated; the open unit's folder carries the unit's name.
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

/// Typing dropped paths the way Terminal does: a backslash before anything a shell would split on, a trailing
/// space so the next word starts clean.
enum DropPaths {
    static func escape(_ path: String) -> String {
        let special = Set(" \t\\'\"()[]{}&;|<>*?$`!#~")
        return String(path.flatMap { special.contains($0) ? ["\\", $0] : [$0] })
    }

    static func typed(_ paths: [String]) -> String { paths.map(escape).joined(separator: " ") + " " }
}

/// The native inspector spans the titlebar only when outside the navigation structure.
/// Keep the older system's established under-toolbar presentation.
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
                        // The collapsed inspector keeps its toolbar items in the window, beside the main
                        // toolbar's own toggle, so this one exists only while the Explorer is open.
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

/// A one-time tip that files can be dropped here. It retires once dismissed or after it has shown in
/// three app launches; mock mode keeps it in memory only.
struct ExplorerDropTip: View {
    @Environment(AirshipStore.self) private var store
    let target: String
    static let retiredKey = "explorerDropTipRetired", launchesKey = "explorerDropTipLaunches"
    @MainActor private static var countedThisLaunch = false
    @State private var retired = false

    var body: some View {
        if !retired && !(!store.mock && UserDefaults.standard.bool(forKey: Self.retiredKey)) {
            ABanner(tone: .info, text: "Drop files here", detail: "They're added to \(target).", closeHelp: "Dismiss tip", inset: false) { retire() }
                .onAppear(perform: countLaunch)
        }
    }

    private func countLaunch() {
        guard !store.mock, !Self.countedThisLaunch else { return }
        Self.countedThisLaunch = true
        let launches = UserDefaults.standard.integer(forKey: Self.launchesKey) + 1
        UserDefaults.standard.set(launches, forKey: Self.launchesKey)
        if launches > 3 { retire() }
    }

    private func retire() {
        retired = true
        if !store.mock { UserDefaults.standard.set(true, forKey: Self.retiredKey) }
    }
}

private struct ExplorerDropZone: ViewModifier {
    @Environment(AirshipStore.self) private var store
    @ViewBuilder func body(content: Content) -> some View {
        if let target = store.terminal {
            content.modifier(FileDropZone(target: target, destination: store.terminalModes[target.id] == true ? .terminal : .chat))
        } else { content }
    }
}
