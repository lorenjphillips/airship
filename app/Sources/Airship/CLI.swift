import Foundation

struct ShellResult: Sendable {
    var status: Int32
    var out: Data
    var err: String
    var timedOut = false
    var ok: Bool { status == 0 && !timedOut }
}

final class ShellCancellation: @unchecked Sendable {
    private let lock = NSLock()
    private var value = false
    var cancelled: Bool { lock.withLock { value } }
    func cancel() { lock.withLock { value = true } }
}

enum Shell {
    static func q(_ s: String) -> String {
        if !s.isEmpty, s.allSatisfy({ $0.isLetter || $0.isNumber || "-_./:=@%+,".contains($0) }), s.allSatisfy(\.isASCII) {
            return s
        }
        return "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    static func join(_ argv: [String]) -> String { argv.map(q).joined(separator: " ") }

    static func path(_ base: String?) -> String {
        let extra = ["/opt/homebrew/bin", "/usr/local/bin"]
        let parts = (base ?? "/usr/bin:/bin:/usr/sbin:/sbin").split(separator: ":").map(String.init)
        return (extra.filter { !parts.contains($0) } + parts).joined(separator: ":")
    }

    static func run(_ exe: String, _ args: [String], env: [String: String]? = nil, timeout: TimeInterval, input: String? = nil) async -> ShellResult {
        let cancellation = ShellCancellation()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { cont in
                DispatchQueue.global(qos: .utility).async {
                    cont.resume(returning: runSync(exe, args, env: env, timeout: timeout, input: input, cancellation: cancellation))
                }
            }
        } onCancel: { cancellation.cancel() }
    }

    static func runSync(_ exe: String, _ args: [String], env: [String: String]? = nil, timeout: TimeInterval, input: String? = nil, cancellation: ShellCancellation? = nil) -> ShellResult {
        if cancellation?.cancelled == true { return ShellResult(status: -1, out: Data(), err: "Command cancelled before launch") }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: exe)
        p.arguments = args
        p.environment = env ?? ProcessInfo.processInfo.environment
        let inputPipe = input == nil ? nil : Pipe()
        if let inputPipe { p.standardInput = inputPipe } else { p.standardInput = FileHandle.nullDevice }
        if let writer = inputPipe?.fileHandleForWriting {
            let fd = writer.fileDescriptor
            #if os(macOS)
            _ = fcntl(fd, F_SETNOSIGPIPE, 1)
            #endif
            _ = fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK)
        }
        let outPipe = Pipe(), errPipe = Pipe()
        p.standardOutput = outPipe
        p.standardError = errPipe
        let done = DispatchSemaphore(value: 0)
        p.terminationHandler = { _ in done.signal() }
        do { try p.run() } catch {
            return ShellResult(status: -1, out: Data(), err: error.localizedDescription)
        }
        let inputBytes = Data((input ?? "").utf8)
        var inputOffset = 0, inputOpen = inputPipe != nil
        defer { if inputOpen { try? inputPipe?.fileHandleForWriting.close() } }
        let readers = [outPipe.fileHandleForReading, errPipe.fileHandleForReading]
        defer { for reader in readers { try? reader.close() } }
        for reader in readers { _ = fcntl(reader.fileDescriptor, F_SETFL, O_NONBLOCK) }
        var output = [Data(), Data()], eof = [false, false], exited = false
        var bytes = [UInt8](repeating: 0, count: 65536)
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        while true {
            if inputOpen, let writer = inputPipe?.fileHandleForWriting {
                if inputOffset < inputBytes.count {
                    let written = inputBytes.withUnsafeBytes {
                        write(writer.fileDescriptor, $0.baseAddress!.advanced(by: inputOffset), min(65536, inputBytes.count - inputOffset))
                    }
                    if written > 0 { inputOffset += written }
                    else if written < 0 && errno != EAGAIN && errno != EINTR {
                        try? writer.close(); inputOpen = false
                    }
                }
                if inputOpen && inputOffset == inputBytes.count { try? writer.close(); inputOpen = false }
            }
            for i in readers.indices where !eof[i] {
                for _ in 0..<64 {
                    let count = read(readers[i].fileDescriptor, &bytes, bytes.count)
                    if count > 0 { output[i].append(contentsOf: bytes.prefix(count)) }
                    else { if count == 0 || (errno != EAGAIN && errno != EINTR) { eof[i] = true }; break }
                }
            }
            if !exited { exited = done.wait(timeout: .now()) == .success }
            if exited && eof.allSatisfy({ $0 }) {
                return ShellResult(status: p.terminationStatus, out: output[0], err: String(decoding: output[1], as: UTF8.self))
            }
            if cancellation?.cancelled == true || ProcessInfo.processInfo.systemUptime >= deadline {
                if !exited {
                    p.terminate()
                    if done.wait(timeout: .now() + 0.5) == .timedOut { kill(p.processIdentifier, SIGKILL); _ = done.wait(timeout: .now() + 1) }
                }
                return ShellResult(status: -2, out: output[0], err: String(decoding: output[1], as: UTF8.self) + "\n" + (cancellation?.cancelled == true ? "Command cancelled" : "timed out after \(timeout) s"), timedOut: cancellation?.cancelled != true)
            }
            let remaining = max(0, deadline - ProcessInfo.processInfo.systemUptime)
            if eof.allSatisfy({ $0 }) && !inputOpen {
                exited = done.wait(timeout: .now() + min(remaining, 0.05)) == .success
            } else {
                var fds = readers.indices.filter { !eof[$0] }.map { pollfd(fd: readers[$0].fileDescriptor, events: Int16(POLLIN), revents: 0) }
                if inputOpen, let writer = inputPipe?.fileHandleForWriting {
                    fds.append(pollfd(fd: writer.fileDescriptor, events: Int16(POLLOUT), revents: 0))
                }
                _ = poll(&fds, nfds_t(fds.count), Int32(min(remaining, 0.05) * 1000))
            }
        }
    }
}

