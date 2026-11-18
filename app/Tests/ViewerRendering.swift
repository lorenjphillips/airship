import AppKit
import SwiftUI
import PDFKit
import ScreenCaptureKit

@MainActor enum ViewerRendering {
    static func run() async throws {
        let output = URL(fileURLWithPath: CommandLine.arguments[1]).deletingLastPathComponent().appendingPathComponent("viewer-shots")
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: true)
        let root = URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("viewer-render-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let empty = root.appendingPathComponent("empty.txt")
        let binary = root.appendingPathComponent("binary.dat")
        let missing = root.appendingPathComponent("missing.txt")
        try Data().write(to: empty)
        try Data([0, 1, 2, 3]).write(to: binary)
        let code = root.appendingPathComponent("navigation.swift")
        let largeSource = root.appendingPathComponent("large.swift")
        let markdown = root.appendingPathComponent("guide.md")
        let huge = root.appendingPathComponent("huge.log")
        let picture = root.appendingPathComponent("landscape.png")
        let pdf = root.appendingPathComponent("reference.pdf")
        let codeText = "import Foundation\n\nstruct Navigation {\n    let title = \"Synthetic workspace\"\n    let count = 42\n\n    func open() async {\n        for index in 0..<count {\n            print(title, index)\n        }\n    }\n}\n\n"
        try Data(String(repeating: codeText, count: 1600).utf8).prefix(204800).write(to: code)
        try Data(String(repeating: "let syntheticValue = 42\n", count: 100_000).utf8).write(to: largeSource)
        try Data("# Embedded file viewer\n\nRead files while your session keeps working.\n\n## Native and bounded\n\n- **Source** with syntax highlighting\n- Markdown in rendered or raw mode\n- Images and PDF\n\n```swift\nlet pageSize = 65_536\nlet readOnly = true\n```\n\nSelections stay on the displayed page. Use **Next Page** to continue through a large file.\n".utf8).write(to: markdown)
        try Data().write(to: huge)
        let handle = try FileHandle(forWritingTo: huge)
        let chunk = Data(String(repeating: "12:34:56 INFO synthetic worker completed task; elapsed=12ms\n", count: 4096).utf8)
        while try handle.offset() < 50 * 1024 * 1024 { try handle.write(contentsOf: chunk) }
        try handle.close()
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 960, pixelsHigh: 540, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        NSColor(calibratedRed: 0.12, green: 0.20, blue: 0.34, alpha: 1).setFill(); NSRect(x: 0, y: 0, width: 960, height: 540).fill()
        NSColor(calibratedRed: 0.35, green: 0.69, blue: 0.65, alpha: 1).setFill()
        let hills = NSBezierPath(); hills.move(to: .zero); hills.line(to: NSPoint(x: 260, y: 340)); hills.line(to: NSPoint(x: 550, y: 90)); hills.line(to: NSPoint(x: 800, y: 400)); hills.line(to: NSPoint(x: 960, y: 150)); hills.line(to: NSPoint(x: 960, y: 0)); hills.close(); hills.fill()
        NSColor(calibratedRed: 0.98, green: 0.79, blue: 0.43, alpha: 1).setFill(); NSBezierPath(ovalIn: NSRect(x: 620, y: 350, width: 100, height: 100)).fill()
        NSGraphicsContext.restoreGraphicsState()
        try bitmap.representation(using: .png, properties: [:])!.write(to: picture)
        let document = PDFDocument()
        document.insert(PDFPage(image: NSImage(cgImage: bitmap.cgImage!, size: .zero))!, at: 0)
        try document.dataRepresentation()!.write(to: pdf)
        let store = AirshipStore(env: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_THREAD_MODE": "chat"], runner: ViewerFixtureRunner(), feedsEnabled: false)
        store.inventory = [InventoryHost(id: "fixture", local: true)]
        let unit = Unit(title: "Improve search results and navigation", title_source: "local", name: "viewer-session", runtime: "codex", activity: "working", session_id: "synthetic", dir: root.path)
        store.frames["fixture"] = HostStatus(id: "fixture", units: [unit,
            Unit(title: unit.title, title_source: "manual", name: "duplicate-title", runtime: "claude", activity: "idle", session_id: "synthetic-duplicate"),
            Unit(title: "New conversation", title_source: "local", name: "generic-title", runtime: "codex", activity: "idle", session_id: "synthetic-generic")])
        store.openTerminal("fixture", "viewer-session")
        store.chat.close(); store.connection = .connected; store.feedUp = true; store.lastSeen["fixture"] = Date()
        let viewer = store.viewer
        viewer.activate("fixture|viewer", persistent: false)
        let window = RenderingHarness.window!
        let previousWindow = PreviewWindow.window
        PreviewWindow.window = window
        defer { PreviewWindow.window = previousWindow }
        window.setContentSize(NSSize(width: 1000, height: 700))
        window.contentView = NSHostingView(rootView: FileViewerPane(viewer: viewer).environment(store))
        await RenderingHarness.settle(0.15)
        let footprint = LiveMetrics.footprintMB()
        let shotsOnly = ProcessInfo.processInfo.environment["AIRSHIP_VIEWER_SHOTS_ONLY"] == "1"
        for index in 0..<(shotsOnly ? 0 : 100) {
            viewer.close()
            await RenderingHarness.settle(0.005)
            let fresh = root.appendingPathComponent("paint-\(index).swift")
            try FileManager.default.copyItem(at: code, to: fresh)
            ViewerDrawProbe.latest = nil
            let start = CACurrentMediaTime()
            viewer.open(ViewerLocation(host: "fixture", path: fresh.path, local: true))
            while viewer.loading { await RenderingHarness.settle(0.001) }
            let deadline = CACurrentMediaTime() + 2
            while ViewerDrawProbe.latest == nil, CACurrentMediaTime() < deadline { await RenderingHarness.settle(0.001) }
            let text = RenderingHarness.views(ViewerTextView.self).first
            RenderingHarness.check(text?.string.isEmpty == false && text?.visibleRect.isEmpty == false, "viewer first paint has visible text")
            RenderingHarness.metrics["viewer.first_draw_ms", default: []].append(((ViewerDrawProbe.latest ?? CACurrentMediaTime()) - start) * 1000)
        }
        let sorted = RenderingHarness.metrics["viewer.first_draw_ms", default: []].sorted()
        if !shotsOnly { RenderingHarness.check(sorted[Int(Double(sorted.count) * 0.95)] < 50, "viewer first draw p95 exceeds 50 ms") }
        window.contentView = NSHostingView(rootView: RootView().environment(store))
        window.setContentSize(NSSize(width: 1200, height: 760))
        await RenderingHarness.settle(0.2)
        store.activateViewer(store.terminal!)
        for appearance in ["dark", "light"] {
            while viewer.active != nil { viewer.close() }
            ThemeState.shared.choose("airship-" + appearance)
            await RenderingHarness.settle(0.1)
            try await snapshot(window, to: output.appendingPathComponent("titled-rows-\(appearance).png"))
            window.setContentSize(NSSize(width: 700, height: 620))
            await RenderingHarness.settle(0.1)
            try await snapshot(window, to: output.appendingPathComponent("titled-rows-narrow-\(appearance).png"))
            window.setContentSize(NSSize(width: 1200, height: 760))
            for (name, file) in [("code", code), ("markdown", markdown), ("image", picture), ("pdf", pdf), ("huge", huge)] {
                store.lastSeen["fixture"] = Date()
                store.openViewer(file.path)
                while viewer.loading { await RenderingHarness.settle(0.005) }
                await RenderingHarness.settle(0.1)
                RenderingHarness.check(viewer.page != nil, "viewer \(name) loaded")
                if name == "code" {
                    let session = RenderingHarness.views(NSView.self).first { $0.identifier?.rawValue == "airship-viewer-session" }
                    let file = RenderingHarness.views(NSView.self).first { $0.identifier?.rawValue == "airship-file-viewer" }
                    let left = session?.convert(session?.bounds ?? .zero, to: nil) ?? .zero
                    let right = file?.convert(file?.bounds ?? .zero, to: nil) ?? .zero
                    RenderingHarness.check(!viewer.compact && viewer.sessionVisible && left.width >= 300 && right.width >= 300 && left.maxX <= right.minX + 1, "initial wide surfaces have valid nonoverlapping native frames: compact=\(viewer.compact), session=\(viewer.sessionVisible), left=\(left), right=\(right)")
                }
                try await snapshot(window, to: output.appendingPathComponent("\(name)-\(appearance).png"))
                if !shotsOnly, appearance == "dark", name == "huge" || name == "code", let text = RenderingHarness.views(ViewerTextView.self).first {
                    if name == "code" {
                        store.openViewer(largeSource.path)
                        while viewer.loading { await RenderingHarness.settle(0.005) }
                        await RenderingHarness.settle(0.05)
                    }
                    let probe = ViewerFrames(text: RenderingHarness.views(ViewerTextView.self).first ?? text, name: name)
                    await probe.run()
                }
            }
            store.openViewer(code.path)
            while viewer.loading { await RenderingHarness.settle(0.005) }
            window.setContentSize(NSSize(width: 700, height: 440))
            await RenderingHarness.settle(0.1)
            let text = RenderingHarness.views(ViewerTextView.self).first
            RenderingHarness.check(text?.visibleRect.width ?? 0 >= 300, "narrow viewer readable width")
            RenderingHarness.check(text?.visibleRect.height ?? 0 >= 200, "narrow viewer readable height")
            try await snapshot(window, to: output.appendingPathComponent("narrow-\(appearance).png"))
            ZoomState.shared.set(4)
            viewer.findOpen = true; viewer.query = "let"
            for width in [700.0, 1200.0] {
                window.setContentSize(NSSize(width: width, height: width == 700 ? 440 : 760))
                for inspector in [false, true] {
                    store.explorerOpen = inspector
                    await RenderingHarness.settle(0.8)
                    let text = RenderingHarness.views(ViewerTextView.self).first
                    let frame = text?.visibleRect ?? .zero
                    RenderingHarness.check(frame.width >= 200 && frame.height >= 200, "maximum zoom viewport at \(width), inspector \(inspector): \(frame)")
                    RenderingHarness.metrics["viewer.viewport.\(Int(width)).inspector-\(inspector).width"] = [frame.width]
                    RenderingHarness.metrics["viewer.viewport.\(Int(width)).inspector-\(inspector).height"] = [frame.height]
                    try await snapshot(window, to: output.appendingPathComponent("zoom-\(Int(width))-inspector-\(inspector)-\(appearance).png"))
                }
            }
            window.setContentSize(NSSize(width: 700, height: 440))
            await RenderingHarness.settle(0.8)
            store.openViewer(code.path, pinned: true, focus: true)
            await RenderingHarness.settle(0.2)
            RenderingHarness.check(!store.explorerOpen, "narrow keyboard open dismisses inspector")
            viewer.findOpen = false; viewer.query = ""; viewer.selection = ""
            ZoomState.shared.set(0)
            window.setContentSize(NSSize(width: 1200, height: 760))
            await RenderingHarness.settle(0.2)
            window.setContentSize(NSSize(width: 700, height: 620))
            await RenderingHarness.settle(0.1)
            try await snapshot(window, to: output.appendingPathComponent("titled-rows-narrow-\(appearance).png"))
            window.setContentSize(NSSize(width: 1200, height: 760))
            for (name, file) in [("empty", empty), ("binary", binary), ("missing", missing)] {
                store.openViewer(file.path, focus: true)
                while viewer.loading { await RenderingHarness.settle(0.005) }
                await RenderingHarness.settle(0.1)
                RenderingHarness.check(ViewerCommands.isDescendant(window.firstResponder as? NSView), "\(name) has a native focus destination")
                try await snapshot(window, to: output.appendingPathComponent("\(name)-\(appearance).png"))
            }
            store.inventory = [InventoryHost(id: "fixture", ssh: "synthetic.invalid", local: false)]
            store.openViewer(code.path, focus: true)
            while viewer.loading { await RenderingHarness.settle(0.005) }
            await RenderingHarness.settle(0.1)
            RenderingHarness.check(viewer.page == nil && viewer.active?.location.local == false, "host reconfiguration removes local page")
            try await snapshot(window, to: output.appendingPathComponent("remote-\(appearance).png"))
            store.inventory = [InventoryHost(id: "fixture", local: true)]

        }
        store.openViewer(code.path, pinned: true, focus: true)
        while viewer.loading { await RenderingHarness.settle(0.005) }
        await RenderingHarness.settle(0.1)
        if let text = RenderingHarness.views(ViewerTextView.self).first, let scroll = text.enclosingScrollView {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: 500))
            scroll.reflectScrolledClipView(scroll.contentView)
            viewer.showSession()
            RenderingHarness.check(viewer.active?.scroll == 500, "immediate native scroll and switch keeps anchor")
            await RenderingHarness.settle(0.05)
            viewer.showFiles()
            while viewer.loading { await RenderingHarness.settle(0.005) }
            await RenderingHarness.settle(0.1)
            RenderingHarness.check((RenderingHarness.views(ViewerTextView.self).first?.enclosingScrollView?.contentView.bounds.minY ?? 0) >= 499, "native anchor restored after remount")
        }
        viewer.findOpen = true; viewer.query = "Synthetic workspace"
        await RenderingHarness.settle(0.1)
        RenderingHarness.check(!viewer.selection.isEmpty, "native find selection freezes revision")
        viewer.findOpen = false; viewer.query = ""; viewer.selection = ""
        await RenderingHarness.settle(0.05)
        if let outside = RenderingHarness.views(PromptTextView.self).first {
            RenderingHarness.check(window.makeFirstResponder(outside) && window.firstResponder === outside, "composer accepts native keyboard ownership")
            viewer.focused = true
            RenderingHarness.check(!ViewerCommands.owns(store), "outside native responder overrides remembered viewer ownership")
            store.openViewer(empty.path, focus: false)
            while viewer.loading { await RenderingHarness.settle(0.005) }
            await RenderingHarness.settle(0.1)
            RenderingHarness.check(window.firstResponder === outside, "no-focus preview does not replay historical request")
        } else { RenderingHarness.check(false, "wide session contains a native composer for focus routing") }
        store.openViewer(code.path)
        while viewer.loading { await RenderingHarness.settle(0.005) }
        await RenderingHarness.settle(0.2)

