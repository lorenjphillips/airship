import SwiftUI
import AppKit

// MARK: Screen

struct SetupScreen: View {
    @Environment(AirshipStore.self) var store
    let step: Int
    @State private var model = SetupModel()

    var body: some View {
        let rows = model.rows(store, step: step)
        let failing = rows.filter { $0.state == .fail }
        let regression = step == 3 && failing.count == 1
        ScrollView {
            VStack(alignment: .leading, spacing: Space.x20) {
                VStack(alignment: .leading, spacing: Space.x8) {
                    PanelMarkView(size: 24)
                    Text("Set Up This Mac").font(AType.display.font.weight(.semibold))
                    Text(subtitle(rows)).foregroundStyle(P.text2).lineLimit(2)
                }
                if model.needsAppMove {
                    ABanner(tone: .info, text: "Move Airship to Applications", info: "Drag Airship to Applications, then reopen it there to finish setup. macOS cannot keep the tmux helper running from a disk image or a temporary app location.", inset: false)
                }
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(rows) { row in
                        if !regression || row.state != .pass {
                            if (row.kind == .claude || row.kind == .codex) && (row.state == .warn || row.state == .pass) {
                                RuntimeSignInView(host: store.inventory.first(where: \.isLocal)?.id ?? "", runtime: row.kind.rawValue)
                                    .padding(.vertical, Space.x4)
                            } else {
                                SetupRowView(row: row)
                            }
                            if let f = model.failure, f.row == row.kind {
                                ErrorBlock(message: f.message, hint: f.hint, command: f.command, retry: { Task { await model.run(store, step: step) } })
                                    .padding(.vertical, Space.x8)
                            }
                        }
                    }
                    if regression {
                        // The collapsed passes read as one more row: pass mark in the mark column, text at the text edge.
                        let passed = rows.filter { $0.state == .pass }.count
                        HStack(spacing: Space.x8) {
                            CheckMark("pass").frame(width: 16, alignment: .leading)
                            Text("\(passed) \(passed == 1 ? "check" : "checks") passed").textStyle(.small).foregroundStyle(P.okFg).lineLimit(1)
                        }
                        .frame(minHeight: 28)
                        .accessibilityElement(children: .combine)
                    }
                }
                VStack(alignment: .leading, spacing: Space.x12) {
                    HStack(spacing: Space.x8) {
                        AButton(primaryLabel(rows), kind: .primary, key: "⌘⏎", loading: model.busy) { Task { await model.run(store, step: step) } }
                        .disabled(primaryBlock(rows) != nil || model.busy)
                        .keyboardShortcut(.return, modifiers: .command)
                        .help(primaryBlock(rows) ?? "\(primaryLabel(rows))  ⌘⏎")
                        Button("Check Again") { Task { model.python = nil; model.runtimesProbed = false; await store.launch(); await model.probe(store, step: store.onboarding ?? step) } }
                            .chord(Shortcuts.key(.reconnect))
                            .disabled(model.busy)
                            .help(Shortcuts.help("Check again", .reconnect))
                        if rows.first(where: { $0.kind == .python })?.state == .fail {
                            Button("Choose Python…") { choosePython() }.help("Choose a Python 3.12 or newer executable")
                        }
                    }
                    .buttonStyle(.airship())
                    // Why the primary waits, inline, with somewhere for the copied fix to go (§7.3).
                    if let reason = primaryBlock(rows), rows.contains(where: { $0.state == .fail && ($0.kind == .tmux || $0.kind == .python) }) {
                        HStack(spacing: Space.x8) {
                            Text(reason).textStyle(.caption).foregroundStyle(P.text2).lineLimit(2)
                            Button("Open Terminal") { openTerminalApp() }.buttonStyle(.airship(.link)).help("Opens Terminal to run the copied fix")
                        }
                    }
                }
                if let hint = model.pathHint {
                    ALabel("CLI installed", info: "Add this directory to your shell's PATH: " + hint)
                }
                if !store.writtenFiles.isEmpty {
                    ADisclosure("Files written outside ~/.airship", count: store.writtenFiles.count, isExpanded: $model.filesOpen) {
                        VStack(alignment: .leading, spacing: Space.x4) {
                            ForEach(store.writtenFiles, id: \.self) { Text($0).textStyle(.monoCaption).foregroundStyle(P.text2).lineLimit(1).truncationMode(.middle).textSelection(.enabled) }
                        }.padding(.vertical, Space.x4)
                    }
                    .padding(.leading, -(Space.textEdge - Space.x8 - 16))
                }
            }
            // A readable column on the leading edge, with the window's standard margins.
            .frame(maxWidth: 520, alignment: .leading)
            .padding(.horizontal, 20).padding(.top, 20).padding(.bottom, Space.x24)
            .frame(maxWidth: .infinity, alignment: .topLeading)
        }
        .task(id: step) { await model.probe(store, step: step) }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            if !model.busy && !model.mock { Task { await store.launch() } }
        }
    }

    private func choosePython() {
        guard !model.mock else { return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose Python"
        panel.begin { response in
            guard response == .OK, let url = panel.url else { return }
            Task { @MainActor in
                let path = await Task.detached { PythonLocator.locate(candidates: [url.path]) }.value
                model.chosenPython = path
                model.python = .some(path)
            }
        }
    }

    private func openTerminalApp() {
        guard !model.mock else { return }
        let terminal = URL(fileURLWithPath: "/System/Applications/Utilities/Terminal.app")
        NSWorkspace.shared.openApplication(at: terminal, configuration: NSWorkspace.OpenConfiguration())
    }

    private func subtitle(_ rows: [SetupRow]) -> String {
        if step == 3 { return "tmux is missing; everything else is ready." }
        return model.needsInstall(step) ? "Install and check this Mac, then start your first agent." : "Check this Mac, then start your first agent."
    }
    private func primaryLabel(_ rows: [SetupRow]) -> String {
        let noRuntime = rows.filter { $0.kind == .claude || $0.kind == .codex }.allSatisfy { $0.state == .pending }
        if model.needsInstall(step) { return step == 2 ? "Update and set up" : "Install and set up" }
        return noRuntime ? "Set up anyway" : "Set up"
    }
    /// Why the primary is disabled, as its tooltip; nil when it can run.
    private func primaryBlock(_ rows: [SetupRow]) -> String? {
        if model.needsAppMove { return "Move Airship to Applications first" }
        if rows.first(where: { $0.kind == .python })?.state == .fail { return "Install Python 3.12 or newer first" }
        if rows.first(where: { $0.kind == .python })?.state == .running { return "Looking for Python…" }
        if rows.first(where: { $0.kind == .tmux })?.state == .fail { return "Install tmux first" }
        if let cli = rows.first(where: { $0.kind == .cli }), cli.state == .fail, cli.status == "not bundled" { return "Reopen a complete Airship app" }
        return nil
    }
}

