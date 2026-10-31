import Foundation

@main
struct BundleCompiler {
    static func words(_ text: String) throws -> [String] {
        var result: [String] = [], word = "", quote: Character?, escaped = false, started = false
        for character in text {
            if escaped { word.append(character); escaped = false; started = true }
            else if character == "\\", quote != "'" { escaped = true; started = true }
            else if let active = quote {
                if character == active { quote = nil } else { word.append(character) }
            } else if character == "'" || character == "\"" { quote = character; started = true }
            else if character.isWhitespace {
                if started { result.append(word); word = ""; started = false }
            } else { word.append(character); started = true }
        }
        guard quote == nil, !escaped else { throw CocoaError(.fileReadCorruptFile) }
        if started { result.append(word) }
        return result
    }

    static func inputs(_ arguments: [String], visited: Set<String> = []) throws -> [URL] {
        var sources: [URL] = []
        for argument in arguments {
            if argument.hasPrefix("@"), FileManager.default.fileExists(atPath: String(argument.dropFirst())) {
                let response = URL(fileURLWithPath: String(argument.dropFirst())).standardizedFileURL
                guard !visited.contains(response.path) else { throw CocoaError(.fileReadCorruptFile) }
                let contents = try String(contentsOf: response, encoding: .utf8)
                sources += try inputs(words(contents), visited: visited.union([response.path]))
            } else if URL(fileURLWithPath: argument).lastPathComponent == "resource_bundle_accessor.swift" {
                sources.append(URL(fileURLWithPath: argument))
            }
        }
        return sources
    }

    static func write(_ content: Data, to url: URL) throws {
        if (try? Data(contentsOf: url)) != content { try content.write(to: url, options: .atomic) }
    }

    static func main() throws {
        guard let compiler = ProcessInfo.processInfo.environment["AIRSHIP_REAL_SWIFTC"], compiler.hasPrefix("/") else {
            throw CocoaError(.executableNotLoadable)
        }
        var arguments = Array(CommandLine.arguments.dropFirst()), seen = Set<String>()
        for source in try inputs(arguments) where seen.insert(source.path).inserted {
            let original = try String(contentsOf: source, encoding: .utf8)
            let adjusted = original.replacingOccurrences(of: "Bundle.main.bundleURL.appendingPathComponent(", with: "(Bundle.main.resourceURL ?? Bundle.main.bundleURL).appendingPathComponent(")
            if adjusted == original { continue }
            let directory = source.deletingLastPathComponent().appendingPathComponent(".airship-bundle-inputs")
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            let mapped = directory.appendingPathComponent(source.lastPathComponent)
            try write(Data(adjusted.utf8), to: mapped)
            let names = Set([source.path, source.standardizedFileURL.path, source.resolvingSymlinksInPath().path]).sorted()
            let roots = names.map { ["type": "file", "name": $0, "external-contents": mapped.resolvingSymlinksInPath().path] }
            let overlay = directory.appendingPathComponent("overlay.json")
            try write(JSONSerialization.data(withJSONObject: ["version": 0, "use-external-names": false, "roots": roots], options: .sortedKeys), to: overlay)
            arguments += ["-vfsoverlay", overlay.path]
        }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: compiler)
        process.arguments = arguments
        try process.run()
        process.waitUntilExit()
        exit(process.terminationReason == .exit ? process.terminationStatus : 128 + process.terminationStatus)
    }
}
