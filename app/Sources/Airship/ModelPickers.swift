import SwiftUI

struct ModelSelection: Equatable {
    var model = ""
    var effort = ""
    var context = ""
    var flags: [String] {
        var a: [String] = []
        if !model.isEmpty { a += ["--model", model] }
        if !effort.isEmpty { a += ["--effort", effort] }
        if !context.isEmpty { a += ["--ctx-limit", context] }
        return a
    }
    func changedFlags(from previous: ModelSelection) -> [String] {
        var a: [String] = []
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
        if defaults?.sources?["ctx_limit"]?.hasPrefix("derived:") == true, let limit = defaults?.ctx_limit, let window = defaults?.ctx_window, window > 0 { return ("", String(Int((Double(limit) / Double(window) * 100).rounded()))) }
        return ("", runtime == "codex" ? "auto" : "70")
    }
    static func argv(runtime: String, context: String, percent: String) -> [String] {
        ["models", "ctx", runtime, !context.isEmpty ? context : percent == "auto" ? "auto" : "\(percent)%"]
    }
    /// One field holds the refresh point: "70" (percent), "auto", or an absolute token count above 100.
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

enum RuntimeName {
    static func label(_ runtime: String) -> String { runtime == "claude" ? "Claude Code" : runtime == "codex" ? "Codex" : runtime.capitalized }
}

// MARK: Shared pickers

/// The model popup (§6.8): grouped roster, the inherit/default item first, Codex's "Show hidden", Claude's
/// "Add model id…" which turns the popup into a `mono` field.
struct ModelPopup: View {
    @Binding var model: String
    let models: [ModelEntry]
    var runtime = "claude"
    var defaultLabel = "Inherit"
    var defaultDetail: String? = nil
    var size: AButtonSize = .md
    @State private var showHidden = false
    @State private var custom = false

    private var sorted: [ModelEntry] {
        models.filter { $0.id != nil && (showHidden || $0.hidden != true || $0.id == model) }
            .sorted { ($0.priority ?? 100, $0.id ?? "") < ($1.priority ?? 100, $1.id ?? "") }
    }
    private var value: String {
        if model.isEmpty { return defaultDetail.map { "\(defaultLabel) · \($0)" } ?? defaultLabel }
        return models.first { $0.id == model }?.label ?? model
    }
    private var items: [AMenuItem] {
        var out = [AMenuItem(defaultLabel, id: "", subtitle: defaultDetail) { model = "" }]
        out += sorted.map { m in AMenuItem(m.label ?? m.id ?? "Unknown", id: m.id ?? "", subtitle: m.label == nil || m.label == m.id ? nil : m.id) { model = m.id ?? "" } }
        if !model.isEmpty, !models.contains(where: { $0.id == model }) { out.append(AMenuItem(model, id: model) {}) }
        if runtime == "codex" { out.append(AMenuItem(showHidden ? "Hide hidden models" : "Show hidden models", id: "hidden", separatorBefore: true) { showHidden.toggle() }) }
        if runtime != "codex" { out.append(AMenuItem("Add model id…", id: "custom", separatorBefore: true) { custom = true }) }
        return out
    }
    var body: some View {
        if custom {
            HStack(spacing: Space.x8) {
                AField(text: $model, placeholder: "model id", mono: true, clearable: true, onSubmit: { custom = false })
                AButton("Done", kind: .quiet, size: .sm, key: "⏎") { custom = false }
            }
        } else {
            APopup(value: value, items: items, selected: model, size: size, help: "Model")
        }
    }
}

/// Effort as a segmented control ("Default" + efforts; a popup above four or when `compact`).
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

/// "Window 1M · assumed" with "Set window…" revealing a `mono` field; `onSet` receives the token count.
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

/// Model · Effort · Context for one unit or a create form (§6.8 Model & context). `defaultLabel` names the first
/// popup item ("Default", "Inherit", "Keep current").
struct ModelControls: View {
    @Binding var selection: ModelSelection
    let models: [ModelEntry]
    var runtime = "claude"
    var defaultLabel = "Inherit"
    var defaultDetail: String? = nil
    var onSetWindow: ((String, Int) -> Void)? = nil
    var body: some View {
        let selected = models.first { $0.id == selection.model }
        VStack(alignment: .leading, spacing: Space.formGap) {
            ALabelled("Model") { ModelPopup(model: $selection.model, models: models, runtime: runtime, defaultLabel: defaultLabel, defaultDetail: defaultDetail) }
            ALabelled("Effort") { EffortControl(effort: $selection.effort, efforts: selected?.efforts ?? [], defaultLabel: defaultLabel == "Keep current" ? "Keep" : "Default") }
            VStack(alignment: .leading, spacing: Space.x4) {
                AField("Context", text: $selection.context, placeholder: defaultLabel == "Keep current" ? "70% · 700K" : "70% · 700K · auto", mono: true,
                       info: "Refresh the conversation at this many tokens, or at this share of the model's window. “auto” lets the runtime compact on its own.")
                WindowCaption(model: selected, onSet: onSetWindow.map { set in { set(selection.model, $0) } })
                if runtime == "codex", selection.context.isEmpty {
                    Text("Codex compacts on its own").textStyle(.caption).foregroundStyle(P.text2)
                }
            }
        }
    }
}

// MARK: Sheet

/// Model & context (`narrow`, ⌥⌘,) for one unit: the controls plus "Applies". Host defaults live in Settings →
/// Models, where Host › Models… goes directly; this sheet never opens without a unit.
struct ModelPickers: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    let unit: Unit
    @State private var selection = ModelSelection()
    @State private var original = ModelSelection()
    @State private var models: [ModelEntry] = []
    @State private var busy = false
    @State private var loaded = false
    @State private var apply = "idle"
    @State private var error: Envelope?
    private var runtime: String { unit.runtime ?? "claude" }
    private var changed: Bool { !selection.changedFlags(from: original).isEmpty }

