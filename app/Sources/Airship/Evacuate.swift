import IOKit.pwr_mgt
import IOKit.ps
import SwiftUI
import AppKit

// MARK: Evacuate

/// Evacuate (`default`, ⌥⌘E): include orchestrators, When, the plan rows, Cancel · "Evacuate N units" ⌘⏎.
struct EvacuateSheet: View {
    @Environment(AirshipStore.self) var store
    @Environment(\.dismiss) var dismiss
    let host: String
    @State private var include = false
    @State private var when = "idle"
    @State private var plan = EvacuatePlan()
    @State private var busy = false
    @State private var loadedKey: String?
    @State private var error: Envelope?
    private var requestKey: String { "\(include):\(when)" }
    private var moving: Int { plan.items.filter { $0.to != nil }.count }

    var body: some View {
        let loading = loadedKey != requestKey && error == nil
        ASheet("Evacuate \(store.label(host))", subtitle: "Moves every lane and agent to another machine", width: .standard, busy: busy, onCancel: { dismiss() }) {
            ASwitch("Include orchestrators", isOn: $include, info: "Orchestrators stay by default so they keep steering from this Mac.")
            HStack(spacing: Space.x12) {
                ALabelled("When") { ASegmented([ASegment("idle", "At next idle"), ASegment("now", "Now")], selection: $when, size: .sm).frame(width: 200) }
                Info("Now interrupts and re-runs each unit's current turn.").padding(.top, Space.x16)
                Spacer(minLength: 0)
            }
            VStack(alignment: .leading, spacing: Space.x4) {
                ABlockLabel("Plan")
                if loading {
                    LoadingBlock(inset: false)
                } else if plan.items.isEmpty {
                    Text("Nothing to move").textStyle(.small).foregroundStyle(P.text3)
                } else {
                    ForEach(Array(plan.items.enumerated()), id: \.offset) { _, item in
                        HStack(spacing: Space.x6) {
                            Text(item.unit ?? "?").textStyle(.bodyMedium).foregroundStyle(P.text).lineLimit(1)
                            if let to = item.to { Text("→ \(store.label(to))").textStyle(.small).foregroundStyle(P.text2).lineLimit(1) }
                            else { Text("· stays: \(item.reason ?? "no capacity")").textStyle(.caption).foregroundStyle(P.warnFg).lineLimit(1) }
                        }.frame(minHeight: 24)
                    }
                }
            }
            Text("Takes a few minutes · needs this Mac awake").textStyle(.caption).foregroundStyle(P.text2)
            if let error { ErrorBlock(message: error.error?.message ?? "Could not plan the evacuation", hint: error.error?.hint, command: "airship " + Shell.join(CLIArgs.full(argv(dry: true), host: nil)), retry: { Task { await load() } }, retryLabel: "Check again") }
        } footer: {
            ASheetActions(primary: "Evacuate \(moving) \(moving == 1 ? "unit" : "units")", disabled: busy || loading || moving == 0, loading: loading,
                          disabledReason: moving == 0 ? "Nothing can move" : nil,
                          onCancel: { dismiss() }, onPrimary: { if store.detach(argv(dry: false), host: nil).succeeded { dismiss() } })
        }
        .background { ShortcutKey("1") { when = "idle" }; ShortcutKey("2") { when = "now" } }
        .task(id: requestKey) { await load() }
    }
    private func load() async {
        let key = requestKey; busy = false; loadedKey = nil; error = nil
        // A read, not an action: no toast behind the sheet (§3.12); failures stay in the ErrorBlock below.
        let e = await store.cli.run(argv(dry: true))
        guard key == requestKey else { return }
        if e.succeeded { plan = e.data(as: EvacuatePlan.self) ?? EvacuatePlan(); loadedKey = key }
        else { plan = EvacuatePlan(); error = e }
    }
    private func argv(dry: Bool) -> [String] { ["evacuate", host, "--when", when] + (include ? ["--include-orchestrators"] : []) + (dry ? ["--dry-run"] : ["--operator"]) }
}

