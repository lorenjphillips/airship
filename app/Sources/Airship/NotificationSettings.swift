import SwiftUI

struct NotificationSettings: View {
    @Environment(AirshipStore.self) private var store

    var body: some View {
        let notifier = store.notifier, preferences = notifier.preferences
        VStack(alignment: .leading, spacing: Space.x16) {
            permission(notifier)
            Hairline()
            ForEach(NotificationClass.allCases, id: \.self) { kind in
                ASettingsRow(kind.title) {
                    VStack(alignment: .leading, spacing: Space.x6) {
                        APopup(value: preferences.style(kind).title, items: NotificationStyle.allCases.map { style in
                            AMenuItem(style.title, id: style.rawValue) { preferences.set(style, for: kind); store.updateHealth() }
                        }, selected: preferences.style(kind).rawValue, size: .sm, help: "How \(kind.title) notifications appear")
                        Text(kind.detail).textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                        if kind == .needsYou, preferences.style(kind) == .off { ANote(text: "Questions will wait unseen until you open Airship.") }
                    }
                }
            }
            Hairline()
            ASettingsRow("Pause for") {
                VStack(alignment: .leading, spacing: Space.x6) {
                    APopup(value: pauseLabel(preferences), items: [
                        AMenuItem("Off") { preferences.pause(until: nil) },
                        AMenuItem("1 hour") { preferences.pause(until: Date().addingTimeInterval(3600)) },
                        AMenuItem("Until tomorrow") { preferences.pause(until: NotificationPreferences.tomorrow(after: Date())) },
                    ], selected: preferences.isPaused(Date()) ? nil : "Off", size: .sm, help: "Pause notifications on this Mac")
                    Text("While paused, only Needs you gets through, without sound.").textStyle(.caption).foregroundStyle(P.text3).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .onAppear { notifier.checkAuthorization() }
    }

    private func permission(_ notifier: Notifier) -> some View {
        ASettingsRow("macOS permission", alignment: .center) {
            HStack(spacing: Space.x8) {
                ADot(color: P.tone(notifier.state.tone).dot, size: 6)
                Text(notifier.state.rawValue).textStyle(.small).foregroundStyle(P.text)
                if let action = notifier.state.action {
                    AButton(action, kind: .secondary, size: .sm, help: notifier.state == .denied ? "Notification settings for Airship" : "Ask macOS to allow notifications") { notifier.requestAuthorization() }
                }
                AButton("Send a test", kind: .secondary, size: .sm, help: "Post one notification now") {
                    notifier.sendTest(label: store.label(store.localConnectionHost))
                }.disabled(!notifier.state.delivers)
            }
        }
    }
    private func pauseLabel(_ preferences: NotificationPreferences) -> String {
        guard let until = preferences.pausedUntil, preferences.isPaused(Date()) else { return "Off" }
        return "Until " + until.formatted(Calendar.current.isDateInToday(until) ? .dateTime.hour().minute() : .dateTime.weekday(.wide).hour().minute())
    }
}

extension AirshipStore {
    func connectNotifications() {
        notifier.open = { [weak self] in self?.openNotification($0) }
        notifier.isViewing = { [weak self] host, unit in
            guard let self, (NSApp as NSApplication?)?.isActive == true, ShellState.shared.mainWindowIsKey, self.chatVisible, let shown = self.terminal, shown.host == host else { return false }
            return shown.target == unit || self.unitForDisplay(shown)?.unit_id == unit
        }
    }
    var needsYouCount: Int {
        guard notifier.preferences.style(.needsYou) != .off else { return 0 }
        let questions = decisions.filter { $0.1.status == "open" || $0.1.isDeliveryUnknown }.count
        let prompts = units.filter { host, unit in unit.blocked != nil && !Notifier.isQuietPrompt(unit, events: frames[host]?.events) }.count
        let others = hosts.reduce(0) { $0 + (frames[$1]?.other ?? []).filter { $0.runtime != nil && $0.blocked != nil }.count }
        return questions + prompts + others + notifier.endedCount
    }
    func openNotification(_ target: NotificationTarget) {
        let shell = ShellState.shared
        if !mock {
            NSApp.activate(ignoringOtherApps: true)
            if case .machine = target {} else { shell.mainWindow?.makeKeyAndOrderFront(nil) }
        }
        switch target {
        case .thread(let host, let name):
            if let unit = unit(host, name) ?? frames[host]?.units?.first(where: { $0.unit_id == name }) { focus(host: host, unit: unit.displayName) }
            else { page(.history); shell.historyFocus = HistoryFocus(host: host, unit: name) }
        case .decision(let id):
            page(.needsYou)
            guard decisions.contains(where: { $0.1.id == id }) else { return }
            shell.selection = .decision(id: id); revealDecision(id)
        case .machine: settingsTab = "Hosts"; ShellActions.perform(.settings, self)
        case .inbox: page(.needsYou)
        }
    }
    private func page(_ page: SidebarPage) {
        ShellState.shared.page = page; ShellState.shared.selection = .page(page)
        if terminal != nil { closeTerminal() }
    }
}
