import SwiftUI
import AppKit

struct ViewerTab: Identifiable, Codable, Equatable {
    var id = UUID()
    let location: ViewerLocation
    var pinned = false
    var offset: Int64 = 0
    var rendered = false
    var wrap = false
    var scroll: Double = 0
}

struct ViewerWorkspace: Codable {
    var tabs: [ViewerTab] = []
    var active: UUID?
    var maximized = false
    var persistent = false
    var touched = Date.timeIntervalSinceReferenceDate
    var closed: [ViewerTab] = []
}

struct ViewerManifest: Codable {
    var version = 1
    var workspaces: [String: ViewerWorkspace]
    static func decode(_ data: Data) -> [String: ViewerWorkspace]? {
        guard data.count <= 1_048_576, let manifest = try? JSONDecoder().decode(Self.self, from: data), manifest.version == 1,
              manifest.workspaces.count <= 50, manifest.workspaces.values.reduce(0, { $0 + $1.tabs.count }) <= 400 else { return nil }
        for (key, workspace) in manifest.workspaces {
            guard key.utf8.count <= 8192, workspace.tabs.count <= 32, workspace.closed.isEmpty,
                  workspace.tabs.allSatisfy({ $0.location.valid && $0.pinned && $0.offset >= 0 && $0.scroll.isFinite && $0.scroll >= 0 }),
                  Set(workspace.tabs.map(\.id)).count == workspace.tabs.count else { return nil }
        }
        return manifest.workspaces.mapValues { workspace in
            var value = workspace
            if !value.tabs.contains(where: { $0.id == value.active }) { value.active = value.tabs.first?.id }
            return value
        }
    }
}

final class ViewerPersistence {
    private let queue = DispatchQueue(label: "airship.viewer.persistence", qos: .utility)
    private let preferences: UserDefaults?
    private var pending: DispatchWorkItem?
    init(_ preferences: UserDefaults?) { self.preferences = preferences }
    func read(_ completion: @escaping @Sendable ([String: ViewerWorkspace]?, Bool) -> Void) {
        queue.async {
            guard let data = self.preferences?.data(forKey: "fileViewer.v1") else { completion([:], false); return }
            let value = ViewerManifest.decode(data)
            completion(value, value == nil)
        }
    }
    func flush() { queue.async { self.pending?.perform(); self.pending = nil } }
    func save(_ workspaces: [String: ViewerWorkspace]) {
        queue.async {
            self.pending?.cancel()
            let work = DispatchWorkItem { [weak self] in
                guard let self, let data = try? JSONEncoder().encode(ViewerManifest(workspaces: workspaces)), data.count <= 1_048_576 else { return }
                self.preferences?.set(data, forKey: "fileViewer.v1")
            }
            self.pending = work
            self.queue.asyncAfter(deadline: .now() + .milliseconds(250), execute: work)
        }
    }
}

@MainActor @Observable final class ViewerStore {
    private(set) var workspaces: [String: ViewerWorkspace] = [:]
    private(set) var key = ""
    private(set) var page: ViewerPage?
    private(set) var loading = false
    var notice = ""
    var filesVisible = false
    var compact = true
    var findOpen = false
    var query = ""
    var selection = ""
    var focusRequest = 0
    var findStep = 0
    var pdfMatches = 0
    var pdfControl: (String, UUID)?
    var ownsExplorer = false
    var focused = false
    private var generation = 0
    private var load: Task<Void, Never>?
    private var refreshTask: Task<Void, Never>?
    private var starts: [Date] = []
    private var reloadPaused = false
    private var watchLease: UUID?
    private let repository: DocumentRepository
    private let persistence: ViewerPersistence
    private var restored = false
    private var modified: Set<String> = []
    var workspace: ViewerWorkspace { workspaces[key] ?? ViewerWorkspace() }
    var tabs: [ViewerTab] { workspace.tabs }
    var active: ViewerTab? { tabs.first { $0.id == workspace.active } }
    var sessionVisible: Bool { !filesVisible || (!compact && !workspace.maximized) }

    init(preferences: UserDefaults? = nil, repository: DocumentRepository = DocumentRepository()) {
        self.repository = repository
        persistence = ViewerPersistence(preferences)
        persistence.read { [weak self] value, corrupt in
            Task { @MainActor in
                guard let self else { return }
                for (key, workspace) in value ?? [:] where !self.modified.contains(key) { self.workspaces[key] = workspace }
                self.restored = true; self.modified.removeAll()
                if corrupt { self.notice = "Saved file tabs could not be restored." }
                self.trim()
            }
        }
    }

