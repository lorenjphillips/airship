import Foundation
import Observation

public enum ConnectionPhase: Equatable, Sendable {
    case disconnected, connecting, online, offline, paused
    public var label: String {
        switch self {
        case .disconnected: return "Disconnected"
        case .connecting: return "Connecting"
        case .online: return "Connected"
        case .offline: return "Offline"
        case .paused: return "Paused"
        }
    }
}

public enum WriteKey: Hashable, Sendable {
    case send(UnitReference), answer(DecisionReference)
}

public enum WriteState: Equatable, Sendable {
    case sending, succeeded(String), failed(MobileError), uncertain(MobileError)
    public var error: MobileError? {
        switch self { case .failed(let error), .uncertain(let error): return error; default: return nil }
    }
    public var isUncertain: Bool { if case .uncertain = self { return true }; return false }
}

@MainActor @Observable
public final class MobileStore {
    public private(set) var phase = ConnectionPhase.disconnected
    public private(set) var isEstablished = false
    public private(set) var isDemo = false
    public private(set) var isForeground = true
    public private(set) var hasSavedConnection = false
    public private(set) var originLabel = ""
    public private(set) var generation = UUID()
    public private(set) var hosts: [HostStatus] = []
    public private(set) var decisions: [Decision] = []
    public private(set) var lastUpdated: Date?
    public private(set) var isRefreshing = false
    public private(set) var connectionError: MobileError?
    public private(set) var statusError: MobileError?
    public private(set) var inboxError: MobileError?
    public private(set) var inboxHostErrors: [String: MobileError] = [:]
    public private(set) var notices: [String] = []
    public private(set) var outputs: [UnitReference: PeekData] = [:]
    public private(set) var outputErrors: [UnitReference: MobileError] = [:]
    public private(set) var loadingOutputs: Set<UnitReference> = []
    public private(set) var writeStates: [WriteKey: WriteState] = [:]
    public private(set) var drafts: [WriteKey: String] = [:]
    public private(set) var isWriting = false
    public private(set) var demoOffline = false

    @ObservationIgnored private let credentials: any CredentialStore
    @ObservationIgnored private let transportFactory: @Sendable () -> any HTTPTransport
    @ObservationIgnored private let automaticallyPoll: Bool
    @ObservationIgnored private var connection: Connection?
    @ObservationIgnored private var client: MobileClient?
    @ObservationIgnored private var demoTransport: DemoTransport?
    @ObservationIgnored private var polling: Task<Void, Never>?
    @ObservationIgnored private var selectedUnit: UnitReference?
    @ObservationIgnored private var selectedOutputOwner: UUID?
    @ObservationIgnored private var outputTickets: [UnitReference: UUID] = [:]
    @ObservationIgnored private var acknowledgedAnswers: Set<DecisionReference> = []

    public init(credentials: any CredentialStore, automaticallyPoll: Bool = true,
                transportFactory: @escaping @Sendable () -> any HTTPTransport = { HTTPSession() }) {
        self.credentials = credentials
        self.automaticallyPoll = automaticallyPoll
        self.transportFactory = transportFactory
    }

    public func restore() async {
        guard !isEstablished, phase != .connecting, !isDemo, isForeground else { return }
        do {
            guard let saved = try credentials.load() else { hasSavedConnection = false; return }
            hasSavedConnection = true
            await connect(saved, save: false)
        } catch {
            hasSavedConnection = true
            connectionError = error as? MobileError ?? MobileError(.credentials, "Saved connection unavailable")
        }
    }

    public func connect(serverURL: String, token: String) async {
        do { await connect(try Connection(serverURL: serverURL, token: token), save: true) }
        catch { connectionError = error as? MobileError ?? MobileError(.invalidInput, "Check the connection details.") }
    }