/// One 28 h checklist row, three parts: mark + name (+ info right after it) | status in `caption` with the tone
/// colour (sans) | one trailing `sm` action slot, so every action ends on the column edge. Installing and
/// updating belong to the primary button alone.
private struct SetupRowView: View {
    let row: SetupRow

    var body: some View {
        HStack(alignment: .center, spacing: Space.x8) {
            CheckMark(row.grade).frame(width: 16, alignment: .leading)
            HStack(spacing: Space.x4) {
                Text(row.name).textStyle(.body).foregroundStyle(row.state == .pending ? P.text2 : P.text).lineLimit(1).fixedSize()
                if let info = row.info { Info(info, code: row.code, size: .sm) }
            }
            ViewThatFits(in: .horizontal) {
                status(row.status)
                status(row.short)
            }
            .frame(maxWidth: .infinity, alignment: .trailing)
            // The slot is a real view even when empty, so every status ends on the same edge.
            ZStack(alignment: .trailing) {
                Color.clear.frame(width: 80, height: 24)
                action
            }
        }
        .frame(minHeight: 28)
        .accessibilityElement(children: .combine)
    }

    private func status(_ text: String) -> some View {
        Text(text).textStyle(.caption).foregroundStyle(row.state == .fail ? P.badFg : row.state == .warn ? P.text2 : P.text3)
            .lineLimit(1).truncationMode(.middle)
    }

    @ViewBuilder private var action: some View {
        switch (row.kind, row.state) {
        case (.python, .fail):
            Button("Get Python") { if let url = URL(string: PythonLocator.downloadURL) { NSWorkspace.shared.open(url) } }.buttonStyle(.airship(size: .sm)).help("Opens python.org/downloads")
        case (.tmux, .fail):
            Button("Copy Fix") { if let c = row.code { copyText(c) } }.buttonStyle(.airship(size: .sm)).help(row.code ?? "")
        case (.claude, .warn), (.codex, .warn):
            Button("Copy") { if let c = row.code { copyText(c) } }.buttonStyle(.airship(size: .sm)).help(row.code.map { "Copy `\($0)`" } ?? "Copy the login command")
        default: EmptyView()
        }
    }
}
