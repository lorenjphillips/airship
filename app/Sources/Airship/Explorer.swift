import SwiftUI
import AppKit

/// The Explorer (app.md §11.3, system.md §5.4): a file tree of this Mac in the window's inspector column, ⇧⌘E.
/// It opens on the open unit's folder when that unit runs on this Mac (ancestors expanded from the home folder,
/// the row marked with the unit's name) and every row drags out as a file: onto the terminal (the path is typed
/// in; a remote unit gets the file through `airship upload` first), into Finder, anywhere. It reads only the
/// local disk; it never lists a remote host.
struct ExplorerPane: View {
    @Environment(AirshipStore.self) private var store
    @AppStorage("explorerHidden") private var showHidden = false
    @State private var expanded: Set<String> = []
    @State private var children: [String: [FileEntry]] = [:]
    @State private var selection: String?

    private let home = NSHomeDirectory()

    private var cwd: String? { store.terminalFolder }
    private var root: String { cwd.map { $0 == home || $0.hasPrefix(home + "/") ? home : "/" } ?? home }

    var body: some View {
        ScrollViewReader { proxy in
            List(selection: $selection) {
                Section {
                    rows(of: root)
                } header: {
                    HStack(spacing: 6) {
                        Text(FileEntry.abbreviated(root)).lineLimit(1).truncationMode(.head)
                        Spacer(minLength: 4)
                        Menu {
                            Button((showHidden ? "✓ " : "") + "Show Hidden Files") { showHidden.toggle() }
                            Button("Reveal the Unit’s Folder") { selection = cwd; expandAncestors(); if let cwd { proxy.scrollTo(cwd, anchor: .center) } }
                                .disabled(cwd == nil)
                        } label: {
                            AToolbarMenuLabel(symbol: "ellipsis")
                        }
                        .menuStyle(.borderlessButton).menuIndicator(.hidden).controlSize(.small).fixedSize()
                        .help("Explorer options")
                    }
                }
            }
            .listStyle(.sidebar)
            .scrollContentBackground(.hidden).background(P.sidebar)
            .background(AListChrome())
            .contextMenu(forSelectionType: String.self) { paths in
                if let path = paths.first { PanelMenuItems(items: items(for: path)) }
            } primaryAction: { paths in
                guard let path = paths.first else { return }
                if isDir(path) { toggle(path) } else { NSWorkspace.shared.open(URL(fileURLWithPath: path)) }
            }
            .onAppear { reveal(proxy) }
            .onChange(of: cwd) { reveal(proxy) }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if let term = store.terminal, cwd == nil {
                Text("Drop files on the terminal to upload them to \(store.label(term.host)).")
                    .font(.subheadline).foregroundStyle(.secondary)
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .task(id: "\(showHidden)|\(cwd ?? "")") {
            // Expanded folders re-list every few seconds so files the agent writes show up.
            while !Task.isCancelled {
                for dir in [root] + expanded { children[dir] = FileEntry.list(dir, hidden: showHidden, keep: cwd) }
                try? await Task.sleep(nanoseconds: 3_000_000_000)
            }
        }
    }

    private func rows(of dir: String) -> AnyView {
        AnyView(ForEach(children[dir] ?? []) { e in
            if e.isDir {
                DisclosureGroup(isExpanded: Binding(get: { expanded.contains(e.path) }, set: { open in if open != expanded.contains(e.path) { toggle(e.path) } })) {
                    rows(of: e.path)
                } label: {
                    row(e)
                }
            } else {
                row(e)
            }
        })
    }

    private func row(_ e: FileEntry) -> some View {
        ExplorerRow(entry: e, isCwd: e.path == cwd, unit: store.terminal?.title).tag(e.path).id(e.path)
    }

    private func isDir(_ path: String) -> Bool {
        var dir: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &dir) && dir.boolValue && !NSWorkspace.shared.isFilePackage(atPath: path)
    }

    private func toggle(_ path: String) {
        if expanded.remove(path) == nil {
            expanded.insert(path)
            children[path] = FileEntry.list(path, hidden: showHidden, keep: cwd)
        }
    }

    private func items(for path: String) -> [AMenuItem] {
        let url = URL(fileURLWithPath: path)
        var out: [AMenuItem] = []
        if store.terminal != nil { out.append(AMenuItem("Insert Path in Session") { store.dropFiles([url]) }) }
        if isDir(path) { out.append(AMenuItem("New Agent Here…") { store.newAgent(in: path) }) }
        else { out.append(AMenuItem("Open") { NSWorkspace.shared.open(url) }) }
        out.append(AMenuItem("Reveal in Finder", separatorBefore: true) { NSWorkspace.shared.activateFileViewerSelecting([url]) })
        out.append(AMenuItem("Copy Path") { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(path, forType: .string) })
        return out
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

/// One file or folder: its icon and name, middle-truncated; the open unit's folder carries the unit's name.
private struct ExplorerRow: View {
    let entry: FileEntry
    let isCwd: Bool
    let unit: String?

    var body: some View {
        Label {
            HStack(spacing: 6) {
                Text(entry.name).lineLimit(1).truncationMode(.middle)
                    .fontWeight(isCwd ? .semibold : .regular)
                    .foregroundStyle(entry.isDir || isCwd ? AnyShapeStyle(.primary) : AnyShapeStyle(.secondary))
                Spacer(minLength: 4)
                if isCwd, let unit { Text(unit).font(.subheadline).foregroundStyle(.secondary).lineLimit(1).help("The open unit works in this folder") }
            }
        } icon: {
            Image(systemName: entry.isDir ? "folder" : "doc")
        }
        .help(FileEntry.abbreviated(entry.path))
        .onDrag { NSItemProvider(object: URL(fileURLWithPath: entry.path) as NSURL) }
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
