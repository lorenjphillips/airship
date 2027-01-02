import Foundation
import Darwin

struct CheckFailure: Error, CustomStringConvertible {
    let description: String
}

struct CheckOutput {
    var out: String
    var err: String
}

final class NativeChecks {
    let app = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
    let work: URL
    private var sequence = 0
    private var built: URL?
    private let lock = NSLock()

    init(work: URL) { self.work = work }

    func require(_ value: Bool, _ message: String) throws {
        if !value { throw CheckFailure(description: message) }
    }

    func text(_ path: String) throws -> String { try String(contentsOf: app.appendingPathComponent(path), encoding: .utf8) }

    func write(_ name: String, _ content: String) throws -> String {
        let path = work.appendingPathComponent(name)
        try content.write(to: path, atomically: true, encoding: .utf8)
        return path.path
    }

    @discardableResult
    func run(_ arguments: [String], environment: [String: String] = [:], timeout: TimeInterval = 120, directory: URL? = nil) throws -> CheckOutput {
        let number = lock.withLock { sequence += 1; return sequence }
        let stdout = work.appendingPathComponent("stdout-\(number)"), stderr = work.appendingPathComponent("stderr-\(number)")
        try Data().write(to: stdout)
        try Data().write(to: stderr)
        let out = try FileHandle(forWritingTo: stdout), err = try FileHandle(forWritingTo: stderr)
        defer { try? out.close(); try? err.close() }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        process.arguments = arguments
        process.environment = ProcessInfo.processInfo.environment.merging(environment) { _, value in value }
        process.currentDirectoryURL = directory ?? app
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = out; process.standardError = err
        try process.run()
        let deadline = Date().addingTimeInterval(timeout)
        while process.isRunning && Date() < deadline { Thread.sleep(forTimeInterval: 0.02) }
        if process.isRunning {
            process.terminate()
            let grace = Date().addingTimeInterval(1)
            while process.isRunning && Date() < grace { Thread.sleep(forTimeInterval: 0.02) }
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            process.waitUntilExit()
            throw CheckFailure(description: "Command timed out: " + arguments.joined(separator: " "))
        }
        process.waitUntilExit()
        let output = CheckOutput(out: try String(contentsOf: stdout, encoding: .utf8), err: try String(contentsOf: stderr, encoding: .utf8))
        try require(process.terminationStatus == 0, arguments.joined(separator: " ") + "\n" + output.out + output.err)
        return output
    }

    func slice(_ source: String, from start: String, to end: String) throws -> String {
        guard let first = source.range(of: start), let last = source.range(of: end, range: first.upperBound..<source.endIndex) else {
            throw CheckFailure(description: "Source boundary missing: " + start)
        }
        return String(source[first.lowerBound..<last.lowerBound])
    }

    func compile(_ name: String, sources: [String], extra: [String] = [], arguments: [String] = []) throws {
        let executable = work.appendingPathComponent(name + "-" + work.pathExtension).path
        try run(["swiftc", "-disable-sandbox", "-O", "-assert-config", "Debug", "-swift-version", "5", "-parse-as-library"] + sources + extra + ["-o", executable], timeout: 600)
        let result = try run([executable] + arguments, timeout: 120)
        print(result.out.trimmingCharacters(in: .whitespacesAndNewlines))
    }

    static let regressions = ["ViewerIntegrationHarness", "RenderStateHarness", "AppDataHarness", "TranscriptRecoveryHarness", "DialogHarness", "AttachmentHarness", "SessionDraftHarness", "ReliabilityHarness", "ReconnectHarness", "ConversationLifecycleHarness", "ComposerStateHarness", "ShellLayoutHarness"]
    static let shared = ["AttachmentPreparationHarness", "ProtocolHarness", "RuntimeSignInHarness", "AccountMachinesHarness", "TitleCompatibilityHarness", "CLIInstallHarness", "HostNamesHarness", "TranscriptHarness", "DraftHarness", "QueueHarness", "ProgrammaticHarness", "ComposerCommandsHarness", "LaunchHarness", "UsageHarness", "TerminalWheelHarness", "TerminalGateHarness", "ZoomHarness", "IconHarness", "ViewerHarness", "ViewerPDFHarness", "ExplorerListingHarness", "MoveHarness", "ShortcutHarness", "ChatRunHarness", "ChatLayoutHarness"]

