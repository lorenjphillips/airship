import SwiftUI
import AppKit

/// The Explorer (app.md §11.3, system.md §5.4): a file tree of this Mac between the list and the terminal,
/// ⇧⌘E. It opens on the open unit's folder when that unit runs on this Mac (ancestors expanded from the home
/// folder, the row marked with the unit's name) and every row drags out as a file: onto the terminal (the path is typed in;
/// a remote unit gets the file through `airship upload` first), into Finder, anywhere. It reads only the local
/// disk; it never lists a remote host.
struct ExplorerPane: View {
    @Environment(AirshipStore.self) private var store
    @AppStorage("explorerHidden") private var showHidden = false
    @State private var expanded: Set<String> = []
    @State private var children: [String: [FileEntry]] = [:]
    @State private var selection: String?
    @State private var menuOpen = false

    static let width: CGFloat = 248
    private let home = NSHomeDirectory()

    private var cwd: String? { store.terminalFolder }
    private var root: String { cwd.map { $0 == home || $0.hasPrefix(home + "/") ? home : "/" } ?? home }

    var body: some View {
        VStack(spacing: 0) {
            header
            Hairline()
            ScrollViewReader { proxy in
                ScrollView(.vertical, showsIndicators: false) {
                    LazyVStack(alignment: .leading, spacing: 0) { rows(of: root, depth: 0) }
                        .padding(.vertical, Space.x4)
                }
                .onAppear { reveal(proxy) }
                .onChange(of: cwd) { reveal(proxy) }
            }
            if let term = store.terminal, cwd == nil {
                Text("Drop files on the terminal to upload them to \(store.label(term.host)).")
                    .textStyle(.caption).foregroundStyle(P.text2)
                    .padding(.horizontal, Space.x12).padding(.vertical, Space.x8)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(width: Self.width)
        .background(P.sidebar)
        .task(id: "\(showHidden)|\(cwd ?? "")") {
            // Expanded folders re-list every few seconds so files the agent writes show up.
            while !Task.isCancelled {
                for dir in [root] + expanded { children[dir] = FileEntry.list(dir, hidden: showHidden, keep: cwd) }
                try? await Task.sleep(nanoseconds: 3_000_000_000)
            }
        }
    }

    private var header: some View {
        HStack(spacing: Space.x8) {
            Text("Explorer").textStyle(.bodyMedium).foregroundStyle(P.text)
            Text(FileEntry.abbreviated(root)).textStyle(.caption).foregroundStyle(P.text2).lineLimit(1).truncationMode(.head)
            Spacer(minLength: Space.x4)
            AIconButton(.more, help: "Explorer options") { menuOpen = true }
                .popover(isPresented: $menuOpen, arrowEdge: .bottom) { AMenu(items: menuItems) { menuOpen = false } }
            AIconButton(.close, help: Shortcuts.help("Close Explorer", .toggleExplorer)) { store.toggleExplorer() }
        }
        .padding(.leading, Space.x12).padding(.trailing, Space.x8)
        .frame(height: Space.headerH)
    }

    private var menuItems: [AMenuItem] {
        [AMenuItem("Show hidden files", checked: showHidden) { showHidden.toggle() },
         AMenuItem("Reveal the unit's folder", disabledReason: cwd == nil ? "The open unit isn't on this Mac" : nil) { selection = cwd; expandAncestors() }]
    }

    private func rows(of dir: String, depth: Int) -> AnyView {
        AnyView(ForEach(children[dir] ?? []) { e in
            ExplorerRow(entry: e, depth: depth, open: expanded.contains(e.path), isCwd: e.path == cwd,
                        onCwdPath: cwd.map { $0.hasPrefix(e.path + "/") } ?? false, selected: selection == e.path) {
                selection = e.path
                guard e.isDir else { return }
                if expanded.remove(e.path) == nil {
                    expanded.insert(e.path)
                    children[e.path] = FileEntry.list(e.path, hidden: showHidden, keep: cwd)
                }
            }
            .id(e.path)
            if e.isDir && expanded.contains(e.path) { rows(of: e.path, depth: depth + 1) }
        })
    }

    /// Expand from the root down to the unit's folder and scroll it to the middle.
    private func reveal(_ proxy: ScrollViewProxy) {
        children[root] = FileEntry.list(root, hidden: showHidden, keep: cwd)
        guard let cwd else { return }
        selection = cwd
        expandAncestors()
        DispatchQueue.main.async { withAnimation(Motion.fast) { proxy.scrollTo(cwd, anchor: .center) } }
    }

    private func expandAncestors() {
        guard let cwd else { return }
        for dir in FileEntry.ancestors(of: cwd, below: root) {
            expanded.insert(dir)
            children[dir] = FileEntry.list(dir, hidden: showHidden, keep: cwd)
        }
    }
}

/// The Explorer opens as a drawer from the list's divider (system.md §5.4): its width grows 0 → full while the pane
/// keeps its full width, leading-aligned and clipped, so nothing slides over the list and no text reflows mid-way.
/// The hairline is the drawer's trailing edge.
struct ExplorerDrawer: ViewModifier, Animatable {
    var progress: CGFloat
    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }
    func body(content: Content) -> some View {
        HStack(spacing: 0) {
            content.frame(width: ExplorerPane.width * progress, alignment: .leading).clipped()
            Hairline(axis: .vertical)
        }
    }
    static var transition: AnyTransition { .modifier(active: ExplorerDrawer(progress: 0), identity: ExplorerDrawer(progress: 1)) }
}

struct FileEntry: Identifiable, Equatable {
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

private struct ExplorerRow: View {
    @Environment(AirshipStore.self) private var store
    let entry: FileEntry
    let depth: Int
    let open: Bool
    let isCwd: Bool
    /// A folder the unit's folder is inside: full `text` so the path reads at a glance.
    let onCwdPath: Bool
    let selected: Bool
    let tap: () -> Void
    @State private var hover = false

