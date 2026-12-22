import Foundation
import Observation

@MainActor @Observable
public final class MobileStore {
    public private(set) var phase = ConnectionPhase.disconnected
    public private(set) var isEstablished = false
    private let devicePreferences: PhonePreferences
    public private(set) var preferences: PhonePreferences
    public private(set) var isDemo = false
    public private(set) var isForeground = true
    public private(set) var hasSavedConnection = false
    public var originLabel: String { isDemo ? "Demo" : connection?.origin.host ?? "" }
    public private(set) var generation = UUID()
    public private(set) var directory = SessionDirectory()
    public var tab = MobileTab.sessions
    public internal(set) var pendingRoute: MobileRoute?
    public internal(set) var alerts = ForegroundAlerts()
    @ObservationIgnored var alertClock: () -> TimeInterval = { Date().timeIntervalSince1970 }
    public var hosts: [HostStatus] { directory.hosts }
    public var needsCount: Int { decisions.count + directory.blocked.count }
    public private(set) var decisions: [Decision] = []
    public private(set) var lastUpdated: Date?
    public private(set) var isRefreshing = false
    public private(set) var connectionError: MobileError?
    public private(set) var statusError: MobileError?
    public private(set) var inboxError: MobileError?
    public private(set) var inboxHostErrors: [String: MobileError] = [:]
    public private(set) var notices: [String] = []
    public private(set) var outputs: [UnitReference: PeekData] = [:]
    private var cachedOutputErrors: [UnitReference: MobileError] = [:]
    private var refusedOutput: UnitReference?
    public var outputErrors: [UnitReference: MobileError] {
        guard let target = refusedOutput else { return cachedOutputErrors }
        var errors = cachedOutputErrors
        if phase != .online || host(target.host)?.acceptsWrites != true {
            errors[target] = MobileError(.offline, "Output unavailable", hint: "Refresh after the host reconnects.")
        } else if reads.isFull {
            errors[target] = MobileError(.server, "Other reads are in progress. Refresh again shortly.")
        }
        return errors
    }
    public var loadingOutputs: Set<UnitReference> { reads.loadingOutputs }
    public internal(set) var startReview: StartReview?
    public internal(set) var startedThread: UnitReference?
    var startAttempt: StartReview?
    var startReceipt: UnitStatus?
    public internal(set) var threadDraft = NewThreadDraft()
    public var laneDraft = LaneDraft()
    public internal(set) var laneReview: LaneReview?
    public internal(set) var launchedLane: UnitReference?
    var laneReceipt: (LaneReview, UnitStatus)?
    public internal(set) var folders = FolderBrowser()
    let transcripts: TranscriptReader
    @ObservationIgnored private(set) var prefersTimeline = false
    @ObservationIgnored private var leaveSelection: (@MainActor () -> Void)?
    public private(set) var capabilities: Set<MobileCapability> = []
    var commandIndex: CommandIndex?
    public internal(set) var interruptReview: InterruptReview?
    public internal(set) var search = MessageSearch()
    var historyPage: HistoryPage?
    var resumeReview: (review: ResumeReview, invalidated: Bool)?
    var pendingResume: (review: ResumeReview, target: UnitReference?)?
    var mutationRefreshPending = false
    public internal(set) var contextReview: ContextReview?
    var sessionReview: SessionReview?
    var stoppedSession: SessionReview?
    public internal(set) var lastSessionChange: UnitReference?
    private var staleOutputs: Set<UnitReference> = []
    public private(set) var writeStates: [WriteKey: WriteState] = [:]
    public private(set) var drafts: [WriteKey: String] = [:]
    private(set) var takeover: ConversationReference?
    public private(set) var isWriting = false
    public private(set) var demoOffline = false

    @ObservationIgnored private let credentials: any CredentialStore
    @ObservationIgnored private let transportFactory: @Sendable () -> any HTTPTransport
    @ObservationIgnored private let automaticallyPoll: Bool
    private var connection: Connection?
    @ObservationIgnored private(set) var client: MobileClient?
    @ObservationIgnored private var demoTransport: DemoTransport?
    @ObservationIgnored private var polling: Task<Void, Never>?
    private(set) var selectedUnit: UnitReference?
    private(set) var selectedOutputOwner: UUID?
    public internal(set) var dialog: DialogReview?
    public internal(set) var settings: LiveSettings?
    public private(set) var reports: [String: UsageReport] = [:]
    @ObservationIgnored private var recentReports: [String] = []
    typealias Reads = MobileReads
    let reads = Reads()
    @ObservationIgnored private var recentOutputs: [UnitReference] = []
    @ObservationIgnored private var acknowledgedAnswers: Set<DecisionReference> = []

