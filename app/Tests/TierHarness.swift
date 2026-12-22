import Foundation

extension LaunchHarness {
    @MainActor static func checkTiers() async throws {
        let cli = LaunchRunner()
        let fixtures = MockCLI(fixtures: URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Fixtures"))
        for args in [["tiers", "ls"], ["config", "get"], ["role", "ls"], ["framework", "show", "--render", "orchestrator"]] {
            precondition(CLIArgs.isRead(args))
            cli.responses[CLIArgs.command(args)] = await fixtures.run(args)
        }
        let warning = CLIWarning(code: "tier_limit_exceeded", message: "Too many tiers", hint: "Remove one")
        var data = cli.responses["tiers ls"]?.data?.object ?? [:]
        data["warnings"] = .array([.object(["code": .string("tier_limit_exceeded"), "message": .string("Too many tiers"), "hint": .string("Remove one")])])
        cli.responses["tiers ls"] = .success(.object(data))
        let state = TierSettingsModel()
        await state.read(cli)
        guard let list = state.listing else { preconditionFailure("Expected a tier list") }
        precondition(list.warnings == [warning] && list.default == "standard" && list.order == state.names)
        precondition(state.names == ["standard", "deep", "review"] && list.tiers[0].effort?.keys.contains("antigravity") == true)
        precondition(state.roleNames == ["orchestrator", "review", "agent", "lane"])
        precondition(state.effective("agent") == "deep" && state.effective("review") == "review")
        await state.loadPreview(cli)
        precondition(cli.calls.last == ["framework", "show", "--render", "orchestrator", "--json"])
        precondition(state.preview == cli.responses["framework show"]?.data?["tier_section"]?.string && state.preview?.hasSuffix("\n") == true)

        let base = LaunchModel(id: "example-model", efforts: ["low"])
        let relay = LaunchModel(id: "example-model", provider: "relay", provider_name: "Example Relay", efforts: ["high"])
        let agent = LaunchAgent(runtime: "codex", models: [base, relay])
        let catalog = TierCandidate.roster([
            LaunchHost(reachable: true, agents: [agent, agent]),
            LaunchHost(reachable: false, agents: [LaunchAgent(runtime: "antigravity", models: [base])])
        ])
        precondition(catalog.count == 3 && catalog[1].display.providerName == "Example Relay")
        precondition(catalog[2].cached && catalog[2].display.brand == "antigravity")
        let live = #"{"hosts":[{"id":"studio","runtimes":{"antigravity":{"models":[{"id":"new-model","efforts":["low"]}]},"codex":{"models":[{"id":"example-model","provider":"relay","provider_name":"New Relay"}]}}}]}"#
        cli.responses["models ls"] = .success(try JSONDecoder().decode(JSONValue.self, from: Data(live.utf8)))
        let cached = [LaunchHost(host: "studio", agents: [agent]), LaunchHost(host: "offline", agents: [LaunchAgent(runtime: "claude", models: [base])])]
        await state.loadRoster(cli, cached: cached)
        precondition(cli.calls.last == ["models", "ls", "--all", "--host", "all", "--json"])
        precondition(state.roster.map(\.option.runtime) == ["antigravity", "codex", "claude"])
        precondition(state.roster[1].display.providerName == "New Relay" && state.roster[2].cached)
        cli.responses["models ls"] = .local("timeout", "Roster timed out")
        await state.loadRoster(cli, cached: cached)
        precondition(state.rosterFailure != nil && state.roster.count == 3 && state.roster.allSatisfy(\.cached))
        func definition(_ commands: [[String]]) throws -> JSONValue {
            precondition(commands[0].count == 4 && commands[0].prefix(2) == ["tiers", "set"])
            return try JSONDecoder().decode(JSONValue.self, from: Data(commands[0][3].utf8))
        }
        var added = TierDraft()
        added.name = "review"
        precondition(added.nameProblem(in: state.names) != nil)
        added.name = "new-tier"
        precondition(added.problem(in: state.names) != nil)
        added.use = "  "
        precondition(added.problem(in: state.names) != nil)
        added.use = String(repeating: "é", count: 512)
        precondition(added.problem(in: state.names) == nil)
        added.use += "a"
        precondition(added.problem(in: state.names) != nil)
        added.use = "Inspect \"quoted\" changes"
        precondition(added.problem(in: state.names) == nil)
        for row in catalog + catalog { added.select(row.option, enabled: true) }
        precondition(added.options.count == 3)
        added.select(catalog[0].option, enabled: false)
        added.options[0].effort = "high"
        added.move(added.options[1].id, by: -1)
        let new = try definition(added.commands(config: state.config))
        precondition(new["use"]?.string == added.use)
        let options = new["options"]?.decode([TierOption].self)
        precondition(options?.first?.runtime == "antigravity" && options?.last?.provider == "relay" && options?.last?.effort == "high")
        for n in 0..<20 { added.select(TierOption(runtime: "test", model: "sample-\(n)"), enabled: true) }
        precondition(added.options.count == 16)

        let stored = state.config.tiers ?? [:]
        var inherited = TierDraft(list.tiers[0])
        precondition(inherited.inheritedEffort == ["codex": "medium"])
        precondition(!inherited.hasChanges && inherited.problem(in: state.names) == nil)
        let unchanged = try inherited.commands(config: state.config)
        precondition(unchanged.isEmpty)
        inherited.setEffort("low", runtime: "antigravity")
        precondition(inherited.hasChanges)
        let overlay = try definition(inherited.commands(config: state.config))
        precondition(overlay == .object(["effort": .object(["antigravity": .string("low")])]))
        var edit = TierDraft(list.tiers[1], stored: stored["deep"] ?? [:])
        precondition(edit.inheritedEffort.isEmpty && edit.inheritedUse == list.tiers[1].use)
        edit.setEffort("", runtime: "codex")
        edit.use = "Updated"
        let changed = try definition(edit.commands(config: state.config))
        precondition(changed["codex"] == stored["deep"]?["codex"] && changed["effort"] == nil && changed["use"]?.string == "Updated")
        var rename = TierDraft(list.tiers[2], stored: stored["review"] ?? [:])
        precondition(!rename.hasChanges)
        rename.name = "audit"
        precondition(rename.hasChanges && rename.problem(in: state.names) == nil)
        var missingUse = rename
        missingUse.use = ""
        precondition(missingUse.problem(in: state.names) != nil)
        let steps = try rename.commands(config: state.config)
        let renamed = try definition(steps)
        precondition(renamed.object == stored["review"] && steps[0][2] == "audit")
        let unreadable = TierDraft(list.tiers[2], stored: ["options": .array([.object([:])])])
        precondition(unreadable.problem(in: []) != nil && (try? unreadable.commands(config: state.config)) == nil)
        precondition(Array(steps.dropFirst()) == [["tiers", "role", "review", "audit"], ["tiers", "rm", "review"]])
        precondition(TierCommand.role("review", tier: nil) == ["tiers", "role", "review"])
        precondition(CLIArgs.full(TierCommand.role("agent", tier: "--help"), host: nil) == ["tiers", "role", "--json", "--", "agent", "--help"])

        cli.responses["tiers set"] = .local("invalid_value", "Invalid tier", hint: "Choose another name")
        cli.calls = []
        let rejected = await state.write(steps, cli: cli)
        precondition(!rejected && cli.calls.count == 1 && state.failure?.message.contains("invalid_value") == true)
        precondition(state.failure?.hint == "Choose another name" && state.failure?.command.contains("tiers set audit") == true)
        cli.responses["tiers set"] = .success(.object(["proposed": .bool(true), "hint": .string("Pending approval")]))
        _ = await state.write(steps, cli: cli)
        precondition(state.notice == "Pending approval" && !cli.calls.contains { $0[1] == "rm" || $0[1] == "role" })

        let pending = "configuration saved; offline: host unreachable (unreachable)"
        cli.responses["tiers set"] = .local("partial", pending)
        cli.responses["tiers role"] = .local("invalid_value", "No such role")
        cli.calls = []
        _ = await state.write(steps, cli: cli)
        precondition(state.failure != nil && !cli.calls.contains { $0[1] == "rm" })
        precondition(state.notice?.contains("Rename interrupted") == true && state.notice?.contains(pending) == true)
        cli.responses["tiers role"] = .success(.object(["proposed": .bool(true)]))
        cli.calls = []
        _ = await state.write(steps, cli: cli)
        precondition(state.failure == nil && !cli.calls.contains { $0[1] == "rm" })
        precondition(state.notice?.contains("Rename interrupted") == true && state.notice?.contains(pending) == true)

        cli.responses["tiers role"] = .success()
        cli.responses["tiers rm"] = .success()
        cli.calls = []
        let saved = await state.write(steps, cli: cli)
        precondition(saved && Array(cli.calls.prefix(3)) == steps.map { $0 + ["--json"] })
        precondition(Set(cli.calls.suffix(3).map(CLIArgs.command)) == ["config get", "tiers ls", "role ls"])
        precondition(state.failure == nil && state.notice == pending)

        let before = state.revision
        cli.responses["tiers role"] = .local("partial", pending)
        _ = await state.write([TierCommand.role("agent", tier: "review")], cli: cli)
        precondition(state.revision == before + 1 && state.failure == nil && state.notice == pending)
        cli.responses["config get"] = .success(.object(["config": .object([:])]))
        await state.read(cli)
        precondition(state.listing != nil && state.config.tiers == nil && state.config.role_tiers == nil)
        print("Tier decoding, model ordering, overrides, rename, role defaults, preview and write checks passed")
    }
}
