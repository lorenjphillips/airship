import Foundation

@main struct SwitchTranscriptFixture {
    static func main() throws {
        guard ProcessInfo.processInfo.environment["AIRSHIP_TEST_CONTAINED"] == "1",
              ProcessInfo.processInfo.environment["AIRSHIP_TEST_NO_SERVICES"] == "1",
              CommandLine.arguments.count > 2, CommandLine.arguments[1] == "transcript" else { exit(2) }
        let name = CommandLine.arguments[2]
        let root = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("switch-pages")
        let marker = root.appendingPathComponent(name + "-delay")
        let held = FileManager.default.fileExists(atPath: marker.path)
        if held { try FileManager.default.removeItem(at: marker) }
        if name == "remote" || held { Thread.sleep(forTimeInterval: 0.35) }
        let tail = CommandLine.arguments.firstIndex(of: "--tail").flatMap { index in CommandLine.arguments.indices.contains(index + 1) ? CommandLine.arguments[index + 1] : nil } ?? "200"
        let small = root.appendingPathComponent(name + "-" + tail + ".json")
        let page = FileManager.default.fileExists(atPath: small.path) ? small : root.appendingPathComponent(name + ".json")
        FileHandle.standardOutput.write(try Data(contentsOf: page))
        _ = FileHandle.standardInput.readDataToEndOfFile()
    }
}