/// The evacuate offer (§6.9): an `ABanner(warn)` above Needs-you with Plan ⌥⌘E and Snooze ⌥⇧⌘E.
struct EvacuateBanner: View {
    @Environment(AirshipStore.self) var store
    let reason: String
    var body: some View {
        // esc dismisses the banner once nothing else (toast, filter, selection) claims it (§8.2).
        ABanner(tone: .warn, text: "Evacuate this Mac?", detail: reason, info: "Moves take a few minutes and need this Mac awake.",
                actions: [AToastAction("Plan", key: Shortcuts.key(.evacuate)) { if let host = store.inventory.first(where: \.isLocal)?.id { store.sheet = .evacuate(host) } },
                          AToastAction("Snooze 30m", key: Shortcuts.key(.snoozeEvacuate)) { PowerWatch.snooze(store: store) }],
                closeHelp: Shortcuts.help("Dismiss", .escape), onClose: { store.evacuateOffer = nil })
            .padding(.vertical, Space.x8)
    }
}

@MainActor enum PowerWatch {
    static var assertion: IOPMAssertionID = 0
    static var snoozedUntil = Date.distantPast
    /// Snooze the offer for 30 minutes (the banner's button, ⌥⇧⌘E and the palette share it).
    static func snooze(store: AirshipStore) { snoozedUntil = Date().addingTimeInterval(1800); store.evacuateOffer = nil }
    static func updateAssertion(store: AirshipStore) {
        let local = store.inventory.first(where: \.isLocal)?.id
        let critical = local.map { h in (store.frames[h]?.moves ?? []).contains { ["freeze", "snapshot", "transfer"].contains($0.phase ?? "") && $0.state == "active" } } ?? false
        if critical && assertion == 0 { IOPMAssertionCreateWithName(kIOPMAssertionTypeNoIdleSleep as CFString, IOPMAssertionLevel(kIOPMAssertionLevelOn), "Airship move in progress" as CFString, &assertion) }
        if !critical { releaseAssertion() }
    }
    static func releaseAssertion() { if assertion != 0 { IOPMAssertionRelease(assertion); assertion = 0 } }
    static func powerState() -> PowerState {
        guard let info = IOPSCopyPowerSourcesInfo()?.takeRetainedValue(),
              let sources = IOPSCopyPowerSourcesList(info)?.takeRetainedValue() as? [CFTypeRef] else { return PowerState(onBattery: false) }
        for source in sources {
            guard let d = IOPSGetPowerSourceDescription(info, source)?.takeUnretainedValue() as? [String: Any] else { continue }
            let battery = d[kIOPSPowerSourceStateKey] as? String == kIOPSBatteryPowerValue
            let current = d[kIOPSCurrentCapacityKey] as? Int, max = d[kIOPSMaxCapacityKey] as? Int
            let percent = current.flatMap { c in max.flatMap { $0 > 0 ? c * 100 / $0 : nil } }
            return PowerState(onBattery: battery, percent: percent)
        }
        return PowerState(onBattery: false)
    }
    static func offer(_ reason: String, store: AirshipStore) {
        guard Date() > snoozedUntil, let host = store.inventory.first(where: \.isLocal)?.id, store.units.contains(where: { $0.0 == host && $0.1.isDraggable }) else { return }
        store.evacuateOffer = reason; store.notifier.appEvent(key: "evacuate:\(reason):\(Int(Date().timeIntervalSince1970 / 1800))", title: "Evacuate this Mac?", body: "Moves take a few minutes and need it awake.")
    }
}

struct PowerState {
    var onBattery: Bool
    var percent: Int?
}

enum EvacuateOfferPolicy {
    static func battery(_ state: PowerState) -> Bool { state.onBattery && (state.percent.map { $0 <= 15 } ?? false) }
    static func network(_ drops: [Date], now: Date) -> Bool { drops.filter { now.timeIntervalSince($0) <= 600 }.count >= 3 }
}
