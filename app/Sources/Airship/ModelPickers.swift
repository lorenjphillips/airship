import SwiftUI

struct ModelSelection: Codable, Equatable {
    var model = ""
    var effort = ""
    var context = ""
    var provider = ""
    var flags: [String] {
        var a: [String] = []
        if !model.isEmpty { a += ["--model", model, "--provider", provider] }
        if !effort.isEmpty { a += ["--effort", effort] }
        if !context.isEmpty { a += ["--ctx-limit", context] }
        return a
    }
    func changedFlags(from previous: ModelSelection) -> [String] {
        var a: [String] = []
        if provider != previous.provider { a += ["--provider", provider] }
        if model != previous.model && !model.isEmpty { a += ["--model", model] }
        if effort != previous.effort && !effort.isEmpty { a += ["--effort", effort] }
        if context != previous.context && !context.isEmpty { a += ["--ctx-limit", context] }
        return a
    }
    func unitArgv(_ name: String, apply: String, previous: ModelSelection? = nil) -> [String] { ["set", name] + (previous.map { changedFlags(from: $0) } ?? flags) + ["--apply", apply] }
    static func defaultArgv(runtime: String, role: String, field: String, value: String) -> [String] {
        ["config", "set", configKey(runtime: runtime, role: role, field: field), value.isEmpty ? "null" : value]
    }
    static func configKey(runtime: String, role: String, field: String) -> String {
        field == "context" ? "context.\(runtime).limit_pct" : "models.\(runtime).\(role).\(field)"
    }
}

enum DefaultContextSelection {
    static func initial(runtime: String, defaults: DefaultRow?) -> (context: String, percent: String) {
        if defaults?.sources?["ctx_limit"]?.hasPrefix("config:") == true, let limit = defaults?.ctx_limit { return (String(limit), "auto") }
        if defaults?.sources?["ctx_limit"]?.hasPrefix("derived:") == true, let limit = defaults?.ctx_limit, let window = defaults?.ctx_window, window > 0 { return ("", String(format: "%.0f", Double(limit) / Double(window) * 100)) }
        return ("", runtime == "claude" ? "70" : "auto")
    }
    static func argv(runtime: String, context: String, percent: String) -> [String] {
        ["models", "ctx", runtime, !context.isEmpty ? context : percent == "auto" ? "auto" : "\(percent)%"]
    }
    static func argv(runtime: String, field: String) -> [String] {
        let v = field.trimmingCharacters(in: .whitespaces).lowercased().replacingOccurrences(of: "%", with: "")
        if let n = Int(v), n > 100 { return argv(runtime: runtime, context: String(n), percent: "") }
        return argv(runtime: runtime, context: "", percent: v.isEmpty ? "auto" : v)
    }
    static func field(runtime: String, defaults: DefaultRow?) -> String {
        let (context, percent) = initial(runtime: runtime, defaults: defaults)
        return context.isEmpty ? percent : context
    }
}

struct CustomModelEdit {
    private(set) var editing = false
    var text = ""

    mutating func begin(_ model: String) {
        text = model
        editing = true
    }

    mutating func commit(to model: Binding<String>) {
        guard editing else { return }
        editing = false
        if text != model.wrappedValue { model.wrappedValue = text }
    }
}

struct ModelPopup: View {
    @Binding var model: String
    let models: [ModelEntry]
    var runtime = "claude"
    var defaultLabel = "Inherit"
    var provider: Binding<String>? = nil
    var defaultDetail: String? = nil
    var size: AButtonSize = .md
    @State private var showHidden = false
    @State private var custom = CustomModelEdit()

