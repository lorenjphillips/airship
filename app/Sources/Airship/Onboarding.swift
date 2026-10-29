import SwiftUI
import AppKit

// First run (docs/design/system.md §7): one Setup screen with a live checklist instead of five states. The
// store still decides *that* setup is needed (`store.onboarding` 1–4 from `Store.launch`); this screen shows
// every row at once, installs the bundled CLI through the CLI's own installer, runs `init` and re-checks.
// `AIRSHIP_SETUP=<row>` previews the screen with that row failing (python · cli · update · tmux · claude · codex · init).

/// The entry point `PanelView` renders while `store.onboarding != nil`.
struct Onboarding: View {
    let step: Int
    var body: some View { SetupScreen(step: step) }
}

// MARK: Rows

enum SetupRowState { case pending, running, pass, warn, fail }

struct SetupRow: Identifiable {
    enum Kind: String, CaseIterable { case python, cli, tmux, claude, codex }
    let kind: Kind
    var state: SetupRowState
    var status: String
    var info: String? = nil
    var code: String? = nil
    /// A shorter status for narrow columns; defaults to the status without its "installed ·" prefix.
    var shortStatus: String? = nil
    var id: String { kind.rawValue }
    var short: String { shortStatus ?? (status.hasPrefix("installed · ") ? String(status.dropFirst("installed · ".count)) : status) }
    var name: String {
        switch kind {
        case .python: return "Python 3.12"
        case .cli: return "airship CLI"
        case .tmux: return "tmux 3.2+"
        case .claude: return "Claude Code"
        case .codex: return "Codex"
        }
    }
    var grade: String {
        switch state { case .pending: return "pending"; case .running: return "running"; case .pass: return "pass"; case .warn: return "warn"; case .fail: return "fail" }
    }
}

/// What `runtimes ls` reports per runtime (cli.md §runtimes).
struct RuntimeRow: Codable { var name: String?; var installed: Bool?; var version: String?; var logged_in: Bool?; var remedy: String? }
struct RuntimeList: Codable { var runtimes: [RuntimeRow]? }

/// A failed step: shown as an `ErrorBlock` under its row.
struct SetupFailure { var row: SetupRow.Kind; var message: String; var hint: String?; var command: String? }

/// Derives the checklist from the store's doctor report, the bundled installer's probes and `runtimes ls`,
/// and runs the setup sequence: install → init → rehost → re-check.
@MainActor @Observable final class SetupModel {
    var python: String?? = nil           // nil: not probed yet · .some(nil): not found · .some(path)
    var runtimes: [RuntimeRow] = []
    var runtimesProbed = false
    var busy = false
    var running: SetupRow.Kind?
    var failure: SetupFailure?
    var filesOpen = false
    var pathHint: String?
    var chosenPython: String?
    var needsAppMove: Bool { preview == "app" || !mock && Bundle.main.bundleURL.pathExtension == "app" && !AppIdentity.canHostServer() }
    let preview: String?
    let mock: Bool

    init(env: [String: String] = ProcessInfo.processInfo.environment) {
        mock = env["AIRSHIP_MOCK"] == "1" || env["AIRSHIP_PREVIEW"] == "1"
        preview = env["AIRSHIP_SETUP"]
    }

    // MARK: Derivation

    func rows(_ s: AirshipStore, step: Int) -> [SetupRow] {
        [pythonRow(step), cliRow(s, step), tmuxRow(s, step), runtimeRow(s, step, "claude"), runtimeRow(s, step, "codex")]
    }

    private func pythonRow(_ step: Int) -> SetupRow {
        if mock {
            return preview == "python" ? SetupRow(kind: .python, state: .fail, status: "not found", info: PythonLocator.remedy, code: PythonLocator.homebrewCommand)
                                       : SetupRow(kind: .python, state: .pass, status: "/opt/homebrew/bin/python3.12")
        }
        if step >= 3 { return SetupRow(kind: .python, state: .pass, status: "ok") }
        switch python {
        case .none: return SetupRow(kind: .python, state: .running, status: "checking…")
        case .some(.none): return SetupRow(kind: .python, state: .fail, status: "not found", info: PythonLocator.remedy + " Airship is a stdlib Python zipapp; the installer pins the interpreter it finds.", code: PythonLocator.homebrewCommand)
        case .some(.some(let path)): return SetupRow(kind: .python, state: .pass, status: path.replacingOccurrences(of: NSHomeDirectory(), with: "~"))
        }
    }

