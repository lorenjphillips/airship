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
        sequence += 1
        let stdout = work.appendingPathComponent("stdout-\(sequence)"), stderr = work.appendingPathComponent("stderr-\(sequence)")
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

    func harnesses() throws {
        let labels = try write("ActivityLabels.swift", slice(text("Sources/Airship/Activity.swift"), from: "enum Activity:", to: "    var color: Color {") + "}\n")
        func sources(_ names: [String]) -> [String] { (names + (names.contains("Model") ? ["ConversationBinding"] : [])).map { app.appendingPathComponent("Sources/Airship/" + $0 + ".swift").path } }
        func harness(_ name: String) -> String { app.appendingPathComponent("Tests/" + name + ".swift").path }
        let protocolSources = sources(["Model", "CLI", "Feed", "CLIInstall"])
        try compile("protocol", sources: protocolSources + sources(["ModelDisplay"]) + [labels, harness("ProtocolHarness")], arguments: [work.path])
        let signIn = try write("RuntimeSignInModel.swift", "import Foundation\nimport Observation\n" + slice(text("Sources/Airship/RuntimeSignIn.swift"), from: "struct RuntimeSignInState:", to: "@MainActor extension AirshipStore"))
        let setupRows = try write("SetupRows.swift", slice(text("Sources/Airship/Onboarding.swift"), from: "enum SetupRowState", to: "struct SetupFailure"))
        try compile("runtime-sign-in", sources: protocolSources + sources(["ModelDisplay"]) + [labels, signIn, setupRows, harness("RuntimeSignInHarness")])
        try compile("title-compatibility", sources: protocolSources + [labels, harness("TitleCompatibilityHarness")])
        try compile("installer", sources: protocolSources + [labels, harness("CLIInstallHarness")])
        try compile("host-names", sources: protocolSources + sources(["HostNames"]) + [labels, harness("HostNamesHarness")])
        try transcript()
        try drafts()
        try compile("queue", sources: sources(["Model", "QueueChange"]) + [labels, harness("QueueHarness")])
        let indicator = try write("SessionIndicator.swift", slice(text("Sources/Airship/Activity.swift"), from: "struct SessionIndicator {", to: "struct StatusGlyph:"))
        try compile("programmatic", sources: sources(["Model", "ProgrammaticSessions", "HistoryGroups"]) + [labels, indicator, harness("ProgrammaticHarness")])
        try compile("composer", sources: sources(["ComposerCommand"]) + [harness("ComposerCommandsHarness")])
        let completion = try write("FolderCompletion.swift", "import Foundation\nimport Observation\n" + slice(text("Sources/Airship/ProjectFinder.swift"), from: "@MainActor @Observable final class FolderCompletion", to: "struct ProjectFinder: View"))
        try compile("launch", sources: protocolSources + sources(["ModelDisplay", "ProjectFolders", "FuzzyMatch", "LaunchOptions", "LaunchTarget", "ProjectIndex", "NewThreadSuggestions", "ComposerRows", "DesignSystem/FinderState", "TierEditing"]) + [labels, completion, harness("LaunchHarness"), harness("TierHarness")], arguments: [work.appendingPathComponent("launch-options.json").path])
        try compile("usage", sources: protocolSources + sources(["ModelDisplay", "ProjectFolders", "FuzzyMatch", "LaunchOptions", "LaunchTarget", "ProjectIndex", "UsageModel"]) + [labels, harness("UsageHarness")], arguments: [app.appendingPathComponent("Fixtures/accounts-ls.json").path])
        try compile("terminal-wheel", sources: sources(["TerminalWheel"]) + [harness("TerminalWheelHarness")])
        try compile("terminal-gate", sources: sources(["TerminalGate"]) + [harness("TerminalGateHarness")])
        let spacing = try write("Space.swift", "import Foundation\n" + slice(text("Sources/Airship/DesignSystem/Tokens.swift"), from: "enum Space {", to: "enum Radius {"))
        try compile("zoom", sources: sources(["DesignSystem/Zoom"]) + [spacing, harness("ZoomHarness")])
        try compile("notifications", sources: sources(["Model", "Notifier"]) + [labels, harness("NotificationPersistenceHarness")], arguments: [work.appendingPathComponent("ledger.json").path])
        try compile("icons", sources: sources(["DesignSystem/AppIconAssets", "DesignSystem/AppIconManager"]) + [harness("IconHarness")])
        try viewer()
        try explorer()
        try moves()
        try shortcuts()
        try permissions()
        try compilerOverlay()
        try fullHarness(composerOnly: true)
    }

    func viewer() throws {
        let names = ["ViewerProvider", "ViewerStore", "ViewerMarkdown", "Markdown", "FileWatchBroker", "ExplorerWatcher"]
        try compile("viewer", sources: names.map { app.appendingPathComponent("Sources/Airship/" + $0 + ".swift").path } + [app.appendingPathComponent("Tests/ViewerHarness.swift").path])
        try viewerPDF()
    }

    func viewerPDF() throws {
        let names = ["ViewerProvider", "ViewerMarkdown", "Markdown"]
        try compile("viewer-pdf", sources: names.map { app.appendingPathComponent("Sources/Airship/" + $0 + ".swift").path } + [app.appendingPathComponent("Tests/ViewerPDFHarness.swift").path], arguments: [work.appendingPathComponent("viewer-pdf").path])
    }

    func explorer() throws {
        let loader = try slice(text("Sources/Airship/Explorer.swift"), from: "@MainActor @Observable\nfinal class ExplorerListings", to: "enum DropPaths")
        let explorer = try write("ExplorerListings.swift", "import Foundation\nimport Observation\n" + loader)
        let fixture = work.appendingPathComponent("explorer-fixture")
        try FileManager.default.createDirectory(at: fixture, withIntermediateDirectories: true)
        try compile("explorer", sources: [explorer, app.appendingPathComponent("Sources/Airship/ExplorerWatcher.swift").path, app.appendingPathComponent("Sources/Airship/FileWatchBroker.swift").path, app.appendingPathComponent("Tests/ExplorerListingHarness.swift").path], arguments: [fixture.path])
    }

    func titleCompatibility() throws {
        let reference = ProcessInfo.processInfo.environment["AIRSHIP_COMPAT_REF"] ?? "main"
        let revision = try run(["git", "rev-parse", reference]).out.trimmingCharacters(in: .whitespacesAndNewlines)
        func prior(_ name: String) throws -> String {
            try run(["git", "show", revision + ":app/Sources/Airship/" + name + ".swift"]).out
        }
        let labels = try write("ActivityLabels.swift", slice(prior("Activity"), from: "enum Activity:", to: "    var color: Color {") + "}\n")
        let files = try run(["git", "ls-tree", "-r", "--full-tree", "--name-only", revision, "app/Sources/Airship"]).out.split(separator: "\n")
        let names = ["Model", "CLI", "Feed", "CLIInstall"] + (files.contains("app/Sources/Airship/ConversationBinding.swift") ? ["ConversationBinding"] : [])
        let sources = try names.map { name in
            try write("Prior" + name + ".swift", prior(name))
        }
        try compile("old-app-title-compatibility", sources: sources + [labels, app.appendingPathComponent("Tests/TitleCompatibilityHarness.swift").path], extra: ["-D", "OLD_APP"])
        print("Old app protocol revision: " + revision)
    }

    func moves() throws {
        func scratch(_ name: String, _ content: String) throws -> String {
            let path = work.appendingPathComponent(name)
            try content.write(to: path, atomically: false, encoding: .utf8)
            return path.path
        }
        let labels = try scratch("MoveActivityLabels.swift", slice(text("Sources/Airship/Activity.swift"), from: "enum Activity:", to: "    var color: Color {") + "}\n")
        let moveState = try scratch("MoveState.swift", "import Foundation\n" + slice(text("Sources/Airship/Moves.swift"), from: "struct MoveSource:", to: "enum MovePhase"))
        try compile("moves", sources: [app.appendingPathComponent("Sources/Airship/Model.swift").path, app.appendingPathComponent("Sources/Airship/ConversationBinding.swift").path, labels, moveState, app.appendingPathComponent("Tests/MoveHarness.swift").path])
    }

    func shortcuts() throws {
        let settings = try text("Sources/Airship/SettingsView.swift")
        let tokens = try text("Sources/Airship/DesignSystem/Tokens.swift")
        func match(_ pattern: String, _ text: String) throws -> String {
            let regex = try NSRegularExpression(pattern: pattern)
            guard let result = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)), let range = Range(result.range(at: 1), in: text) else { throw CheckFailure(description: "Metadata pattern missing") }
            return String(text[range])
        }
        let panes = try match(#"static let panes = (\[[^\n]+\])"#, settings)
        let limit = try match(#"enum ASegmentedLimit\s*\{\s*static let max = (\d+)"#, tokens)
        let metadata = try write("ShortcutMetadata.swift", "enum SettingsView { static let panes = \(panes) }\nenum ASegmentedLimit { static let max = \(limit) }\nenum KeyCap { static func help(_ text: String, _ key: String?) -> String { text } }\n")
        try compile("shortcuts", sources: [app.appendingPathComponent("Sources/Airship/Shortcuts.swift").path, metadata, app.appendingPathComponent("Tests/ShortcutHarness.swift").path])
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

    func drafts() throws {
        try compile("drafts", sources: ["Sources/Airship/Model.swift", "Sources/Airship/ConversationBinding.swift", "Sources/Airship/ConversationDrafts.swift", "Sources/Airship/DesignSystem/AttachmentLabels.swift", "Tests/DraftHarness.swift"].map { app.appendingPathComponent($0).path })
    }

    func transcript() throws {
        let labels = try write("ActivityLabels.swift", slice(text("Sources/Airship/Activity.swift"), from: "enum Activity:", to: "    var color: Color {") + "}\n")
        let sources = ["Model", "ConversationBinding", "CLI", "Feed", "CLIInstall", "Transcript", "Markdown", "ChatHistory", "ChatScroll"].map { app.appendingPathComponent("Sources/Airship/" + $0 + ".swift").path }
        let harnesses = ["TranscriptHarness", "ChatScrollHarness"].map { app.appendingPathComponent("Tests/" + $0 + ".swift").path }
        let recovery = try write("StreamRecovery.swift", "import Foundation\n" + slice(text("Sources/Airship/ThreadActions.swift"), from: "@MainActor final class StreamRecovery", to: "extension ChatSession"))
        try compile("transcript", sources: sources + [labels, recovery] + harnesses, arguments: [app.appendingPathComponent("Fixtures/transcript-5000.json").path])
    }

    func notifications() throws {
        let labels = try write("ActivityLabels.swift", slice(text("Sources/Airship/Activity.swift"), from: "enum Activity:", to: "    var color: Color {") + "}\n")
        let sources = ["Model", "ConversationBinding", "Notifier"].map { app.appendingPathComponent("Sources/Airship/" + $0 + ".swift").path }
        try compile("notifications", sources: sources + [labels, app.appendingPathComponent("Tests/NotificationPersistenceHarness.swift").path], arguments: [work.appendingPathComponent("ledger.json").path])
    }

    func fullHarness(rendering: Bool = false, composerOnly: Bool = false) throws {
        let root = work.appendingPathComponent("full-harness"), sources = root.appendingPathComponent("Sources/Airship")
        try FileManager.default.createDirectory(at: sources.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Sources/Airship"), to: sources)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Resources"), to: root.appendingPathComponent("Resources"))
        try FileManager.default.copyItem(at: app.appendingPathComponent("Icon"), to: root.appendingPathComponent("Icon"))
        try FileManager.default.copyItem(at: app.appendingPathComponent("Fixtures"), to: root.appendingPathComponent("Fixtures"))
        let launcher = sources.appendingPathComponent("AirshipApp.swift")
        let original = try String(contentsOf: launcher, encoding: .utf8)
        try original.replacingOccurrences(of: "@main enum Launcher", with: "enum Launcher").write(to: launcher, atomically: true, encoding: .utf8)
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
                    ("prepare(page.events ?? [])", "SwitchTrace.mark(\"prepare_start\"); prepare(page.events ?? []); SwitchTrace.mark(\"prepared\")")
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
        } else if composerOnly {
            try text("Tests/ComposerStateHarness.swift").write(to: sources.appendingPathComponent("ComposerStateHarness.swift"), atomically: true, encoding: .utf8)
        } else {
            let markers = [
                ("ConnectionStatus.swift", ".hairline(.bottom)", "connection banner"),
                ("ConnectionStatus.swift", "{ store.recoverConnection(host) }", "Reconnect"),
                ("DesignSystem/States.swift", ".chord(KeyCap.copyCommand)", "Copy")
            ]
            for (file, anchor, label) in markers {
                let url = sources.appendingPathComponent(file)
                var source = try String(contentsOf: url, encoding: .utf8)
                guard let match = source.range(of: anchor) else { throw CheckFailure(description: "Missing shell probe: " + label) }
                source.insert(contentsOf: ".background(ShellLayoutHarness.Probe(label: \"\(label)\"))", at: match.upperBound)
                try source.write(to: url, atomically: true, encoding: .utf8)
            }
            for name in ["ViewerIntegrationHarness", "DialogHarness", "AttachmentHarness", "SessionDraftHarness", "ReliabilityHarness", "ConversationLifecycleHarness", "ComposerStateHarness", "TranscriptRecoveryHarness", "AppDataHarness", "RenderStateHarness", "ShellLayoutHarness"] {
                try text("Tests/" + name + ".swift").replacingOccurrences(of: "@main struct", with: "struct").write(to: sources.appendingPathComponent(name + ".swift"), atomically: true, encoding: .utf8)
            }
            try "@main struct RegressionHarness { @MainActor static func main() async throws { try await ViewerIntegrationHarness.main(); try await RenderStateHarness.main(); try await AppDataHarness.main(); try await TranscriptRecoveryHarness.main(); try await DialogHarness.main(); try await AttachmentHarness.main(); try await SessionDraftHarness.main(); try await ReliabilityHarness.main(); try await ConversationLifecycleHarness.main(); try await ComposerStateHarness.main(); try await ShellLayoutHarness.main() } }".write(to: sources.appendingPathComponent("RegressionHarness.swift"), atomically: true, encoding: .utf8)
        }
        let package = try text("Package.swift")
        guard let end = package.range(of: "        .testTarget(") else { throw CheckFailure(description: "Missing test target") }
        try (String(package[..<end.lowerBound]) + "    ]\n)\n").write(to: root.appendingPathComponent("Package.swift"), atomically: true, encoding: .utf8)
        try FileManager.default.copyItem(at: app.appendingPathComponent("Package.resolved"), to: root.appendingPathComponent("Package.resolved"))
        try run(["swift", "build", "--jobs", "2", "--disable-sandbox", "--cache-path", work.appendingPathComponent("cache").path, "--package-path", root.path, "--scratch-path", root.appendingPathComponent("build").path], timeout: 600)
        let binary = try run(["swift", "build", "--show-bin-path", "--disable-sandbox", "--cache-path", work.appendingPathComponent("cache").path, "--package-path", root.path, "--scratch-path", root.appendingPathComponent("build").path]).out.trimmingCharacters(in: .whitespacesAndNewlines)
        if rendering {
            let executable = URL(fileURLWithPath: binary).appendingPathComponent("Airship-" + work.pathExtension)
            try FileManager.default.copyItem(at: URL(fileURLWithPath: binary).appendingPathComponent("Airship"), to: executable)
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
        if composerOnly {
            let executable = URL(fileURLWithPath: binary).appendingPathComponent("Airship-" + work.pathExtension)
            try FileManager.default.copyItem(at: URL(fileURLWithPath: binary).appendingPathComponent("Airship"), to: executable)
            print(try run([executable.path], environment: ["AIRSHIP_PREVIEW": "1"], timeout: 60).out.trimmingCharacters(in: .whitespacesAndNewlines))
            return
        }
        let fixture = work.appendingPathComponent("conversation-fixture-" + work.pathExtension)
        try run(["swiftc", "-parse-as-library", app.appendingPathComponent("Tests/ConversationTranscriptFixture.swift").path, "-o", fixture.path], timeout: 120)
        let executable = URL(fileURLWithPath: binary).appendingPathComponent("Airship-" + work.pathExtension)
        try FileManager.default.copyItem(at: URL(fileURLWithPath: binary).appendingPathComponent("Airship"), to: executable)
        let result = try run([executable.path, work.appendingPathComponent("timings.json").path], environment: ["AIRSHIP_PREVIEW": "1", "AIRSHIP_CONVERSATION_FIXTURE": fixture.path, "AIRSHIP_CONVERSATION_ROOT": work.appendingPathComponent("conversations").path], timeout: 60)
        print(result.out)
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
        case "viewer": try checks.viewer()
        case "viewer-pdf": try checks.viewerPDF()
        case "harnesses": try checks.harnesses()
        case "title-compatibility": try checks.titleCompatibility()
        case "explorer": try checks.explorer()
        case "drafts": try checks.drafts()
        case "transcript": try checks.transcript()
        case "overlay": try checks.compilerOverlay()
        case "moves": try checks.moves()
        case "full": try checks.fullHarness()
        case "rendering": try checks.fullHarness(rendering: true)
        case "gui": try checks.previews()
        case "reliability-gui": try checks.reliabilityPreviews()
        case "dist": try checks.distribution()
        default: throw CheckFailure(description: "Unknown check group")
        }
    }
}
