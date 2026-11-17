import Foundation

@MainActor final class FileWatchBroker {
    static let shared = FileWatchBroker()
    private struct Lease {
        let paths: Set<String>
        let changed: () -> Void
        let priority: Bool
    }
    private var leases: [UUID: Lease] = [:]
    private var watcher: ExplorerWatcher?
    private var watched: Set<String> = []
    func lease(_ paths: Set<String>, priority: Bool = false, changed: @escaping () -> Void) -> UUID {
        let id = UUID()
        leases[id] = Lease(paths: Set(paths.prefix(128)), changed: changed, priority: priority)
        configure()
        return id
    }
    func release(_ id: UUID) { leases.removeValue(forKey: id); configure() }
    private func configure() {
        if watcher == nil {
            watcher = ExplorerWatcher(notifyAdded: false) { [weak self] paths in
                Task { @MainActor in
                    guard let self else { return }
                    let callbacks = self.leases.values.filter { !$0.paths.isDisjoint(with: paths) }.map(\.changed)
                    for callback in callbacks { callback() }
                }
            }
        }
        let priority = Set(leases.values.filter(\.priority).flatMap(\.paths))
        let paths = Set((priority.sorted() + Set(leases.values.flatMap(\.paths)).subtracting(priority).sorted()).prefix(256))
        watched = paths; watcher?.configure(paths, priority: priority)
    }
}
