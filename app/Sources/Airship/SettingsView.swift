import SwiftUI
import ServiceManagement

@MainActor enum LoginItem {
    static var allowed: Bool {
        Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.object(forInfoDictionaryKey: "CFBundleName") as? String == "Airship" && Bundle.main.bundleIdentifier == AppIdentity.expectedBundleID
    }
    static func set(_ on: Bool) throws { if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() } }
}

/// Settings (⌘,, §6.10): a 180 pt rail of panes (⌘1–6) and a `canvas` pane with a title, hairline and label/control
/// rows. 720 wide; the window's height (480–800) flows to the rail and the pane's scroll view.
struct SettingsView: View {
    @Environment(AirshipStore.self) var store
    @AppStorage("cliPath") private var cliPath = ""
    @State private var login = SMAppService.mainApp.status == .enabled
    @State private var frameworks = FrameworkList()
    @State private var frameworksLoaded = false
    @State private var theme = Appearance.stored()
    @AppStorage("terminalFontSize") private var terminalFontSize: Double = 12
    @AppStorage(QuitHold.defaultsKey) private var holdToQuit = true
    static let panes = ["General", "Appearance", "Hosts", "Models", "Framework", "About"]

    var body: some View {
        HStack(spacing: 0) {
            rail
            Hairline(axis: .vertical)
            VStack(alignment: .leading, spacing: 0) {
                Text(store.settingsTab).textStyle(.title).foregroundStyle(P.text)
                    .padding(.horizontal, Space.x24).padding(.top, Space.x20).padding(.bottom, Space.x12)
                Hairline()
                ScrollView {
                    pane.padding(Space.x24).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .background(P.canvas)
        }
        .frame(width: 720)
        .frame(maxHeight: .infinity)
        .background(P.canvas)
        .foregroundStyle(P.text)
        .background { ForEach(Array(Self.panes.enumerated()), id: \.offset) { i, pane in ShortcutKey(KeyEquivalent(Character(String(i + 1)))) { store.settingsTab = pane } } }
        .task {
            let e = await store.cli.run(["framework", "ls"])
            frameworks = e.data(as: FrameworkList.self) ?? FrameworkList(); frameworksLoaded = true
            if !e.succeeded { store.show(e, args: ["framework", "ls"]) }
        }
    }

    private var rail: some View {
        VStack(alignment: .leading, spacing: Space.x2) {
            Text("Settings").textStyle(.micro).foregroundStyle(P.text3).padding(.horizontal, Space.x12).frame(height: Space.groupH).padding(.top, Space.x12)
            ForEach(Array(Self.panes.enumerated()), id: \.offset) { i, pane in
                RailRow(title: pane, key: "⌘\(i + 1)", selected: store.settingsTab == pane) { store.settingsTab = pane }
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Space.x8).padding(.bottom, Space.x8)
        .frame(width: 180)
        .background(P.sidebar)
    }

    @ViewBuilder private var pane: some View {
        switch store.settingsTab {
        case "General": general
        case "Appearance": appearance
        case "Hosts": HostsSettings()
        case "Models": ModelsSettings()
        case "Framework": FrameworkSettings(frameworks: frameworks, loaded: frameworksLoaded)
        default: about
        }
    }

    // MARK: General

    private var general: some View {
        let local = store.inventory.first(where: \.isLocal)?.id
        let server = local.flatMap { store.frames[$0]?.tmux?.server }
        let notifications = store.notifier.state
        return VStack(alignment: .leading, spacing: Space.x16) {
            ASettingsRow("CLI", info: "Airship bundles its own copy of the CLI and installs it to ~/.airship/bin.") {
                CLIRow(cliPath: $cliPath)
            }
            ASettingsRow("Open at login", info: LoginItem.allowed ? nil : "Available once Airship runs from an installed, signed app bundle.", alignment: .center) {
                ASwitch(login ? "On" : "Off", isOn: $login).disabled(!LoginItem.allowed)
                    .onChange(of: login) { _, value in
                        do { try LoginItem.set(value) } catch { store.setToast(Toast(message: error.localizedDescription, error: true)) }
                    }
            }
            ASettingsRow("Host tmux from Airship", info: "Stops repeated macOS privacy prompts by making Airship the process that owns the tmux server.", alignment: .center) {
                HStack(spacing: Space.x12) {
                    ASwitch(server?.hosted_by == "app" ? "On" : "Off", isOn: Binding(get: { server?.hosted_by == "app" }, set: { store.perform($0 ? AppIdentity.rehostArguments() : ["server", "rehost", "cli"]) }))
                        .disabled(!store.mock && !AppIdentity.canHostServer())
                    Text(!store.mock && !AppIdentity.canHostServer() ? "Move Airship to Applications" : tmuxStatus(server)).textStyle(.caption).foregroundStyle(P.text3).lineLimit(1)
                }
            }
            ASettingsRow("Hold ⌘Q to quit", info: "A tap of ⌘Q shows a reminder instead of quitting; hold it for a second to quit. Quit from the menu or the Dock quits at once.", alignment: .center) {
                ASwitch(holdToQuit ? "On" : "Off", isOn: $holdToQuit)
            }
            ASettingsRow("Notifications", alignment: .center) {
                HStack(spacing: Space.x8) {
                    ADot(color: P.tone(notifications.tone).dot, size: 6)
                    Text(notifications.rawValue).textStyle(.small).foregroundStyle(P.text)
                    if notifications == .notAsked {
                        AButton("Enable", kind: .secondary, size: .sm, help: "Ask macOS to allow notifications") { store.notifier.requestAuthorization() }
                    } else if let action = notifications.action {
                        AButton(action, kind: .secondary, size: .sm, help: "Notification settings for Airship") {
                            if let u = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") { NSWorkspace.shared.open(u) }
                        }
                    }
                }
            }
            if !store.writtenFiles.isEmpty {
                ASettingsRow("Also wrote", info: "Files setup created outside ~/.airship.", alignment: .top) {
                    VStack(alignment: .leading, spacing: Space.x4) {
                        ForEach(store.writtenFiles, id: \.self) { Text($0).textStyle(.mono).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle).textSelection(.enabled) }
                    }
                }
            }
        }
    }
    private func tmuxStatus(_ server: TmuxServer?) -> String {
        guard let server else { return store.feedUp ? "not reporting" : "waiting for status" }
        var s = server.hosted_by == "app" ? "hosted by Airship" : server.hosted_by == "cli" ? "hosted by the CLI" : "not running"
        if server.rehost_pending == true { s += " · switches when the server next starts" }
        return s
    }

    /// Settings → Appearance (system.md §6.10): theme, app icon, terminal font size, Reduce Motion (read-only).
    /// Every row is `stacked` (label above its control) because the six icon tiles need the whole pane, and one
    /// pane never mixes a stacked row with the 180 pt label column.
    private var appearance: some View {
        VStack(alignment: .leading, spacing: Space.x20) {
            ASettingsRow("Theme", info: "System follows macOS. Light and Dark apply to every window, sheet and the terminal.", stacked: true) {
                ASegmented(Appearance.allCases.map { ASegment($0, $0.label) }, selection: $theme).frame(width: 240)
                    .onChange(of: theme) { _, value in Appearance.current = value }
            }
            ASettingsRow("App icon", info: "Dock, ⌘-Tab and window icon while Airship runs. Finder and Launchpad keep the default: the app bundle is never modified, so its signature stays valid.", stacked: true) {
                AppIconPicker()
            }
            ASettingsRow("Terminal font", info: "Also ⌘= and ⌘− while the terminal is focused; ⌘0 resets.", stacked: true) {
                AStepper(value: $terminalFontSize, range: AirshipTerminal.sizes)
            }
            ASettingsRow("Reduce Motion", info: "Follows System Settings → Accessibility → Display. Airship halves its animations and swaps the working arc for a pulse.", stacked: true) {
                Text(Motion.reduced ? "On · from System" : "Off · from System").textStyle(.small).foregroundStyle(P.text2)
            }
        }
    }
// MARK: About

    private var about: some View {
        AboutPane()
    }
}

/// One rail row: 32 h, `small`, selected `active` with the accent bar; the key cap appears on hover.
private struct RailRow: View {
    let title: String
    let key: String
    let selected: Bool
    let action: () -> Void
    @State private var hover = false
    var body: some View {
        HStack(spacing: Space.x8) {
            Text(title).textStyle(selected ? .bodyMedium : .body).foregroundStyle(selected ? P.text : P.text2).lineLimit(1)
            Spacer(minLength: 0)
            if hover { KeyCap(key, dim: true) }
        }
        .padding(.horizontal, Space.x12).frame(height: Space.rowH1)
        .background(selected ? P.active : hover ? P.hover : .clear, in: RoundedRectangle(cornerRadius: Radius.r2, style: .continuous))
        .overlay(alignment: .leading) { if selected { RoundedRectangle(cornerRadius: 1).fill(P.accent).frame(width: 2).padding(.vertical, Space.x8) } }
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .onTapGesture(perform: action)
        .animation(Motion.hover, value: hover)
        .help(KeyCap.help(title, key))
        .accessibilityAddTraits(selected ? [.isButton, .isSelected] : .isButton)
    }
}

/// CLI path, version, Reinstall, and the path override behind "Advanced".
private struct CLIRow: View {
    @Environment(AirshipStore.self) var store
    @Binding var cliPath: String
    @State private var advanced = false
    @State private var reinstalling = false
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            HStack(spacing: Space.x8) {
                Text(store.cli.path ?? "not found").textStyle(.mono).foregroundStyle(store.cli.path == nil ? P.badFg : P.text).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                if !store.cliVersion.isEmpty { Text(store.cliVersion).textStyle(.caption).foregroundStyle(P.text3).fixedSize() }
                Spacer(minLength: Space.x8)
                AButton("Reinstall", kind: .secondary, size: .sm, loading: reinstalling, help: "Install the bundled CLI again") { Task { await reinstall() } }
            }
            AButton(advanced ? "Hide advanced" : "Advanced…", kind: .link, size: .sm, help: "Path override") { withAnimation(Motion.fast) { advanced.toggle() } }
            if advanced {
                HStack(alignment: .bottom, spacing: Space.x8) {
                    AField("Path override", text: $cliPath, placeholder: "/usr/local/bin/airship", mono: true, info: "Used instead of the bundled CLI. Leave empty to search the usual places.", clearable: true, onSubmit: apply)
                    AButton("Apply", kind: .secondary, size: .md, key: "⏎", help: "Use this path and check again", action: apply)
                }
            }
        }
    }
    private func apply() {
        Task {
            store.cli = store.mock ? MockCLI(fixtures: store.fixtures) : CLI(path: CLILocator.locate(env: ProcessInfo.processInfo.environment, override: cliPath))
            await store.launch()
        }
    }
    private func reinstall() async {
        guard !reinstalling else { return }
        if store.mock { store.setToast(Toast(message: "Not available in preview", error: false)); return }
        reinstalling = true
        let outcome = await CLIInstaller.install()
        reinstalling = false
        switch outcome {
        case .installed:
            store.setToast(Toast(message: "Reinstalled the CLI", error: false))
            store.cli = CLI(path: CLILocator.locate(env: ProcessInfo.processInfo.environment, override: cliPath))
            await store.launch()
        case .failed(let message, let hint, let command):
            store.setToast(Toast(message: message, hint: hint, command: command, error: true))
        default:
            store.setToast(Toast(message: outcome.message, error: true))
        }
    }
}