    public init(credentials: any CredentialStore, automaticallyPoll: Bool = true,
                preferences: PhonePreferences = PhonePreferences(),
                transportFactory: @escaping @Sendable () -> any HTTPTransport = { HTTPSession() }) {
        transcripts = TranscriptReader(reads: reads)
        devicePreferences = preferences
        self.preferences = preferences
        self.credentials = credentials
        self.automaticallyPoll = automaticallyPoll
        self.transportFactory = transportFactory
    }

    func redactDiagnostic(_ text: String) -> String { connection?.redacting(text) ?? text }

    public func restore() async {
        guard !isEstablished, phase != .connecting, !isDemo, isForeground else { return }
        do {
            guard let saved = try credentials.load() else { hasSavedConnection = false; connectionError = nil; return }
            hasSavedConnection = true
            await connect(saved, save: false)
        } catch {
            hasSavedConnection = true
            connectionError = error as? MobileError ?? MobileError(.credentials, "Saved connection unavailable")
        }
    }

    public func connect(serverURL: String, token: String) async {
        guard !isDemo else { return }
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
        preferences = PhonePreferences(stored: devicePreferences.appearance.rawValue) { _ in }
        isDemo = true
        demoOffline = false
        guard let next = try? Connection(serverURL: "https://demo.invalid", token: "demo-only") else {
            connectionError = MobileError(.invalidInput, "The demo connection could not be created.")
            return
        }
        connection = next
        isEstablished = true
        client = MobileClient(connection: next, transport: demo)
        phase = .connecting
        await refresh()
        startPolling()
    }

    public func disconnect() {
        let forget = !isDemo && isEstablished
        retire()
        clearSnapshot()
        connection = nil
        demoTransport = nil
        preferences = devicePreferences
        isEstablished = false
        isDemo = false
        demoOffline = false
        phase = .disconnected
        connectionError = nil
        if forget { forgetSavedConnection() }
    }

    public func forgetSavedConnection() {
        guard phase == .disconnected, hasSavedConnection else { return }
        do { try credentials.remove(); hasSavedConnection = false; connectionError = nil }
        catch { connectionError = error as? MobileError ?? MobileError(.credentials, "Couldn’t forget the saved connection") }
    }

    public func setForeground(_ foreground: Bool) {
        guard isForeground != foreground else { return }
        isForeground = foreground
        alerts.pause()
        pendingRoute = nil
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
        repeat {
            let checkingMutation = mutationRefreshPending
            let snapshot = await Self.snapshot(client)
            guard generation == ticket, !Task.isCancelled, isForeground else { return }
            if checkingMutation { mutationRefreshPending = false }
            if !mutationRefreshPending { apply(snapshot) }
        } while mutationRefreshPending
        reconcileDialog()
        _ = refreshSelection(scheduled: true)
    }

    public func refreshReport(_ id: String) async {
        guard isEstablished, isForeground, !Task.isCancelled, let client, validHost(id),
              phase == .online, host(id)?.acceptsWrites == true else { return }
        let parts = ReportPart.allCases.filter { capabilities.contains($0.feature) }
        guard !parts.isEmpty else { return }
        let current = generation
        let ticket = reads.start(host: id, kind: .report, request: .report(id)) { [weak self] in
            for part in parts {
                guard !Task.isCancelled else { return }
                let result = try? await client.request(.report(part, host: id))
                guard let self, !Task.isCancelled, self.generation == current,
                      self.availability(of: part.feature, on: id) == .available else { return }
                self.recentReports.removeAll { $0 == id }
                self.recentReports.append(id)
                if self.recentReports.count > 4 { self.reports[self.recentReports.removeFirst()] = nil }
                self.reports[id, default: UsageReport()].update(part, result)
            }
        }
        if let ticket { await reads.wait(for: ticket) }
    }

    private func invalidateReports() {
        for id in reports.keys { reports[id]?.invalidate() }
    }

    public func outputAvailability(_ target: UnitReference) -> Availability {
        guard unit(target) != nil else { return .unsupported }
        guard phase == .online, host(target.host)?.acceptsWrites == true else { return .stale }
        if loadingOutputs.contains(target) { return .loading }
        if staleOutputs.contains(target) || outputErrors[target] != nil { return .stale }
        return outputs[target] == nil ? .idle : .available
    }

    public func selectUnit(_ target: UnitReference, owner: UUID, timeline: Bool = true) async {
        if let ticket = beginSelection(target, owner: owner, timeline: timeline) { await reads.wait(for: ticket) }
    }