enum AirshipPaths {
    static func home(_ env: [String: String] = ProcessInfo.processInfo.environment) -> String {
        if let h = env["AIRSHIP_HOME"], !h.isEmpty { return (h as NSString).expandingTildeInPath }
        return NSHomeDirectory() + "/.airship"
    }

    static var support: URL {
        if let custom = ProcessInfo.processInfo.environment["AIRSHIP_APP_SUPPORT"], custom.hasPrefix("/") { return URL(fileURLWithPath: custom, isDirectory: true) }
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory() + "/Library/Application Support")
        return base.appendingPathComponent(AppIdentity.isDevelopment ? "Airship Dev" : "Airship")
    }

    static var jobs: String { home() + "/jobs" }
}

enum CLILocator {
    static let overrideKey = "cliPath"

    static func candidates(env: [String: String], override: String?, bundled: String? = BundledCLI.executable()?.path) -> [String] {
        var out: [String] = []
        if let e = env["AIRSHIP_CLI"], !e.isEmpty { out.append((e as NSString).expandingTildeInPath) }
        if let o = override?.trimmingCharacters(in: .whitespaces), !o.isEmpty { out.append((o as NSString).expandingTildeInPath) }
        if let bundled { out.append(bundled) }
        out.append(AirshipPaths.home(env) + "/bin/airship")
        for directory in Shell.path(env["PATH"]).split(separator: ":") where directory.hasPrefix("/") {
            out.append(String(directory) + "/airship")
        }
        var seen = Set<String>()
        return out.filter { seen.insert($0).inserted }
    }

    static func locate(env: [String: String], override: String?,
                       isExecutable: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }) -> String? {
        candidates(env: env, override: override).first(where: isExecutable)
    }
}

