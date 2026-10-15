import SwiftUI
import AppKit

// MARK: Framework

/// Settings → Framework: the active framework, its settings from `framework describe`, Validate → `CheckList`.
struct FrameworkSettings: View {
    @Environment(AirshipStore.self) var store
    let frameworks: FrameworkList
    var loaded = true
    @State private var checks: [Check]?
    @State private var validating = false
    var body: some View {
        let entries = frameworks.frameworks ?? []
        VStack(alignment: .leading, spacing: Space.x16) {
            if !loaded {
                LoadingBlock(inset: false)
            } else {
                ASettingsRow("Active", info: "A framework adds lane roles, tiers and review rules. “none” runs core only.", alignment: .center) {
                    APopup(value: store.framework.name,
                           items: (entries.isEmpty ? [FrameworkEntry(name: store.framework.name)] : entries).map { f in
                               AMenuItem(f.name ?? "unknown", id: f.name ?? "", subtitle: [f.version, f.source].compactMap { $0 }.joined(separator: " · ")) { store.perform(["framework", "use", f.name ?? ""]) }
                           }, selected: store.framework.name)
                }
                let settings = store.framework.settings ?? []
                if settings.isEmpty {
                    ASettingsRow("Settings") { Text("None for this framework").textStyle(.small).foregroundStyle(P.text3) }
                } else {
                    ForEach(settings, id: \.key) { item in FrameworkSettingRow(item: item) }
                }
                Hairline()
                ASettingsRow("Checks", info: "Runs the framework's own checks on this Mac.", alignment: .center) {
                    AButton("Validate", kind: .secondary, size: .sm, loading: validating, help: "Run the framework checks") { Task { await validate() } }
                }
                if let checks { ASettingsRow("", alignment: .top) { CheckList(checks: checks) } }
            }
        }
    }
    private func validate() async {
        validating = true
        let e = await store.action(["framework", "validate"])
        validating = false
        checks = e.data(as: CheckReport.self)?.checks ?? []
    }
}

private struct FrameworkSettingRow: View {
    @Environment(AirshipStore.self) var store
    let item: FrameworkSetting
    @State private var value = ""
    @State private var seeded = false
    var body: some View {
        // Framework keys surface humanised ("review.max_files" → "Max files"); the raw key stays in the Info popover.
        ASettingsRow(Fmt.humanize(item.key ?? "Setting"), info: item.description ?? "Framework setting", code: item.key, alignment: .center) {
            if item.type == "bool" || item.type == "boolean" {
                ASwitch(value == "true" ? "On" : "Off", isOn: Binding(get: { value == "true" }, set: { value = $0 ? "true" : "false"; save() }))
            } else if let options = item.enum {
                APopup(value: value.isEmpty ? "Choose" : value, items: options.map { o in AMenuItem(o, id: o) { value = o; save() } }, selected: value, size: .sm)
            } else {
                HStack(spacing: Space.x8) {
                    AField(text: $value, placeholder: item.default?.display ?? "", mono: item.type == "number", onSubmit: save).frame(maxWidth: 240)
                    AButton("Save", kind: .quiet, size: .sm, key: "⏎", action: save)
                }
            }
        }
        .onAppear { guard !seeded else { return }; seeded = true; if let v = item.value ?? item.default { if let b = v.bool { value = b ? "true" : "false" } else { value = v.display } } }
    }
    private func save() { if let key = item.key { store.perform(["framework", "settings", key, value]) } }
}
