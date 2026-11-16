import Foundation

extension NativeChecks {
    struct PreviewResult {
        var trace: [String: Any]
        var log: String
        var calls: [[String]] { trace["mockCalls"] as? [[String]] ?? [] }
        func actions(_ names: Set<String>) -> [[String]] { calls.filter { names.contains($0.first ?? "") } }
        func value(_ key: String) -> String { trace[key] as? String ?? "" }
        func flag(_ key: String) -> Bool { trace[key] as? Bool ?? false }
        func count(_ key: String) -> Int { trace[key] as? Int ?? 0 }
    }

    func preview(_ screen: String, _ keys: String = "", zoom: Int = 0, extra: [String: String] = [:]) throws -> PreviewResult {
        guard let binary = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_BINARY"], FileManager.default.isExecutableFile(atPath: binary) else {
            throw CheckFailure(description: "PENDING: set AIRSHIP_PREVIEW_BINARY to the built app")
        }
        let home = work.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: true)
        let snapshot = home.appendingPathComponent("preview.png")
        let environment = ["HOME": home.path, "CFFIXED_USER_HOME": home.path, "AIRSHIP_HOME": home.appendingPathComponent("airship").path,
                           "AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_PREVIEW_SCREEN": screen, "AIRSHIP_SIZE": "small",
                           "AIRSHIP_KEYS": keys, "AIRSHIP_PREVIEW_TRACE": "1", "AIRSHIP_PREVIEW_ZOOM": String(zoom),
                           "AIRSHIP_DEBUG_KEYS": "1", "AIRSHIP_SNAPSHOT_DELAY": "6", "AIRSHIP_APPEARANCE": "dark",
                           "AIRSHIP_SNAPSHOT": snapshot.path].merging(extra) { _, value in value }
        let result = try run([binary], environment: environment, timeout: 45)
        let data = try Data(contentsOf: snapshot.deletingPathExtension().appendingPathExtension("json"))
        guard let trace = try JSONSerialization.jsonObject(with: data) as? [String: Any] else { throw CheckFailure(description: "Missing preview trace") }
        return PreviewResult(trace: trace, log: result.err)
    }

    func equal<T: Equatable>(_ actual: T, _ expected: T, _ message: String) throws {
        try require(actual == expected, message + ": received \(actual), expected \(expected)")
    }

    func option(_ args: [String], _ name: String) -> String? {
        guard let index = args.firstIndex(of: name), args.indices.contains(index + 1) else { return nil }
        return args[index + 1]
    }

    func matches(_ pattern: String, in source: String) throws -> [String] {
        let regex = try NSRegularExpression(pattern: pattern)
        return regex.matches(in: source, range: NSRange(source.startIndex..., in: source)).compactMap {
            Range($0.range(at: 1), in: source).map { String(source[$0]) }
        }
    }

    func previews() throws {
        try menu()
        try zoomPreviews()
        try conversationPreviews()
        try setupPreviews()
        try tourPreviews()
        print("Native menu, keyboard, setup, tour and conversation preview checks passed")
    }

    func reliabilityPreviews() throws {
        let fixture = work.appendingPathComponent("reliability-transcript-" + work.pathExtension)
        try run(["swiftc", "-parse-as-library", app.appendingPathComponent("Tests/ReliabilityTranscriptFixture.swift").path, "-o", fixture.path], timeout: 120)
        for size in ["small", "large"] {
            for contrast in ["normal", "high"] {
                for outcome in ["reply", "failure", "retry"] {
                    let transcriptTrace = work.appendingPathComponent(UUID().uuidString + ".transcript")
                    try FileManager.default.createDirectory(at: transcriptTrace, withIntermediateDirectories: true)
                    let result = try preview("session-reliability-" + outcome, extra: ["AIRSHIP_SIZE": size,
                        "AIRSHIP_PREVIEW_CONTRAST": contrast, "AIRSHIP_RELIABILITY_CLI": fixture.path,
                        "AIRSHIP_RELIABILITY_ROOT": work.path,
                        "AIRSHIP_RELIABILITY_TRACE_DIR": transcriptTrace.path,
                        "AIRSHIP_RELIABILITY_REPLY": work.appendingPathComponent(UUID().uuidString + ".reply").path])
                    let stages = result.trace["reliabilityStages"] as? [[String: Any]] ?? []
                    let label = outcome + " " + size + " " + contrast
                    try equal(result.actions(["start"]).count, outcome == "retry" ? 2 : 1, label + " start attempts")
                    try equal(result.actions(["send"]).count, 0, label + " first message travels with start")
                    try equal(result.actions(["wait"]).count, 0, label + " readiness belongs to queued input")
                    try equal(stages.first?["shownKey"] as? String, "draft", label + " New selects draft")
                    try equal(stages.first?["pendingText"] as? String, "Keep this exact first message.", label + " initial text")
                    try equal(stages.first?["startCount"] as? Int, 0, label + " New never starts")
                    try equal(stages.first?["sendCount"] as? Int, 0, label + " New never sends")
                    if outcome == "failure" || outcome == "retry" {
                        let failure = stages.first { $0["stage"] as? String == "failure" }
                        try equal(failure?["shownKey"] as? String, "draft", label + " failed selection")
                        try equal(failure?["pendingText"] as? String, "Keep this exact first message.", label + " retained text")
                        try equal(failure?["failure"] as? String, "no_capacity", label + " visible cause")
                    }
                    if outcome == "failure" {
                        try equal(result.value("shownKey"), "draft", label + " final draft selection")
                        try equal(result.value("launchFailure"), "no_capacity", label + " inline failure")
                        try equal(result.value("pendingText"), "Keep this exact first message.", label + " final text")
                        try equal((result.trace["transcriptInvocations"] as? [[String]] ?? []).count, 0, label + " failed launch starts no follower")
                    } else {
                        let send = result.actions(["start"]).last ?? []
                        try equal(option(send, "--prompt"), "Keep this exact first message.", label + " exact sent text")
                        try equal(option(send, "--host"), "box-b", label + " selected remote host")
                        try require(send.contains("--request-id"), label + " idempotent request")
                        try equal(result.value("shownKey"), "unit:box-b:fresh-session", label + " selected launched unit")
                        for stage in stages where ["launched", "frame-without-unit", "frame-recovered", "reply"].contains(stage["stage"] as? String ?? "") {
                            try equal(stage["shownKey"] as? String, "unit:box-b:fresh-session", label + " detail selection remains stable")
                        }
                        let omitted = stages.first { $0["stage"] as? String == "frame-without-unit" }
                        try equal(omitted?["canCompose"] as? Bool, true, label + " omitted row preserves draft editing")
                        try equal(omitted?["canSend"] as? Bool, false, label + " omitted row fences sends")
                        try equal(omitted?["composerVisible"] as? Bool, true, label + " omitted row preserves composer")
                        try equal(result.trace["replyTexts"] as? [String], ["Synthetic reply preserved."], label + " first reply")
                        try equal(result.value("chatFailure"), "", label + " transcript success")
                        try equal(result.value("draft"), "", label + " submitted text clears")
                        let followers = result.trace["transcriptInvocations"] as? [[String]] ?? []
                        try equal(followers.filter { !$0.contains("--follow") }.count, 1, label + " one initial transcript tail")
                        try equal(followers.filter { $0.contains("--follow") }.count, 1, label + " one transcript follower")
                    }
                    let views = result.trace["views"] as? [[String: Any]] ?? []
                    let composers = views.filter { ($0["type"] as? String ?? "").contains("PromptTextView") }
                    try require(!composers.isEmpty, label + " composer exists")
                    let height = size == "small" ? 540.0 : 1000.0
                    for composer in composers {
                        let y = composer["y"] as? Double ?? -1, h = composer["height"] as? Double ?? 0
                        try require(y >= -1 && h > 0 && y + h <= height + 1, label + " composer stays inside viewport")
                    }
                    try require(result.actions(["stop", "restart", "answer", "attach"]).isEmpty, label + " no unrelated mutation")
                    print("Session reliability preview passed: " + label)
                }
            }
        }
    }

    func menu() throws {
        guard let binary = ProcessInfo.processInfo.environment["AIRSHIP_PREVIEW_BINARY"] else { throw CheckFailure(description: "PENDING: preview binary unavailable") }
        let result = try run([binary], environment: ["AIRSHIP_MOCK": "1", "AIRSHIP_PREVIEW": "1", "AIRSHIP_DUMP_MENU": "1"], timeout: 60)
        let lines = result.out.split(separator: "\n").map(String.init)
        try require(!lines.contains { $0.hasPrefix("DUPLICATE") }, "Duplicate menu equivalents")
        var keyed: [String: String] = [:]
        for line in lines {
            let fields = line.split(separator: "\t", omittingEmptySubsequences: false)
            if fields.count >= 2 { keyed[String(fields[0])] = String(fields[1]) }
        }
        let expected = ["Edit › Copy Command": "⇧⌘C", "Needs You › Next": "⌥⌘J", "Go › Find…": "⌘F", "Edit › Find Next": "⌘G",
                        "Edit › Find Previous": "⇧⌘G", "Edit › Search Conversations…": "⇧⌘F", "Unit › Details": "⌘I", "Unit › Open Terminal": "⌘O",
                        "Unit › Stop": "⌃⌘.", "Help › Take the Tour": "⌘T", "View › Appearance › Dark": "⌃⌘3", "View › Zoom In": "⌘=",
                        "View › Zoom Out": "⌘-", "View › Actual Size": "⌘0", "Go › Focus Composer": "⇧⌘L", "View › Switch Chat / Terminal": "⇧⌘J",
                        "Go › Jump to Latest": "⌥⇧⌘↓", "Go › Earlier History": "⌥⇧⌘↑", "View › Expand / Collapse Tool": "⌃⌘L",
                        "Edit › Copy Last Reply": "⌃⇧⌘C", "Go › Next Session Chip": "⇧⌘]", "Go › Previous Session Chip": "⇧⌘["]
        for (title, key) in expected { try equal(keyed[title], key, title) }
        try equal(keyed["View › Show Terminal"] ?? keyed["View › Hide Terminal"], "⌃⌘T", "Terminal toggle")
        for forbidden in ["⌥⌘C", "⌥⌘T", "⌘J", "⌘."] { try require(!keyed.values.contains(forbidden), "Reserved menu equivalent " + forbidden) }
    }

    func zoomPreviews() throws {
        let rows: [(String, String, [String])] = [
            ("chat-working", "cmd+shift+l,cmd+=,cmd+shift+=,cmd+=,cmd+=,cmd+-,cmd+0", ["1","2","3","4","3","0"]),
            ("chat-browsing", "cmd+shift+l,cmd+=,cmd+=,cmd+=,cmd+=", ["1","2","3","4"]),
            ("chat-terminal", "cmd+opt+right,cmd+=,cmd+shift+=,cmd+-,cmd+0", ["1","2","1","0"]),
            ("shortcuts", "cmd+=,cmd+shift+=,cmd+-,cmd+0", ["1","2","1","0"])]
        for (screen, keys, levels) in rows {
            let result = try preview(screen, keys)
            try equal(matches(#"Airship keys: zoom level (-?\d+)"#, in: result.log), levels, screen + " zoom")
            if screen == "chat-terminal" {
                try require(result.log.contains("terminal=1"), "Terminal focus")
                try equal(matches(#"Airship keys: terminal font ([\d.]+)"#, in: result.log), ["13.2", "14.4", "13.2", "12.0"], "Terminal font")
                try require(!result.log.lowercased().contains("configuration rejected"), "Terminal configuration")
            }
            if screen == "chat-working" { try require(result.log.contains("field=1"), "Composer focus") }
            if ["chat-working", "chat-browsing"].contains(screen) {
                let visible = try matches(#"Airship keys: chat visible (\d+)"#, in: result.log).last.flatMap(Int.init) ?? 0
                try require(visible > 0, "Zoom left history blank")
            }
        }
        for screen in ["chat-find-zero", "chat-find-many", "chat-find-earlier"] {
            for zoom in [-2, 4] {
                let result = try preview(screen, zoom: zoom)
                let visible = try matches(#"Airship keys: chat visible (\d+)"#, in: result.log).last.flatMap(Int.init) ?? 0
                try require(visible > 0, "Find preview history invisible")
            }
        }
    }

    func conversationPreviews() throws {
        for (keys, opens) in [("cmd+2,cmd+opt+left,space", true), ("cmd+2,cmd+opt+left,cmd+i", true), ("cmd+2,cmd+f,cmd+i", false)] {
            let result = try preview("main-selected", keys)
            let selected = try matches(#"Airship keys: code .* row=(unit:\S+) responder="#, in: result.log).last
            try require(selected != nil, "Details command has a selected unit")
            try equal(result.value("shownKey"), selected ?? "", "Details retains the selected conversation")
            let opened = try matches(#"Airship keys: details (\S+) open"#, in: result.log)
            try equal(opened, opens ? [selected ?? ""] : [], "Details opens exactly once for the selected row")
            if !opens { try require(result.log.contains("field=1"), "Filter focus") }
        }
        for (screen, keys, command, flag, value) in [("main", "1", "answer", "--text", "Ship it on"), ("search", "1", "dialog", "--choose", "1"), ("search", "cmd+return", "dialog", "--choose", "1")] {
            let result = try preview(screen, keys), calls = result.actions(["answer", "dialog"])
            try equal(calls.count, 1, "Answer count")
            try equal(calls.first?.first, command, "Answer command")
            try equal(option(calls.first ?? [], flag), value, "Answer value")
        }
        let failure = try preview("session-failure")
        let views = failure.trace["views"] as? [[String: Any]] ?? []
        let lists = views.filter { $0["type"] as? String == "SwiftUIOutlineListView" }
        let cells = views.filter { $0["type"] as? String == "cell-0" }
        try require(!lists.isEmpty && !cells.isEmpty, "Native sidebar missing")
        try require((lists.first?["y"] as? Double ?? -100) >= -1, "Sidebar outside viewport")
        try require((cells.first?["y"] as? Double ?? -1) >= 0, "First row outside viewport")
        try require((cells.first?["y"] as? Double ?? 1000) + (cells.first?["height"] as? Double ?? 1000) < 540, "First row clipped")
        try require(failure.actions(["start", "stop", "send"]).isEmpty, "Failure preview mutation")

        let scalarCases: [(String, String, [String: String], [String: Bool], [String: Int])] = [
            ("chat-long", "cmd+opt+left,cmd+f,t:build,cmd+f", ["filterText":""], ["findOpen":false], [:]),
            ("chat-long", "cmd+f,t:retry,cmd+g", ["findQuery":"retry"], ["findOpen":true], ["findSelected":1]),
            ("chat-terminal", "cmd+f,cmd+g,cmd+shift+g", [:], ["terminalMode":true,"findOpen":false,"historySearchOpen":false], [:]),
            ("chat-find-many", "cmd+shift+l,cmd+g", [:], [:], ["findSelected":0]),
            ("chat-terminal", "cmd+shift+l,t:Draft", ["chatDraft":"Draft"], ["terminalMode":false], [:]),
            ("chat-dialog", "cmd+shift+l,1,2", ["chatDraft":"12"], [:], [:]),
            ("chat-long", "cmd+shift+l,t:Draft,cmd+opt+shift+up", ["chatDraft":"Draft"], ["chatBrowsing":true], [:]),
            ("chat-terminal", "cmd+ctrl+l,cmd+opt+shift+up,cmd+ctrl+.", ["selectedTool":""], ["terminalMode":true], [:]),
            ("chat-long", "cmd+shift+l,cmd+opt+down,cmd+opt+up", ["terminal":"build-auth"], [:], [:]),
            ("chat-long", "cmd+shift+j,cmd+shift+j", ["terminal":"build-auth"], ["terminalMode":false], [:]),
            ("chat-draft-a", "", ["terminal":"planner","chatDraft":"/review-changes docs/","slashDismissed":"/review-changes docs/"], [:], [:]),
            ("chat-draft-b", "", ["terminal":"build-auth","chatDraft":"Check the retry tests before changing the implementation."], [:], [:]),
            ("chat-slash-filtered", "cmd+shift+l,return", ["chatDraft":"/review-changes "], [:], [:]),
            ("chat-slash-long", "cmd+shift+l,down,tab", ["chatDraft":"/model "], ["terminalMode":false], [:]),
            ("chat-slash-long", "cmd+shift+l,esc", ["chatDraft":"/","slashDismissed":"/"], [:], [:]),
            ("chat-find-context", "ctrl+shift+cmd+.,cmd+return", ["chatDraft":"Keep the live conversation draft.","terminal":"build-auth","findQuery":"retry","contextSession":"synthetic-session","historyEvent":"event-115","contextAnchor":""], ["findOpen":true,"terminalMode":false], [:])]
        for (screen, keys, strings, flags, numbers) in scalarCases {
            let result = try preview(screen, keys)
            for (key, value) in strings { try equal(result.value(key), value, screen + " " + key) }
            for (key, value) in flags { try equal(result.flag(key), value, screen + " " + key) }
            for (key, value) in numbers { try equal(result.count(key), value, screen + " " + key) }
            try require(result.actions(["search", "start", "stop", "send", "interrupt", "queue", "attach", "unit-commands"]).isEmpty, screen + " unexpected action")
            if screen == "chat-long", keys.contains("--before") || keys.contains("cmd+opt+shift+up") { try equal(result.calls.filter { $0.first == "transcript" && $0.contains("--before") }.count, 1, "History page") }
            if screen == "chat-long", keys.contains("t:retry") { try require(result.count("findCount") > 1, "Loaded find matches") }
            if screen == "chat-dialog" { try require(!result.calls.contains { $0.first == "dialog" && $0.contains("--choose") }, "Composer digits answered dialog") }
            if screen == "chat-terminal", keys.contains("cmd+ctrl+l") { try require(!result.calls.contains { $0.contains("--before") }, "Terminal history shortcut leaked") }
            if screen == "chat-find-context" {
                let reads = result.actions(["transcript"])
                try require(!reads.isEmpty && reads.allSatisfy { option($0, "--session") == "synthetic-session" && option($0, "--around") == "event-115" && !$0.contains("--follow") }, "History retains its read-only anchored transcript")
            }
        }
        let tool = try preview("chat-long", "cmd+ctrl+l")
        try require(!tool.value("selectedTool").isEmpty && tool.actions(["send", "stop", "start"]).isEmpty, "Loaded tool shortcut")
        for screen in ["chat-interrupt-working", "chat-interrupt-failed"] {
            let result = try preview(screen, "cmd+shift+l,t:Keep this draft,ctrl+shift+cmd+.")
            let actions = result.actions(["interrupt"])
            try equal(actions.count, 1, "Interrupt count")
            try equal(actions.first?.dropFirst().first, "planner", "Interrupt target")
            try equal(option(actions.first ?? [], "--host"), "studio", "Interrupt host")
            try equal(result.value("chatDraft"), "Keep this draft", "Interrupt draft")
            try require(!result.flag("terminalMode") && result.actions(["send"]).isEmpty, "Interrupt routing")
        }
        for (screen, keys, text, flag) in [("chat-long", "cmd+shift+l,t:Draft,cmd+return", "Draft", "--queue"), ("chat-queue-3", "cmd+shift+l,return", "Then review the remaining changes.", "--queue"), ("chat-slash-terminal", "cmd+shift+l,return,return", "/model ", "--draft")] {
            let result = try preview(screen, keys), calls = result.actions(["send"])
            try equal(calls.count, 1, "Send count")
            try equal(option(calls.first ?? [], "--text"), text, "Send exact text")
            try require(calls.first?.contains(flag) == true, "Send gate")
            if flag == "--draft" { try require(result.flag("terminalMode"), "Terminal slash routing") }
            else { try equal(result.value("chatDraft"), "", "Cleared submitted draft") }
        }
        for (keys, expected) in [("cmd+shift+l,t:Draft,cmd+ctrl+.,esc", ["stop"]), ("cmd+shift+l,t:Draft,cmd+ctrl+.,cmd+z", ["stop","restart"]), ("cmd+shift+l,t:Draft,cmd+ctrl+.,esc,cmd+z", ["stop"])] {
            let result = try preview("chat-long", keys), actions = result.actions(["stop", "restart"])
            try equal(result.value("chatDraft"), "Draft", "Stop draft")
            try equal(actions.compactMap(\.first), expected, "Stop and undo")
            if actions.count == 2 {
                try equal(actions[0].dropFirst().first, actions[1].dropFirst().first, "Undo target")
                try equal(option(actions[0], "--host"), option(actions[1], "--host"), "Undo host")
            }
        }
        let palette = try preview("palette-stop", "return")
        try equal(palette.actions(["stop"]).count, 1, "Palette stop")
        try require(!palette.flag("paletteOpen"), "Palette closes")
        let close = try preview("chat-long", "cmd+delete,cmd+z")
        let actions = close.calls.filter { $0.first == "close" || Array($0.prefix(2)) == ["history", "resume"] }
        try equal(actions.compactMap(\.first), ["close","history"], "Close and undo")
        try equal(Array((actions.last ?? []).dropFirst().prefix(2)), ["resume","h-abcdef123456"], "Archive resume")
        let editing = try preview("chat-long", "cmd+shift+l,t:Draft,cmd+delete")
        try require(editing.actions(["close"]).isEmpty, "Close yielded to editing")
        let chips = try preview("session-fresh", "cmd+shift+],cmd+shift+],cmd+shift+[")
        try equal(matches(#"Airship keys: session chip ([^\s]+)"#, in: chips.log), ["where","agent","where"], "Chip focus order")
        try require(chips.actions(["start","stop","send"]).isEmpty, "Chip navigation mutated")
    }

    func setupPreviews() throws {
        for (screen, keys, expected) in [
            ("add-host", "cmd+return", ["host","setup-prompt","--runtime","claude","--json"]),
            ("add-host-codex", "cmd+return", ["host","setup-prompt","--runtime","codex","--json","--","box-b"]),
            ("add-host-manual", "cmd+return", []),
            ("add-host-health", "cmd+r", ["host","check","box-b","--json"])] {
            let result = try preview(screen, keys)
            try require(result.actions(["start","stop","ssh"]).isEmpty && !result.calls.contains { [ ["host","add"], ["host","deploy"], ["host","approve"] ].contains(Array($0.prefix(2))) }, "Mock setup mutation")
            if !expected.isEmpty { try require(result.calls.contains(expected), "Missing setup read") }
            else { try require(!result.calls.contains { Array($0.prefix(2)) == ["host","setup-prompt"] }, "Manual setup read") }
        }
    }

    func tourPreviews() throws {
        for (screen, keys, step, palette) in [
            ("main","cmd+t",0,false), ("main","cmd+t,return,return",2,true), ("main","cmd+t,return,return,left",1,false),
            ("main","cmd+t,return,return,esc",-1,false), ("main","cmd+k,t:tour,return",0,false),
            ("main","cmd+t,return,return,return,return,return",5,false),
            ("main","cmd+t,return,return,return,return,return,left",4,false),
            ("main","cmd+t,return,return,return,return,return,return",-1,false),
            ("terminal","cmd+t,return,return,return",3,false)] {
            let result = try preview(screen, keys, extra: ["AIRSHIP_PREVIEW_CONTRAST":"high"])
            try equal(result.count("tourStep"), step, "Tour step")
            try equal(result.flag("paletteOpen"), palette, "Tour palette")
            try require(result.actions(["tour","start","lane","attach","answer","send"]).isEmpty, "Tour mutation")
            if step == 5 { try equal(result.value("settingsTab"), "Appearance", "Tour appearance") }
            if screen == "terminal" { try equal(result.value("terminal"), "planner", "Tour preserves terminal") }
        }
    }
}