    private func connect(_ next: Connection, save: Bool) async {
        guard isForeground else { return }
        retire()
        clearSnapshot()
        isDemo = false
        demoTransport = nil
        isEstablished = false
        connectionError = nil
        connection = next
        originLabel = next.origin.host ?? "Server"
        phase = .connecting
        let active = MobileClient(connection: next, transport: transportFactory())
        client = active
        let ticket = generation
        let snapshot = await Self.snapshot(active)
        guard generation == ticket, isForeground else { return }
        guard !Task.isCancelled else {
            retire()
            connection = nil
            phase = .disconnected
            return
        }
        do {
            _ = try snapshot.status.get()
            if save { try credentials.save(next) }
            hasSavedConnection = true
            isEstablished = true
            apply(snapshot)
            startPolling()
        } catch {
            retire()
            connection = nil
            phase = .disconnected
            connectionError = error as? MobileError ?? MobileError(.credentials, "Couldn’t save the connection")
        }
    }

    public func startDemo() async {
        retire()
        clearSnapshot()
        connectionError = nil
        let demo = DemoTransport()
        demoTransport = demo
        isDemo = true
        demoOffline = false
        // This connection is memory-only and never reaches URLSession or the Keychain.
        guard let next = try? Connection(serverURL: "https://demo.invalid", token: "demo-only") else {
            connectionError = MobileError(.invalidInput, "The demo connection could not be created.")
            return
        }
        connection = next
        originLabel = "Demo"
        isEstablished = true
        client = MobileClient(connection: next, transport: demo)
        phase = .connecting
        await refresh()
        startPolling()
    }

    public func disconnect() {
        let forget = !isDemo
        retire()
        clearSnapshot()
        connection = nil
        demoTransport = nil
        selectedUnit = nil
        isEstablished = false
        isDemo = false
        demoOffline = false
        originLabel = ""
        phase = .disconnected
        connectionError = nil
        if forget {
            do { try credentials.remove(); hasSavedConnection = false }
            catch { connectionError = error as? MobileError ?? MobileError(.credentials, "Couldn’t forget the saved connection") }
        }
    }

    public func forgetSavedConnection() {
        do { try credentials.remove(); hasSavedConnection = false; connectionError = nil }
        catch { connectionError = error as? MobileError ?? MobileError(.credentials, "Couldn’t forget the saved connection") }
    }

    public func setForeground(_ foreground: Bool) {
        guard isForeground != foreground else { return }
        isForeground = foreground
        retire()
        guard let connection else { return }
        guard foreground else {
            if isEstablished { phase = .paused }
            else { self.connection = nil; phase = .disconnected }
            return
        }
        guard isEstablished else { return }
        client = MobileClient(connection: connection, transport: demoTransport ?? transportFactory())
        phase = .connecting
        startPolling(forceRefresh: true)
    }

    public func setDemoOffline(_ offline: Bool) async {
        guard isDemo, let demoTransport else { return }
        demoOffline = offline
        await demoTransport.setOffline(offline)
        await refresh()
    }

    public func refresh() async {
        guard isEstablished, isForeground, let client, !isRefreshing else { return }
        isRefreshing = true
        let ticket = generation
        defer { if generation == ticket { isRefreshing = false } }
        let snapshot = await Self.snapshot(client)
        guard generation == ticket, !Task.isCancelled, isForeground else { return }
        apply(snapshot)
        if let selectedUnit { await loadOutput(selectedUnit) }
    }

    public func selectUnit(_ target: UnitReference, owner: UUID) async {
        guard isEstablished, isForeground, !Task.isCancelled else { return }
        selectedUnit = target
        selectedOutputOwner = owner
        await loadOutput(target)
    }

    public func unselectUnit(_ target: UnitReference, owner: UUID) {
        if selectedUnit == target, selectedOutputOwner == owner {
            selectedUnit = nil
            selectedOutputOwner = nil
        }
    }

    public func loadOutput(_ target: UnitReference) async {
        guard isEstablished, isForeground, let client, !loadingOutputs.contains(target) else { return }
        let ticket = generation, outputTicket = UUID()
        outputTickets[target] = outputTicket
        loadingOutputs.insert(target)
        defer {
            if generation == ticket, outputTickets[target] == outputTicket {
                loadingOutputs.remove(target)
                outputTickets[target] = nil
            }
        }
        do {
            let output = try await client.peek(target)
            guard generation == ticket, outputTickets[target] == outputTicket, !Task.isCancelled else { return }
            outputs[target] = output.value
            outputErrors[target] = nil
        } catch {
            guard generation == ticket, outputTickets[target] == outputTicket, !Task.isCancelled else { return }
            outputErrors[target] = error as? MobileError ?? MobileError(.offline, "Output unavailable")
        }
    }

