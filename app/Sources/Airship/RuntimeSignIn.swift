import SwiftUI
import AppKit

struct RuntimeSignInState: Codable, Equatable {
    var runtime: String?
    var account: String?
    var installed: Bool?
    var logged_in: Bool?
    var state: String?
    var attempt_state: String?
    var attempt: String?
    var expires_at: Double?
    var url: String?
    var device_code: String?
    var manual_code: Bool?
    var input_required: Bool?
    var email: String?

    var active: Bool { ["starting", "waiting", "cancelling"].contains(state ?? "") }
    var signedIn: Bool? { logged_in ?? (state == "signed_in" ? true : state == "signed_out" ? false : nil) }
    var label: String {
        switch state {
        case "signed_in": return "Signed in"
        case "signed_out": return "Signed out"
        case "starting", "waiting", "cancelling": return "Signing in"
        case "cancelled": return "Sign-in cancelled"
        case "expired": return "Sign-in expired"
        case "failed": return "Sign-in failed"
        case "not_installed": return "Not installed"
        default: return "Sign-in needs checking"
        }
    }

    var browserURL: URL? {
        guard active, let url, let parsed = URLComponents(string: url), parsed.scheme == "https",
              parsed.user == nil, parsed.password == nil, parsed.port == nil, parsed.fragment == nil else { return nil }
        let allowed = ["claude.ai": "/oauth/authorize", "console.anthropic.com": "/oauth/authorize",
                       "platform.claude.com": "/oauth/authorize", "claude.com": "/cai/oauth/authorize",
                       "auth.openai.com": "/codex/device", "accounts.google.com": "/o/oauth2/auth"]
        guard let host = parsed.percentEncodedHost, allowed[host] == parsed.percentEncodedPath else { return nil }
        if host == "accounts.google.com" {
            func values(_ name: String) -> [String?] { (parsed.queryItems ?? []).filter { $0.name == name }.map(\.value) }
            guard values("redirect_uri") == ["https://antigravity.google/oauth-callback"], values("response_type") == ["code"] else { return nil }
        }
        return parsed.url
    }
}

enum SignInPhase: Equatable { case idle, starting, waiting, checking, cancelling, done, ended(String) }

struct SignInEffects {
    var open: @MainActor (URL) -> Void = { _ in }
    var copy: @MainActor (String) -> Void = { _ in }
    var signedIn: @MainActor (RuntimeSignInModel) async -> String? = { _ in nil }
}

@MainActor @Observable final class RuntimeSignInModel {
    private enum Outcome { case applied, failed, unsupported, replaced }

    let host: String
    let runtime: String
    let account: String
    var snapshot: RuntimeSignInState?
    var failure: Envelope?
    var busy = false
    var completedAt: Double?
    var failedCommand: [String] = []
    var copied = false
    private(set) var welcome = false
    private(set) var terminalUnit: String?
    private(set) var terminalHost = ""
    @ObservationIgnored var effects = SignInEffects()
    @ObservationIgnored var pause: Duration = .seconds(2)
    private(set) var answeredAt: Date?
    private(set) var unconfirmed = false
    @ObservationIgnored private var omitsAccount = false
    @ObservationIgnored private var observedAttempt: String?
    @ObservationIgnored private var arriving = false
    @ObservationIgnored private var opened = false
    @ObservationIgnored private var cancelled = false
    @ObservationIgnored private var generation = 0
    @ObservationIgnored private var following: Task<Void, Never>?

    init(host: String, runtime: String, account: String = "default") { self.host = host; self.runtime = runtime; self.account = account }

    var id: String { AccountID.make(runtime: runtime, name: account) }
    var copyableCommand: String {
        let args = failure == nil ? command("sign-in") : failedCommand
        return "airship " + Shell.join(CLIArgs.full(args, host: host.isEmpty ? nil : host).filter { $0 != "--json" })
    }
    var phase: SignInPhase {
        if welcome { return .done }
        if let failure { return .ended(failure.error?.message ?? "Could not sign in") }
        switch snapshot?.state {
        case "starting": return .starting
        case "waiting" where snapshot?.url == nil && snapshot?.device_code == nil: return .starting
        case "waiting": return snapshot?.manual_code == true && snapshot?.input_required == false ? .checking : .waiting
        case "cancelling": return .cancelling
        case "expired": return .ended("Sign-in expired before it finished")
        case "failed": return .ended("Sign-in did not finish")
        default: return .idle
        }
    }

