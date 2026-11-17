import Foundation
import AppKit
import Darwin

@main struct ViewerHarness {
    @MainActor static func main() async throws {
        var checks = 0
        func check(_ value: Bool, _ message: String) { checks += 1; precondition(value, message) }
        let root = URL(fileURLWithPath: ProcessInfo.processInfo.environment["TMPDIR"] ?? NSHomeDirectory()).appendingPathComponent("viewer-model-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let source = root.appendingPathComponent("sample.swift")
        try Data("let answer = 42\nprint(answer)\n".utf8).write(to: source)
        let provider = LocalFileProvider()
        let location = ViewerLocation(host: "fixture", path: source.path, local: true)
        let page = try await provider.read(location, offset: 0).get()
        check(page.text.hasPrefix("let answer"), "source text")
        check(page.kind == .source && !page.tokens.isEmpty, "source highlighting")
        check(page.offset == 0 && page.end == page.size, "source range")
        let remote = ViewerLocation(host: "other", path: source.path, local: false)
        if case .success = await provider.read(remote, offset: 0) { preconditionFailure("remote became local") }
        if case .success = await RemoteUnavailableProvider().read(remote, offset: 0) { preconditionFailure("remote fallback") }
        checks += 2
        let fifo = root.appendingPathComponent("pipe")
        check(mkfifo(fifo.path, 0o600) == 0, "fixture fifo")
        if case .failure(.unsupported) = await provider.read(ViewerLocation(host: "fixture", path: fifo.path, local: true), offset: 0) { checks += 1 }
        else { preconditionFailure("special file was read") }
        for (name, data) in [("unicode.txt", Data(String(repeating: "aé字\r\n", count: 20_000).utf8)), ("utf16.txt", Data([0xFF, 0xFE]) + (String(repeating: "abc𝄞\r\n", count: 20_000).data(using: .utf16LittleEndian) ?? Data()))] {
            let file = root.appendingPathComponent(name)
            try data.write(to: file)
            let item = ViewerLocation(host: "fixture", path: file.path, local: true)
            let first = try await provider.read(item, offset: 0).get()
            let next = try await provider.read(item, offset: first.end).get()
            check(first.kind == .text && next.kind == .text, "Unicode pages decode")
            check(first.end == next.offset, "Unicode pages contiguous")
            check(!first.text.contains("�") && !next.text.contains("�"), "Unicode preserved")
        }
        let huge = root.appendingPathComponent("huge.log")
        FileManager.default.createFile(atPath: huge.path, contents: nil)
        let writer = try FileHandle(forWritingTo: huge)
        let chunk = Data(String(repeating: "Synthetic log line 1234567890\n", count: 4096).utf8)
        while try writer.offset() < 50 * 1024 * 1024 { try writer.write(contentsOf: chunk) }
        try writer.close()
        let hugeLocation = ViewerLocation(host: "fixture", path: huge.path, local: true)
        let hugePage = try await provider.read(hugeLocation, offset: 40 * 1024 * 1024).get()
        check(hugePage.count <= 65_536 && hugePage.cost < 300_000, "large file bounded")
        let repository = DocumentRepository()
        for index in 0..<40 { _ = await repository.read(hugeLocation, offset: Int64(index * 65_536)) }
        let cost = await repository.bytes
        check(cost <= 8 * 1024 * 1024, "aggregate cache budget")
        let viewer = ViewerStore(repository: repository)
        viewer.activate("fixture|stable", persistent: true)
        viewer.open(location)
        try await wait { viewer.page != nil }
        let firstID = viewer.active?.id
        viewer.open(location, pinned: true)
        check(viewer.tabs.count == 1 && viewer.active?.id == firstID && viewer.active?.pinned == true, "promote without duplicate")
        viewer.selection = "answer"
        try Data("let changed = 1\n".utf8).write(to: source, options: .atomic)
        try await wait { viewer.notice.contains("Changed on disk") }
        check(viewer.page?.text == page.text, "selection retains revision")
        viewer.refresh()
        try await wait { viewer.page?.text.contains("changed") == true }
        check(viewer.selection.isEmpty, "explicit refresh releases selection")
        viewer.close()
        check(!viewer.filesVisible && viewer.tabs.isEmpty, "last tab closes to session")
        viewer.reopen()
        check(viewer.filesVisible && viewer.tabs.count == 1, "reopen after last close")
        for index in 0..<1000 {
            viewer.open(ViewerLocation(host: "remote", path: "/synthetic/\(index).txt", local: false))
        }
        check(viewer.tabs.count == 2, "preview replacement bounded")
        for index in 0..<60 { viewer.activate("fixture|\(index)", persistent: false) }
        check(viewer.workspaces.count <= 50, "workspace bound")
        viewer.open(ViewerLocation(host: "remote", path: "/synthetic/guide.markdown", local: false))
        check(viewer.active?.rendered == true && viewer.active?.wrap == true, "Markdown defaults to rendered wrapping")
        viewer.suspend()
        let tab = ViewerTab(location: location, pinned: true)
        let saved = ViewerManifest(workspaces: ["stable": ViewerWorkspace(tabs: [tab], active: UUID(), persistent: true)])
        let encoded = try JSONEncoder().encode(saved)
        check(ViewerManifest.decode(encoded)?.count == 1, "manifest roundtrip")
        let suite = "viewer-fixture-" + UUID().uuidString
        let preferences = UserDefaults(suiteName: suite)!
        preferences.set(encoded, forKey: "fileViewer.v1")
        let restored = ViewerStore(preferences: preferences)
        restored.activate("stable", persistent: true)
        try await wait { restored.tabs.count == 1 }
        check(restored.active?.id == tab.id, "startup activation cannot discard restored tabs")
        check(!restored.filesVisible, "restored workspace selects session first")
        preferences.removePersistentDomain(forName: suite)
        check(ViewerManifest.decode(Data(repeating: 0, count: 1_048_577)) == nil, "oversized manifest")
        check(ViewerManifest.decode(Data("{}".utf8)) == nil, "corrupt manifest")
        let markdown = ViewerMarkup.render("# Title\n\nA **bold** paragraph.\n\n- First\n- Second\n")
        check(markdown.text.contains("Title") && !markdown.text.contains("**"), "rendered markdown")
        check(markdown.spans.contains(where: { $0.bold }), "markdown styles")
        print("Viewer model: \(checks) checks passed; huge page \(hugePage.count) bytes; cache \(cost) bytes")
    }
    @MainActor static func wait(_ ready: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(4)
        while !ready(), Date() < deadline { try await Task.sleep(for: .milliseconds(10)) }
        precondition(ready(), "viewer state timed out")
    }
}
