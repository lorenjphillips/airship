import SwiftUI
import AppKit

@MainActor @Observable final class FolderCompletion {
    private(set) var pages: [String: ProjectFolderPage] = [:]
    private(set) var failures: [String: Envelope] = [:]
    private(set) var loading: Set<String> = []
    @ObservationIgnored private var requested: Set<String> = []

    static func key(_ host: String, _ directory: String) -> String { host + "|" + directory }

    func load(host: String, directory: String, runner: any CLIRunner) {
        let key = Self.key(host, directory)
        guard pages[key] == nil, !loading.contains(key), !requested.contains(key) else { return }
        requested.insert(key); loading.insert(key); failures[key] = nil
        Task {
            let result = await runner.run(["folders", "--path", directory, "--limit", "200"], host: host, timeout: 12)
            loading.remove(key); requested.remove(key)
            if result.succeeded, let page = result.data(as: ProjectFolderPage.self) { pages[key] = page }
            else { failures[key] = result.succeeded ? .local("folder_response", "Could not read the folder list") : result }
        }
    }

    func entries(host: String, query: String) -> (page: ProjectFolderPage?, rows: [ProjectFolder], failure: Envelope?, loading: Bool) {
        let parts = ProjectPath.split(query)
        let key = Self.key(host, parts.directory)
        let page = pages[key]
        let prefix = parts.prefix.lowercased()
        let rows = (page?.entries ?? []).filter { prefix.isEmpty || $0.name.lowercased().hasPrefix(prefix) }
        return (page, rows, failures[key], loading.contains(key))
    }
}

struct ProjectFinder: View {
    @Environment(AirshipStore.self) private var store
    let current: LaunchTarget
    var initialQuery = ""
    let choose: (_ host: String, _ path: String, _ keys: FinderKeys) -> Void
    let close: () -> Void
    @State private var completion = FolderCompletion()
    @State private var panel: NSOpenPanel?

    private var machines: [String] { store.launchCatalog.hosts.compactMap(\.host) }
    private var tabs: [String] { machines.count > 1 ? ["All machines"] + machines.map(store.label) : [] }
    private func machine(_ state: FinderState) -> String? { state.tab > 0 && state.tab <= machines.count ? machines[state.tab - 1] : nil }
    private func pathHost(_ state: FinderState) -> String { machine(state) ?? current.host }
    private var local: String? { store.inventory.first(where: \.isLocal)?.id }

    var body: some View {
        AFinder(placeholder: "Find a project, or type a path", tabs: tabs, width: ComposerMenu.projects.width, listHeight: Space.scaled(300), initialQuery: initialQuery,
                emptyText: store.launchCatalog.projects.isEmpty ? "No projects indexed yet. Type a path such as ~/work" : "No matching projects",
                loading: store.launchCatalog.refreshing,
                sections: sections, onQuery: nil, onState: request, onStep: nil, onComplete: complete,
                onSelect: { item, keys in select(item, keys) }, onClose: close) {
            Hairline()
            HStack(spacing: Space.x12) {
                if let local {
                    AButton("Browse on this Mac…", kind: .quiet, size: .sm, help: "Choose a folder with the system folder panel") { browse(local) }
                }
                Spacer(minLength: 0)
                HStack(spacing: Space.x4) { KeyCap("⏎"); Text("use") }
                HStack(spacing: Space.x4) { KeyCap("⌥⏎"); Text("new worktree") }
            }
            .textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
            .padding(.horizontal, Space.x12).frame(height: Space.scaled(32))
        }
        .onDisappear { panel?.cancel(nil); panel = nil }
    }

    private func request(_ state: FinderState) {
        let query = state.query.trimmingCharacters(in: .whitespaces)
        guard ProjectPath.looksLikePath(query) else { return }
        completion.load(host: pathHost(state), directory: ProjectPath.split(query).directory, runner: store.cli)
    }