    func recoveredLogin(since: Double?) -> Bool {
        snapshot?.state == "signed_in" && completedAt.map { $0 >= (since ?? 0) } == true
    }

    func read(_ cli: any CLIRunner, quiet: Bool = false) async {
        guard !busy else { return }
        _ = await request("sign-in-status", quiet: quiet, cli: cli)
    }

    func presentAttempt() {
        guard let snapshot, snapshot.active else { return }
        arriving = true
        arrive(snapshot)
    }

    func receive(_ result: Envelope, since: Date, cli: any CLIRunner) async -> Bool {
        guard !busy, snapshot?.active != true, answeredAt ?? .distantPast <= since else { return true }
        omitsAccount = false
        return await request("sign-in-status", quiet: true, supplied: result, cli: cli) != .failed
    }

    func settleSignOut(_ loggedIn: Bool?) {
        stop()
        generation += 1
        completedAt = nil; failure = nil; welcome = false; observedAttempt = nil
        answeredAt = Date()
        unconfirmed = loggedIn == nil
        snapshot = RuntimeSignInState(runtime: runtime, account: id, logged_in: loggedIn, state: loggedIn.map { $0 ? "signed_in" : "signed_out" } ?? "unknown",
                                      email: loggedIn == true ? snapshot?.email : nil)
    }

    func start(_ cli: any CLIRunner, mock: Bool, terminal: Bool = false, grouped: Bool = false, supplied: Envelope? = nil) async {
        guard !busy else { return }
        stop()
        observedAttempt = nil
        completedAt = nil; failure = nil; welcome = false; copied = false; opened = false; cancelled = false; omitsAccount = false; terminalUnit = nil
        if mock {
            guard !terminal else { return }
            let device = runtime == "codex"
            observedAttempt = "preview"
            snapshot = RuntimeSignInState(runtime: runtime, installed: true, state: "waiting", attempt: "preview",
                                          url: device ? "https://auth.openai.com/codex/device" : "https://example.invalid/sign-in",
                                          device_code: device ? "ABCD-EFGH" : nil, manual_code: !device, input_required: !device)
            return
        }
        busy = true
        defer { busy = false }
        if !terminal {
            let before = snapshot
            snapshot = RuntimeSignInState(runtime: runtime, state: "starting")
            arriving = !grouped
            let outcome = await request("sign-in", grouped: grouped, supplied: supplied, cli: cli)
            if outcome == .applied { return }
            snapshot = before
            if outcome != .unsupported { return }
        }
        await openPane(cli)
    }

    func update(_ cli: any CLIRunner, mock: Bool, code: String? = nil) async {
        guard let attempt = snapshot?.attempt, snapshot?.active == true, !busy else { return }
        if mock {
            snapshot = RuntimeSignInState(runtime: runtime, installed: true, logged_in: code != nil,
                                          state: code == nil ? "cancelled" : "signed_in", email: code == nil ? nil : "person@example.com")
            if code != nil { completedAt = Date().timeIntervalSince1970; finish() }
            return
        }
        busy = true
        defer { busy = false }
        cancelled = code == nil
        if await request("sign-in", ["--attempt", attempt] + (code.map { ["--code", $0] } ?? ["--cancel"]), cli: cli) != .applied { cancelled = false }
    }

    func settleTerminal(_ cli: any CLIRunner, completed: Bool, account: RuntimeAccount?) async {
        guard !busy else { return }
        let outcome = await request("sign-in-status", quiet: true, cli: cli)
        guard completed, !busy, snapshot?.active != true else { return }
        if outcome != .applied || snapshot?.signedIn == nil, account?.signed_in == true {
            snapshot = RuntimeSignInState(runtime: runtime, logged_in: true, state: "signed_in", email: account?.email)
        }
        if snapshot?.state == "signed_in" { completedAt = Date().timeIntervalSince1970 }
    }

    func show(_ state: RuntimeSignInState?) { snapshot = state; welcome = state?.state == "signed_in" }
    func stop() { following?.cancel(); following = nil }

    private func command(_ verb: String, _ rest: [String] = []) -> [String] {
        ["runtimes", verb, runtime] + (omitsAccount ? [] : ["--account", account]) + rest
    }

