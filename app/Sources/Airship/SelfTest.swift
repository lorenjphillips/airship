import SwiftUI

/// The CLI smoke test is deliberately separate from the UI tour. Results stay visible in General,
/// including partial results on failure. It uses the existing CLI boundary and creates no app-side policy.
struct SelfTestResult: Decodable {
    struct Step: Decodable {
        var name: String
        var ok: Bool
        var ms: Double?
        var detail: String?
    }
    var steps: [Step]
    static let example = SelfTestResult(steps: [
        Step(name: "start orchestrator", ok: true, ms: 180, detail: "self-test:planner"),
        Step(name: "start lane", ok: true, ms: 150, detail: "self-test:worker"),
        Step(name: "ask decision", ok: true, ms: 42, detail: "Question received"),
        Step(name: "answer decision", ok: true, ms: 80, detail: "Answer preserved verbatim"),
        Step(name: "verify delivery", ok: false, ms: 1000, detail: "Delivery timed out"),
    ])
}

struct SelfTestView: View {
    @Environment(AirshipStore.self) private var store
    @State private var running = false
    @State private var result: SelfTestResult?
    @State private var failure: String?
    @State private var hint: String?
    private let command = "airship tour --runtime stub --json"

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Self-test").textStyle(.heading)
                if running { Text("Running…").textStyle(.caption).foregroundStyle(P.text2) }
                else if failure != nil { Text("Failed").textStyle(.caption).foregroundStyle(P.badFg) }
                else if result != nil { Text("Passed").textStyle(.caption).foregroundStyle(P.okFg) }
                Spacer()
                AButton("Run self-test", kind: .secondary, size: .sm, loading: running,
                        help: "Starts and removes two temporary units; needs two free slots") { Task { await run() } }
                    .disabled(running)
            }
            Text("Uses two free slots for temporary units.").textStyle(.caption).foregroundStyle(P.text3)
            if let result {
                ForEach(Array(result.steps.enumerated()), id: \.offset) { _, step in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 8) {
                            CheckMark(step.ok ? "pass" : "fail")
                            Text(Fmt.humanize(step.name)).textStyle(.small)
                            Spacer()
                            if let ms = step.ms { Text("\(Int(ms)) ms").textStyle(.monoCaption).foregroundStyle(P.text3) }
                        }
                        if let detail = step.detail { Text(detail).textStyle(detail.contains(":") ? .monoCaption : .caption).foregroundStyle(P.text2).textSelection(.enabled).padding(.leading, 22) }
                    }
                }
            }
            if let failure {
                ErrorBlock(message: failure, hint: hint, command: command)
            } else {
                HStack(spacing: 8) {
                    Text(command).textStyle(.monoCaption).foregroundStyle(P.text3).textSelection(.enabled)
                    Spacer(minLength: 0)
                    AButton("Copy", kind: .quiet, size: .sm) { copyText(command) }
                }
            }
        }
        .task {
            guard ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_SCREEN"] == "settings-self-test" else { return }
            result = .example; failure = "Delivery timed out"; hint = "Run Doctor, then try again."
        }
    }
    private func run() async {
        guard !running else { return }
        running = true; result = nil; failure = nil; hint = nil
        defer { running = false }
        let envelope = await store.cli.run(["tour", "--runtime", "stub"], host: nil, timeout: 120)
        result = envelope.data(as: SelfTestResult.self)
        if !envelope.succeeded {
            failure = envelope.error?.message ?? "Self-test failed"
            hint = envelope.error?.hint ?? "Run airship doctor to check this machine."
        } else if result == nil {
            failure = "No self-test results received"
            hint = "Run the command in Terminal to inspect its output."
        }
    }
}