    private func sections(_ state: FinderState) -> [FinderSection] {
        let query = state.query.trimmingCharacters(in: .whitespaces)
        if ProjectPath.looksLikePath(query) { return pathSections(query, host: pathHost(state)) }
        let index = store.projectIndex
        let filter = machine(state)
        if query.isEmpty {
            let recent = index.recents(host: filter, limit: 8)
            let host = filter ?? current.host
            let seen = Set(recent.filter { $0.host == host }.compactMap(\.path))
            return [FinderSection(id: "recent", title: "Recent", items: recent.map(item)),
                    FinderSection(id: "host", title: "On " + store.label(host), items: index.all(host: host, excluding: seen).map(item))]
        }
        return [FinderSection(id: "matches", items: index.search(query, host: filter, current: current.host).map(item))]
    }

    private func item(_ entry: ProjectEntry) -> FinderItem {
        let host = entry.host ?? "", path = entry.path ?? ""
        let row = store.launchCatalog.snapshot.host(host)
        let reason = row?.isReachable == false || store.frames[host]?.reachable == false ? "Unreachable" : row.map(LaunchResolver.accepts) == false ? "Not accepting threads" : row?.capacity?.free == false ? "Full" : nil
        return FinderItem(id: host + "|" + path, title: entry.name ?? ProjectPath.name(path), subtitle: [ProjectPath.abbreviated(path), entry.branch].compactMap { $0 }.joined(separator: "  "),
                          badge: store.label(host), detail: ProjectPath.age(entry.last_used), icon: .symbol(entry.repository == true ? "folder.badge.gearshape" : "folder"),
                          checked: host == current.host && path == current.cwd, disabledReason: reason, monoSubtitle: true)
    }

    private func pathSections(_ query: String, host: String) -> [FinderSection] {
        let parts = ProjectPath.split(query)
        let listing = completion.entries(host: host, query: query)
        var items: [FinderItem] = []
        if let failure = listing.failure {
            items.append(FinderItem(id: "failure", title: failure.error?.message ?? "Could not read this folder", icon: .symbol("exclamationmark.triangle"), disabledReason: ""))
        }
        if let page = listing.page, parts.prefix.isEmpty {
            items.append(FinderItem(id: host + "|" + page.path, title: "Use " + ProjectPath.name(page.path), subtitle: ProjectPath.abbreviated(page.path), badge: store.label(host), icon: .symbol("checkmark.circle"), monoSubtitle: true))
        }
        items += listing.rows.map { row in
            FinderItem(id: host + "|" + row.path, title: row.name, subtitle: ProjectPath.abbreviated(row.path), badge: nil, detail: "⇥ open",
                       icon: .symbol(row.repository ? "folder.badge.gearshape" : "folder"), monoSubtitle: true)
        }
        if listing.loading && items.isEmpty { items.append(FinderItem(id: "loading", title: "Reading folders…", icon: .symbol("ellipsis"), disabledReason: "")) }
        return [FinderSection(id: "path", title: "Folders on " + store.label(host), items: items)]
    }

    private func complete(_ state: FinderState, _ item: FinderItem?) -> String? {
        let query = state.query.trimmingCharacters(in: .whitespaces)
        guard ProjectPath.looksLikePath(query) else { return nil }
        guard let item, let bar = item.id.firstIndex(of: "|") else { return query }
        let path = String(item.id[item.id.index(after: bar)...])
        let parts = ProjectPath.split(query)
        if item.title.hasPrefix("Use ") && parts.prefix.isEmpty { return query }
        let base = parts.directory == "/" ? "/" : parts.directory + "/"
        return base + ProjectPath.name(path) + "/"
    }

    private func select(_ item: FinderItem, _ keys: FinderKeys) {
        guard let bar = item.id.firstIndex(of: "|") else { return }
        choose(String(item.id[..<bar]), String(item.id[item.id.index(after: bar)...]), keys)
    }

    private func browse(_ host: String) {
        guard !store.mock, panel == nil else { return }
        let picker = NSOpenPanel()
        picker.canChooseDirectories = true; picker.canChooseFiles = false
        picker.allowsMultipleSelection = false; picker.canCreateDirectories = true
        picker.prompt = "Use folder"; picker.message = "Choose a folder on this Mac"
        panel = picker
        picker.begin { response in
            Task { @MainActor in
                guard panel === picker else { return }
                panel = nil
                guard response == .OK, let url = picker.url else { return }
                choose(host, url.path, [])
            }
        }
    }
}