    private func otherAccount(_ result: Envelope) -> Bool {
        result.data?["account"]?.string.map { !$0.isEmpty && $0 != account && $0 != id } ?? false
    }

    private func request(_ verb: String, _ rest: [String] = [], quiet: Bool = false, grouped: Bool = false, supplied: Envelope? = nil, cli: any CLIRunner) async -> Outcome {
        generation += 1
        let turn = generation, target = host.isEmpty ? nil : host
        var args = command(verb, rest)
        let asked = Date()
        var result: Envelope
        if let supplied { result = supplied } else { result = await cli.run(args, host: target) }
        if account == "default", !omitsAccount, rest.isEmpty, result.code == "bad_args", turn == generation {
            omitsAccount = true
            args = command(verb)
            result = await cli.run(args, host: target)
        }
        guard turn == generation else { return .replaced }
        if result.succeeded, !otherAccount(result), let next = result.data(as: RuntimeSignInState.self),
           next.runtime == nil || next.runtime == runtime, next.state != nil || next.logged_in != nil {
            failure = nil
            answeredAt = asked
            unconfirmed = false
            apply(next, cli: cli)
            return .applied
        }
        if !grouped, rest.isEmpty, verb == "sign-in", result.code == "sign_in_unsupported" || args.contains("--account") && result.code == "bad_args" { return .unsupported }
        if quiet { return .failed }
        stop()
        if let code = CLIArgs.code(in: args) {
            func safe(_ text: String?) -> String? { text.flatMap { $0.contains(code) || $0.contains("--code") ? nil : $0 } }
            failure = .local(safe(result.code) ?? "internal", safe(result.error?.message) ?? "Could not confirm the code",
                             hint: safe(result.error?.hint) ?? "Check the sign-in state before trying another code.")
            failedCommand = command("sign-in-status")
        } else {
            failure = result.succeeded ? .local("internal", "Could not read sign-in state", hint: "Check that this machine runs the current Airship.") : result
            failedCommand = args
        }
        return .failed
    }

    private func apply(_ next: RuntimeSignInState, cli: any CLIRunner) {
        let wasActive = snapshot?.active == true
        snapshot = next
        if next.active {
            if !wasActive { completedAt = nil; opened = false; copied = false }
            if observedAttempt == nil { observedAttempt = next.attempt }
            arrive(next)
            follow(cli)
            return
        }
        stop()
        defer { observedAttempt = nil; arriving = false; cancelled = false }
        guard wasActive else { return }
        let now = Date().timeIntervalSince1970, watched = next.attempt != nil && next.attempt == observedAttempt
        let unsettled = ["signed_in", "signed_out", "unknown", nil].contains(next.state)
        if watched, let own = next.attempt_state { snapshot?.state = own }
        else if cancelled { snapshot?.state = "cancelled" }
        else if unsettled, let end = next.expires_at, end <= now { snapshot?.state = "expired" }
        else if unsettled, next.state != "signed_in" { snapshot?.state = "failed" }
        if watched, snapshot?.state == "signed_in" { completedAt = now; finish() }
    }

    private func arrive(_ next: RuntimeSignInState) {
        guard arriving else { return }
        if let code = next.device_code, !copied { effects.copy(code); copied = true }
        if let url = next.browserURL, !opened { opened = true; effects.open(url) }
    }

    private func follow(_ cli: any CLIRunner) {
        guard following == nil else { return }
        following = Task { [weak self] in
            var misses = 0
            while let pause = self?.pause {
                try? await Task.sleep(for: pause)
                guard !Task.isCancelled, let self, self.snapshot?.active == true, misses < 3 else { break }
                if self.busy { continue }
                let outcome = await self.request("sign-in-status", quiet: misses < 2, cli: cli)
                misses = outcome == .failed || outcome == .unsupported ? misses + 1 : 0
            }
            if !Task.isCancelled { self?.following = nil }
        }
    }

    private func finish() {
        welcome = true
        let reload = Task {
            if let email = await effects.signedIn(self), snapshot?.state == "signed_in", snapshot?.email == nil { snapshot?.email = email }
        }
        Task {
            try? await Task.sleep(for: pause)
            await reload.value
            welcome = false
        }
    }

