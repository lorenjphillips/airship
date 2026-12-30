import Foundation

typealias CacheReader = @Sendable (URL) -> Data?

@MainActor final class StartupCache {
    var launched = false
    var feedStarted = false
    var restoration: Task<Void, Never>?
    var cachedHosts: Set<String> = []
    private(set) var scope: Set<String>?
    private var beats: Set<String> = []

    static func read<Value: Sendable>(
        _ load: @escaping @Sendable () -> Value,
        install: @escaping @MainActor (Value) -> Void
    ) -> Task<Void, Never> {
        let work = Task.detached(priority: .userInitiated) { load() }
        return Task {
            let result = await withTaskCancellationHandler {
                await work.value
            } onCancel: {
                work.cancel()
            }
            if !Task.isCancelled { install(result) }
        }
    }

    func noteBeat(_ host: String) {
        if restoration != nil { beats.insert(host) }
    }

    func restrict(to ids: Set<String>) {
        cachedHosts.formIntersection(ids)
        if restoration != nil { scope = scope?.intersection(ids) ?? ids }
    }

    func eligible(_ host: String) -> Bool {
        !beats.contains(host) && (scope?.contains(host) ?? true)
    }

    func finish() {
        restoration = nil
        scope = nil
        beats.removeAll()
    }
}

extension AirshipStore {
    func restoreSnapshot(read: @escaping CacheReader) {
        guard snapshots.enabled else { return }
        startup.restoration = StartupCache.read({ [snapshots] in snapshots.load(read: read) }) { [weak self] cached in
            guard let self else { return }
            defer { self.startup.finish() }
            guard active, !cached.inventory.isEmpty else { return }
            let useInventory = startup.scope == nil && inventory.isEmpty
            let current = byID(useInventory ? cached.inventory : inventory)
            var restored: [String: HostSnapshot] = [:]
            for prior in cached.inventory {
                guard let id = prior.id, let host = current[id], startup.eligible(id), frames[id] == nil,
                      host.isLocal == prior.isLocal, host.ssh == prior.ssh, let saved = cached.hosts[id] else { continue }
                restored[id] = saved
            }
            if !restored.isEmpty {
                startup.cachedHosts = Set(restored.keys)
                frames.insertCached(restored)
                lastSeen.merge(restored.mapValues { Date(timeIntervalSince1970: $0.saved) }) { current, _ in current }
            }
            if useInventory {
                localHost = localHost ?? cached.inventory.first(where: \.isLocal)?.id
                inventory = cached.inventory
            } else if !restored.isEmpty {
                rebuildRows()
            }
        }
    }

    func settleRestoration() async {
        await startup.restoration?.value
        await launchCatalog.settleRestoration()
    }

    func cancelRestoration() {
        startup.restoration?.cancel()
        startup.finish()
        launchCatalog.cancelRestoration()
    }

    private func byID(_ hosts: [InventoryHost]) -> [String: InventoryHost] {
        Dictionary(hosts.compactMap { host in host.id.map { ($0, host) } }, uniquingKeysWith: { first, _ in first })
    }

    func reconcileCache(with hosts: [InventoryHost]) -> Set<String> {
        let current = byID(hosts)
        let ids = Set(current.keys)
        var removed = Set(inventory.compactMap(\.id)).subtracting(ids)
        for prior in inventory {
            guard let id = prior.id, startup.cachedHosts.contains(id), let host = current[id] else { continue }
            if prior.isLocal != host.isLocal || prior.ssh != host.ssh { removed.insert(id) }
        }
        let eligible = ids.subtracting(removed)
        startup.restrict(to: eligible)
        launchCatalog.restrictCache(to: eligible)
        return removed
    }

    func noteFeedStart() {
        if startup.feedStarted { cancelRestoration() }
        startup.feedStarted = true
    }
}