    func beginSelection(_ target: UnitReference, owner: UUID, timeline: Bool,
                        leaving: (@MainActor () -> Void)? = nil) -> Reads.Ticket? {
        guard isEstablished, isForeground, !Task.isCancelled else { return nil }
        if selectedOutputOwner != owner { leaveSelection?() }
        leaveSelection = leaving
        if let old = selectedUnit, old != target || prefersTimeline != timeline { cancelOutput(old) }
        if let takeover, takeover.target != target { self.takeover = nil }
        prefersTimeline = timeline
        if selectedOutputOwner != owner || selectedUnit != target { invalidateComposer(reset: true) }
        selectedUnit = target
        selectedOutputOwner = owner
        return refreshSelection(scheduled: false)
    }
    public func unselectUnit(_ target: UnitReference, owner: UUID) {
        if selectedUnit == target, selectedOutputOwner == owner {
            takeover = nil
            leaveSelection = nil
            transcripts.activate(nil)
            invalidateComposer(reset: true)
            selectedUnit = nil
            selectedOutputOwner = nil
            cancelOutput(target)
        }
    }

    func requestOutput(_ target: UnitReference, scheduled: Bool = false) -> Reads.Ticket? {
        guard isEstablished, isForeground, !Task.isCancelled, unit(target)?.isCommand == false else { return nil }
        guard phase == .online, let client, host(target.host)?.acceptsWrites == true else {
            if !scheduled { refusedOutput = target }
            return nil
        }
        let current = generation
        let ticket = reads.start(host: target.host, kind: .peek, request: .peek(target), scheduled: scheduled) { [weak self] in
            let result = await Self.capture { try await client.peek(target) }
            guard let self, !Task.isCancelled, self.generation == current, self.unit(target) != nil else { return }
            self.refusedOutput = nil
            self.retainOutput(target)
            switch result {
            case .success(let output):
                self.outputs[target] = output.value
                self.staleOutputs.remove(target)
                self.cachedOutputErrors[target] = output.partial.map {
                    MobileError(.server, $0.message ?? "Output is incomplete", hint: $0.hint, code: $0.code)
                }
            case .failure(let error):
                self.cachedOutputErrors[target] = error
            }
        }
        guard let ticket else {
            if !scheduled { refusedOutput = target }
            return nil
        }
        if refusedOutput == target { refusedOutput = nil }
        return ticket
    }

    private func retainOutput(_ target: UnitReference) {
        recentOutputs.removeAll { $0 == target }
        recentOutputs.append(target)
        if recentOutputs.count > 8 {
            let oldest = recentOutputs.removeFirst()
            outputs[oldest] = nil
            cachedOutputErrors[oldest] = nil
            staleOutputs.remove(oldest)
        }
    }

    public func setDraft(_ text: String, for key: WriteKey) {
        guard isEstablished else { return }
        if case .send = key, !Self.validDraft(text) { return }
        drafts[key] = text.isEmpty ? nil : text
    }