    var body: some View {
        ASheet("Model & context", subtitle: "\(unit.displayName) · \(store.label(host))", width: .narrow, busy: busy, onCancel: { dismiss() }) {
            if !loaded {
                LoadingBlock(inset: false)
            } else {
                ModelControls(selection: $selection, models: models, runtime: runtime, defaultLabel: "Keep current")
                APopup(label: "Applies", value: ModelApply.label(apply), items: ModelApply.options.map { o in AMenuItem(o.label, id: o.id) { apply = o.id } }, selected: apply,
                       info: "Restarts on the same conversation. Context applies \(runtime == "codex" ? "at restart" : "now") for \(RuntimeName.label(runtime)).")
                if let error {
                    ErrorBlock(message: error.error?.message ?? "Could not apply", hint: error.error?.hint,
                               command: "airship " + Shell.join(CLIArgs.full(selection.unitArgv(unit.displayName, apply: apply, previous: original), host: host)))
                }
            }
        } footer: {
            ASheetActions(primary: "Apply", disabled: busy || !changed, loading: busy, disabledReason: "Nothing changed yet",
                          onCancel: { dismiss() }, onPrimary: { Task { await save() } })
        }
        .task {
            let (roster, _) = await store.roster(host)
            models = roster.hosts?.first(where: { $0.id == host })?.runtimes?[runtime]?.models ?? []
            selection = ModelSelection(model: unit.model ?? "", effort: unit.effort ?? "", context: unit.ctx_limit.map(String.init) ?? "")
            original = selection
            loaded = true
        }
    }
    private func save() async {
        guard changed, !busy else { return }
        busy = true
        let e = await store.action(selection.unitArgv(unit.displayName, apply: apply, previous: original), host: host)
        busy = false
        if e.succeeded { dismiss() } else { error = e }
    }
}

enum ModelApply {
    static let options: [(id: String, label: String)] = [("idle", "At next idle"), ("next-restart", "At next restart"), ("now", "Now")]
    static func label(_ id: String) -> String { options.first { $0.id == id }?.label ?? id }
}

// MARK: Settings → Models