enum CLIArgs {
    static func connectionRead(_ args: [String]) -> Bool {
        if args.contains(where: { ["--repair", "--canary", "--live"].contains($0.split(separator: "=", maxSplits: 1).first.map(String.init) ?? "") }) { return false }
        let head = args.prefix(2).joined(separator: " ")
        if ["status", "doctor", "version"].contains(args.first ?? "") { return true }
        return ["host ls", "framework describe", "framework ls", "models ls", "models defaults", "config get", "service status", "accounts ls"].contains(head)
    }

    static func connectionFailure(_ envelope: Envelope) -> Bool {
        !envelope.succeeded && ["service_unavailable", "unreachable", "timeout"].contains(envelope.code ?? "")
    }

    static let retryPauses: [TimeInterval] = [1, 2, 5, 10]
    static func transientFailure(_ envelope: Envelope) -> Bool {
        connectionFailure(envelope) && envelope.error?.details?["retryable"]?.bool != false
    }

    static let readTimeout: TimeInterval = 8
    static let bulkReadTimeout: TimeInterval = 15

    static func isRead(_ args: [String]) -> Bool {
        if args.contains("--dry-run") { return true }
        return readCommand(args)
    }

    static func readCommand(_ args: [String]) -> Bool {
        let first = args.first ?? "", head = args.prefix(2).joined(separator: " ")
        if ["status", "version", "show", "peek", "transcript", "search", "usage", "launch-options", "projects", "folders", "unit-commands", "ls"].contains(first) { return true }
        if first == "dialog" { return !args.contains { $0 == "--choose" || $0.hasPrefix("--choose=") } }
        if first == "doctor" { return connectionRead(args) }
        return ["host ls", "host show", "framework describe", "framework ls", "framework show", "tiers ls", "role ls", "models ls", "models defaults", "config get", "service status",
                "queue ls", "move check", "move ls", "move show", "history ls", "decisions ls", "accounts ls", "providers ls", "runtimes ls", "runtimes sign-in-status", "operation ls", "operation show"].contains(head)
    }

    static func timeout(for args: [String]) -> TimeInterval {
        let first = args.first ?? "", head = args.prefix(2).joined(separator: " ")
        if head == "service ensure" { return 90 }
        if head == "host approve" { return 600 }
        if args.contains("--with-lanes") { return 90 }
        if ["start", "adopt", "init", "tour"].contains(first) || ["host add", "host propose", "host check", "history resume", "host deploy"].contains(head) {
            return 120
        }
        if ["transcript", "search", "unit-commands", "projects", "doctor"].contains(first), isRead(args) { return bulkReadTimeout }
        if isRead(args) { return readTimeout }
        return 30
    }

    static func lane(for args: [String], host: String?, timeout: TimeInterval) -> GateLane {
        let target = destination(args, host: host)
        let kind: GateLane.Kind = timeout >= 120 ? .transfer : isRead(args) ? .read : .action
        return GateLane(host: target ?? "local", kind: kind)
    }

    static func destination(_ args: [String], host: String?) -> String? {
        guard args.contains(where: { $0 == "--host" || $0.hasPrefix("--host=") }) else { return host }
        return routed(args, host: host).host
    }

    static func full(_ args: [String], host: String?) -> [String] { routed(args, host: host).argv }