    public func takeOver(_ conversation: ConversationReference) {
        guard canTakeOver(conversation) else { return }
        takeover = conversation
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

    func reportChange(_ key: WriteKey, _ message: String) {
        guard writeStates[key] != .sending, writeStates[key]?.isUncertain != true else { return }
        writeStates[key] = .failed(MobileError(.invalidInput, message))
    }

    func write(_ key: WriteKey, text: String? = nil, operation: (MobileClient) async throws -> String) async -> Bool {
        guard maySubmit(key), let client else { return false }
        let ticket = generation
        writeStates[key] = .sending
        isWriting = true
        defer { if generation == ticket { isWriting = false } }
        do {
            let message = try await operation(client)
            guard generation == ticket else { return false }
            guard !Task.isCancelled else { writeStates[key] = key.unconfirmed(); return false }
            writeStates[key] = .succeeded(message)
            if let text, draft(for: key).utf8.elementsEqual(text.utf8) { drafts[key] = nil }
            return true
        } catch {
            guard generation == ticket else { return false }
            let issue = error as? MobileError ?? .uncertain
            writeStates[key] = issue.isUncertain ? key.unconfirmed(issue) : .failed(issue)
            return false
        }
    }

    func finishStart(confirmed: Bool) {
        writeStates[.start] = confirmed ? nil : WriteKey.start.unconfirmed()
    }

    private func retire() {
        laneReview = nil
        launchedLane = nil
        if laneReceipt != nil { writeStates[.lane] = WriteKey.lane.unconfirmed() }
        laneReceipt = nil
        resetHistory()
        sessionReview = nil
        stoppedSession = nil
        settings = nil
        dismissDialog()
        retireStart()
        takeover = nil
        invalidateComposer(reset: true)
        generation = UUID()
        polling?.cancel()
        polling = nil
        client?.cancel()
        client = nil
        isRefreshing = false
        mutationRefreshPending = false
        transcripts.interrupt()
        reads.cancelAll(in: directory)
        invalidateReports()
        staleOutputs = Set(outputs.keys)
        for (key, value) in writeStates where value == .sending { writeStates[key] = key.unconfirmed() }
        isWriting = false
    }

    private func clearSnapshot() {
        alerts = ForegroundAlerts()
        tab = .sessions
        pendingRoute = nil
        laneDraft = LaneDraft()
        startAttempt = nil
        threadDraft = NewThreadDraft()
        folders = FolderBrowser()
        transcripts.clear()
        prefersTimeline = false
        directory = SessionDirectory()
        reads.sync(directory, client: nil)
        decisions = []
        lastUpdated = nil
        statusError = nil
        inboxError = nil
        inboxHostErrors = [:]
        notices = []
        capabilities = []
        reports = [:]
        recentReports = []
        recentOutputs = []
        staleOutputs = []
        outputs = [:]
        cachedOutputErrors = [:]
        refusedOutput = nil
        lastSessionChange = nil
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

    private func apply(_ snapshot: Snapshot) {
        notices = []
        refusedOutput = nil
        switch snapshot.status {
        case .success(let result):
            if reportFeatures != result.capabilities.intersection([.usage, .providers]) {
                reports = [:]
                recentReports = []
                for case .report(let id) in reads.loading { reads.cancel(host: id, kind: .report, request: .report(id)) }
            }
            capabilities = result.capabilities
            let incoming = result.value.hosts ?? []
            let failures = result.partial?.details?.hosts
            var updated = incoming.map { row in
                var host = row
                if let id = host.id, host.error == nil { host.error = failures?[id] }
                return host.retaining(hosts.first { $0.id == host.id })
            }
            if let failures, !failures.isEmpty {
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
            if updated != hosts {
                let next = SessionDirectory(updated)
                if let target = takeover?.target, unit(target)?.session_id != next.unit(target)?.session_id ||
                    unit(target)?.started != next.unit(target)?.started {
                    takeover = nil
                }
                directory = next
            }
            if let takeover, host(takeover.target.host)?.acceptsWrites != true ||
                unit(takeover.target)?.programmatic != true || liveComposerMode(for: takeover) != .editable {
                self.takeover = nil
            }
            invalidateChangedSettings()
            writeStates = writeStates.filter { retainWrite($0.key, $0.value) }
            for case .report(let id) in reads.loading where host(id)?.acceptsWrites != true {
                reads.cancel(host: id, kind: .report, request: .report(id))
            }
            for id in reports.keys where host(id)?.acceptsWrites != true { reports[id]?.invalidate() }
            for target in loadingOutputs where unit(target) == nil || host(target.host)?.acceptsWrites != true {
                cancelOutput(target)
            }
            for target in outputs.keys where unit(target) == nil || host(target.host)?.acceptsWrites != true {
                staleOutputs.insert(target)
            }
            phase = .online
            statusError = nil
            lastUpdated = Date()
            notices += result.warnings.compactMap(\.message)
            if let partial = result.partial { notices.append(partial.message ?? "Some hosts are unavailable.") }
        case .failure(let issue):
            transcripts.interrupt()
            reads.cancelAll(in: directory)
            invalidateReports()
            staleOutputs = Set(outputs.keys)
            takeover = nil
            settings = nil
            phase = .offline
            statusError = issue
        }
        invalidateComposer()
        reconcileHistory()
        reconcileSessionReview()
        reads.sync(directory, client: availability(of: .launchRead) == .available ? client : nil, features: capabilities)
        reconcileFolders()
        if let pending = laneReceipt {
            laneReceipt = nil
            if let target = verifiedLane(pending.0, receipt: pending.1) {
                launchedLane = target
                laneDraft = LaneDraft()
                writeStates[.lane] = nil
            } else { writeStates[.lane] = WriteKey.lane.unconfirmed() }
        }
        reconcileStart()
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
                    let retained = decisions.filter { inboxHostErrors[$0.host ?? ""] != nil }
                    let cached = Set(retained.compactMap(\.reference))
                    next.removeAll { $0.reference.map(cached.contains) == true }
                    next += retained
                } else {
                    inboxError = MobileError(.server, partial.message ?? "Inbox is incomplete. Refresh before answering.")
                    let received = Set(next.compactMap(\.reference))
                    next += decisions.filter { $0.reference.map { !received.contains($0) } ?? true }
                }
            }
            decisions = next.filter { decision in
                decision.deliveryUnknown || (decision.reference.map { !acknowledgedAnswers.contains($0) } ?? true)
            }
            notices += result.warnings.compactMap(\.message)
            if let partial = result.partial { notices.append(partial.message ?? "Some decisions are unavailable.") }
        case .failure(let issue):
            inboxError = issue
        }
        projectAlerts()
    }
}