    private func cliRow(_ s: AirshipStore, _ step: Int) -> SetupRow {
        if running == .cli { return SetupRow(kind: .cli, state: .running, status: "installing…") }
        switch step {
        case 1:
            if !mock, BundledCLI.directory() == nil {
                return SetupRow(kind: .cli, state: .fail, status: "not bundled", info: "Download a complete Airship app, move it to Applications, then reopen it. The matching CLI is included in the app.")
            }
            return SetupRow(kind: .cli, state: .fail, status: "not installed")
        case 2:
            let found = mock ? "0.9.2" : s.cliVersion.isEmpty ? "incompatible" : s.cliVersion
            return SetupRow(kind: .cli, state: .warn, status: "\(found) · needs \(Schema.minCLI)", info: "The installed CLI speaks an older protocol. Update reinstalls the bundled copy over it; nothing in ~/.airship is lost.", shortStatus: "needs \(Schema.minCLI)")
        default: return SetupRow(kind: .cli, state: .pass, status: s.cliVersion.isEmpty ? "installed" : s.cliVersion)
        }
    }

    private func tmuxRow(_ s: AirshipStore, _ step: Int) -> SetupRow {
        if step <= 2 { return SetupRow(kind: .tmux, state: .pending, status: "after install") }
        if step == 3 || (mock && preview == "tmux") {
            let check = s.doctorChecks.first { ["tmux.missing", "tmux.version"].contains($0.id ?? "") }
            let detail = check?.detail.flatMap { $0.isEmpty ? nil : $0 } ?? "not installed"
            let remedy = check?.remedy ?? "install tmux 3.2 or newer"
            let command = check?.command.map(Shell.join) ?? "brew install tmux"
            return SetupRow(kind: .tmux, state: .fail, status: detail, info: remedy.prefix(1).uppercased() + remedy.dropFirst() + ". Airship re-checks when you come back.", code: command)
        }
        if let check = s.doctorChecks.first(where: { $0.id == "tmux.version" }) {
            return SetupRow(kind: .tmux, state: check.grade == "pass" ? .pass : .fail, status: check.detail?.isEmpty == false ? check.detail! : check.grade == "pass" ? "ok" : "not installed")
        }
        return SetupRow(kind: .tmux, state: mock ? .pass : .pending, status: mock ? "3.4" : "checking…")
    }

    private func runtimeRow(_ s: AirshipStore, _ step: Int, _ name: String) -> SetupRow {
        let kind: SetupRow.Kind = name == "claude" ? .claude : .codex
        let login = "Sign in here, or use the runtime’s login in a terminal on this Mac"
        if mock {
            let failing = preview == name
            if failing { return SetupRow(kind: kind, state: .pending, status: "not detected", info: "Install \(kind.rawValue == "claude" ? "Claude Code" : "Codex") and sign in; Airship re-checks when you come back.", code: name == "claude" ? "npm install -g @anthropic-ai/claude-code" : "npm install -g @openai/codex") }
            if name == "claude" && preview != "init" { return SetupRow(kind: kind, state: .warn, status: "installed · sign in", info: login, code: "claude auth login") }
            return SetupRow(kind: kind, state: .pass, status: "installed · signed in")
        }
        if step <= 2 { return SetupRow(kind: kind, state: .pending, status: "after install") }
        let installed = s.doctorChecks.first { $0.id == "runtime.\(name)" }
        let loginCheck = s.doctorChecks.first { $0.id == "runtime.\(name).login" }
        let rt = runtimes.first { $0.name == name }
        let isInstalled = installed.map { $0.grade == "pass" } ?? rt?.installed
        let loggedIn: Bool? = loginCheck.map { $0.grade == "pass" ? true : $0.grade == "fail" ? false : nil } ?? rt?.logged_in
        let remedy = loginCheck?.remedy ?? installed?.remedy ?? rt?.remedy
        guard let isInstalled else { return SetupRow(kind: kind, state: runtimesProbed ? .pending : .running, status: runtimesProbed ? "not detected" : "checking…") }
        guard isInstalled else {
            return SetupRow(kind: kind, state: .pending, status: "not detected", info: remedy.map { "Not required. " + $0 } ?? "Not required. Install it and sign in; Airship re-checks when you come back.", code: remedy.flatMap(commandIn))
        }
        switch loggedIn {
        case .some(true): return SetupRow(kind: kind, state: .pass, status: "installed · signed in")
        case .some(false): return SetupRow(kind: kind, state: .warn, status: "installed · sign in", info: login, code: remedy.flatMap(commandIn) ?? "\(name) login")
        case .none: return SetupRow(kind: kind, state: .pass, status: "installed", info: "Sign-in state could not be read; the first agent will tell you if it needs a login.")
        }
    }