    public func host(_ id: String) -> HostStatus? { hosts.first { $0.id == id } }
    public func unit(_ target: UnitReference) -> UnitStatus? {
        host(target.host)?.units?.first { $0.reference(on: target.host) == target }
    }
    public func decision(_ target: DecisionReference) -> Decision? { decisions.first { $0.reference == target } }
    public func inboxIssue(on host: String) -> MobileError? { inboxError ?? inboxHostErrors[host] }

    public func draft(for key: WriteKey) -> String { drafts[key] ?? "" }
    public func setDraft(_ text: String, for key: WriteKey) {
        guard isEstablished else { return }
        drafts[key] = text.isEmpty ? nil : text
    }

    public func canSend(_ target: UnitReference) -> Bool {
        guard phase == .online, isForeground, host(target.host)?.acceptsWrites == true, let unit = unit(target) else { return false }
        return !["moving", "stopped", "done", "failed"].contains(unit.activity ?? "")
    }
    public func canAnswer(_ target: DecisionReference) -> Bool {
        phase == .online && isForeground && inboxIssue(on: target.host) == nil && host(target.host)?.acceptsWrites == true && decision(target)?.isOpen == true
    }
    public func maySubmit(_ key: WriteKey) -> Bool { !isWriting && writeStates[key]?.isUncertain != true }

    @discardableResult
    public func send(to target: UnitReference, text: String) async -> Bool {
        guard canSend(target) else { return false }
        return await write(.send(target), text: text) { client in
            let receipt = try await client.send(to: target, text: text)
            return receipt.result == "queued" ? "Queued" : receipt.result == "sent" ? "Sent" : "Received"
        }
    }

    @discardableResult
    public func answer(_ target: DecisionReference, text: String) async -> Bool {
        guard canAnswer(target) else { return false }
        let success = await write(.answer(target), text: text) { client in
            let receipt = try await client.answer(target, text: text)
            return receipt.delivery == "queued" ? "Answer queued" : "Answered"
        }
        if success {
            acknowledgedAnswers.insert(target)
            decisions.removeAll { $0.reference == target }
        }
        return success
    }

    public func acknowledgeUncertain(_ key: WriteKey) {
        guard writeStates[key]?.isUncertain == true else { return }
        writeStates[key] = nil
    }

    private func write(_ key: WriteKey, text: String, operation: (MobileClient) async throws -> String) async -> Bool {
        guard maySubmit(key), let client else { return false }
        let ticket = generation
        writeStates[key] = .sending
        isWriting = true
        defer { if generation == ticket { isWriting = false } }
        do {
            let message = try await operation(client)
            guard generation == ticket else { return false }
            guard !Task.isCancelled else { writeStates[key] = .uncertain(.uncertain); return false }
            writeStates[key] = .succeeded(message)
            // String equality folds canonically equivalent Unicode. Only clear the
            // exact UTF-8 bytes submitted, leaving edits made during this write alone.
            if draft(for: key).utf8.elementsEqual(text.utf8) { drafts[key] = nil }
            return true
        } catch {
            guard generation == ticket else { return false }
            let issue = error as? MobileError ?? .uncertain
            writeStates[key] = issue.isUncertain ? .uncertain(issue) : .failed(issue)
            return false
        }
    }

    private func retire() {
        generation = UUID()
        polling?.cancel()
        polling = nil
        client?.cancel()
        client = nil
        isRefreshing = false
        loadingOutputs = []
        outputTickets = [:]
        for (key, value) in writeStates where value == .sending { writeStates[key] = .uncertain(.uncertain) }
        isWriting = false
    }

