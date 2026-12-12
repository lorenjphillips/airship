import SwiftUI
import AppKit

struct RuntimeSignInState: Codable, Equatable {
    var runtime: String?
    var installed: Bool?
    var logged_in: Bool?
    var state: String?
    var attempt: String?
    var expires_at: Double?
    var url: String?
    var device_code: String?
    var manual_code: Bool?
    var input_required: Bool?

    var active: Bool { ["starting", "waiting", "cancelling"].contains(state ?? "") }
    var label: String {
        switch state {
        case "terminal": return "Use Terminal"
        case "signed_in": return "Signed in"
        case "signed_out": return "Signed out"
        case "starting": return "Starting sign-in…"
        case "waiting": return "Finish in your browser"
        case "cancelling": return "Cancelling…"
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
                       "auth.openai.com": "/codex/device"]
        guard let host = parsed.host, allowed[host] == parsed.path else { return nil }
        return parsed.url
    }
}

@MainActor @Observable final class RuntimeSignInModel {
    let host: String
    let runtime: String
    var snapshot: RuntimeSignInState?
    var failure: Envelope?
    var busy = false
    var completedAt: Double?
    private(set) var terminalUnit: String?
    private(set) var terminalHost = ""
    private var observedAttempt: String?

    func recoveredLogin(since: Double?) -> Bool {
        snapshot?.state == "signed_in" && completedAt.map { $0 >= (since ?? 0) } == true
    }
    func statusLabel(blocked: Bool, since: Double?) -> String {
        if blocked && snapshot?.active != true {
            return recoveredLogin(since: since) ? "Ready to restart" : "Sign-in required"
        }
        return snapshot?.label ?? "Checking sign-in…"
    }
    var openOnArrival = false
    var failedCommand: [String] = []

    init(host: String, runtime: String) { self.host = host; self.runtime = runtime }

    func read(_ cli: any CLIRunner) async {
        if RuntimeName.terminalSignIn(runtime) {
            guard !busy else { return }
            busy = true
            defer { busy = false }
            let args = ["runtimes", "ls"]
            let result = await cli.run(args, host: host.isEmpty ? nil : host)
            if result.succeeded {
                let installed = result.data?["runtimes"]?.array?.first { $0["name"]?.string == runtime }?["installed"]?.bool
                snapshot = RuntimeSignInState(runtime: runtime, installed: installed, state: installed == false ? "not_installed" : "terminal")
                failure = nil
            } else { failure = result; failedCommand = args }
            return
        }
        await request(["runtimes", "sign-in-status", runtime], cli: cli)
    }

    func start(_ cli: any CLIRunner, mock: Bool) async {
        guard !busy else { return }
        completedAt = nil
        if RuntimeName.terminalSignIn(runtime) {
            openOnArrival = false
            terminalUnit = nil
            terminalHost = host
            if mock {
                snapshot = RuntimeSignInState(runtime: runtime, installed: true, state: "terminal")
                return
            }
            busy = true
            defer { busy = false }
            let args = ["accounts", "sign-in", runtime + ":default"]
            let result = await cli.run(args, host: host.isEmpty ? nil : host, timeout: 60)
            guard result.succeeded, let unit = result.data?["unit"]?.string, !unit.isEmpty else {
                failure = result.succeeded ? .local("sign_in_response", "The sign-in terminal did not report its name", hint: "Refresh, then open it from the sidebar.") : result
                failedCommand = args
                return
            }
            terminalUnit = unit
            if host.isEmpty, let target = result.data?["target"]?.string {
                terminalHost = target.split(separator: ":", maxSplits: 1).first.map(String.init) ?? host
            }
            snapshot = RuntimeSignInState(runtime: runtime, installed: true, state: "terminal")
            failure = nil
            return
        }
        openOnArrival = !mock
        if mock {
            observedAttempt = "preview"
            snapshot = RuntimeSignInState(runtime: runtime, installed: true, state: "waiting", attempt: "preview",
                                          url: "https://example.invalid/sign-in", device_code: "ABCD-EFGH")
            return
        }
        await request(["runtimes", "sign-in", runtime], cli: cli)
    }

    func update(_ cli: any CLIRunner, mock: Bool, code: String? = nil) async {
        guard let attempt = snapshot?.attempt, snapshot?.active == true, !busy else { return }
        if mock {
            if code != nil { completedAt = Date().timeIntervalSince1970 }
            snapshot = RuntimeSignInState(runtime: runtime, installed: true, logged_in: code != nil,
                                          state: code == nil ? "cancelled" : "signed_in")
            return
        }
        let args = ["runtimes", "sign-in", runtime, "--attempt", attempt] + (code.map { ["--code", $0] } ?? ["--cancel"])
        await request(args, cli: cli)
    }