    /// A command inside a remedy sentence ("run `claude auth login`"), else the sentence itself when it looks like one.
    private func commandIn(_ remedy: String) -> String? {
        if let open = remedy.firstIndex(of: "`"), let close = remedy[remedy.index(after: open)...].firstIndex(of: "`") { return String(remedy[remedy.index(after: open)..<close]) }
        return remedy.split(separator: " ").count <= 3 ? remedy : nil
    }

    // MARK: Probes

    func probe(_ s: AirshipStore, step: Int) async {
        if mock { return }
        if step <= 2, python == nil { python = .some(await PythonLocator.locate()) }
        if step >= 3, !runtimesProbed, s.doctorChecks.first(where: { ($0.id ?? "").hasPrefix("runtime.") }) == nil {
            let e = await s.cli.run(["runtimes", "ls"])
            runtimes = e.data(as: RuntimeList.self)?.runtimes ?? []
            runtimesProbed = true
        }
    }

    // MARK: The primary

    func needsInstall(_ step: Int) -> Bool { step <= 2 }

    /// Install → init → rehost → re-check, stopping at the first failure with an `ErrorBlock` under its row.
    func run(_ s: AirshipStore, step: Int) async {
        guard !busy, !needsAppMove else { return }
        busy = true; failure = nil
        defer { busy = false; running = nil }
        if mock { await s.launch(); return }
        if needsInstall(step) {
            running = .cli
            let outcome = await CLIInstaller.install(python: chosenPython)
            running = nil
            switch outcome {
            case .installed(let wrapper, let hint):
                s.cli = CLI(path: wrapper)
                pathHint = hint
            case .pythonMissing(let remedy):
                python = .some(nil)
                failure = SetupFailure(row: .python, message: "Python 3.12 or newer was not found", hint: remedy, command: PythonLocator.homebrewCommand); return
            case .notBundled:
                failure = SetupFailure(row: .cli, message: "This build carries no CLI", hint: "Download a complete Airship app and reopen it from Applications.", command: nil); return
            case .failed(let message, let hint, let command):
                failure = SetupFailure(row: .cli, message: message, hint: tailoredHint(message) ?? hint, command: tailoredCommand(message) ?? command); return
            }
            await s.launch()
            guard let next = s.onboarding else { showPathHint(s); return }
            if next <= 2 { failure = SetupFailure(row: .cli, message: "The CLI is still not usable", hint: "run `airship version` in a terminal to see why", command: "airship version"); return }
            if next == 3 { return }
        }
        if s.onboarding == 4 || step == 4 {
            let e = await s.action(["init"])
            s.toast = nil
            guard e.succeeded else {
                failure = SetupFailure(row: .cli, message: e.error?.message ?? "init failed", hint: e.error?.hint, command: "airship init"); return
            }
            s.writtenFiles = e.data?["files_outside_home"]?.array?.compactMap(\.string) ?? e.data?["files"]?.array?.compactMap(\.string) ?? []
            if AppIdentity.canHostServer() {
                let hosted = await s.action(AppIdentity.rehostArguments())
                s.toast = nil
                guard hosted.succeeded else {
                    failure = SetupFailure(row: .cli, message: hosted.error?.message ?? "Could not host tmux", hint: hosted.error?.hint, command: "airship " + Shell.join(AppIdentity.rehostArguments())); return
                }
                let files = hosted.data?["files_outside_home"]?.array?.compactMap(\.string) ?? []
                s.writtenFiles = Array(Set(s.writtenFiles + files)).sorted()
            }
            await s.launch()
            showPathHint(s)
        }
    }

    private func showPathHint(_ s: AirshipStore) {
        guard let pathHint else { return }
        s.setToast(Toast(message: "CLI installed", hint: "Add to PATH: " + pathHint, command: "export PATH=" + Shell.q(pathHint) + ":\"$PATH\"", error: false))
    }

    private func tailoredHint(_ message: String) -> String? {
        let m = message.lowercased()
        if m.contains("permission denied") { return "~/.airship is not writable by you; fix its ownership, then try again" }
        if m.contains("quarantine") || m.contains("not permitted") { return "macOS quarantined the bundled CLI; clear the flag, then try again" }
        return nil
    }
    private func tailoredCommand(_ message: String) -> String? {
        let m = message.lowercased()
        if m.contains("permission denied") { return "sudo chown -R \"$USER\" ~/.airship" }
        if m.contains("quarantine") || m.contains("not permitted"), let dir = BundledCLI.directory() { return "xattr -d com.apple.quarantine " + Shell.q(dir.appendingPathComponent("airship.pyz").path) }
        return nil
    }
}