    private static func routed(_ args: [String], host: String?) -> (argv: [String], host: String?) {
        let valued: Set<String> = ["--accepts", "--access", "--account", "--request-id", "--path", "--prefix", "--app", "--apply", "--around", "--as", "--asker", "--attach", "--attach-range", "--attachment", "--attempt", "--base", "--base-url", "--before", "--block", "--branch", "--cap", "--carry", "--choose", "--code", "--confirm", "--context", "--conversation-revision", "--ctx-limit", "--cwd", "--dest-down", "--effort", "--emulate", "--evacuate-target", "--extends", "--extra-path", "--file", "--fingerprint", "--for", "--format", "--framework", "--full", "--header", "--host", "--https-origin", "--ids", "--interval", "--key", "--launch-id", "--label", "--last-message", "--leave", "--limit", "--lines", "--message", "--min-disk-gb", "--min-free-pct", "--model", "--name", "--note", "--only", "--option", "--parallel", "--parent", "--permissions", "--port", "--prompt", "--prompt-file", "--provider", "--question", "--rec", "--rename", "--render", "--resume", "--revision", "--role", "--runtime", "--session", "--set", "--slots", "--ssh", "--state", "--status", "--statusline-command", "--tag", "--tags", "--tail", "--text", "--tier", "--timeout", "--to", "--unattended", "--unit", "--until", "--wait", "--when", "--wire-api"]
        var options: [String] = [], tail: [String] = []
        var explicitHost: String?, hasJSON = false, i = 0
        while i < args.count {
            let arg = args[i]
            if arg == "--" { tail = Array(args[i...]); break }
            if arg == "--host" { explicitHost = i + 1 < args.count ? args[i + 1] : "" }
            if arg.hasPrefix("--host=") { explicitHost = String(arg.dropFirst("--host=".count)) }
            if arg == "--json" { hasJSON = true }
            if valued.contains(arg), i + 1 < args.count {
                let value = args[i + 1]
                if value.hasPrefix("-") { options.append(arg + "=" + value) }
                else { options += [arg, value] }
                i += 2
            } else { options.append(arg); i += 1 }
        }
        if let host, explicitHost == nil { options += ["--host", host] }
        if !hasJSON { options.append("--json") }
        return (options + tail, explicitHost ?? host)
    }

    static let inheritedSession = ["TMUX", "TMUX_PANE", "AIRSHIP_UNIT", "AIRSHIP_CALLER", "AIRSHIP_FORWARDED"]

    static func environment(_ base: [String: String] = ProcessInfo.processInfo.environment) -> [String: String] {
        var env = base
        env["AIRSHIP_CLIENT"] = "app"
        env["AIRSHIP_JSON"] = "1"
        env["PATH"] = Shell.path(base["PATH"])
        for inherited in inheritedSession { env.removeValue(forKey: inherited) }
        return env
    }

    static func envelope(from out: Data) -> Envelope? {
        envelope(from: out, as: Envelope.self)
    }

    static func envelope<Payload>(from out: Data, as type: CommandEnvelope<Payload>.Type) -> CommandEnvelope<Payload>? {
        let lines = out.split(separator: UInt8(ascii: "\n"))
        for line in lines.reversed() {
            guard let env = try? JSONDecoder().decode(type, from: Data(line)), env.ok != nil else { continue }
            guard env.schema == nil || env.schema == Schema.id else {
                return .local("version_skew", "The CLI returned an incompatible schema", hint: "Update the CLI, then try again.")
            }
            return env
        }
        return nil
    }

    static func code(in args: [String]) -> String? {
        if let index = args.firstIndex(of: "--code"), index + 1 < args.count { return args[index + 1] }
        return args.first { $0.hasPrefix("--code=") }.map { String($0.dropFirst("--code=".count)) }
    }

    static func missingResult(_ result: ShellResult, args: [String]) -> Envelope {
        let mutations: Set<String> = ["start", "lane", "send", "stop", "close", "restart", "refresh", "rename", "set", "auto", "answer", "dialog", "queue", "interrupt", "adopt", "upload", "move", "evacuate", "init"]
        let head = args.prefix(2).joined(separator: " ")
        let reads: Set<String> = ["move check", "move ls", "move show", "move wait", "queue ls"]
        let readOnly = reads.contains(head) || args.first == "dialog" && !args.contains("--choose")
        let uncertain = result.status != -1 && mutations.contains(args.first ?? "") && !readOnly && !args.contains("--dry-run")
        let operation = result.err.split(separator: "\n").last(where: { $0.hasPrefix("operation: ") }).map { String($0.dropFirst("operation: ".count)) }
        let inspect = operation.map { "airship operation show " + Shell.q($0) } ?? "airship operation ls"
        if uncertain {
            var failure = Envelope.local("operation_outcome_unknown", "Command outcome is unconfirmed", hint: inspect, command: command(args))
            var details: [String: JSONValue] = ["inspect": .string(inspect)]
            if let operation { details["operation_id"] = .string(operation) }
            failure.error?.details = .object(details)
            return failure
        }
        let secret = code(in: args) ?? ""
        let shown = args.map { $0 == secret ? "REDACTED" : $0.hasPrefix("--code=") ? "--code=REDACTED" : $0 }
        let err = secret.isEmpty ? result.err : result.err.replacingOccurrences(of: secret, with: "REDACTED")
        return .local(result.timedOut ? "timeout" : "internal", result.timedOut ? "The CLI timed out" : err.split(separator: "\n").last.map(String.init) ?? "The CLI returned no result", hint: "airship " + Shell.join(shown), command: command(args))
    }