    func activate(_ key: String, persistent: Bool) {
        guard self.key != key else { return }
        suspend()
        self.key = key; filesVisible = false; focused = false; ownsExplorer = false; page = nil; notice = ""; selection = ""; findOpen = false
        if workspaces[key] == nil { workspaces[key] = ViewerWorkspace(persistent: persistent) }
        workspaces[key]?.touched = Date.timeIntervalSinceReferenceDate
        trim(); if restored { persist() }
    }

    func open(_ location: ViewerLocation, pinned: Bool = false, focus: Bool = false) {
        guard location.valid, !key.isEmpty else { notice = "A valid absolute file path is required."; return }
        if let existing = tabs.first(where: { $0.location == location }) {
            workspaces[key]?.active = existing.id
            if pinned { keep() }
            if page?.location == location, filesVisible { if focus { focusRequest += 1; focused = true }; persist(); return }
        } else {
            var next = workspace
            next.tabs.removeAll { !$0.pinned }
            var tab = ViewerTab(location: location, pinned: pinned, rendered: ["md", "markdown"].contains((location.path as NSString).pathExtension.lowercased()), wrap: ["md", "markdown", "txt"].contains((location.path as NSString).pathExtension.lowercased()))
            if next.tabs.count >= 32 { tab.pinned = false; notice = "32 files are kept open. Close one to keep this preview." }
            next.tabs.append(tab); next.active = tab.id; workspaces[key] = next
        }
        filesVisible = true; ownsExplorer = true
        if focus { focusRequest += 1; focused = true }
        refresh(); trim(); persist()
    }

    func keep() {
        guard let id = active?.id, let index = tabs.firstIndex(where: { $0.id == id }) else { return }
        if tabs[index].pinned { return }
        guard tabs.filter(\.pinned).count < 32 else { notice = "32 files are kept open. Close one before keeping this preview."; return }
        workspaces[key]?.tabs[index].pinned = true; persist()
    }

    func select(_ id: UUID) {
        guard tabs.contains(where: { $0.id == id }) else { return }
        workspaces[key]?.active = id; selection = ""; page = nil; focusRequest += 1; focused = true
        refresh(); persist()
    }

    func cycle(_ direction: Int) {
        guard !tabs.isEmpty, let index = tabs.firstIndex(where: { $0.id == workspace.active }) else { return }
        select(tabs[(index + direction + tabs.count) % tabs.count].id)
    }

    func close(_ id: UUID? = nil) {
        guard let id = id ?? active?.id, let index = tabs.firstIndex(where: { $0.id == id }) else { return }
        let wasActive = id == workspace.active
        var next = workspace
        next.closed.append(next.tabs.remove(at: index)); next.closed = Array(next.closed.suffix(20))
        if wasActive { next.active = next.tabs.isEmpty ? nil : next.tabs[min(index, next.tabs.count - 1)].id }
        workspaces[key] = next
        if next.tabs.isEmpty { showSession(); page = nil }
        else if wasActive { selection = ""; page = nil; refresh(); focusRequest += 1 }
        trim(); persist()
    }

    func reopen() {
        guard var tab = workspaces[key]?.closed.popLast() else { return }
        if let existing = tabs.first(where: { $0.location == tab.location }) {
            filesVisible = true; select(existing.id); keep(); return
        }
        tab.pinned = tabs.filter(\.pinned).count < 32
        if !tab.pinned { workspaces[key]?.tabs.removeAll { !$0.pinned } }
        workspaces[key]?.tabs.append(tab); workspaces[key]?.active = tab.id
        showFiles(); focusRequest += 1; persist()
    }

    func showFiles() { guard active != nil else { return }; filesVisible = true; refresh() }
    func showSession() { filesVisible = false; focused = false; ownsExplorer = false; findOpen = false; suspend() }
    func suspend() {
        generation += 1; load?.cancel(); load = nil; refreshTask?.cancel(); refreshTask = nil; loading = false
        if let watchLease { FileWatchBroker.shared.release(watchLease); self.watchLease = nil }
    }

    func updateTab(_ change: (inout ViewerTab) -> Void) {
        guard let index = tabs.firstIndex(where: { $0.id == workspace.active }) else { return }
        change(&workspaces[key, default: ViewerWorkspace()].tabs[index]); persist()
    }

