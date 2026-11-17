import Foundation

@MainActor final class FileWatchBroker {
    static let shared = FileWatchBroker()
    private struct Lease {
        let paths: Set<String>
        let changed: (Set<String>) -> Void
        let priority: Bool
    }
    private var leases: [UUID: Lease] = [:]
    private var watcher: ExplorerWatcher?
    func lease(_ paths: Set<String>, priority: Bool = false, changed: @escaping (Set<String>) -> Void) -> UUID {
        let id = UUID()
        leases[id] = Lease(paths: paths, changed: changed, priority: priority)
        configure()
        return id
    }
    func release(_ id: UUID) { leases.removeValue(forKey: id); configure() }
    func unmonitored(_ id: UUID) -> Set<String> {
        let priority = Set(leases.values.filter(\.priority).flatMap(\.paths))
        let admitted = Set((priority.sorted() + Set(leases.values.flatMap(\.paths)).subtracting(priority).sorted()).prefix(128))
        return leases[id]?.paths.subtracting(admitted) ?? []
    }
    private func configure() {
        if watcher == nil {
            watcher = ExplorerWatcher(notifyAdded: false) { [weak self] paths in
                Task { @MainActor in
                    guard let self else { return }
                    for lease in self.leases.values {
                        let dirty = lease.paths.intersection(paths)
                        if !dirty.isEmpty { lease.changed(dirty) }
                    }
                }
            }
        }
        let priority = Set(leases.values.filter(\.priority).flatMap(\.paths))
        let paths = Set((priority.sorted() + Set(leases.values.flatMap(\.paths)).subtracting(priority).sorted()).prefix(128))
        watcher?.configure(paths, priority: priority)
    }
}
