import Foundation

public struct LaneDraft: Sendable {
    public internal(set) var host = ""
    public var role = "" {
        didSet { if role != oldValue { reference = ""; tier = ""; model = nil } }
    }
    public var reference = ""
    public var task = ""
    public var tier = "" { didSet { if tier != oldValue { model = nil } } }
    public var model: ModelChoice?
}

public struct LaneOptions: Sendable {
    public let roles, tiers: [String]
    public let models: [ModelChoice]
    public let referenceLabel, tierLabel, details: String
    public let problem: String?
    fileprivate let tier: String?

    init(_ draft: LaneDraft, catalog: LaunchCatalog, now: Double, clock: ContinuousClock.Instant = .now) {
        let machine = catalog.machines[draft.host] ?? LaunchMachine()
        let framework = catalog.framework
        let supported = (framework?.roles ?? []).filter {
            $0.kind == "lane" && !["lane", "run", "ls", "stop", "reap"].contains($0.name)
                && $0.name.range(of: #"^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}\z"#, options: .regularExpression) != nil
                && $0.flags?.isEmpty == true && ["issue", "pr", "text", "none"].contains($0.ref?.type ?? "")
                && ($0.requires_unattended != "required" || machine.unattended)
        }
        roles = supported.map(\.name)
        let role = supported.first { $0.name == draft.role }
        let ref = role?.ref
        referenceLabel = ref.flatMap { $0.type == "none" ? nil : "Reference (\($0.type))" } ?? ""
        let inherited = framework?.listing.role_tiers[draft.role] ?? role?.default_tier
        tierLabel = inherited.map { "Role default (\($0))" } ?? "Role default"
        let tiers = (framework?.listing.order ?? []).filter {
            $0.range(of: #"^[A-Za-z0-9_-]{1,64}\z"#, options: .regularExpression) != nil
        }
        self.tiers = tiers
        let name = draft.tier.isEmpty ? inherited : draft.tier
        tier = name
        let selected = framework?.ordered.first { $0.name == name && tiers.contains($0.name) }
        let agents = machine.installedAgents.filter { role?.runtime == nil || $0.runtime == role?.runtime }
        var seen = Set<ModelChoice>()
        let available = (selected?.options ?? []).compactMap { option -> ModelChoice? in
            guard !option.model.isEmpty, option.model.utf8.count <= 1024, !option.model.hasPrefix("-"),
                  option.model == option.model.trimmingCharacters(in: .whitespacesAndNewlines),
                  option.model.rangeOfCharacter(from: .controlCharacters.union(.newlines)) == nil,
                  option.choice.provider.range(of: #"^[a-z0-9-]{0,32}\z"#, options: .regularExpression) != nil,
                  agents.contains(where: {
                $0.runtime == option.runtime && machine.supports(option.provider ?? "", for: $0, at: now)
            }), seen.insert(option.choice).inserted else { return nil }
            return option.choice
        }
        models = available
        details = [role?.summary, ref?.help, ref?.pattern, role?.runtime.map { "Role runtime · " + $0 },
                   role?.requires_unattended.map { "Unattended access · " + $0 }, selected?.details]
            .compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: "\n")
        problem = {
            guard machine.isCurrent, let framework, clock < framework.received + .seconds(300) else {
                return "Refresh launch options before reviewing a lane."
            }
            guard machine.options?.accepts?.contains("lane") == true, machine.freeSlots > 0 else {
                return "This host has no available lane slot."
            }
            guard !supported.isEmpty else { return "No supported lane roles. Check framework settings on the computer." }
            guard let role, let ref else { return "Choose an available lane role." }
            let value = draft.reference
            if ref.type != "none" {
                guard !value.isEmpty, value.utf8.count <= 256, !value.hasPrefix("-"),
                      value == value.trimmingCharacters(in: .whitespacesAndNewlines),
                      value.rangeOfCharacter(from: .controlCharacters.union(.newlines)) == nil else {
                    return "Enter a single-line reference up to 256 UTF-8 bytes, without surrounding spaces or a leading dash."
                }
                if ref.pattern == "^[0-9]+$", !value.utf8.allSatisfy({ (48...57).contains($0) }) {
                    return "Enter a numeric reference."
                }
            } else if !value.isEmpty { return "This role takes no reference." }
            if name != nil && selected == nil { return "Selected tier unavailable." }
            if selected?.options.isEmpty == false && available.isEmpty { return "No available tier option for this role." }
            if selected?.options.isEmpty != false && role.runtime != "none" &&
                !agents.contains(where: { machine.supports($0.default_provider ?? "", for: $0, at: now) }) {
                return "No available account for this role."
            }
            if let model = draft.model {
                let stamp = seconds(machine.options?.roster_at)
                guard stamp > 0, now - stamp <= 600, stamp - now <= 60, available.contains(model) else {
                    return "Model unavailable. Refresh options or use tier order."
                }
            }
            let task = draft.task
            if !task.isEmpty && (task.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ||
                task.utf8.count > 16384 || task.utf8.contains(0)) {
                return "Enter up to 16 KiB of task text or clear it."
            }
            return nil
        }()
    }
}

public struct LaneReview: Identifiable, Sendable {
    public let id = UUID()
    public let draft: LaneDraft
    public let hostLabel, summary: String
    public let permissions: Permissions
    let body: Data
    fileprivate let generation: UUID
    fileprivate let expires = ContinuousClock.now + .seconds(300)

    fileprivate func matches(_ unit: UnitStatus) -> Bool {
        unit.host == draft.host && unit.role == "lane" && unit.tags?["role"] == draft.role &&
            ["runner", "session"].contains(unit.process_kind ?? "") && unit.permissions?.mode == permissions.mode &&
            unit.unit_id?.range(of: #"^u-[0-9a-f]{32}\z"#, options: .regularExpression) != nil &&
            unit.launch_id?.range(of: #"^[0-9a-f]{32}\z"#, options: .regularExpression) != nil &&
            unit.reference(on: draft.host) != nil
    }
}

extension MobileStore {
    public var launchingLane: Bool { writeStates[.lane] == .sending || laneReceipt != nil }

    public var laneOptions: LaneOptions {
        LaneOptions(laneDraft, catalog: launchCatalog, now: Date().timeIntervalSince1970)
    }

    public func openLaneDraft(on host: String) {
        guard !launchingLane else { return }
        if laneDraft.host != host { laneDraft = LaneDraft(host: host) }
        laneReview = nil
        launchedLane = nil
        warmLaunchCatalog()
    }

    private func laneProposal() throws -> LaneReview {
        let draft = laneDraft
        let id = draft.host
        guard validHost(id), [.lane, .frameworkRead, .launchRead].allSatisfy({ availability(of: $0, on: id) == .available }),
              let machine = host(id), (machine.stale_s ?? 0) == 0, machine.units != nil,
              let policy = machine.permissions, policy.read_only != true, policy.policy_stale != true,
              ["ask", "auto", "unattended"].contains(policy.mode ?? "") else {
            throw MobileError(.invalidInput, "Check host status, permissions and lane, framework-read and launch-read access.")
        }
        guard !warmingCatalog, !mutationRefreshPending, maySubmit(.lane), !launchingLane else {
            throw MobileError(.invalidInput, "Finish the current operation or check its outcome.")
        }
        let options = laneOptions
        if let problem = options.problem { throw MobileError(.invalidInput, problem) }
        var fields = ["host": id, "role": draft.role]
        if !draft.reference.isEmpty { fields["ref"] = draft.reference }
        if !draft.task.isEmpty { fields["prompt"] = draft.task }
        fields["tier"] = options.tier
        fields["model"] = draft.model?.model
        fields["provider"] = draft.model?.provider
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        let body = try encoder.encode(fields)
        guard body.count <= 32768 else { throw MobileError(.invalidInput, "Shorten the task.") }
        let summary = ["Role · " + draft.role, options.details, "Tier · " + (options.tier ?? "Default"),
                       "Model · " + (draft.model?.label ?? "Automatic"),
                       "This runs the configured framework once. It may create a worktree, change files or post results."]
            .joined(separator: "\n")
        return LaneReview(draft: draft, hostLabel: threadHostLabel(id), summary: summary,
                          permissions: policy, body: body, generation: generation)
    }

    public func reviewLane() {
        guard laneReview == nil, !launchingLane else { return }
        do { laneReview = try laneProposal() }
        catch { reportChange(.lane, (error as? MobileError)?.message ?? "Check lane options.") }
    }

    public func cancelLaneReview() { laneReview = nil }

    public func confirmLane(_ review: LaneReview) async {
        guard !Task.isCancelled, laneReview?.id == review.id else { return }
        laneReview = nil
        guard ContinuousClock.now < review.expires, review.generation == generation,
              let next = try? laneProposal(), next.body == review.body, next.summary == review.summary,
              next.hostLabel == review.hostLabel, next.permissions == review.permissions else {
            reportChange(.lane, "Review expired or selection changed. Review again.")
            return
        }
        var receipt: UnitStatus?
        let sent = await write(.lane) { client in
            let unit = try await client.request(.lane(review)).value.unit
            guard review.matches(unit) else { throw MobileError.uncertain }
            receipt = unit
            return "Checking lane status…"
        }
        guard generation == review.generation else { return }
        if sent, let receipt { laneReceipt = (review, receipt) }
        mutationRefreshPending = true
        await refresh()
    }

    func verifiedLane(_ review: LaneReview, receipt: UnitStatus) -> UnitReference? {
        guard generation == review.generation, let target = receipt.reference(on: review.draft.host),
              isLive(target), (host(target.host)?.stale_s ?? 0) == 0, let current = unit(target),
              review.matches(current), current.name == receipt.name, current.launch_id == receipt.launch_id,
              current.process_kind == receipt.process_kind else { return nil }
        return target
    }
}