        for width in [440.0, 640.0] {
            for zoom in [1.0, 1.4] {
                RenderingHarness.check(ViewerWorkspaceView<EmptyView>.compact(width: width, zoom: zoom, previous: false), "narrow layout at \(width)/\(zoom)")
            }
        }
        let previous = viewer.page?.revision
        let start = CACurrentMediaTime()
        try Data("let liveReload = true\n".utf8).write(to: code, options: .atomic)
        while viewer.page?.revision == previous, CACurrentMediaTime() - start < 3 { await RenderingHarness.settle(0.002) }
        let reload = (CACurrentMediaTime() - start) * 1000
        RenderingHarness.metrics["viewer.reload_ms"] = [reload]
        RenderingHarness.check(viewer.page?.text.contains("liveReload") == true, "viewer atomic reload")
        RenderingHarness.check(reload < 250, "viewer reload exceeds 250 ms budget")
        RenderingHarness.metrics["viewer.incremental_footprint_mb"] = [LiveMetrics.footprintMB() - footprint]
        RenderingHarness.check(LiveMetrics.footprintMB() - footprint < 192, "viewer memory budget")
        for index in 0..<30 {
            try Data("let streaming = \(index)\n".utf8).write(to: code)
            await RenderingHarness.settle(0.04)
        }
        RenderingHarness.check(viewer.notice.contains("Changing too quickly"), "continuous native writer reaches stable busy state")
        try await snapshot(window, to: output.appendingPathComponent("continuous-writer.png"))
        viewer.refresh()
        while viewer.loading { await RenderingHarness.settle(0.005) }
        await RenderingHarness.settle(0.3)
        let idleCPU = LiveMetrics.cpuSeconds(), idleMemory = LiveMetrics.footprintMB()
        try await Task.sleep(for: .seconds(3))
        RenderingHarness.metrics["viewer.idle_cpu_seconds"] = [LiveMetrics.cpuSeconds() - idleCPU]
        RenderingHarness.metrics["viewer.idle_growth_mb"] = [LiveMetrics.footprintMB() - idleMemory]
        viewer.popoverOpen = true
        await RenderingHarness.settle(0.1)
        RenderingHarness.check(viewer.popoverOpen, "Go opens its native popover")
        if let popup = NSApp.windows.first(where: { candidate in
            candidate !== window && candidate.isVisible && RenderingHarness.views(NSView.self, in: candidate.contentView).contains { $0.identifier?.rawValue == "airship-file-viewer" }
        }), let field = RenderingHarness.views(NSTextField.self, in: popup.contentView).first {
            popup.makeKey(); popup.makeFirstResponder(field); PreviewWindow.window = popup
            RenderingHarness.check(ViewerCommands.owns(store), "Go field editor remains inside viewer command scope")
            RenderingHarness.check(!ShellActions.enabled(.chatSend, store), "Go cannot submit the composer")
            let escape = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: popup.windowNumber, context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: 53)!
            RenderingHarness.check(!ViewerCommands.route(escape, store: store), "native Go popover receives Escape first")
            NSApp.sendEvent(escape)
            await RenderingHarness.settle(0.1)
            RenderingHarness.check(!viewer.popoverOpen && viewer.filesVisible, "Escape dismisses Go without hiding the file")
            PreviewWindow.window = window
        } else { RenderingHarness.check(false, "Go popover has a native field editor") }
        while viewer.active != nil { viewer.close() }
        await RenderingHarness.settle(0.1)
        RenderingHarness.check(window.firstResponder is PromptTextView, "final close restores the native session composer")
        viewer.suspend()
        try await TitleRendering.run(window, output: output)
        print("Viewer screenshots: " + output.path)
    }
    static func snapshot(_ window: NSWindow, to path: URL) async throws {
        if path.lastPathComponent.hasPrefix("pdf-") {
            let available = try await SCShareableContent.currentProcess
            guard let owned = available.windows.first(where: { $0.windowID == CGWindowID(window.windowNumber) }) else { throw CocoaError(.fileReadUnknown) }
            let filter = SCContentFilter(desktopIndependentWindow: owned)
            let configuration = SCStreamConfiguration()
            configuration.width = Int(window.frame.width); configuration.height = Int(window.frame.height)
            configuration.showsCursor = false
            let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: configuration)
            try NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])!.write(to: path)
            return
        }
        let content = window.contentView!
        content.layoutSubtreeIfNeeded(); content.displayIfNeeded()
        let bitmap = content.bitmapImageRepForCachingDisplay(in: content.bounds)!
        content.cacheDisplay(in: content.bounds, to: bitmap)
        try bitmap.representation(using: .png, properties: [:])!.write(to: path)
    }
}