    static func command(_ args: [String]) -> String {
        args.prefix { !$0.hasPrefix("-") }.prefix(2).joined(separator: " ")
    }
}

private extension CommandEnvelope {
    init(_ envelope: Envelope, data: Payload?) {
        self.init(schema: envelope.schema, ok: envelope.ok, command: envelope.command, host: envelope.host,
                  data: data, error: envelope.error, warnings: envelope.warnings)
    }
}

protocol CLIRunner: AnyObject, Sendable {
    var path: String? { get }
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope
    func readProjects() async -> CommandEnvelope<ProjectsData>
    func runInput(_ args: [String], host: String?, input: String) async -> Envelope
    @MainActor func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope
}

extension CLIRunner {
    func readProjects() async -> CommandEnvelope<ProjectsData> {
        let response = await run(["projects", "--host", "all"], host: nil, timeout: 20)
        return CommandEnvelope(response, data: response.data(as: ProjectsData.self))
    }

    func runInput(_ args: [String], host: String?, input: String) async -> Envelope {
        .local("internal", "This runner does not support secure input")
    }
    func run(_ args: [String], host: String? = nil) async -> Envelope { await run(args, host: host, timeout: nil) }

    @MainActor func retrying(_ args: [String], host: String? = nil, pauses: [TimeInterval] = CLIArgs.retryPauses, while current: @MainActor () -> Bool = { true }) async -> Envelope {
        var result = await run(args, host: host)
        for pause in pauses where CLIArgs.transientFailure(result) && current() {
            try? await Task.sleep(for: .seconds(pause))
            guard current(), !Task.isCancelled else { break }
            result = await run(args, host: host)
        }
        return result
    }
}

struct GateLane: Hashable, Sendable {
    enum Kind: Hashable, Sendable { case read, action, transfer }
    var host: String
    var kind: Kind
    var limit: Int {
        switch kind {
        case .read: 4
        case .action: 3
        case .transfer: 2
        }
    }
}

actor ActionGate {
    private var running: [GateLane: Int] = [:]
    private var waiting: [GateLane: [(UUID, CheckedContinuation<Bool, Never>)]] = [:]
    private let limit: Int?
    init(limit: Int? = nil) { self.limit = limit }

    func enter(_ lane: GateLane = GateLane(host: "local", kind: .action)) async -> Bool {
        guard !Task.isCancelled else { return false }
        if running[lane, default: 0] < (limit ?? lane.limit) { running[lane, default: 0] += 1; return true }
        let id = UUID()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                if Task.isCancelled { continuation.resume(returning: false) }
                else { waiting[lane, default: []].append((id, continuation)) }
            }
        } onCancel: { Task { await self.cancel(id, lane) } }
    }

    private func cancel(_ id: UUID, _ lane: GateLane) {
        guard let index = waiting[lane]?.firstIndex(where: { $0.0 == id }) else { return }
        waiting[lane]?.remove(at: index).1.resume(returning: false)
    }

    func leave(_ lane: GateLane = GateLane(host: "local", kind: .action)) {
        if let next = waiting[lane]?.first {
            waiting[lane]?.removeFirst()
            next.1.resume(returning: true)
        } else {
            running[lane] = max(0, running[lane, default: 0] - 1)
        }
        if waiting[lane]?.isEmpty == true { waiting.removeValue(forKey: lane) }
        if running[lane] == 0 { running.removeValue(forKey: lane) }
    }
}