    private var sorted: [ModelEntry] {
        ProviderModelChoices.sorted(models.filter { $0.id != nil && (provider != nil || $0.provider == nil) && (showHidden || $0.hidden != true || $0.id == model) })
    }
    private var display: ModelDisplay { ModelDisplay(model: model, provider: provider?.wrappedValue ?? "", runtime: runtime, models: models) }
    private var value: String {
        if model.isEmpty { return defaultDetail.map { "\(defaultLabel) · \($0)" } ?? defaultLabel }
        return display.name
    }
    private var items: [AMenuItem] {
        var out = [AMenuItem(defaultLabel, id: "", subtitle: defaultDetail) { model = ""; provider?.wrappedValue = "" }]
        var previousGroup: String? = nil
        for m in sorted {
            let presentation = ModelDisplay(model: m.id ?? "", provider: m.provider ?? "", runtime: runtime, models: models)
            let group = m.provider ?? ""
            let groupChanged = previousGroup != group
            out.append(AMenuItem(presentation.name, id: (m.provider ?? "") + ":" + (m.id ?? ""), modelDisplay: presentation, sectionTitle: groupChanged ? presentation.providerName : nil) {
                model = m.id ?? ""; provider?.wrappedValue = m.provider ?? ""
            })
            previousGroup = group
        }
        if !model.isEmpty, !models.contains(where: { $0.id == model && ($0.provider ?? "") == (provider?.wrappedValue ?? "") }) { out.append(AMenuItem(display.name, id: (provider?.wrappedValue ?? "") + ":" + model, modelDisplay: display) {}) }
        if models.contains(where: { $0.hidden == true }) { out.append(AMenuItem(showHidden ? "Hide hidden models" : "Show hidden models", id: "hidden", separatorBefore: true) { showHidden.toggle() }) }
        out.append(AMenuItem("Add model id…", id: "custom", separatorBefore: true) { custom.begin(model) })
        return out
    }
    var body: some View {
        if custom.editing {
            HStack(spacing: Space.x8) {
                AField(text: $custom.text, placeholder: "model id", mono: true, clearable: true, onSubmit: commit)
                AButton("Done", kind: .quiet, size: .sm, key: "⏎", action: commit)
            }
        } else {
            APopup(value: value, items: items, selected: model.isEmpty ? "" : (provider?.wrappedValue ?? "") + ":" + model, size: size, help: display.help, modelDisplay: model.isEmpty ? nil : display)
        }
    }
    private func commit() { custom.commit(to: $model) }
}

struct EffortControl: View {
    @Binding var effort: String
    let efforts: [String]
    var defaultLabel = "Default"
    var size: AButtonSize = .md
    var compact = false
    private var segments: [ASegment<String>] {
        var list = efforts
        if !effort.isEmpty, !list.contains(effort) { list.append(effort) }
        return [ASegment("", defaultLabel)] + list.map { ASegment($0, $0.capitalized) }
    }
    var body: some View {
        if segments.count <= 4, !compact {
            ASegmented(segments, selection: $effort, size: size)
        } else {
            APopup(value: effort.isEmpty ? defaultLabel : effort.capitalized, items: segments.map { s in AMenuItem(s.label, id: s.value) { effort = s.value } }, selected: effort, size: size, help: "Effort")
        }
    }
}

struct WindowCaption: View {
    let model: ModelEntry?
    var onlyAssumed = false
    var onSet: ((Int) -> Void)? = nil
    @State private var editing = false
    @State private var text = ""
    var body: some View {
        if let model, let window = model.window, !onlyAssumed || model.window_source == "assumed" {
            let assumed = model.window_source == "assumed"
            VStack(alignment: .leading, spacing: Space.x4) {
                HStack(spacing: Space.x6) {
                    Text("Window \(Fmt.tokens(window))\(assumed ? " · assumed" : "")").textStyle(.caption).foregroundStyle(P.text2)
                    if assumed, onSet != nil { AButton("Set window…", kind: .link, size: .sm, help: "Record the real context window for this model") { editing.toggle() } }
                }
                if editing {
                    HStack(spacing: Space.x8) {
                        AField(text: $text, placeholder: "tokens", mono: true, onSubmit: commit).frame(maxWidth: 160)
                        AButton("Set", kind: .secondary, size: .sm, key: "⏎", action: commit).disabled(Int(text) == nil)
                    }
                }
            }
        }
    }
    private func commit() { if let n = Int(text) { onSet?(n); editing = false } }
}

@MainActor @Observable final class DefaultsReader {
    private(set) var host = ""
    private(set) var scope = ""
    private(set) var loaded = false
    private var roster = ModelsList()
    private(set) var defaults = ModelsDefaults()
    var config: JSONValue?
    var failure: Envelope?
    var failedArgs: [String] = []

    func select(_ scope: String?, local: String?) {
        self.scope = scope ?? ""
        let next = self.scope.isEmpty ? (local ?? "local") : self.scope
        if host != next {
            host = next
            failure = nil
            defaults = ModelsDefaults()
        }
    }

    func models(_ rt: String) -> [ModelEntry] {
        roster.hosts?.first(where: { $0.id == host })?.runtimes?[rt]?.models ?? []
    }

