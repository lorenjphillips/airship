import Foundation
import Observation

@MainActor final class LiveObservationProbe {
    private(set) var counts: [String: Int] = [:]
    private var active = true

    func watch(_ name: String, _ read: @escaping @MainActor () -> Void) {
        withObservationTracking { read() } onChange: { [weak self] in
            Task { @MainActor in
                guard let self, self.active else { return }
                self.counts[name, default: 0] += 1
                self.watch(name, read)
            }
        }
    }

    func stop() -> String {
        active = false
        return counts.sorted { $0.value > $1.value }.map { "\($0.key) \($0.value)" }.joined(separator: ", ")
    }

    var total: Int { counts.values.reduce(0, +) }
}

extension LiveCheck {
    func observeIdle() -> LiveObservationProbe {
        let probe = LiveObservationProbe()
        let store = store, shell = ShellState.shared, chat = store.chat
        probe.watch("store.units") { _ = store.units.count }
        probe.watch("store.decisions") { _ = store.decisions.count }
        probe.watch("store.historyCount") { _ = store.historyCount }
        probe.watch("store.staleHosts") { _ = store.staleHosts }
        probe.watch("store.feedUp") { _ = store.feedUp }
        probe.watch("store.connection") { _ = store.connection }
        probe.watch("store.inventory") { _ = store.inventory.count }
        probe.watch("store.frames") { for host in store.hosts { _ = store.frames[host] } }
        probe.watch("store.terminal") { _ = store.terminal }
        probe.watch("store.terminalModes") { _ = store.terminalModes }
        probe.watch("store.unitForDisplay") { if let target = store.terminal { _ = store.unitForDisplay(target) } }
        probe.watch("store.endedTerminals") { _ = store.endedTerminals; _ = store.termGeneration }
        probe.watch("store.fileTransfers") { _ = store.fileTransfers; _ = store.fileDropHover }
        probe.watch("store.toast") { _ = store.toast?.message; _ = store.sheet?.id; _ = store.paletteOpen; _ = store.showNumbers }
        probe.watch("store.misc") { _ = store.chatVisible; _ = store.takenOver; _ = store.pendingSession; _ = store.onboarding; _ = store.cliVersion; _ = store.doctorChecks.count; _ = store.evacuateOffer }
        probe.watch("catalog") { _ = store.launchCatalog.snapshot; _ = store.launchCatalog.refreshing; _ = store.launchCatalog.revision; _ = store.launchCatalog.loadedAt }
        probe.watch("chat.rows") { _ = chat.history.revision; _ = chat.loading; _ = chat.ended; _ = chat.failure; _ = chat.unavailable }
        probe.watch("chat.inputs") { _ = chat.inputs; _ = chat.draft; _ = chat.draftAttachments; _ = chat.sendFailure; _ = chat.deliveredQueueIDs; _ = chat.queueOverride }
        probe.watch("chat.dialog") { _ = chat.dialog; _ = chat.dialogOutput; _ = chat.dialogFailure }
        probe.watch("shell.focus") { _ = shell.mainWindowIsKey; _ = shell.fieldFocused; _ = shell.terminalFocused; _ = shell.filterFocused; _ = shell.explorerFocused }
        probe.watch("shell.selection") { _ = shell.selection; _ = shell.page; _ = shell.columns; _ = shell.filterText; _ = shell.collapsedHosts; _ = shell.expandedParents }
        probe.watch("zoom.theme") { _ = ZoomState.shared.terminalFontSize; _ = ThemeState.shared.revision }
        return probe
    }
}