    func maximize() { workspaces[key]?.maximized.toggle(); persist() }
    func movePage(_ direction: Int) {
        guard let page else { return }
        let next = direction > 0 ? page.end : max(0, page.offset - Int64(LocalFileProvider.pageSize))
        guard next < page.size || next == 0 else { return }
        seek(next)
    }
    func seek(_ offset: Int64) {
        guard offset >= 0 else { return }
        updateTab { $0.offset = offset; $0.scroll = 0 }; selection = ""; page = nil; refresh()
    }

    func refresh(automatic: Bool = false) {
        guard filesVisible, let tab = active else { return }
        if automatic, !selection.isEmpty { notice = "Changed on disk. Selection retains the displayed revision; Refresh to replace it."; return }
        let now = Date()
        starts.removeAll { now.timeIntervalSince($0) > 2 }
        if automatic, reloadPaused || starts.count >= 3 { reloadPaused = true; notice = "Changing too quickly. Refresh when stable."; return }
        if !automatic { starts.removeAll(); reloadPaused = false; selection = "" }
        starts.append(now)
        generation += 1; let token = generation, currentKey = key
        load?.cancel(); loading = true
        if page?.location != tab.location { page = nil }
        if !automatic { notice = "" }
        if let watchLease { FileWatchBroker.shared.release(watchLease); self.watchLease = nil }
        if tab.location.local {
            watchLease = FileWatchBroker.shared.lease([tab.location.path, (tab.location.path as NSString).deletingLastPathComponent], priority: true) { [weak self] in
                guard let self, self.key == currentKey, self.active?.id == tab.id, self.filesVisible else { return }
                self.refreshTask?.cancel()
                let delay = max(0.15, 0.25 - (self.starts.last.map { Date().timeIntervalSince($0) } ?? 1))
                self.refreshTask = Task { [weak self] in
                    try? await Task.sleep(for: .seconds(delay))
                    guard !Task.isCancelled else { return }
                    self?.refresh(automatic: true)
                }
            }
        }
        load = Task { [weak self, repository] in
            guard !Task.isCancelled else { return }
            if self?.page == nil, let cached = await repository.cached(tab.location, offset: tab.offset),
               let self, !Task.isCancelled, self.generation == token, self.key == currentKey, self.active?.id == tab.id {
                self.page = cached; self.notice = "Cached page. Checking disk…"
            }
            guard !Task.isCancelled, self?.generation == token else { return }
            let result = await repository.read(tab.location, offset: tab.offset)
            guard let self, !Task.isCancelled, self.generation == token, self.key == currentKey, self.active?.id == tab.id else { return }
            self.loading = false
            switch result {
            case .success(let page):
                if automatic, self.page?.revision == page.revision { return }
                if !self.selection.isEmpty, self.page?.revision != page.revision { self.notice = "Changed on disk. Refresh to replace the retained selection."; return }
                let moved = self.page != nil && self.page?.revision != page.revision
                self.page = page
                self.notice = moved ? "Reloaded from disk. Position is approximate after edits." : ""
            case .failure(let failure): self.notice = (self.page == nil ? "" : "Retained old page. ") + (failure.errorDescription ?? "Could not load this file.")
            }
        }
    }

    private func trim() {
        while workspaces.count > 50 || workspaces.values.reduce(0, { $0 + $1.tabs.count }) > 400 {
            guard let oldest = workspaces.filter({ $0.key != key }).min(by: { $0.value.touched < $1.value.touched })?.key else { break }
            workspaces.removeValue(forKey: oldest)
        }
        var remaining = 200
        for entry in workspaces.sorted(by: { $0.value.touched > $1.value.touched }) {
            let kept = Array(entry.value.closed.suffix(min(remaining, 20)))
            workspaces[entry.key]?.closed = kept; remaining -= kept.count
        }
    }

    func flush() { persist(); persistence.flush() }
    func persist() {
        if !restored { modified.insert(key) }
        guard restored else { return }
        var saved: [String: ViewerWorkspace] = [:]
        for (key, workspace) in workspaces where workspace.persistent {
            var value = workspace; value.tabs.removeAll { !$0.pinned }; value.closed = []
            if !value.tabs.contains(where: { $0.id == value.active }) { value.active = value.tabs.first?.id }
            if !value.tabs.isEmpty { saved[key] = value }
        }
        persistence.save(saved)
    }
}