    func load(_ cli: any CLIRunner, host requested: String) async {
        func current() -> Bool { !Task.isCancelled && !requested.isEmpty && host == requested }
        guard current() else { return }
        let cfg = await cli.run(["config", "get"])
        guard current() else { return }
        let modelArgs = ["models", "ls", "--all"]
        let models = await cli.run(modelArgs, host: requested)
        guard current() else { return }
        let rows = await cli.run(["models", "defaults"], host: requested)
        guard current() else { return }
        config = cfg.data?["config"]
        roster = models.data(as: ModelsList.self) ?? ModelsList()
        defaults = rows.data(as: ModelsDefaults.self) ?? ModelsDefaults()
        if !cfg.succeeded { failure = cfg; failedArgs = ["config", "get"] }
        else if !models.succeeded { failure = models; failedArgs = CLIArgs.full(modelArgs, host: requested) }
        else if !rows.succeeded { failure = rows; failedArgs = CLIArgs.full(["models", "defaults"], host: requested) }
        loaded = true
    }
}

struct DefaultsSettings: View {
    @Environment(AirshipStore.self) var store
    @State private var reader = DefaultsReader()
    @State private var role = "orchestrator"
    @State private var overrides = false
    @State private var frameworks = FrameworkList()
    @State private var saving = false

    private var scope: String { reader.scope }
    private var runtime: String { reader.config?["defaults"]?["orchestrator_runtime"]?.string ?? reader.defaults.role_runtimes?["orchestrator"] ?? "" }
    private func row(_ rt: String, _ role: String, scope: String = "") -> DefaultRow {
        let raw = scope.isEmpty ? reader.config : reader.config?["hosts"]?[scope]
        return DefaultRow(model: raw?["models"]?[rt]?[role]?["model"]?.string,
                          provider: raw?["models"]?[rt]?[role]?["provider"]?.string,
                          effort: raw?["models"]?[rt]?[role]?["effort"]?.string)
    }
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x20) {
            if !reader.loaded { LoadingBlock(inset: false) }
            else {
                HStack {
                    Text("Start with").textStyle(.small).foregroundStyle(P.text2)
                    Spacer()
                    APopup(value: runtime.isEmpty ? "Available runtime" : RuntimeName.label(runtime), items: runtimeItems, selected: runtime, size: .sm)
                        .disabled(saving)
                }
                VStack(spacing: Space.x16) {
                    ForEach(RuntimeName.all, id: \.self) { rt in
                        HStack(alignment: .top, spacing: Space.x12) {
                            Text(RuntimeName.label(rt)).textStyle(.small).foregroundStyle(P.text2).frame(width: Space.scaled(96), height: Space.scaled(24), alignment: .leading)
                            DefaultModelCell(runtime: rt, role: "default", host: nil, models: reader.models(rt), defaults: row(rt, "default"), compact: true, onSaved: reloadConfig)
                                .frame(maxWidth: .infinity, alignment: .trailing)
                        }
                    }
                }
                Text("New sessions use these defaults unless overridden.").textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                Hairline()
                ADisclosure("Overrides & framework", inset: 0, isExpanded: $overrides) {
                    VStack(alignment: .leading, spacing: Space.x16) {
                        HStack(spacing: Space.x8) {
                            APopup(value: scope.isEmpty ? "All hosts" : store.label(scope), items: [AMenuItem("All hosts", id: "") { select(nil) }] + store.hosts.map { h in AMenuItem(store.label(h), id: h) { select(h) } }, selected: scope, size: .sm)
                            APopup(value: role.capitalized, items: ["orchestrator", "agent", "lane", "default"].map { r in AMenuItem(r.capitalized, id: r) { role = r } }, selected: role, size: .sm)
                        }
                        if scope.isEmpty, role != "default" {
                            APopup(label: "Runtime", value: RuntimeName.label(reader.config?["defaults"]?[role + "_runtime"]?.string ?? reader.defaults.role_runtimes?[role] ?? ""), items: RuntimeName.all.map { rt in AMenuItem(RuntimeName.label(rt), id: rt) { Task { await setRuntime(rt, roles: [role]) } } }, size: .sm)
                        }
                        ForEach(RuntimeName.all, id: \.self) { rt in
                            VStack(alignment: .leading, spacing: Space.x8) {
                                Text(RuntimeName.label(rt)).textStyle(.small).foregroundStyle(P.text2)
                                DefaultModelCell(runtime: rt, role: role, host: scope.isEmpty ? nil : scope, models: reader.models(rt), defaults: row(rt, role, scope: scope), compact: true, inherited: true, onSaved: reloadConfig)
                                    .id("\(rt):\(role):\(scope)")
                                ContextDefaultRow(runtime: rt, host: scope.isEmpty ? nil : scope, defaults: reader.defaults.row(rt, "default"))
                                    .id("ctx:\(rt):\(scope)")
                            }
                        }
                        Hairline()
                        FrameworkSettings(frameworks: frameworks)
                    }.padding(.top, Space.x12)
                }
                .task(id: overrides) {
                    if overrides {
                        let e = await store.cli.run(["framework", "ls"])
                        frameworks = e.data(as: FrameworkList.self) ?? FrameworkList()
                    }
                }
                if let failure = reader.failure { ErrorBlock(message: failure.error?.message ?? "Could not save defaults", hint: failure.error?.hint, command: "airship " + Shell.join(CLIArgs.full(reader.failedArgs, host: nil))) }
            }
        }
        .onChange(of: store.settingsModelHost, initial: true) { _, value in
            select(value)
            overrides = !scope.isEmpty || store.settingsOverridesOpen
            store.settingsOverridesOpen = false
        }
        .task(id: reader.host) { [host = reader.host] in await reader.load(store.cli, host: host) }
        .onChange(of: store.settingsOverridesOpen) { _, value in
            if value { overrides = true; store.settingsOverridesOpen = false }
        }
    }
    private func select(_ scope: String?) {
        reader.select(scope, local: store.hosts.first)
    }
    private var runtimeItems: [AMenuItem] {
        RuntimeName.all.map { rt in AMenuItem(RuntimeName.label(rt), id: rt) { Task { await setRuntime(rt, roles: ["orchestrator", "agent", "lane"]) } } }
    }
    private func setRuntime(_ rt: String, roles: [String]) async {
        saving = true; reader.failure = nil
        for role in roles {
            let args = ["config", "set", "defaults." + role + "_runtime", rt]
            let e = await store.cli.run(args)
            if !e.succeeded { reader.failure = e; reader.failedArgs = args; break }
        }
        await reader.load(store.cli, host: reader.host); saving = false
    }
    private func reloadConfig() {
        Task {
            let e = await store.cli.run(["config", "get"])
            if e.succeeded { reader.config = e.data?["config"] }
            else { reader.failure = e; reader.failedArgs = ["config", "get"] }
        }
    }
}

