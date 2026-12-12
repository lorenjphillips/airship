import Foundation
import Observation

@MainActor @Observable
final class MobileReads {
    enum CatalogRead: Hashable {
        case framework, options, projects, accounts(String)

        var priority: (Int, String) {
            switch self {
            case .accounts(let host): (0, host)
            case .framework, .projects: (1, "")
            case .options: (2, "")
            }
        }
    }
    enum Request: Hashable {
        case inspection(UUID), search
        case commands(CommandScope), folders(host: String, prefix: String), peek(UnitReference), history(String), report(String), transcript(UnitReference),
             dialog(UnitReference), settings(ConversationReference), catalog(CatalogRead)
    }
    enum Kind: Hashable { case inspection, search, commands, folders, peek, history, report, transcript, dialog, settings, catalog(CatalogRead) }
    typealias Ticket = ReadCoordinator<Kind, Request>.Ticket

    private let coordinator = ReadCoordinator<Kind, Request>()
    @ObservationIgnored private var client: MobileClient?
    private var pending: [CatalogRead] = []
    private(set) var launchCatalog = LaunchCatalog()

    init() {
        coordinator.didFinish = { [weak self] in self?.schedule() }
    }

    var loading: Set<Request> { coordinator.loading }
    var isFull: Bool { coordinator.isFull && loadingCatalog.isEmpty }
    var warmingCatalog: Bool { !pending.isEmpty || !loadingCatalog.isEmpty }
    var loadingOutputs: Set<UnitReference> {
        Set(coordinator.loading.compactMap { if case .peek(let target) = $0 { return target }; return nil })
    }
    private var loadingCatalog: [CatalogRead] {
        coordinator.loading.compactMap { if case .catalog(let read) = $0 { return read }; return nil }
    }

    func start(host: String, kind: Kind, request: Request, scheduled: Bool = false,
               operation: @escaping @MainActor () async -> Void) -> Ticket? {
        let ticket = coordinator.start(host: host, kind: kind, request: request,
                                       scheduled: scheduled, operation: operation)
        guard ticket == nil, !scheduled,
              let read = loadingCatalog.min(by: { $0.priority < $1.priority }) else { return ticket }
        coordinator.cancel(host: "", kind: .catalog(read), request: .catalog(read))
        pending.insert(read, at: 0)
        return coordinator.start(host: host, kind: kind, request: request, operation: operation)
    }

    func cancel(host: String, kind: Kind, request: Request) {
        coordinator.cancel(host: host, kind: kind, request: request)
        schedule()
    }

    func wait(for ticket: Ticket) async {
        await coordinator.wait(for: ticket)
        schedule()
    }

    func cancelAll(in directory: SessionDirectory) {
        coordinator.cancelAll()
        sync(directory, client: nil)
    }

    func sync(_ directory: SessionDirectory, client: MobileClient?, features: Set<MobileCapability> = []) {
        self.client = client
        var next = launchCatalog
        let groups = client == nil ? [] : features.intersection([.frameworkRead, .providers])
        let changed = next.features != groups
        guard next.sync(directory, enabled: client != nil) || changed else { return }
        if changed {
            if next.features.contains(.frameworkRead) != groups.contains(.frameworkRead) {
                next.framework = nil
            }
            next.features = groups
        }
        let membershipChanged = changed || next.active != launchCatalog.active
        launchCatalog = next
        guard membershipChanged else { return }
        pending = []
        for read in loadingCatalog {
            coordinator.cancel(host: "", kind: .catalog(read), request: .catalog(read))
        }
        warmLaunchCatalog()
    }

    func warmLaunchCatalog() {
        guard !warmingCatalog, !launchCatalog.active.isEmpty else { return }
        pending = [.options, .projects]
        if launchCatalog.features.contains(.frameworkRead) { pending.append(.framework) }
        pending += launchCatalog.active.sorted().map(CatalogRead.accounts)
        schedule()
    }

    private func schedule() {
        guard let client else { return }
        while !coordinator.isFull, let read = pending.first {
            pending.removeFirst()
            _ = coordinator.start(host: "", kind: .catalog(read), request: .catalog(read), scheduled: true) { [weak self] in
                switch read {
                case .framework:
                    let roles = try? await client.request(.roles)
                    guard !Task.isCancelled else { return }
                    let tiers = try? await client.request(.tiers)
                    if !Task.isCancelled { self?.launchCatalog.framework = LaunchFramework(roles, tiers) }
                case .options:
                    let result = try? await client.request(.launchOptions)
                    if !Task.isCancelled { self?.launchCatalog.merge(result) }
                case .projects:
                    let result = try? await client.request(.projects)
                    if !Task.isCancelled { self?.launchCatalog.merge(result) }
                case .accounts(let host):
                    let result = try? await client.request(.accounts(on: host))
                    guard !Task.isCancelled else { return }
                    var providers: ReadResult<ReportData>?
                    if self?.launchCatalog.features.contains(.providers) == true {
                        providers = try? await client.request(.report(.providers, host: host))
                    }
                    if !Task.isCancelled { self?.launchCatalog.merge(result, on: host, providers: providers) }
                }
            }
        }
    }
}

extension MobileStore {
    public var launchCatalog: LaunchCatalog { reads.launchCatalog }
    public var warmingCatalog: Bool { reads.warmingCatalog }

    public func warmLaunchCatalog() { reads.warmLaunchCatalog() }
}

extension MobileStore {
    struct Snapshot: Sendable {
        let status: Result<ReadResult<StatusData>, MobileError>
        let decisions: Result<ReadResult<DecisionsData>, MobileError>
    }

    nonisolated static func capture<T: Sendable>(_ operation: @Sendable () async throws -> T) async -> Result<T, MobileError> {
        do { return .success(try await operation()) }
        catch { return .failure(error as? MobileError ?? MobileError(.offline, "Server unavailable")) }
    }

    nonisolated static func snapshot(_ client: MobileClient) async -> Snapshot {
        async let status = capture { try await client.status() }
        async let decisions = capture { try await client.decisions() }
        return await Snapshot(status: status, decisions: decisions)
    }
}