    func concurrently(_ jobs: [() throws -> Void]) throws {
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 4
        let lock = NSLock()
        var failures: [String] = []
        for job in jobs {
            queue.addOperation {
                do { try job() } catch { lock.withLock { failures.append(String(describing: error)) } }
            }
        }
        queue.waitUntilAllOperationsAreFinished()
        try require(failures.isEmpty, failures.joined(separator: "\n"))
    }

    func harnesses() throws {
        try concurrently([{ _ = try self.buildApp() }, notifications, permissions, compilerOverlay])
        try shared(Self.shared + ["ReconnectHarness", "ComposerStateHarness", "ShellLayoutHarness"])
    }

    func shared(_ names: [String]) throws {
        let binary = try buildApp()
        let executable = binary.deletingLastPathComponent().appendingPathComponent("Airship-" + work.pathExtension)
        try FileManager.default.copyItem(at: binary, to: executable)
        defer { try? FileManager.default.removeItem(at: executable) }
        let explorer = work.appendingPathComponent("explorer-fixture")
        try FileManager.default.createDirectory(at: explorer, withIntermediateDirectories: true)
        let arguments = ["ProtocolHarness": work.path,
                         "LaunchHarness": work.appendingPathComponent("launch-options.json").path,
                         "UsageHarness": app.appendingPathComponent("Fixtures/accounts-ls.json").path,
                         "ViewerPDFHarness": work.appendingPathComponent("viewer-pdf").path,
                         "ExplorerListingHarness": explorer.path]
        try concurrently(names.map { name in {
            var environment = ["AIRSHIP_HARNESS": name]
            if Self.regressions.contains(name) { environment["AIRSHIP_PREVIEW"] = "1" }
            let started = Date()
            let result = try self.run([executable.path] + [arguments[name]].compactMap { $0 }, environment: environment)
            print(name + String(format: " (%.1f s): ", Date().timeIntervalSince(started)) + result.out.trimmingCharacters(in: .whitespacesAndNewlines))
        } })
    }