    private func clearSnapshot() {
        hosts = []
        decisions = []
        lastUpdated = nil
        statusError = nil
        inboxError = nil
        inboxHostErrors = [:]
        notices = []
        outputs = [:]
        outputErrors = [:]
        writeStates = [:]
        drafts = [:]
        acknowledgedAnswers = []
        selectedUnit = nil
        selectedOutputOwner = nil
    }

    private func startPolling(forceRefresh: Bool = false) {
        guard isEstablished, isForeground, automaticallyPoll || forceRefresh else { return }
        polling?.cancel()
        polling = Task { [weak self] in
            if forceRefresh { await self?.refresh() }
            guard self?.automaticallyPoll == true else { return }
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(5)) } catch { return }
                guard !Task.isCancelled, self != nil else { return }
                await self?.refresh()
            }
        }
    }

    private struct Snapshot: Sendable {
        let status: Result<ReadResult<StatusData>, MobileError>
        let decisions: Result<ReadResult<DecisionsData>, MobileError>
    }

    nonisolated private static func capture<T: Sendable>(_ operation: @Sendable () async throws -> T) async -> Result<T, MobileError> {
        do { return .success(try await operation()) }
        catch { return .failure(error as? MobileError ?? MobileError(.offline, "Server unavailable")) }
    }

    nonisolated private static func snapshot(_ client: MobileClient) async -> Snapshot {
        async let status = capture { try await client.status() }
        async let decisions = capture { try await client.decisions() }
        return await Snapshot(status: status, decisions: decisions)
    }

    private func apply(_ snapshot: Snapshot) {
        notices = []
        switch snapshot.status {
        case .success(let result):
            let incoming = result.value.hosts ?? []
            var updated = incoming.map { host in host.retaining(hosts.first { $0.id == host.id }) }
            if let failures = result.partial?.details?.hosts {
                let received = Set(incoming.compactMap(\.id))
                for (id, error) in failures where !received.contains(id) {
                    var retained = hosts.first { $0.id == id } ?? HostStatus()
                    retained.id = id
                    retained.error = error
                    retained.reachable = error.kind != "unreachable"
                    updated.append(retained)
                }
            } else if result.partial != nil {
                let received = Set(incoming.compactMap(\.id))
                for host in hosts where !received.contains(host.id ?? "") {
                    var retained = host
                    retained.reachable = false
                    updated.append(retained)
                }
            }
            hosts = updated
            phase = .online
            statusError = nil
            lastUpdated = Date()
            notices += result.warnings.compactMap(\.message)
            if let partial = result.partial { notices.append(partial.message ?? "Some hosts are unavailable.") }
        case .failure(let issue):
            phase = .offline
            statusError = issue
        }
        switch snapshot.decisions {
        case .success(let result):
            var next = result.value.decisions ?? []
            inboxHostErrors = [:]
            inboxError = nil
            if let partial = result.partial {
                if let failures = partial.details?.hosts, !failures.isEmpty {
                    inboxHostErrors = failures.mapValues {
                        MobileError(.server, $0.message ?? "Host inbox unavailable", hint: $0.hint, code: $0.code)
                    }
                    next += decisions.filter { inboxHostErrors[$0.host ?? ""] != nil }
                } else {
                    // Without failed-host identities no absence is authoritative.
                    inboxError = MobileError(.server, partial.message ?? "Inbox is incomplete. Refresh before answering.")
                    let received = Set(next.compactMap(\.reference))
                    next += decisions.filter { $0.reference.map { !received.contains($0) } ?? true }
                }
            }
            // An older GET can complete after a successful answer. IDs are unique:
            // ignore stale open rows for acknowledged answers. A later uncertain
            // delivery must remain visible even after a queued receipt.
            decisions = next.filter { decision in
                decision.status == "delivery_unknown" || (decision.reference.map { !acknowledgedAnswers.contains($0) } ?? true)
            }
            notices += result.warnings.compactMap(\.message)
            if let partial = result.partial { notices.append(partial.message ?? "Some decisions are unavailable.") }
        case .failure(let issue):
            inboxError = issue
        }
    }
}