final class CLI: CLIRunner, @unchecked Sendable {
    let path: String?
    private let gate = ActionGate()

    init(path: String?) { self.path = path }

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        await run(args, host: host, timeout: timeout, as: Envelope.self)
    }

    func readProjects() async -> CommandEnvelope<ProjectsData> {
        await run(["projects", "--host", "all"], host: nil, timeout: 20, as: CommandEnvelope<ProjectsData>.self)
    }

    private func run<Payload>(_ args: [String], host: String?, timeout: TimeInterval?,
                              as type: CommandEnvelope<Payload>.Type) async -> CommandEnvelope<Payload> {
        let argv = CLIArgs.full(args, host: host)
        guard let path else {
            return .local("cli_missing", "airship CLI not found", hint: "install it, then Check again", command: CLIArgs.command(args))
        }
        let limit = timeout ?? CLIArgs.timeout(for: args)
        let lane = CLIArgs.lane(for: args, host: host, timeout: limit)
        guard await gate.enter(lane) else { return .local("cancelled", "Read cancelled") }
        guard !Task.isCancelled else { await gate.leave(lane); return .local("cancelled", "Read cancelled") }
        let r = await Shell.run(path, argv, env: CLIArgs.environment(), timeout: limit)
        await gate.leave(lane)
        if let env = CLIArgs.envelope(from: r.out, as: type) { return env }
        return CommandEnvelope(CLIArgs.missingResult(r, args: argv), data: nil)
    }

    func runInput(_ args: [String], host: String?, input: String) async -> Envelope {
        guard let path else { return .local("cli_missing", "airship CLI not found") }
        let limit = CLIArgs.timeout(for: args)
        let lane = CLIArgs.lane(for: args, host: host, timeout: limit)
        guard await gate.enter(lane) else { return .local("cancelled", "Command cancelled before launch") }
        let result = await Shell.run(path, CLIArgs.full(args, host: host), env: CLIArgs.environment(), timeout: limit, input: input)
        await gate.leave(lane)
        return CLIArgs.envelope(from: result.out) ?? CLIArgs.missingResult(result, args: CLIArgs.full(args, host: host))
    }

    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        guard let path else { return .local("cli_missing", "airship CLI not found") }
        let fm = FileManager.default
        try? fm.createDirectory(atPath: (log as NSString).deletingLastPathComponent, withIntermediateDirectories: true)
        fm.createFile(atPath: log, contents: nil)
        guard let fh = FileHandle(forWritingAtPath: log) else { return .local("internal", "can't write \(log)") }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = CLIArgs.full(args, host: host)
        p.environment = CLIArgs.environment()
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = fh
        p.standardError = fh
        defer { try? fh.close() }
        do { try p.run() } catch { return .local("internal", error.localizedDescription) }
        return .success(.object(["log": .string(log)]), command: CLIArgs.command(args))
    }
}

final class MockCLI: CLIRunner, @unchecked Sendable {
    let path: String? = "/mock/airship"
    let fixtures: URL?
    private let lock = NSLock()
    private var _calls: [[String]] = []
    private var dialogFixture = "dialog"
    func useDialogFixture(_ name: String) { lock.withLock { dialogFixture = name } }
    private var searchFixture = "search"
    func useSearchFixture(_ name: String) { lock.withLock { searchFixture = name } }
    private var transcriptFixture = "transcript"
    func useTranscriptFixture(_ name: String) { lock.withLock { transcriptFixture = name } }
    private var chatResponses: [String: Envelope] = [:]
    func useChatResponse(_ command: String, _ response: Envelope) { lock.withLock { chatResponses[command] = response } }
    var calls: [[String]] { lock.lock(); defer { lock.unlock() }; return _calls }

    init(fixtures: URL?) { self.fixtures = fixtures }

    private func record(_ argv: [String]) { lock.withLock { _calls.append(argv) } }

