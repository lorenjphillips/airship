import Foundation

public struct StartReview: Identifiable, Sendable {
    public let id = UUID()
    public let folder: LaunchFolder
    public let hostLabel, summary, hints: String
    public let permissions: Permissions
    public let prompt: String?
    public let worktree: Bool
    public var name: String { "thread-" + requestID }
    let requestID: String
    let body: Data
    fileprivate let generation: UUID
    fileprivate let role: String
    fileprivate let expires = ContinuousClock.now + .seconds(300)

    fileprivate func matches(_ unit: UnitStatus) -> Bool {
        unit.host == folder.host && unit.name == name && unit.role == role &&
            unit.process_kind == "session" && unit.permissions?.mode == permissions.mode &&
            unit.unit_id?.range(of: "^u-[0-9a-f]{32}\\z", options: .regularExpression) != nil &&
            unit.launch_id?.range(of: "^[0-9a-f]{32}\\z", options: .regularExpression) != nil &&
            unit.reference(on: folder.host) != nil
    }
}

extension MobileStore {
    public var startingThread: Bool { writeStates[.start] == .sending || startReceipt != nil }

    public var startInspection: String? {
        guard let attempt = startAttempt, writeStates[.start]?.isUncertain == true else { return nil }
        let hostID = attempt.folder.host
        let address = hostID + ":" + attempt.name
        guard !mutationRefreshPending, phase == .online, let machine = host(hostID),
              machine.acceptsWrites, (machine.stale_s ?? 0) == 0, machine.units != nil else {
            return "Refresh status to check " + address
        }
        if directory.session(named: attempt.name, on: hostID) != nil {
            return "Status lists \(address). Inspect it in Sessions."
        }
        return "Status doesn’t show \(address) yet. It may still start."
    }

    private func proposal(_ requestID: String) throws -> StartReview {
        guard let selection = threadSelection else { throw MobileError(.invalidInput, "Choose a host.") }
        let folder = selection.folder
        let hostID = folder.host
        guard validHost(hostID), availability(of: .start, on: hostID) == .available,
              availability(of: .launchRead, on: hostID) == .available else {
            throw MobileError(.invalidInput, "Starting requires an online host with start and launch-read enabled.")
        }
        guard let machine = host(hostID), (machine.stale_s ?? 0) == 0, machine.units != nil,
              let policy = machine.permissions, policy.read_only != true, policy.policy_stale != true,
              ["ask", "auto", "unattended"].contains(policy.mode ?? "") else {
            throw MobileError(.invalidInput, "Refresh host status and check permissions on the Mac.")
        }
        guard !warmingCatalog, !mutationRefreshPending, maySubmit(.start), !startingThread else {
            throw MobileError(.invalidInput, "Finish the current operation or check its outcome.")
        }
        let picker = selection.picker
        guard ["agent", "orchestrator"].contains(picker.role) else {
            throw MobileError(.invalidInput, "Choose agent or orchestrator to start from your phone.")
        }
        guard selection.canStart, var fields = picker.filters else {
            throw MobileError(.invalidInput, picker.problem ?? "Check the folder and available slots.")
        }
        fields["host"] = hostID
        fields["cwd"] = folder.path
        fields["role"] = picker.role
        fields["request_id"] = requestID
        if threadDraft.worktree { fields["worktree"] = "yes" }
        let text = threadDraft.prompt
        if text.isEmpty { fields["idle"] = "yes" }
        else {
            guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  text.utf8.count <= 16384, !text.utf8.contains(0) else {
                throw MobileError(.invalidInput, "Enter up to 16 KiB of nonblank text or clear the message to start idle.")
            }
            fields["prompt"] = text
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let body = try encoder.encode(fields)
        guard body.count <= 32768 else { throw MobileError(.invalidInput, "Shorten the first message.") }
        return StartReview(folder: folder, hostLabel: threadHostLabel(hostID), summary: picker.summary,
                           hints: picker.hints, permissions: policy, prompt: fields["prompt"], worktree: threadDraft.worktree,
                           requestID: requestID, body: body, generation: generation, role: picker.role)
    }

    public func reviewStart() {
        guard !startingThread, startReview == nil else { return }
        do {
            if let attempt = startAttempt, let next = try? proposal(attempt.requestID), next.body == attempt.body {
                startReview = next
            } else {
                startReview = try proposal(UUID().uuidString.lowercased().replacingOccurrences(of: "-", with: ""))
            }
        } catch {
            reportChange(.start, (error as? MobileError)?.message ?? "Check launch options.")
        }
    }

    func currentStart(_ review: StartReview) -> Bool {
        guard let next = try? proposal(review.requestID) else { return false }
        return next.generation == review.generation && next.body == review.body &&
            next.permissions == review.permissions && next.hostLabel == review.hostLabel &&
            next.summary == review.summary && next.hints == review.hints
    }

    public func cancelStart() { startReview = nil }

    public func confirmStart(_ review: StartReview) async {
        await confirmStart(review, at: .now)
    }

    func confirmStart(_ review: StartReview, at now: ContinuousClock.Instant) async {
        guard !Task.isCancelled, startReview?.id == review.id else { return }
        startReview = nil
        guard now < review.expires, currentStart(review) else {
            reportChange(.start, "Review expired or selection changed. Review again.")
            return
        }
        startAttempt = review
        var receipt: UnitStatus?
        let success = await write(.start) { client in
            let unit = try await client.request(.start(review)).value.unit
            guard review.matches(unit) else { throw MobileError.uncertain }
            receipt = unit
            return "Checking status…"
        }
        guard generation == review.generation else { return }
        if success { startReceipt = receipt }
        else if writeStates[.start]?.isUncertain != true { startAttempt = nil }
        mutationRefreshPending = true
        await refresh()
    }

    func retireStart() {
        startReview = nil
        startedThread = nil
        if startReceipt != nil { finishStart(confirmed: false) }
        startReceipt = nil
    }

    func reconcileStart() {
        if let review = startReview, !currentStart(review) { cancelStart() }
        if let receipt = startReceipt {
            startReceipt = nil
            if let target = verifiedStart(receipt) {
                startedThread = target
                startAttempt = nil
                threadDraft = NewThreadDraft()
                folders = FolderBrowser()
                finishStart(confirmed: true)
            } else {
                finishStart(confirmed: false)
            }
        }
    }

    private func verifiedStart(_ receipt: UnitStatus) -> UnitReference? {
        guard let attempt = startAttempt, attempt.generation == generation,
              let target = receipt.reference(on: attempt.folder.host), isLive(target),
              (host(target.host)?.stale_s ?? 0) == 0,
              let current = unit(target), attempt.matches(current), current.readOnlyReason == nil,
              current.launch_id == receipt.launch_id else { return nil }
        return target
    }

    public func takeStartedThread() -> UnitReference? {
        defer { startedThread = nil }
        guard let target = startedThread, isLive(target), unit(target) != nil else { return nil }
        return target
    }
}