    func permissions() throws {
        let model = try slice(text("Sources/Airship/PermissionsSheet.swift"), from: "enum PermissionMode:", to: "struct PermissionBadge:")
        let label = try slice(text("Sources/Airship/DesignSystem/Marks.swift"), from: "    static func label(", to: "    var body:")
        let wire = try String(contentsOf: app.deletingLastPathComponent().appendingPathComponent("ios/Sources/AirshipMobileCore/Wire.swift"), encoding: .utf8)
        let mobile = try slice(wire, from: "public struct Permissions:", to: "public struct UnitStatus:")
        let assertions = #"""
        @main struct PermissionHarness {
            static func main() throws {
                precondition(PermissionMode.allCases.map(\.rawValue) == ["ask", "auto", "unattended"])
                precondition(PermissionMode.allCases.map(\.label) == ["Asks first", "Auto-review", "Full Access"])
                precondition(PermissionMark.label(nil) == "Asks first")
                var change = PermissionChange(host: "box-a", mode: .unattended, previous: "ask")
                precondition(!change.canConfirm)
                change.typed = "box-a"
                precondition(change.canConfirm)
                precondition(change.argv() == ["host", "set", "box-a", "--permissions", "unattended", "--apply", "next-restart", "--confirm", "unattended box-a"])
                precondition(!change.argv(dryRun: true).contains("--confirm"))
                let mobile = try JSONDecoder().decode(Permissions.self, from: Data("{\"mode\":\"unattended\"}".utf8))
                precondition(mobile.displayName == "Full Access" && mobile.mode == "unattended")
                print("Permission checks passed")
            }
        }
        """#
        let source = try write("Permissions.swift", "import Foundation\nenum PermissionMark {\n" + label + "}\n" + model + mobile + assertions)
        try compile("permissions", sources: [source])
    }

    func compilerOverlay() throws {
        let compiler = try run(["xcrun", "--find", "swiftc"]).out.trimmingCharacters(in: .whitespacesAndNewlines)
        let sdk = try run(["xcrun", "--show-sdk-path"]).out.trimmingCharacters(in: .whitespacesAndNewlines)
        let wrapper = work.appendingPathComponent("bundle-swiftc-" + work.pathExtension).path
        try run([compiler, "-sdk", sdk, "-parse-as-library", app.appendingPathComponent("Tools/BundleCompiler.swift").path, "-o", wrapper])
        let real = work.appendingPathComponent("overlay-real"), alias = work.appendingPathComponent("overlay-alias")
        try FileManager.default.createDirectory(at: real, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: real)
        let source = alias.appendingPathComponent("resource_bundle_accessor.swift")
        let original = "import Foundation\n@main struct Probe { static func main() { print(Bundle.main.bundleURL.appendingPathComponent(\"assets\").path) } }\n"
        try original.write(to: source, atomically: true, encoding: .utf8)
        for responseFile in [false, true] {
            let bundle = real.appendingPathComponent("Probe.app"), executable = bundle.appendingPathComponent("Contents/MacOS/Probe")
            try FileManager.default.createDirectory(at: executable.deletingLastPathComponent(), withIntermediateDirectories: true)
            try FileManager.default.createDirectory(at: bundle.appendingPathComponent("Contents/Resources"), withIntermediateDirectories: true)
            let metadata = ["CFBundleExecutable": "Probe", "CFBundleIdentifier": "party.airship.probe", "CFBundlePackageType": "APPL"]
            try PropertyListSerialization.data(fromPropertyList: metadata, format: .xml, options: 0).write(to: bundle.appendingPathComponent("Contents/Info.plist"))
            let response = alias.appendingPathComponent("sources")
            try ShellQuote.quote(source.path).write(to: response, atomically: true, encoding: .utf8)
            try run([wrapper, "-sdk", sdk, "-parse-as-library", responseFile ? "@" + response.path : source.path, "-o", executable.path], environment: ["AIRSHIP_REAL_SWIFTC": compiler])
            let mapped = real.appendingPathComponent(".airship-bundle-inputs/resource_bundle_accessor.swift")
            try require(String(contentsOf: mapped, encoding: .utf8).contains("Bundle.main.resourceURL"), "Compiler overlay was not generated")
            let relocated = work.appendingPathComponent("Relocated.app")
            try FileManager.default.moveItem(at: bundle, to: relocated)
            let result = try run([relocated.appendingPathComponent("Contents/MacOS/Probe").path])
            try require(URL(fileURLWithPath: result.out.trimmingCharacters(in: .whitespacesAndNewlines)).resolvingSymlinksInPath() == relocated.appendingPathComponent("Contents/Resources/assets").resolvingSymlinksInPath(), "Relocated resources failed: " + result.out)
            try require(String(contentsOf: source, encoding: .utf8) == original, "Compiler wrapper changed its input")
            try FileManager.default.removeItem(at: relocated)
        }
    }

    func notifications() throws {
        let labels = try write("ActivityLabels.swift", slice(text("Sources/Airship/Activity.swift"), from: "enum Activity:", to: "    var color: Color {") + "}\n")
        let sources = ["Model", "ConversationBinding", "ProgrammaticSessions", "NotificationPolicy", "Notifier"].map { app.appendingPathComponent("Sources/Airship/" + $0 + ".swift").path }
        try compile("notifications", sources: sources + [labels, app.appendingPathComponent("Tests/NotificationPersistenceHarness.swift").path], arguments: [work.appendingPathComponent("ledger.json").path])
    }

    func buildApp(rendering: Bool = false) throws -> URL {
        if let built { return built }
        let root = work.appendingPathComponent("stage"), sources = root.appendingPathComponent("Sources/Airship")
        try FileManager.default.createDirectory(at: sources.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Sources/Airship"), to: sources)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Resources"), to: root.appendingPathComponent("Resources"))
        try FileManager.default.copyItem(at: app.appendingPathComponent("Icon"), to: root.appendingPathComponent("Icon"))
        try FileManager.default.copyItem(at: app.appendingPathComponent("Fixtures"), to: root.appendingPathComponent("Fixtures"))
        let launcher = sources.appendingPathComponent("AirshipApp.swift")
        let original = try String(contentsOf: launcher, encoding: .utf8)
        try original.replacingOccurrences(of: "@main enum Launcher", with: "enum Launcher").write(to: launcher, atomically: true, encoding: .utf8)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Tests/FixtureEvent.swift"), to: sources.appendingPathComponent("FixtureEvent.swift"))
        if rendering {
            let viewerText = sources.appendingPathComponent("ViewerText.swift")
            try String(contentsOf: viewerText, encoding: .utf8).replacingOccurrences(of: "final class ViewerTextView: NSTextView {", with: "final class ViewerTextView: NSTextView {\n    override func draw(_ dirtyRect: NSRect) { super.draw(dirtyRect); ViewerDrawProbe.record(self) }").write(to: viewerText, atomically: true, encoding: .utf8)
            try text("Tests/ViewerRendering.swift").write(to: sources.appendingPathComponent("ViewerRendering.swift"), atomically: true, encoding: .utf8)
            try text("Tests/TitleRendering.swift").write(to: sources.appendingPathComponent("TitleRendering.swift"), atomically: true, encoding: .utf8)
            try text("Tests/SwitchRendering.swift").write(to: sources.appendingPathComponent("SwitchRendering.swift"), atomically: true, encoding: .utf8)
            let probes: [String: [(String, String)]] = [
                "Transcript.swift": [
                    ("let gen = generation", "SwitchTrace.mark(\"launch\"); let gen = generation"),
                    ("try p.run(); process = p", "try p.run(); SwitchTrace.mark(\"process\"); process = p"),
                    ("if let parsed = TranscriptParser.parse(line)", "SwitchTrace.mark(\"bytes\"); SwitchTrace.record(\"page_bytes\", Double(line.count)); if let parsed = TranscriptParser.parse(line)"),
                    ("page.events = page.events.map(prepareEvents)", "SwitchTrace.mark(\"prepare_start\"); page.events = page.events.map(prepareEvents); SwitchTrace.mark(\"prepared\")")
                ],
                "ChatSession.swift": [("history.reconcile(page)", "SwitchTrace.mark(\"apply_start\"); history.reconcile(page); SwitchTrace.mark(\"applied\")")],
                "ChatWaiting.swift": [("delayed = true", "delayed = true; SwitchTrace.mark(\"hint\")")],
                "ChatView.swift": [("ChatWaiting(title: store.displayTitle(term)).id(term.id)", "ChatWaiting(title: store.displayTitle(term)).id(term.id).onAppear { SwitchTrace.mark(\"placeholder\") }")]
            ]
            for (file, replacements) in probes {
                let url = sources.appendingPathComponent(file)
                var source = try String(contentsOf: url, encoding: .utf8)
                for (old, new) in replacements {
                    guard source.contains(old) else { throw CheckFailure(description: "Missing switch probe: " + old) }
                    source = source.replacingOccurrences(of: old, with: new)
                }
                try source.write(to: url, atomically: true, encoding: .utf8)
            }
            try text("Tests/RenderingHarness.swift").write(to: sources.appendingPathComponent("RenderingHarness.swift"), atomically: true, encoding: .utf8)
            try text("Tests/RenderStateHarness.swift").replacingOccurrences(of: "@main struct", with: "struct").write(to: sources.appendingPathComponent("RenderStateHarness.swift"), atomically: true, encoding: .utf8)
        } else {
            let markers = [
                ("CommandPalette.swift", ".id(cmd.id)", #"palette \(cmd.id)"#),
                ("ConnectionStatus.swift", ".hairline(.bottom)", "connection banner"),
                ("ConnectionStatus.swift", "{ store.recoverConnection(host) }", "Reconnect"),
                ("DesignSystem/States.swift", ".chord(KeyCap.copyCommand)", "Copy")
            ]
            let layoutProbes = [
                "ChatHistory.swift": [
                    ("static let limit = 400", "static var limit = 400")
                ],
                "ChatScroll.swift": [
                    ("aiming = Task { @MainActor [weak self] in", "ChatLayoutHarness.aims += 1; aiming = Task { @MainActor [weak self] in defer { ChatLayoutHarness.aims -= 1 }"),
                    ("Task.sleep(for: .milliseconds(16))", "ChatLayoutHarness.correctionTick()"),
                    ("scroll.extent = extent", #"ChatLayoutHarness.record(\.geometry); scroll.extent = extent"#),
                    ("init(_ geometry: ScrollGeometry) {", "init(_ geometry: ScrollGeometry) { ChatLayoutHarness.sample(geometry)"),
                    ("proxy.scrollTo(", #"ChatLayoutHarness.record(\.scrolls); proxy.scrollTo("#),
                    ("clip.scroll(to:", #"ChatLayoutHarness.record(\.scrolls); clip.scroll(to:"#),
                    ("let revised = previous.revision", #"if previous.viewport != next.viewport { ChatLayoutHarness.record(\.sizes) }; let revised = previous.revision"#)
                ],
                "ChatView.swift": [
                    (".focused($toolFocused)", #".focused($toolFocused).onReceive(NotificationCenter.default.publisher(for: ChatLayoutHarness.focusTool)) { if $0.object as? String == item.id { toolFocused = true } }"#),
                    ("input: input, queue: queue).padding(.bottom, Space.x16)", "input: input, queue: queue).padding(.bottom, Space.x16).modifier(ChatLayoutHarness.MeasureRow())"),
                    ("scroll.follow(", #"ChatLayoutHarness.record(\.follows); scroll.follow("#),
                    ("viewportHeight = height", #"ChatLayoutHarness.record(\.heights); viewportHeight = height"#)
                ]
            ]
            for (file, replacements) in layoutProbes {
                let url = sources.appendingPathComponent(file)
                var source = try String(contentsOf: url, encoding: .utf8)
                for (old, new) in replacements {
                    guard source.contains(old) else { throw CheckFailure(description: "Missing chat layout probe: " + old) }
                    source = source.replacingOccurrences(of: old, with: new)
                }
                try source.write(to: url, atomically: true, encoding: .utf8)
            }
            let chatView = sources.appendingPathComponent("ChatView.swift"), row = "}.padding(.bottom, Space.scaled(CGFloat(row.gap)))"
            let transcript = try String(contentsOf: chatView, encoding: .utf8)
            guard transcript.contains(row) else { throw CheckFailure(description: "Missing chat row probe") }
            try transcript.replacingOccurrences(of: row, with: row + ".background(ChatLayoutHarness.RowMark(id: row.id)).modifier(ChatLayoutHarness.MeasureRow())").write(to: chatView, atomically: true, encoding: .utf8)
            for (file, anchor, label) in markers {
                let url = sources.appendingPathComponent(file)
                var source = try String(contentsOf: url, encoding: .utf8)
                guard let match = source.range(of: anchor) else { throw CheckFailure(description: "Missing shell probe: " + label) }
                source.insert(contentsOf: ".background(ShellLayoutHarness.Probe(label: \"\(label)\").allowsHitTesting(false))", at: match.upperBound)
                try source.write(to: url, atomically: true, encoding: .utf8)
            }
            let names = Self.regressions + Self.shared
            for name in names + ["ChatScrollHarness", "TierHarness"] {
                let source = try text("Tests/" + name + ".swift").replacingOccurrences(of: "@main struct", with: "struct").replacingOccurrences(of: "@main\nstruct", with: "struct")
                try source.write(to: sources.appendingPathComponent(name + ".swift"), atomically: true, encoding: .utf8)
            }
            let cases = names.map { "case \"\($0)\": try await \($0).main()" }.joined(separator: "\n")
            let runner = """
            import AppKit
            @main struct RegressionHarness {
                @MainActor static func main() async throws {
                    let name = ProcessInfo.processInfo.environment["AIRSHIP_HARNESS"] ?? ""
                    if \(Self.regressions).contains(name) { NSApplication.shared.setActivationPolicy(.prohibited) }
                    switch name {
                    \(cases)
                    default: fatalError("Unknown harness " + name)
                    }
                }
            }
            """
            try runner.write(to: sources.appendingPathComponent("RegressionHarness.swift"), atomically: true, encoding: .utf8)
        }
        let manifest = try text("Package.swift")
        guard let end = manifest.range(of: "        .testTarget(") else { throw CheckFailure(description: "Missing test target") }
        try (String(manifest[..<end.lowerBound]) + "    ]\n)\n").write(to: root.appendingPathComponent("Package.swift"), atomically: true, encoding: .utf8)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Package.resolved"), to: root.appendingPathComponent("Package.resolved"))
        guard let shared = ProcessInfo.processInfo.environment["AIRSHIP_CHECK_BUILD"] else { throw CheckFailure(description: "Use Tests/check.sh for the shared build") }
        let package = URL(fileURLWithPath: shared).appendingPathComponent(rendering ? "rendering" : "harnesses")
        try FileManager.default.createDirectory(at: package, withIntermediateDirectories: true)
        try run(["rsync", "-rlc", "--delete", "--exclude", "/build", root.path + "/", package.path + "/"])
        let options = ["--jobs", ProcessInfo.processInfo.environment["AIRSHIP_CHECK_JOBS"] ?? "4", "-Xswiftc", "-O", "-Xswiftc", "-assert-config", "-Xswiftc", "Debug", "--disable-sandbox", "--cache-path", shared + "/cache", "--package-path", package.path, "--scratch-path", package.path + "/build"]
        try run(["swift", "build"] + options, timeout: 600)
        let binary = try run(["swift", "build", "--show-bin-path"] + options).out.trimmingCharacters(in: .whitespacesAndNewlines)
        let result = URL(fileURLWithPath: binary).appendingPathComponent("Airship")
        built = result
        return result
    }

    func fullHarness(rendering: Bool = false) throws {
        let binary = try buildApp(rendering: rendering)
        let executable = binary.deletingLastPathComponent().appendingPathComponent("Airship-" + work.pathExtension)
        try FileManager.default.copyItem(at: binary, to: executable)
        defer { try? FileManager.default.removeItem(at: executable) }
        if rendering {
            let fixture = work.appendingPathComponent("switch-fixture")
            try run(["swiftc", "-parse-as-library", app.appendingPathComponent("Tests/SwitchTranscriptFixture.swift").path, "-o", fixture.path], timeout: 120)
            let configurations: [(String, [String: String])] = ProcessInfo.processInfo.environment["AIRSHIP_RENDER_MATRIX"] == "1"
                ? [("small", ["AIRSHIP_RENDER_FILES": "4", "AIRSHIP_RENDER_QUICK": "1"]), ("large", [:])]
                : [("rendering", [:])]
            for (name, settings) in configurations {
                let environment = ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_SWITCH_FIXTURE": fixture.path].merging(settings) { _, value in value }
                let result = try run([executable.path, work.appendingPathComponent(name + ".json").path], environment: environment, timeout: 300)
                print(name + "\n" + result.out)
            }
            return
        }
        let fixture = work.appendingPathComponent("conversation-fixture-" + work.pathExtension)
        try run(["swiftc", "-parse-as-library", app.appendingPathComponent("Tests/ConversationTranscriptFixture.swift").path, "-o", fixture.path], timeout: 120)
        try concurrently(Self.regressions.map { name in {
            let home = self.work.appendingPathComponent(name), state = home.appendingPathComponent("airship")
            try FileManager.default.createDirectory(at: state, withIntermediateDirectories: true)
            let environment = ["AIRSHIP_HARNESS": name, "AIRSHIP_PREVIEW": "1", "HOME": home.path, "CFFIXED_USER_HOME": home.path, "AIRSHIP_HOME": state.path,
                               "AIRSHIP_CONVERSATION_FIXTURE": fixture.path, "AIRSHIP_CONVERSATION_ROOT": self.work.appendingPathComponent("conversations").path]
            let started = Date()
            let result = try self.run([executable.path, self.work.appendingPathComponent("timings.json").path], environment: environment, timeout: 60)
            print(name + String(format: " (%.1f s): ", Date().timeIntervalSince(started)) + result.out.trimmingCharacters(in: .whitespacesAndNewlines))
        } })
        print("Full harnesses passed: \(Self.regressions.count)")
    }
}

enum ShellQuote {
    static func quote(_ value: String) -> String { "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'" }
}

@main
struct NativeChecksMain {
    static func main() throws {
        guard ProcessInfo.processInfo.environment["AIRSHIP_TEST_CONTAINED"] == "1", CommandLine.arguments.count >= 2 else { throw CheckFailure(description: "Use Tests/check.sh for isolated native checks") }
        let checks = NativeChecks(work: URL(fileURLWithPath: CommandLine.arguments[1]))
        let mode = CommandLine.arguments.dropFirst(2).first ?? "harnesses"
        switch mode {
        case "notifications": try checks.notifications()
        case "viewer": try checks.shared(["ViewerHarness", "ViewerPDFHarness"])
        case "viewer-pdf": try checks.shared(["ViewerPDFHarness"])
        case "harnesses": try checks.harnesses()
        case "explorer": try checks.shared(["ExplorerListingHarness"])
        case "drafts": try checks.shared(["DraftHarness"])
        case "attachments": try checks.shared(["AttachmentPreparationHarness"])
        case "composer": try checks.shared(["ComposerStateHarness", "SessionDraftHarness", "ProgrammaticHarness"])
        case "queue": try checks.shared(["QueueHarness"])
        case "transcript": try checks.shared(["TranscriptHarness"])
        case "overlay": try checks.compilerOverlay()
        case "shell-layout": try checks.shared(["ShellLayoutHarness"])
        case "chat-runs": try checks.shared(["ChatRunHarness"])
        case "chat-layout": try checks.shared(["ChatLayoutHarness"])
        case "moves": try checks.shared(["MoveHarness"])
        case "app-data": try checks.shared(["AppDataHarness"])
        case "full": try checks.fullHarness()
        case "rendering": try checks.fullHarness(rendering: true)
        case "gui": try checks.previews()
        case "reliability-gui": try checks.reliabilityPreviews()
        case "dist": try checks.distribution()
        default: throw CheckFailure(description: "Unknown check group")
        }
    }
}