private struct DefaultModelCell: View {
    @Environment(AirshipStore.self) var store
    let runtime: String
    let role: String
    let host: String?
    let models: [ModelEntry]
    let defaults: DefaultRow?
    var compact = false
    var inherited = false
    var onSaved: (() -> Void)? = nil
    @State private var selection = ModelSelection()
    @State private var seeded: ModelSelection?
    @State private var saved = false
    @State private var message = ""
    @State private var saveGeneration = 0

    var body: some View {
        let selected = models.first { $0.id == selection.model && ($0.provider ?? "") == selection.provider }
        VStack(alignment: .leading, spacing: Space.x6) {
            if !compact { HStack(spacing: Space.x8) {
                Text(role.capitalized).textStyle(.captionMedium).foregroundStyle(P.text2)

                Spacer(minLength: 0)
                ASavedMark(shown: saved)
            } }
            HStack(spacing: Space.x8) {
                ModelPopup(model: $selection.model, models: models, runtime: runtime, defaultLabel: inherited ? "Inherit model" : compact ? "Default model" : "Inherit", provider: $selection.provider, size: .sm)
                EffortControl(effort: $selection.effort, efforts: selected?.efforts ?? [], defaultLabel: inherited ? "Inherit effort" : compact ? "Default effort" : "Inherit", size: .sm, compact: true)
            }
            if !compact || inherited { WindowCaption(model: selected, onlyAssumed: true) { tokens in
                Task { await store.action(["config", "set", "models.\(runtime).windows.\(selection.model)", String(tokens)], host: host) }
            } }
            if !message.isEmpty { Text(message).textStyle(.caption).foregroundStyle(P.warnFg).fixedSize(horizontal: false, vertical: true) }
        }
        .animation(Motion.fast, value: saved)
        .task(id: defaults) {
            selection.model = defaults?.model ?? ""; selection.provider = defaults?.provider ?? ""; selection.effort = defaults?.effort ?? ""
            seeded = selection
        }
        .onChange(of: [selection.model, selection.provider]) { _, _ in
            guard let seeded, seeded.model != selection.model || seeded.provider != selection.provider else { return }
            if let model = models.first(where: { $0.id == selection.model && ($0.provider ?? "") == selection.provider }), !selection.effort.isEmpty,
               model.efforts?.contains(selection.effort) == false { selection.effort = "" }
            save("model", selection.model)
        }
        .onChange(of: selection.effort) { _, value in save("effort", value) }
    }
    private func save(_ field: String, _ value: String) {
        guard let seeded, (field == "model" ? seeded.model != value || seeded.provider != selection.provider : seeded.effort != value) else { return }
        let requested = selection
        let args = field == "model"
            ? ProviderModelChoices.useArguments(runtime: runtime, provider: requested.provider, model: value.isEmpty ? "default" : value) + ["--role", role]
            : ModelSelection.defaultArgv(runtime: runtime, role: role, field: field, value: value)
        Task {
            let e = await store.action(args, host: host)
            message = e.error?.message ?? (e.warnings ?? []).compactMap(\.message).joined(separator: " · ")
            if e.succeeded {
                if field == "model" { self.seeded?.model = value; self.seeded?.provider = requested.provider }
                else { self.seeded?.effort = value }
                onSaved?(); await flashSaved()
            }
        }
    }
    private func flashSaved() async {
        saveGeneration += 1; let g = saveGeneration
        saved = true
        try? await Task.sleep(for: .seconds(2))
        if g == saveGeneration { saved = false }
    }
}