/// Settings → Models (§6.10): scope, then a Claude × Codex grid of Orchestrator · Lane · Agent · Default cells
/// that save on commit, and one "Refresh at" row per runtime.
struct ModelsSettings: View {
    @Environment(AirshipStore.self) var store
    @State private var host = ""
    @State private var allHosts = true
    @State private var roster = ModelsList()
    @State private var defaults = ModelsDefaults()
    @State private var loaded = false
    @State private var failed = false
    private static let roles = ["orchestrator", "lane", "agent", "default"]

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            HStack(spacing: Space.x12) {
                ASegmented([ASegment(true, "All hosts"), ASegment(false, "This host")], selection: $allHosts, size: .sm).frame(width: 180)
                if !allHosts {
                    APopup(value: store.label(host), items: store.hosts.map { h in AMenuItem(store.label(h), id: h, subtitle: h == store.label(h) ? nil : h) { host = h } }, selected: host, size: .sm, help: "Host")
                }
                Spacer(minLength: 0)
            }
            if !loaded {
                LoadingBlock(inset: false)
            } else if failed, roster.hosts == nil {
                ErrorBlock(message: "Roster unavailable", hint: "\(store.label(host)) did not answer; defaults update when it is reachable.", retry: { Task { await load(fresh: true) } })
            } else {
                HStack(alignment: .top, spacing: Space.x16) {
                    ForEach(["claude", "codex"], id: \.self) { runtime in
                        let models = roster.hosts?.first(where: { $0.id == host })?.runtimes?[runtime]?.models ?? []
                        VStack(alignment: .leading, spacing: Space.x12) {
                            Text(RuntimeName.label(runtime)).textStyle(.heading).foregroundStyle(P.text)
                            Hairline()
                            ForEach(Self.roles, id: \.self) { role in
                                DefaultModelCell(runtime: runtime, role: role, host: allHosts ? nil : host, models: models, defaults: defaults.row(runtime, role))
                                    .id("\(runtime):\(role):\(host):\(allHosts)")
                            }
                            Hairline()
                            ContextDefaultRow(runtime: runtime, host: allHosts ? nil : host, defaults: defaults.row(runtime, "default"))
                                .id("ctx:\(runtime):\(host):\(allHosts)")
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            HStack(spacing: Space.x4) {
                Text("Applies to new units").textStyle(.caption).foregroundStyle(P.text2)
                Info("Running units keep their model, effort and context until you change them from the unit's Model & context sheet.", size: .sm)
            }
        }
        .task {
            host = store.settingsModelHost ?? store.hosts.first ?? "local"
            allHosts = store.settingsModelHost == nil
        }
        .task(id: host) { await load() }
    }
    private func load(fresh: Bool = false) async {
        let requested = host
        guard !requested.isEmpty else { return }
        let result = await store.roster(requested, fresh: fresh)
        guard host == requested else { return }
        (roster, defaults) = result
        failed = result.0.hosts == nil
        loaded = true
    }
}

/// One grid cell: role label, model popup, effort segmented; saves each change as it is made.
private struct DefaultModelCell: View {
    @Environment(AirshipStore.self) var store
    let runtime: String
    let role: String
    let host: String?
    let models: [ModelEntry]
    let defaults: DefaultRow?
    @State private var selection = ModelSelection()
    @State private var seeded: ModelSelection?
    @State private var saved = false
    @State private var message = ""
    @State private var saveGeneration = 0

    var body: some View {
        let selected = models.first { $0.id == selection.model }
        VStack(alignment: .leading, spacing: Space.x6) {
            HStack(spacing: Space.x8) {
                Text(role.capitalized).textStyle(.captionMedium).foregroundStyle(P.text2)
                if role == "default" { Info("Used by any role without its own setting.", size: .sm) }
                Spacer(minLength: 0)
                ASavedMark(shown: saved)
            }
            HStack(spacing: Space.x8) {
                ModelPopup(model: $selection.model, models: models, runtime: runtime, defaultLabel: "Inherit", size: .sm)
                EffortControl(effort: $selection.effort, efforts: selected?.efforts ?? [], defaultLabel: "Inherit", size: .sm, compact: true)
            }
            WindowCaption(model: selected, onlyAssumed: true) { tokens in
                Task { await store.action(["config", "set", "models.\(runtime).windows.\(selection.model)", String(tokens)], host: host) }
            }
            if !message.isEmpty { Text(message).textStyle(.caption).foregroundStyle(P.warnFg).fixedSize(horizontal: false, vertical: true) }
        }
        .animation(Motion.fast, value: saved)
        .task(id: defaults) {
            selection.model = defaults?.model ?? ""; selection.effort = defaults?.effort ?? ""
            seeded = selection
        }
        .onChange(of: selection.model) { _, value in save("model", value) }
        .onChange(of: selection.effort) { _, value in save("effort", value) }
    }
    private func save(_ field: String, _ value: String) {
        guard let seeded, (field == "model" ? seeded.model : seeded.effort) != value else { return }
        Task {
            let e = await store.action(ModelSelection.defaultArgv(runtime: runtime, role: role, field: field, value: value), host: host)
            message = e.error?.message ?? (e.warnings ?? []).compactMap(\.message).joined(separator: " · ")
            if e.succeeded { self.seeded = selection; await flashSaved() }
        }
    }
    private func flashSaved() async {
        saveGeneration += 1; let g = saveGeneration
        saved = true
        try? await Task.sleep(for: .seconds(2))
        if g == saveGeneration { saved = false }
    }
}

/// "Refresh at [70 %  = 280K]" once per runtime; saves on ⏎ (`models ctx`). The unit and the computed limit live
/// inside the field as trailing captions; "auto" and absolute counts show no "%".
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
        VStack(alignment: .leading, spacing: Space.x6) {
            HStack(spacing: Space.x8) {
                ALabel("Refresh at", info: "Refreshes a conversation when its context reaches this share of the model's window. A number above 100 is an absolute token count; “auto” lets \(RuntimeName.label(runtime)) compact on its own. ⏎ saves.")
                AField(text: $field, placeholder: runtime == "codex" ? "auto" : "70", mono: true, trailing: trailing, onSubmit: save).frame(width: 128)
                ASavedMark(shown: saved)
                Spacer(minLength: 0)
            }
            if !message.isEmpty { Text(message).textStyle(.caption).foregroundStyle(P.warnFg).fixedSize(horizontal: false, vertical: true) }
        }
        .animation(Motion.fast, value: saved)
        .task(id: defaults) { field = DefaultContextSelection.field(runtime: runtime, defaults: defaults) }
    }
    /// "%" only for a percentage, then the computed limit.
    private var trailing: String? {
        let v = field.trimmingCharacters(in: .whitespaces).lowercased().replacingOccurrences(of: "%", with: "")
        let percent = Int(v).map { $0 <= 100 } ?? (v.isEmpty && runtime != "codex")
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
