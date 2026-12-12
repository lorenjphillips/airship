import Foundation

private actor SignInCalls {
    private(set) var calls: [[String]] = []
    var missingUnit = false

    func run(_ args: [String], host: String?) -> Envelope {
        calls.append(CLIArgs.full(args, host: host))
        if args == ["runtimes", "ls"] {
            return .success(.object(["runtimes": .array([.object(["name": .string("antigravity"), "installed": .bool(true)])])]))
        }
        if args.first == "accounts" {
            return .success(.object(missingUnit ? [:] : ["unit": .string("signin-antigravity-default"), "target": .string("box-local:signin-antigravity-default")]))
        }
        return .success(.object(["state": .string("waiting"), "attempt": .string("fixture")]))
    }
    func omitUnit() { missingUnit = true }
}

private final class SignInRunner: CLIRunner {
    let path: String? = "/fixture/airship"
    let recorder = SignInCalls()
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        await recorder.run(args, host: host)
    }
    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        .local("unexpected_call", "Sign-in must use the CLI runner")
    }
}

@main struct RuntimeSignInHarness {
    @MainActor static func main() async throws {
        for state in [SetupRowState.pass, .warn] {
            precondition(!SetupRow(kind: .antigravity, state: state, status: "installed").offersBrowserSignIn,
                         "Setup must use an informational row for Antigravity")
            for runtime in [SetupRow.Kind.claude, .codex] {
                precondition(SetupRow(kind: runtime, state: state, status: "installed").offersBrowserSignIn,
                             "Setup must keep browser sign-in for Claude and Codex")
            }
        }

        let runner = SignInRunner()
        let model = RuntimeSignInModel(host: "box-a", runtime: "antigravity")
        await model.read(runner)
        precondition(model.snapshot?.installed == true && model.snapshot?.logged_in == nil)
        await model.start(runner, mock: false)
        precondition(model.terminalUnit == "signin-antigravity-default" && model.terminalHost == "box-a")
        precondition(!model.openOnArrival && model.snapshot?.active == false && model.snapshot?.browserURL == nil)
        precondition(!model.recoveredLogin(since: nil))
        let calls = await runner.recorder.calls
        precondition(calls == [["runtimes", "ls", "--host", "box-a", "--json"], ["accounts", "sign-in", "antigravity:default", "--host", "box-a", "--json"]])
        await model.start(runner, mock: true)
        let afterMock = await runner.recorder.calls
        precondition(afterMock == calls && model.terminalUnit == nil)
        let local = RuntimeSignInModel(host: "", runtime: "antigravity")
        await local.start(runner, mock: false)
        precondition(local.terminalHost == "box-local")
        let finalCalls = await runner.recorder.calls
        precondition(finalCalls.last == ["accounts", "sign-in", "antigravity:default", "--json"])
        await runner.recorder.omitUnit()
        await model.start(runner, mock: false)
        precondition(model.failure?.code == "sign_in_response" && model.terminalUnit == nil)
        let browser = RuntimeSignInModel(host: "box-b", runtime: "claude")
        await browser.start(runner, mock: false)
        precondition(browser.snapshot?.active == true && browser.terminalUnit == nil)
        print("Setup keeps browser sign-in for Claude and Codex and defers Antigravity sign-in. Host sign-in routes Antigravity to an account terminal, and mock and malformed responses stay contained.")
    }
}