@MainActor private final class ViewerFrames: NSObject {
    let text: ViewerTextView
    let name: String
    var continuation: CheckedContinuation<Void, Never>?
    var link: CADisplayLink?
    var count = 0
    var costs: [Double] = []
    var previous = CACurrentMediaTime()
    var misses = 0
    var maximumOffset: CGFloat = 0
    init(text: ViewerTextView, name: String) { self.text = text; self.name = name }
    func run() async {
        await withCheckedContinuation { continuation in
            self.continuation = continuation
            link = text.displayLink(target: self, selector: #selector(tick(_:)))
            link?.add(to: .main, forMode: .common)
        }
    }
    @objc func tick(_ sender: CADisplayLink) {
        let now = CACurrentMediaTime()
        if count > 0, now - previous > 0.025 { misses += 1 }
        previous = now
        let start = RenderingHarness.threadCPU()
        if let scroll = text.enclosingScrollView {
            let maximum = max(0, text.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: 0, y: min(maximum, CGFloat(count % 90) * 30)))
            scroll.reflectScrolledClipView(scroll.contentView)
            maximumOffset = max(maximumOffset, scroll.contentView.bounds.minY)
            text.window?.contentView?.layoutSubtreeIfNeeded(); text.window?.displayIfNeeded()
        }
        costs.append((RenderingHarness.threadCPU() - start) * 1000)
        count += 1
        if count == 3600 {
            link?.invalidate(); link = nil
            RenderingHarness.metrics["viewer.\(name).frame_main_ms"] = costs
            RenderingHarness.metrics["viewer.\(name).missed_callbacks"] = [Double(misses)]
            RenderingHarness.check(maximumOffset > 100, "viewer scroll must move content")
            let sorted = costs.sorted()
            RenderingHarness.check(sorted[Int(Double(sorted.count) * 0.99)] < 16, "viewer \(name) scroll p99 exceeds 16 ms")
            RenderingHarness.check((costs.max() ?? 0) < 32, "viewer \(name) scroll max exceeds 32 ms")
            continuation?.resume(); continuation = nil
        }
    }
}

@MainActor enum ViewerDrawProbe {
    static var latest: Double?
    static func record(_ text: NSTextView) {
        if latest == nil, !text.string.isEmpty, !text.visibleRect.isEmpty { latest = CACurrentMediaTime() }
    }
}

@MainActor private final class ViewerFixtureRunner: CLIRunner {
    nonisolated let path: String? = nil
    func run(_ args: [String], host: String?, timeout: TimeInterval?) async -> Envelope {
        guard args.first == "transcript" else { return .success() }
        return .success(.object(["session_id": .string("synthetic"), "events": .array([
            .object(["id": .string("request"), "kind": .string("user"), "text": .string("Review the file viewer and check that large files remain responsive.")]),
            .object(["id": .string("reply"), "kind": .string("assistant"), "text": .string("The viewer uses bounded pages and keeps your session available beside the file.\n\nI am checking syntax highlighting, document reloads, and keyboard navigation.")])
        ])]))
    }
    nonisolated func spawnDetached(_ args: [String], host: String?, log: String) -> Envelope { preconditionFailure("Viewer rendering cannot spawn processes") }
}
