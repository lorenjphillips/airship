import Foundation

@MainActor final class FrameworkReads {
    private var identities: [String: String] = [:]
    private var loaded = false
    private var task: Task<Envelope, Never>?
    private var followUp = false
    private var reportFailure = false

    func reset() {
        task?.cancel()
        task = nil
        identities.removeAll()
        loaded = false
        followUp = false
        reportFailure = false
    }

    func forget(_ host: String) { identities[host] = nil }

    func observe(_ identity: String, host: String, store: AirshipStore) {
        let previous = identities.updateValue(identity, forKey: host)
        guard previous != identity else { return }
        if previous == nil {
            guard task == nil else { return }
            if loaded {
                guard host == store.localHost, let local = store.framework.identity, local != identity else { return }
            }
        }
        request(store, refresh: true, report: true)
    }

    @discardableResult func request(_ store: AirshipStore, refresh: Bool, report: Bool) -> Task<Envelope, Never> {
        reportFailure = reportFailure || report
        if let task {
            followUp = followUp || refresh
            return task
        }
        let id = store.launchID
        let args = ["framework", "describe"]
        let read = Task<Envelope, Never> {
            guard id == store.launchID, !Task.isCancelled else { return .local("cancelled", "Read cancelled") }
            var result: Envelope
            repeat {
                followUp = false
                result = await store.cli.run(args)
                guard id == store.launchID, !Task.isCancelled else { return result }
            } while followUp
            task = nil
            loaded = result.succeeded
            if loaded { store.framework = result.data(as: FrameworkDescribe.self) ?? FrameworkDescribe() }
            else if reportFailure { store.show(result, args: args) }
            reportFailure = false
            return result
        }
        task = read
        return read
    }
}

extension AirshipStore {
    @discardableResult func reloadFramework(report: Bool = true) async -> Envelope {
        await frameworkReads.request(self, refresh: true, report: report).value
    }
}
