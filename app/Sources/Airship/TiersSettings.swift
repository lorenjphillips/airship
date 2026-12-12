import SwiftUI

struct TiersSettings: View {
    @Environment(AirshipStore.self) private var store
    @State private var model = TierSettingsModel()
    @State private var editing: TierDraft?
    @State private var previewOpen = false

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            HStack {
                Text("Role defaults").textStyle(.heading)
                Spacer()
                AButton("Refresh", kind: .quiet, size: .sm, loading: model.busy || model.loadingRoster) { Task { await refresh() } }
            }
            if let failure = model.failure { TierError(failure: failure) }
            if let notice = model.notice { Text(verbatim: notice).textStyle(.small).foregroundStyle(P.warnFg).textSelection(.enabled) }
            if let listing = model.listing {
                ForEach(listing.warnings ?? [], id: \.self) { warning in
                    Text([warning.code, warning.message, warning.hint].compactMap { $0 }.joined(separator: " · "))
                        .textStyle(.small).foregroundStyle(P.warnFg).textSelection(.enabled)
                }
                VStack(spacing: Space.x8) {
                    ForEach(model.roleNames, id: \.self) { role in rolePicker(role, listing) }
                }
                Hairline()
                HStack {
                    Text("Tiers").textStyle(.heading)
                    Spacer()
                    AButton("Add tier…", size: .sm, glyph: .plus) { begin(TierDraft()) }
                }
                if listing.tiers.isEmpty {
                    Text("Add a tier to choose models for each role.").textStyle(.small).foregroundStyle(P.text2)
                }
                ForEach(listing.tiers, id: \.name) { tier in
                    if let name = tier.name { tierRow(tier, name: name) }
                }
                Hairline()
                ADisclosure("Orchestrator brief preview", inset: 0, isExpanded: $previewOpen) {
                    VStack(alignment: .leading, spacing: Space.x8) {
                        if let failure = model.previewFailure { TierError(failure: failure) }
                        else if let preview = model.preview {
                            Text(verbatim: preview).textStyle(.mono).textSelection(.enabled)
                                .fixedSize(horizontal: false, vertical: true)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(Space.x12).background(P.inset, in: RoundedRectangle(cornerRadius: Radius.r2))
                        } else { LoadingBlock(inset: false) }
                    }
                    .task(id: model.revision) { await model.loadPreview(store.cli) }
                }
            } else if model.busy { LoadingBlock(inset: false) }
        }
        .disabled(model.busy)
        .task { await refresh() }
        .sheet(item: $editing) { draft in
            TierEditor(model: model, draft: draft).environment(store)
        }
        .onChange(of: model.revision) { old, _ in
            if old > 0 { Task { await store.reloadFramework(report: false) } }
        }
    }

    private func refresh() async {
        let cached = store.launchCatalog.hosts
        let cli = store.cli
        async let live: Void = model.loadRoster(cli, cached: cached)
        await model.read(store.cli)
        await live
    }

    private func begin(_ draft: TierDraft) {
        model.failure = nil
        editing = draft
    }

    private func rolePicker(_ role: String, _ listing: TierListing) -> some View {
        let selected = model.config.role_tiers?[role]
        let value = selected ?? model.effective(role).map { "Inherit · \($0)" } ?? "Inherit"
        let reset = AMenuItem("Inherit", id: "", subtitle: "Use the framework default") { set(role, nil) }
        let items = listing.tiers.compactMap { tier -> AMenuItem? in
            guard let name = tier.name else { return nil }
            return AMenuItem(name, id: name, subtitle: tier.use) { set(role, name) }
        }
        return HStack(spacing: Space.x12) {
            Text(role).textStyle(.small).foregroundStyle(P.text2).lineLimit(1).help(role)
            Spacer()
            APopup(value: value, items: model.canAssign(role) ? [reset] + items : [reset], selected: selected ?? "", size: .sm, help: "Default tier for \(role)")
                .accessibilityLabel("Default tier for \(role)").disabled(store.mock)
        }
    }

    private func set(_ role: String, _ tier: String?) {
        guard !store.mock, tier != model.config.role_tiers?[role] else { return }
        Task { _ = await model.write([TierCommand.role(role, tier: tier)], cli: store.cli) }
    }

    private func tierRow(_ tier: Tier, name: String) -> some View {
        let stored = model.config.tiers?[name]
        let local = stored == nil && (tier.source == "config" || tier.source == "override")
        let source = local ? "Host override" : tier.source == "config" ? "Custom" : tier.source == "override" ? "Override" : "Framework"
        let count = tier.options?.count ?? 0
        return HStack(spacing: Space.x12) {
            VStack(alignment: .leading, spacing: Space.x4) {
                HStack(spacing: Space.x6) {
                    Text(name).textStyle(.bodyMedium).lineLimit(1).help(name)
                    AChip(source)
                    if name == model.listing?.default { AChip("Default") }
                }
                if let use = tier.use, !use.isEmpty {
                    Text(use).textStyle(.small).foregroundStyle(P.text2).lineLimit(2).help(use)
                }
                if count > 0 {
                    Text("\(count) model \(count == 1 ? "option" : "options")").textStyle(.caption).foregroundStyle(P.text3)
                }
            }
            Spacer(minLength: 0)
            AButton("Edit…", kind: .quiet, size: .sm, help: local ? "Configured on this host only" : "Edit \(name)") {
                begin(TierDraft(tier, stored: stored ?? [:]))
            }.disabled(local)
        }
    }
}