    private func openPane(_ cli: any CLIRunner) async {
        let args = AccountCommands.signIn(id)
        let result = await cli.run(args, host: host.isEmpty ? nil : host, timeout: 60)
        guard result.succeeded, let unit = result.data?["unit"]?.string, !unit.isEmpty else {
            failure = result.succeeded ? .local("sign_in_response", "The sign-in terminal did not report its name", hint: "Refresh, then open it from the sidebar.") : result
            failedCommand = args
            return
        }
        terminalHost = host.isEmpty ? result.data?["target"]?.string?.split(separator: ":", maxSplits: 1).first.map(String.init) ?? host : host
        terminalUnit = unit
        snapshot = nil
    }
}

struct SignInPane {
    let model: RuntimeSignInModel
    let finished: Set<String>
    let previous: TermTarget?
    var seen = false
}

@MainActor extension AirshipStore {
    func runtimeSignIn(host: String, runtime: String, account: String? = nil) -> RuntimeSignInModel {
        let main = launchCatalog.snapshot.accounts(host: host, runtime: runtime).first { $0.default == true }?.displayName
        let name = account.map(AccountID.name).flatMap { $0.isEmpty ? nil : $0 } ?? main ?? "default"
        let key = host + "|" + AccountID.make(runtime: runtime, name: name)
        let model = runtimeSignIns[key] ?? RuntimeSignInModel(host: host, runtime: runtime, account: name)
        if runtimeSignIns[key] == nil {
            if !mock {
                model.effects = SignInEffects(open: { NSWorkspace.shared.open($0) }, copy: copyText, signedIn: { [weak self] in await self?.reloadAccount($0)?.email })
            }
            runtimeSignIns[key] = model
        }
        return model
    }

    func startSignIn(_ model: RuntimeSignInModel, terminal: Bool = false) {
        Task {
            guard !model.busy else { return }
            let finished = Set((frames[model.host]?.units ?? []).filter(\.isFinished).compactMap(\.unit_id))
            await model.start(cli, mock: mock, terminal: terminal)
            guard !mock, let unit = model.terminalUnit else { return }
            guard onboarding == nil else {
                model.failure = .local("sign_in_terminal", "This sign-in continues in a terminal", hint: "Run the command to finish it.")
                model.failedCommand = ["attach", unit]
                return
            }
            openSignIn(model, finished: finished, unit: unit)
        }
    }

    func settleSignInPanes(_ host: String, _ units: [Unit]) {
        for (key, pane) in signInPanes where key.hasPrefix(host + "|") {
            let unit = units.first { host + "|" + $0.displayName == key }
            if let unit, !unit.isFinished { signInPanes[key]?.seen = true; continue }
            guard pane.seen || unit?.unit_id.map({ !pane.finished.contains($0) }) == true else { continue }
            signInPanes[key] = nil
            if terminal?.id == key {
                if let back = pane.previous, self.unit(back.host, back.target) != nil {
                    ShellState.shared.activate(RowID.unit(host: back.host, name: back.target).key, self, focusTerminal: false)
                } else { closeTerminal() }
                openAccounts(host: host)
            }
            Task {
                let account = await reloadAccount(pane.model)
                await pane.model.settleTerminal(cli, completed: unit?.activity == "done", account: account)
            }
        }
    }

    private func reloadAccount(_ model: RuntimeSignInModel) async -> RuntimeAccount? {
        refresh()
        let host = model.host.isEmpty ? inventory.first(where: \.isLocal)?.id ?? "" : model.host
        guard !host.isEmpty else { return nil }
        let result = await launchCatalog.readAccounts(runner: cli, host: host, since: Date(), probe: true)
        refreshLaunchCatalog(force: true)
        return result?.succeeded == false ? nil : launchCatalog.snapshot.account(host: host, id: model.id)
    }
}