private struct ContextDefaultRow: View {
    @Environment(AirshipStore.self) var store
    let runtime: String
    let host: String?
    let defaults: DefaultRow?
    @State private var field = ""
    @State private var saved = false
    @State private var message = ""
    @State private var generation = 0
    var body: some View {
        let unavailable = RuntimeName.refreshUnavailable(runtime)
        VStack(alignment: .leading, spacing: Space.x6) {
            HStack(spacing: Space.x8) {
                ALabel("Refresh at", info: unavailable ?? "Refreshes a conversation when its context reaches this share of the model's window. A number above 100 is an absolute token count. “auto” lets \(RuntimeName.label(runtime)) compact on its own. ⏎ saves.")
                AField(text: $field, placeholder: "auto", mono: true, trailing: trailing, onSubmit: save)
                    .frame(width: 128)
                    .disabled(unavailable != nil)
                ASavedMark(shown: saved)
                Spacer(minLength: 0)
            }
            if let unavailable {
                Text(unavailable).textStyle(.caption).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            }
            if !message.isEmpty { Text(message).textStyle(.caption).foregroundStyle(P.warnFg).fixedSize(horizontal: false, vertical: true) }
        }
        .animation(Motion.fast, value: saved)
        .task(id: defaults) { field = DefaultContextSelection.field(runtime: runtime, defaults: defaults) }
    }
    private var trailing: String? {
        let v = field.trimmingCharacters(in: .whitespaces).lowercased().replacingOccurrences(of: "%", with: "")
        let percent = Int(v).map { $0 <= 100 } ?? (v.isEmpty && runtime == "claude")
        let limit = defaults?.ctx_limit.map { "= \(Fmt.tokens($0))" }
        return [percent ? "%" : nil, limit].compactMap { $0 }.joined(separator: "  ")
    }
    private func save() {
        Task {
            let e = await store.action(DefaultContextSelection.argv(runtime: runtime, field: field), host: host)
            message = e.error?.message ?? (e.warnings ?? []).compactMap(\.message).joined(separator: " · ")
            if e.succeeded {
                generation += 1; let g = generation; saved = true
                try? await Task.sleep(for: .seconds(2))
                if g == generation { saved = false }
            }
        }
    }
}

extension ModelSelection {
    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        model = try values.decodeIfPresent(String.self, forKey: .model) ?? ""
        effort = try values.decodeIfPresent(String.self, forKey: .effort) ?? ""
        context = try values.decodeIfPresent(String.self, forKey: .context) ?? ""
        provider = try values.decodeIfPresent(String.self, forKey: .provider) ?? ""
    }
}