private struct TierError: View {
    let failure: TierFailure
    var body: some View { ErrorBlock(message: failure.message, hint: failure.hint, command: failure.command) }
}

private struct TierEditor: View {
    @Environment(AirshipStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    let model: TierSettingsModel
    @State var draft: TierDraft
    @State private var confirming = false
    @State private var query = ""
    @State private var encodingError: String?

    private var removeTitle: String { draft.original?.source == "override" ? "Restore default" : "Remove" }
    private var problem: String? { draft.problem(in: model.names) }
    private var references: [String] {
        guard draft.original?.source == "config", let name = draft.original?.name else { return [] }
        return (model.config.role_tiers ?? [:]).filter { $0.value == name }.keys.sorted()
    }
    private var primaryDisabled: Bool {
        store.mock || (confirming ? !references.isEmpty : problem != nil || !draft.hasChanges)
    }

    var body: some View {
        ASheet(draft.original == nil ? "Add tier" : "Edit tier", width: .wide, busy: model.busy, onCancel: cancel) {
            if confirming {
                let name = draft.original?.name ?? ""
                Text("\(removeTitle) for \(name)?").textStyle(.heading)
                Text("This deletes the saved definition, including any model settings for this tier.").textStyle(.small)
            } else {
                if draft.original == nil || draft.original?.source == "config" {
                    AField("Name", text: $draft.name, placeholder: "Tier name", mono: true,
                           error: draft.name.isEmpty ? nil : draft.nameProblem(in: model.names), autofocus: draft.original == nil)
                    if let old = draft.original?.name, draft.name != old, problem == nil {
                        Text("Saving creates \(draft.name), moves role defaults, then removes \(old).")
                            .textStyle(.caption).foregroundStyle(P.text2)
                    }
                } else {
                    Text(draft.name).textStyle(.heading)
                }
                AField("Use", text: $draft.use, placeholder: draft.inheritedUse ?? "When should the orchestrator use this tier?",
                       error: draft.useProblem, clearable: true)
                if !draft.readable, let problem { Text(problem).textStyle(.small).foregroundStyle(P.badFg) }
                if draft.original?.source == "override" {
                    Text("Leave a field empty to inherit its default.").textStyle(.caption).foregroundStyle(P.text2)
                }
                runtimeEfforts(model.roster)
                Hairline()
                options(model.roster)
                if let failure = model.rosterFailure { TierError(failure: failure) }
                choices(model.roster)
            }
            if let message = encodingError { Text(message).textStyle(.small).foregroundStyle(P.badFg) }
        } footer: {
            VStack(alignment: .leading, spacing: Space.x8) {
                if let failure = model.failure {
                    ScrollView { TierError(failure: failure) }.frame(maxHeight: 120).fixedSize(horizontal: false, vertical: true)
                    if let notice = model.notice { Text(verbatim: notice).textStyle(.small).foregroundStyle(P.warnFg) }
                }
                if !references.isEmpty {
                    Text("Reassign these roles before removing this tier. \(references.joined(separator: ", "))")
                        .textStyle(.small).foregroundStyle(P.warnFg)
                }
                HStack(spacing: Space.controlGap) {
                    if !confirming, let source = draft.original?.source, ["override", "config"].contains(source) {
                        AButton(removeTitle + "…", kind: .destructive) { model.failure = nil; confirming = true }
                            .disabled(store.mock || !references.isEmpty)
                    }
                    ASheetActions(primary: confirming ? removeTitle : "Save", primaryKind: confirming ? .destructiveFilled : .primary,
                                  disabled: primaryDisabled, loading: model.busy,
                                  onCancel: cancel, onPrimary: save)
                }
            }
        }
        .disabled(model.busy)
        .interactiveDismissDisabled(model.busy)
    }

    private func cancel() {
        guard !model.busy else { return }
        model.failure = nil
        if confirming { confirming = false } else { dismiss() }
    }

    private func save() {
        guard !model.busy, !primaryDisabled else { return }
        do {
            let commands = confirming ? [TierCommand.args("rm", [draft.original?.name ?? ""])] : try draft.commands(config: model.config)
            Task { if await model.write(commands, cli: store.cli) { dismiss() } }
        } catch { encodingError = error.localizedDescription }
    }

    private func runtimeEfforts(_ roster: [TierCandidate]) -> some View {
        let saved = (draft.fields["effort"]?.object ?? [:]).keys
        let known = (draft.original?.effort ?? [:]).keys
        let runtimes = Set(RuntimeName.all + roster.map(\.option.runtime) + draft.options.map(\.option.runtime)).union(saved).union(known)
        return VStack(alignment: .leading, spacing: Space.x8) {
            Text("Effort by runtime").textStyle(.heading)
            ForEach(runtimes.sorted(), id: \.self) { runtime in
                let values = roster.filter { $0.option.runtime == runtime }.flatMap(\.efforts)
                let modelID = draft.original?.model?[runtime] ?? nil
                let effort = Binding(get: { draft.effort(runtime) }, set: { draft.setEffort($0, runtime: runtime) })
                HStack(spacing: Space.x8) {
                    ProviderLogo(brand: RuntimeName.brand(runtime))
                    Text(RuntimeName.label(runtime)).textStyle(.small)
                    if let modelID, draft.options.isEmpty {
                        Text(modelID).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1).help(modelID)
                    }
                    Spacer()
                    effortPicker(effort, values, inherited: draft.inheritedEffort[runtime], label: RuntimeName.label(runtime))
                }
            }
        }
    }