struct SignInFlow: View {
    @Environment(AirshipStore.self) private var store
    let model: RuntimeSignInModel
    var current = true
    var retry: (() -> Void)? = nil
    @State private var returnCode = ""

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            switch model.phase {
            case .idle: EmptyView()
            case .starting: progress("Starting…")
            case .checking: progress("Checking the code…")
            case .cancelling: progress("Cancelling…")
            case .waiting: waiting
            case .done:
                HStack(spacing: Space.x8) {
                    CheckMark("pass")
                    Text(model.snapshot?.email.map { "Signed in as " + $0 } ?? "Signed in").textStyle(.bodyMedium).foregroundStyle(P.okFg)
                }
                .accessibilityElement(children: .combine)
            case .ended(let reason): ended(reason)
            }
        }
        .onChange(of: model.snapshot?.active == true ? model.snapshot?.attempt : nil) { _, _ in returnCode = "" }
        .onDisappear { returnCode = "" }
    }

    private var cancel: some View {
        AButton("Cancel", kind: .quiet, size: .sm, help: "Stop this sign-in") { Task { await model.update(store.cli, mock: store.mock) } }.disabled(model.busy)
    }

    private func progress(_ text: String) -> some View {
        HStack(spacing: Space.x8) {
            ASpinner()
            Text(text).textStyle(.small).foregroundStyle(P.text2)
            if model.snapshot?.attempt != nil, model.phase != .cancelling { cancel }
        }
    }

    @ViewBuilder private var waiting: some View {
        let browser = model.snapshot?.browserURL
        Text(!current ? "Waiting for another machine" : browser == nil ? "Open this link to finish" : "Finish in your browser").textStyle(.bodyMedium).foregroundStyle(P.text)
        if browser == nil, let url = model.snapshot?.url {
            HStack(spacing: Space.x8) {
                Text(url).textStyle(.monoCaption).foregroundStyle(P.text2).lineLimit(2).textSelection(.enabled)
                AButton("Copy", kind: .quiet, size: .sm, help: "Copy the link") { copy(url) }
            }
        }
        if let code = model.snapshot?.device_code {
            HStack(spacing: Space.x8) {
                Text(code).font(.appSystem(size: 20, weight: .semibold, design: .monospaced)).foregroundStyle(P.text).textSelection(.enabled)
                AButton("Copy", kind: .quiet, size: .sm, help: "Copy the code") { copy(code); model.copied = true }
                if model.copied { Text("Copied").textStyle(.caption).foregroundStyle(P.okFg) }
            }
        }
        if model.snapshot?.manual_code == true {
            HStack(spacing: Space.x8) {
                AField(text: $returnCode, placeholder: "Paste the code from your browser", mono: true, autofocus: current, onSubmit: submit)
                AButton("Continue", kind: .primary, size: .sm, loading: model.busy, action: submit)
                    .disabled(returnCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || model.busy)
            }.disabled(!current)
        }
        HStack(spacing: Space.x8) {
            if current, let browser { AButton("Open browser again", kind: .secondary, size: .sm) { model.effects.open(browser) } }
            cancel
        }
    }

    private func ended(_ reason: String) -> some View {
        VStack(alignment: .leading, spacing: Space.x6) {
            Text([reason, model.failure?.error?.hint].compactMap { $0 }.joined(separator: ". ")).textStyle(.small).foregroundStyle(P.badFg)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            HStack(spacing: Space.x8) {
                AButton("Try again", kind: .secondary, size: .sm) {
                    if let retry { retry() } else if model.snapshot?.active == true { Task { await model.read(store.cli) } } else { store.startSignIn(model) }
                }
                if retry == nil { AButton("Use terminal instead", kind: .quiet, size: .sm, help: "Sign in from a managed terminal") { store.startSignIn(model, terminal: true) } }
                AButton("Copy command", kind: .quiet, size: .sm, help: model.copyableCommand) { copy(model.copyableCommand) }
            }.disabled(model.busy)
        }
        .accessibilityElement(children: .contain)
    }

    private func copy(_ text: String) { if !store.mock { copyText(text) } }
    private func submit() {
        let code = returnCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard current, !code.isEmpty, !model.busy else { return }
        returnCode = ""
        let attempt = model.snapshot?.attempt
        Task { if model.snapshot?.attempt == attempt { await model.update(store.cli, mock: store.mock, code: code) } }
    }
}