    private func request(_ args: [String], cli: any CLIRunner) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        let result = await cli.run(args, host: host.isEmpty ? nil : host)
        if result.succeeded, let decoded = result.data(as: RuntimeSignInState.self) {
            if decoded.active { observedAttempt = decoded.attempt }
            if decoded.state == "signed_in", let attempt = decoded.attempt, attempt == observedAttempt {
                completedAt = Date().timeIntervalSince1970
                observedAttempt = nil
            }
            snapshot = decoded
            failure = nil
        } else {
            failure = result.succeeded ? .local("internal", "Could not read sign-in state") : result
            failedCommand = args.contains("--code") ? ["runtimes", "sign-in-status", runtime] : args
        }
    }
}

@MainActor extension AirshipStore {
    func runtimeSignIn(host: String, runtime: String) -> RuntimeSignInModel {
        let key = host + "|" + runtime
        if let existing = runtimeSignIns[key] { return existing }
        let model = RuntimeSignInModel(host: host, runtime: runtime)
        runtimeSignIns[key] = model
        return model
    }
}

struct RuntimeSignInView: View {
    @Environment(AirshipStore.self) private var store
    let host: String
    let runtime: String
    var target: String? = nil
    var loginBlocked = false
    var blockedSince: Double? = nil
    var blockedFingerprint: String? = nil
    @State private var firstBlockedSince: Double?
    private var recoverySince: Double? { firstBlockedSince ?? blockedSince }
    private var blockIdentity: String { "\(host)|\(runtime)|\(target ?? "")|\(blockedFingerprint ?? "")" }
    @State private var returnCode = ""