    static func fixtureNames(_ args: [String]) -> [String] {
        let words = args.prefix { !$0.hasPrefix("-") && !$0.contains(":") }
        var names: [String] = []
        if words.count >= 3 { names.append(words.prefix(3).joined(separator: "-")) }
        if words.count >= 2 {
            let two = words.prefix(2).joined(separator: "-")
            if let i = args.firstIndex(of: "--to"), i + 1 < args.count, args[i + 1] != "all" { names.append(two + "-dest") }
            names.append(two)
        }
        if let first = words.first { names.append(first) }
        return names
    }

    func runInput(_ args: [String], host: String?, input: String) async -> Envelope {
        await run(args, host: host, timeout: nil)
    }

    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        record(CLIArgs.full(args, host: host))
        if let response = lock.withLock({ chatResponses[args.first ?? ""] }) { return response }
        var names = Self.fixtureNames(args)
        if args.first == "search" { names = [lock.withLock { searchFixture }] }
        if args.first == "transcript" {
            names = [lock.withLock { transcriptFixture }]
            if args.contains("--before") { names = ["transcript-earlier"] }
            else if args.contains("--full") { names = ["transcript-full"] }
        }
        if args.first == "dialog" { names = [lock.withLock { dialogFixture }] }
        if args.prefix(2) == ["host", "setup-prompt"], let index = args.firstIndex(of: "--runtime"), index + 1 < args.count {
            names = ["host-setup-prompt-" + args[index + 1], "host-setup-prompt"]
        }
        for name in names {
            guard let url = fixtures?.appendingPathComponent(name + ".json"),
                  let data = try? Data(contentsOf: url) else { continue }
            if var env = try? JSONDecoder().decode(Envelope.self, from: data), env.ok != nil {
                env.data = env.data.map { Fixtures.relativize($0) }
                return env
            }
            if let value = try? JSONDecoder().decode(JSONValue.self, from: data) {
                return .success(Fixtures.relativize(value), command: CLIArgs.command(args))
            }
        }
        return .success(command: CLIArgs.command(args))
    }

    func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope {
        record(CLIArgs.full(args, host: host))
        return .success(.object(["log": .string(log)]), command: CLIArgs.command(args))
    }
}

enum Fixtures {
    static let timeKeys: Set<String> = ["observed_at", "resets_at", "ts", "since", "created", "started", "closed", "changed_at", "activity_since",
                                        "updated", "moved_at", "self_heal_at", "roster_at", "cooldown_until", "answered", "delivered_at", "last_used"]

    static func relativize(_ v: JSONValue, now: Double = Date().timeIntervalSince1970) -> JSONValue {
        switch v {
        case .object(let o):
            var out: [String: JSONValue] = [:]
            for (k, x) in o {
                if ["resets_at", "exhausted_until", "until"].contains(k), case .number(let n) = x, abs(n) < 604800 { out[k] = .number((now + n).rounded()) }
                else if timeKeys.contains(k), case .number(let n) = x, n < 0 { out[k] = .number((now + n).rounded()) }
                else { out[k] = relativize(x, now: now) }
            }
            return .object(out)
        case .array(let a): return .array(a.map { relativize($0, now: now) })
        default: return v
        }
    }

    static func directory(env: [String: String] = ProcessInfo.processInfo.environment) -> URL? {
        if let p = env["AIRSHIP_FIXTURES"] { return URL(fileURLWithPath: p) }
        let fm = FileManager.default
        let starts = [Bundle.main.executableURL?.resolvingSymlinksInPath().deletingLastPathComponent(),
                      URL(fileURLWithPath: fm.currentDirectoryPath)].compactMap { $0 }
        for start in starts {
            var dir = start
            for _ in 0..<7 {
                for sub in ["Fixtures", "app/Fixtures"] {
                    let f = dir.appendingPathComponent(sub)
                    if fm.fileExists(atPath: f.appendingPathComponent("status.jsonl").path) { return f }
                }
                dir.deleteLastPathComponent()
            }
        }
        return nil
    }
}