    var body: some View {
        HStack(spacing: Space.x4) {
            GlyphView(glyph: open ? .chevronDown : .chevronRight, size: .sm, color: P.text3).opacity(entry.isDir ? 1 : 0)
            GlyphView(glyph: entry.isDir ? .folder : .file, size: .sm, color: isCwd ? P.accent : P.text2)
            Text(entry.name).textStyle(isCwd ? .captionMedium : .caption)
                .foregroundStyle(isCwd || onCwdPath || entry.isDir ? P.text : P.text2)
                .lineLimit(1).truncationMode(.middle)
            Spacer(minLength: Space.x4)
            if isCwd { AChip(store.terminal?.title ?? "unit", tone: .info, hint: "The open unit works in this folder") }
        }
        .padding(.leading, Space.x8 + CGFloat(depth) * Space.x12)
        .padding(.trailing, Space.x8)
        .frame(height: 24)
        .background(isCwd ? P.accentSoft : selected ? P.active : hover ? P.hover : .clear,
                    in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .padding(.horizontal, Space.x4)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture(count: 2) { if !entry.isDir { NSWorkspace.shared.open(URL(fileURLWithPath: entry.path)) } }
        .onTapGesture(perform: tap)
        .onDrag { NSItemProvider(object: URL(fileURLWithPath: entry.path) as NSURL) }
        .help(FileEntry.abbreviated(entry.path))
        .contextMenu { PanelMenuItems(items: items) }
    }

    private var items: [AMenuItem] {
        let url = URL(fileURLWithPath: entry.path)
        var out: [AMenuItem] = []
        if store.terminal != nil { out.append(AMenuItem("Insert Path in Session") { store.dropFiles([url]) }) }
        if entry.isDir { out.append(AMenuItem("New Agent Here…") { store.newAgent(in: entry.path) }) }
        else { out.append(AMenuItem("Open") { NSWorkspace.shared.open(url) }) }
        out.append(AMenuItem("Reveal in Finder", separatorBefore: true) { NSWorkspace.shared.activateFileViewerSelecting([url]) })
        out.append(AMenuItem("Copy Path") { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(entry.path, forType: .string) })
        return out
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