    var body: some View {
        let model = store.runtimeSignIn(host: host, runtime: runtime)
        content(model)
        .task(id: "\(host)|\(runtime)") { if model.snapshot == nil { await model.read(store.cli) } }
        .task(id: "\(host)|\(runtime)|\(model.snapshot?.attempt ?? "")") {
            guard !store.mock else { return }
            while model.snapshot?.active == true && !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(2)) } catch { return }
                guard !Task.isCancelled else { return }
                await model.read(store.cli)
            }
            if model.snapshot?.state == "signed_in" { store.refresh() }
        }
        .onChange(of: model.snapshot?.url) { _, _ in
            if model.openOnArrival, model.snapshot?.browserURL != nil { openBrowser(model) }
        }
        .onAppear {
            if loginBlocked && firstBlockedSince == nil { firstBlockedSince = blockedSince ?? Date().timeIntervalSince1970 }
        }
        .onChange(of: blockIdentity) { _, _ in firstBlockedSince = blockedSince ?? Date().timeIntervalSince1970 }
        .onDisappear { returnCode = "" }
    }

    private func content(_ model: RuntimeSignInModel) -> some View {
        VStack(alignment: .leading, spacing: Space.x8) {
            header(model)
            if RuntimeName.terminalSignIn(runtime) {
                Text("The attached terminal runs agy login. Complete sign-in there; Airship cannot verify Antigravity sign-in yet.")
                    .textStyle(.small).foregroundStyle(P.text2).fixedSize(horizontal: false, vertical: true)
            }
            activeFlow(model)
            if !loginBlocked, model.snapshot?.state == "signed_in", let target {
                AButton("Restart session", kind: .secondary, size: .sm, help: "Resume this conversation with the signed-in account") {
                    guard !store.mock else { return }
                    store.perform(["restart", target], host: host)
                }
            }
            if let failure = model.failure {
                ErrorBlock(message: failure.error?.message ?? "Could not sign in", hint: failure.error?.hint,
                           command: "airship " + Shell.join(CLIArgs.full(model.failedCommand, host: host.isEmpty ? nil : host)),
                           retry: { Task { await model.read(store.cli) } })
            } else if let state = model.snapshot?.state, ["failed", "expired"].contains(state) {
                ErrorBlock(message: model.snapshot?.label ?? "Sign-in ended",
                           hint: "Try signing in again, or use the runtime’s login in a terminal on this machine.",
                           command: "airship " + Shell.join(CLIArgs.full(["runtimes", "sign-in", runtime], host: host.isEmpty ? nil : host)))
            }
        }
    }

    @ViewBuilder private func header(_ model: RuntimeSignInModel) -> some View {
        if loginBlocked {
            VStack(alignment: .leading, spacing: Space.x8) {
                if model.snapshot?.active == true {
                    Text(model.statusLabel(blocked: true, since: recoverySince)).textStyle(.caption).foregroundStyle(P.text2)
                }
                HStack(spacing: Space.x8) {
                    signInAction(model)
                    Spacer(minLength: 0)
                    recheck(model)
                }
            }
        } else {
            HStack(spacing: Space.x8) {
                Text(RuntimeName.label(runtime)).textStyle(.bodyMedium)
                Spacer(minLength: 8)
                Text(model.statusLabel(blocked: false, since: nil)).textStyle(.caption).foregroundStyle(P.text2)
                signInAction(model)
                recheck(model)
            }
        }
    }

    @ViewBuilder private func signInAction(_ model: RuntimeSignInModel) -> some View {
        if RuntimeName.terminalSignIn(runtime) {
            if model.snapshot?.installed != false {
                AButton("Open sign-in terminal", kind: .primary, size: .sm, help: "Run agy login on \(host.isEmpty ? "this Mac" : store.label(host))") {
                    Task {
                        await model.start(store.cli, mock: store.mock)
                        if !store.mock, let unit = model.terminalUnit { store.openSignIn(host: model.terminalHost.isEmpty ? store.inventory.first(where: \.isLocal)?.id ?? host : model.terminalHost, unit: unit) }
                    }
                }.disabled(model.busy)
            }
        } else if model.snapshot?.active == true {
            AButton("Cancel", kind: .quiet, size: .sm) { Task { await model.update(store.cli, mock: store.mock) } }.disabled(model.busy)
        } else if loginBlocked, model.recoveredLogin(since: recoverySince), let target {
            AButton("Restart session", kind: .primary, size: .sm, help: "Resume this conversation with the signed-in account") {
                guard !store.mock else { return }
                store.perform(["restart", target], host: host)
            }
        } else if (model.snapshot?.state != "signed_in" || (loginBlocked && !model.recoveredLogin(since: recoverySince))) && model.snapshot?.installed != false {
            AButton("Sign in", kind: .primary, size: .sm, help: "Sign in on \(host.isEmpty ? "this Mac" : store.label(host))") {
                Task { await model.start(store.cli, mock: store.mock) }
            }.disabled(model.busy)
        }
    }

    private func recheck(_ model: RuntimeSignInModel) -> some View {
        AButton("Recheck", kind: .quiet, size: .sm) { Task { await model.read(store.cli) } }.disabled(model.busy)
    }
    @ViewBuilder private func activeFlow(_ model: RuntimeSignInModel) -> some View {
        if let snapshot = model.snapshot, snapshot.active {
            if let code = snapshot.device_code {
                HStack(spacing: Space.x8) {
                    Text(code).textStyle(.mono).textSelection(.enabled)
                    AButton("Copy code", kind: .quiet, size: .sm) { if !store.mock { copyText(code) } }
                }
            }
            if let url = snapshot.url {
                Text(url).textStyle(.monoCaption).foregroundStyle(P.text2).lineLimit(2).textSelection(.enabled)
                HStack(spacing: Space.x8) {
                    AButton("Open Browser", kind: .secondary, size: .sm) { openBrowser(model) }
                        .disabled(snapshot.browserURL == nil && !store.mock)
                    AButton("Copy URL", kind: .quiet, size: .sm) { if !store.mock { copyText(url) } }
                }
            }
            if snapshot.manual_code == true, snapshot.url != nil {
                HStack(alignment: .bottom, spacing: Space.x8) {
                    AField("Browser return code", text: $returnCode, placeholder: "Paste the complete code", mono: true)
                    AButton("Continue", kind: .primary, size: .sm) {
                        let code = returnCode
                        returnCode = ""
                        Task { await model.update(store.cli, mock: store.mock, code: code) }
                    }.disabled(returnCode.isEmpty || model.busy)
                }
            }
        }
    }

    private func openBrowser(_ model: RuntimeSignInModel) {
        guard !store.mock, let url = model.snapshot?.browserURL else { return }
        model.openOnArrival = false
        NSWorkspace.shared.open(url)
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
                RuntimeSignInView(host: host, runtime: runtime, loginBlocked: loginBlocked)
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
            let model = store.runtimeSignIn(host: "box-a", runtime: runtime)
            if RuntimeName.terminalSignIn(runtime) {
                model.snapshot = RuntimeSignInState(runtime: runtime, installed: true, state: "terminal")
            } else if let url = store.fixtures?.appendingPathComponent("sign-in-" + runtime + "-" + phase + ".json"),
                      let data = try? Data(contentsOf: url), let envelope = try? JSONDecoder().decode(Envelope.self, from: data) {
                model.snapshot = envelope.data(as: RuntimeSignInState.self)
            }
        }
    }
    var body: some View {
        VStack(alignment: .leading, spacing: Space.x16) {
            Text("Box A").textStyle(.heading)
            RuntimeSignInView(host: "box-a", runtime: "codex")
            RuntimeSignInView(host: "box-a", runtime: "claude")
            RuntimeSignInView(host: "box-a", runtime: "antigravity")
        }.padding(Space.x24).frame(width: 520).background(P.canvas)
    }
}