    @ViewBuilder private func effortPicker(_ value: Binding<String>, _ values: [String], inherited: String?, label: String) -> some View {
        let placeholder = inherited.map { "Inherit · \($0)" } ?? "Inherit"
        var seen = Set<String>()
        let efforts = values.filter { !$0.isEmpty && seen.insert($0).inserted }
        Group {
            if efforts.isEmpty {
                AField(text: value, placeholder: placeholder, clearable: true)
            } else {
                EffortControl(effort: value, efforts: efforts, defaultLabel: placeholder, size: .sm, compact: true)
            }
        }.frame(width: 144).accessibilityLabel("Effort for \(label)")
    }

    private func options(_ roster: [TierCandidate]) -> some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            HStack {
                Text("Model order").textStyle(.heading)
                Spacer()
                Text("\(draft.options.count) of 16").textStyle(.caption).foregroundStyle(P.text3)
            }
            Text(draft.options.isEmpty ? "With no selection, each runtime uses its usual model." : "The target host tries these models in order. A model’s effort overrides the runtime setting.")
                .textStyle(.small).foregroundStyle(P.text2)
            ForEach($draft.options) { $selection in
                let option = selection.option
                let row = roster.first { $0.id == option.key } ?? TierCandidate(option, cached: true)
                let tierEffort = draft.effort(option.runtime)
                let inherited = tierEffort.isEmpty ? draft.inheritedEffort[option.runtime] : tierEffort
                let id = selection.id
                let index = draft.options.firstIndex { $0.id == id } ?? 0
                let title = row.display.name
                HStack(spacing: Space.x6) {
                    Text("\(index + 1)").textStyle(.mono).foregroundStyle(P.text3)
                    ProviderLogo(brand: RuntimeName.brand(option.runtime))
                    VStack(alignment: .leading, spacing: Space.x2) {
                        Text(title).textStyle(.bodyMedium).lineLimit(1)
                        details(row)
                    }.help(row.display.help)
                    Spacer(minLength: 0)
                    effortPicker($selection.effort, row.efforts, inherited: inherited, label: title)
                    AIconButton("chevron.up", size: .sm, help: "Move \(title) up") { draft.move(id, by: -1) }.disabled(index == 0)
                    AIconButton("chevron.down", size: .sm, help: "Move \(title) down") { draft.move(id, by: 1) }.disabled(index + 1 == draft.options.count)
                    AIconButton(.close, help: "Remove \(title)") { draft.options.removeAll { $0.id == id } }
                }
            }
        }
    }

    private func details(_ row: TierCandidate) -> some View {
        Text([RuntimeName.label(row.option.runtime), row.display.providerName, row.cached ? "Cached" : nil].compactMap { $0 }.joined(separator: " · "))
            .textStyle(.caption).foregroundStyle(P.text2).lineLimit(1)
    }

    private func choices(_ roster: [TierCandidate]) -> some View {
        let matches = roster.filter { row in
            query.isEmpty || (row.id + [row.display.name, row.display.providerName]).joined(separator: " ").localizedCaseInsensitiveContains(query)
        }
        return VStack(alignment: .leading, spacing: Space.x8) {
            AField("Available models", text: $query, placeholder: "Search by model, runtime or provider", clearable: true)
            if matches.isEmpty {
                Text(model.loadingRoster ? "Loading models…" : roster.isEmpty ? "No models reported by any host." : "No matching models.")
                    .textStyle(.small).foregroundStyle(P.text2)
            }
            LazyVStack(alignment: .leading, spacing: Space.x8) {
                ForEach(matches) { row in
                    let chosen = draft.options.contains { $0.option.key == row.id }
                    HStack(spacing: Space.x8) {
                        ProviderLogo(brand: RuntimeName.brand(row.option.runtime))
                        ACheck(row.display.name, isOn: Binding(get: { chosen }, set: { draft.select(row.option, enabled: $0) }))
                            .disabled(!chosen && draft.options.count >= 16)
                            .accessibilityLabel("\(row.display.name), \(row.display.providerName), \(RuntimeName.label(row.option.runtime))")
                        Spacer()
                        details(row)
                    }.help(row.display.help)
                }
            }
        }
    }
}