struct RuntimeSignInView: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let runtime: String
    var account: String? = nil
    var target: String? = nil
    var loginBlocked = false
    var titled = false
    var blockedSince: Double? = nil
    var blockedFingerprint: String? = nil
    @State private var firstBlockedSince: Double?
    private var blockIdentity: String { "\(host)|\(runtime)|\(target ?? "")|\(blockedFingerprint ?? "")" }

    var body: some View {
        let model = store.runtimeSignIn(host: host, runtime: runtime, account: account)
        VStack(alignment: .leading, spacing: Space.x8) {
            if loginBlocked && !titled { recovery(model) } else { row(model) }
            if model.phase != .idle { SignInFlow(model: model) }
        }
        .task(id: "\(host)|\(model.id)") { if !store.mock || model.snapshot == nil { await model.read(store.cli) } }
        .onAppear {
            if loginBlocked && firstBlockedSince == nil { firstBlockedSince = blockedSince ?? Date().timeIntervalSince1970 }
        }
        .onChange(of: blockIdentity) { _, _ in firstBlockedSince = blockedSince ?? Date().timeIntervalSince1970 }
    }

    private func row(_ model: RuntimeSignInModel) -> some View {
        HStack(spacing: Space.x8) {
            ProviderLogo(brand: ComposerLabels.brand(runtime))
            VStack(alignment: .leading, spacing: 0) {
                Text(RuntimeName.label(runtime)).textStyle(.bodyMedium).foregroundStyle(P.text)
                if let email = model.snapshot?.email { Text(email).textStyle(.caption).foregroundStyle(P.text2) }
            }
            Spacer(minLength: Space.x8)
            AChip(model.snapshot?.label ?? "Not checked", tone: model.snapshot?.state == "signed_in" ? .ok : model.snapshot?.state == "signed_out" ? .warn : .neutral)
            if model.phase == .idle, model.snapshot?.installed != false, loginBlocked || model.snapshot?.state != "signed_in" { signIn(model) }
        }
    }

    @ViewBuilder private func recovery(_ model: RuntimeSignInModel) -> some View {
        if model.recoveredLogin(since: firstBlockedSince ?? blockedSince), let target {
            AButton("Restart session", kind: .primary, size: .sm, help: "Resume this conversation with the signed-in account") {
                guard !store.mock else { return }
                store.perform(["restart", target], host: host)
            }
        } else if model.phase == .idle, model.snapshot?.installed != false { signIn(model) }
    }

    private func signIn(_ model: RuntimeSignInModel) -> some View {
        AButton("Sign in", kind: .primary, size: .sm, loading: model.busy, help: "Sign in on \(host.isEmpty ? "this Mac" : store.label(host))") { store.startSignIn(model) }
    }
}

struct HostRuntimeSignIns: View {
    let host: String
    var loginBlocked = false
    @State private var runtimes: [RuntimeRow] = []
    @State private var failure: Envelope?
    @State private var loading = true
    @Environment(AirshipStore.self) private var store

    var body: some View {
        VStack(alignment: .leading, spacing: Space.x12) {
            if loading && runtimes.isEmpty { LoadingBlock() }
            ForEach(runtimes.compactMap(\.name), id: \.self) { runtime in
                RuntimeSignInView(host: host, runtime: runtime, loginBlocked: loginBlocked, titled: true)
            }
            if let failure {
                ErrorBlock(message: failure.error?.message ?? "Could not check accounts", hint: failure.error?.hint,
                           command: "airship " + Shell.join(CLIArgs.full(["runtimes", "ls"], host: host)),
                           retry: { Task { await load() } })
            }
        }
        .task(id: host) { await load() }
    }

    private func load() async {
        loading = true
        defer { loading = false }
        let result = await store.cli.run(["runtimes", "ls"], host: host)
        runtimes = result.data(as: RuntimeList.self)?.runtimes ?? []
        failure = result.succeeded ? nil : result
    }
}

struct RuntimeSignInPreview: View {
    @MainActor static func seed(_ store: AirshipStore, phase: String) {
        guard store.mock else { return }
        for runtime in RuntimeName.all {
            if let url = store.fixtures?.appendingPathComponent("sign-in-" + runtime + "-" + phase + ".json"),
               let data = try? Data(contentsOf: url), let envelope = try? JSONDecoder().decode(Envelope.self, from: data) {
                store.runtimeSignIn(host: "box-a", runtime: runtime, account: "default").show(envelope.data(as: RuntimeSignInState.self))
            }
        }
    }
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            Text("Box A").textStyle(.heading)
            ForEach(["codex", "claude", "antigravity"], id: \.self) { RuntimeSignInView(host: "box-a", runtime: $0, account: "default") }
        }.padding(Space.x24).frame(width: 520).background(P.canvas)
    }
}
