import AppKit
import SwiftUI

extension LiveCheck {
    func live(_ host: String) -> Bool {
        guard store.feedUp, let frame = store.frames[host], frame.units != nil, frame.reachable != false, frame.error == nil else { return false }
        return store.lastSeen[host] != nil && store.lastSeen[host] != baseline[host]
    }

    func catalogReady() -> Bool {
        let snapshot = store.launchCatalog.snapshot
        return liveHosts.allSatisfy { host in
            snapshot.host(host)?.agents?.isEmpty == false && snapshot.projects.contains { $0.host == host } && snapshot.accounts[host]?.isEmpty == false
        }
    }

    func launch() async {
        var seen: [String: Double] = [:]
        let hosts = liveHosts
        let expected = hosts.count + (config.dead == nil ? 0 : 1) + 3
        _ = await wait(25, every: 0.005) {
            if seen["window"] == nil, ShellState.shared.mainWindow?.isVisible == true { seen["window"] = sinceLaunch }
            if seen["rows"] == nil, let window = ShellState.shared.mainWindow, (RootView.sidebarTable(in: window.contentView)?.numberOfRows ?? 0) > 0 { seen["rows"] = sinceLaunch }
            for host in hosts where seen["live." + host] == nil && live(host) { seen["live." + host] = sinceLaunch }
            if let dead = config.dead, seen["dead"] == nil, store.frames[dead]?.reachable == false { seen["dead"] = sinceLaunch }
            if seen["catalog"] == nil, catalogReady() { seen["catalog"] = sinceLaunch }
            return seen.count >= expected
        }
        record("launch.window", ok: seen["window"] != nil, ms: seen["window"], budget: 1500, detail: "main window visible, from process start")
        let cached = cachedUnits > 0 || config.priming
        record("launch.cached_rows", ok: seen["rows"] != nil && cached, ms: seen["rows"], budget: 1500,
               detail: "\(cachedUnits) cached units restored before the first frame" + (config.priming ? " (priming run)" : ""))
        for host in hosts {
            record("launch.live." + host, ok: seen["live." + host] != nil, ms: seen["live." + host], budget: host == local ? 2000 : 4000,
                   detail: "\(store.frames[host]?.units?.count ?? 0) live units")
        }
        if let dead = config.dead {
            let others = hosts.compactMap { seen["live." + $0] }.max() ?? .infinity
            record("launch.dead_host", ok: seen["dead"] != nil && others < 6000, ms: seen["dead"], budget: 6000,
                   detail: "\(dead) " + (store.frames[dead]?.error?.code ?? "no error") + "; slowest live host \(Int(others)) ms")
        }
        record("launch.catalog", ok: seen["catalog"] != nil, ms: seen["catalog"], budget: 6000,
               detail: "\(store.launchCatalog.snapshot.hosts.count) hosts, \(store.launchCatalog.snapshot.projects.count) projects")
        let connected = await wait(20) { store.connection == .connected && hosts.allSatisfy { store.canMutate($0) } }
        record("launch.connected", ok: connected != nil, ms: sinceLaunch, budget: 6000, detail: store.connection.rawValue)
        let missing = config.units.filter { unit($0) == nil }.map(\.label)
        record("launch.units", ok: missing.isEmpty, detail: missing.isEmpty ? "\(config.units.count) units listed" : "missing " + missing.joined(separator: ", "))
        await pause(0.4)
        snapshot("main")
    }

    func terminals() async {
        guard let first = pick(local: true, runtime: "claude"), let second = pick(local: true, runtime: "codex") else {
            record("terminal.local.attach", ok: false, detail: "needs a local Claude and a local Codex unit"); return
        }
        var start = now
        select(first, terminal: true)
        let bytes = await firstBytes(first)
        record("terminal.local.attach", ok: bytes != nil, ms: bytes.map { _ in (now - start) * 1000 }, budget: 1500,
               detail: first.label + " · " + String(screen(first).count) + " characters on the Ghostty surface")
        let pane = await paneShown(first)
        record("terminal.local.content", ok: pane.ms != nil, ms: pane.ms.map { _ in (now - start) * 1000 }, budget: 2500,
               detail: pane.ms != nil ? "surface shows the pane (\"" + pane.marker + "\" also in airship peek)" : "surface never showed pane text such as \"" + pane.marker + "\"")
        await clearSelection()
        snapshot("terminal")
        let original = attached(first)
        start = now
        select(second, terminal: true)
        let other = await firstBytes(second)
        record("terminal.switch.away", ok: other != nil, ms: other.map { _ in (now - start) * 1000 }, budget: 1500, detail: second.label)
        start = now
        select(first, terminal: true)
        let back = await wait(5, every: 0.005) { attached(first)?.view.window != nil }
        let text = screen(first).trimmingCharacters(in: .whitespacesAndNewlines)
        let same = original != nil && attached(first) === original && original?.ended == false
        record("terminal.switch.back", ok: back != nil && same && !text.isEmpty, ms: back.map { _ in (now - start) * 1000 }, budget: 150,
               detail: same ? "cached surface reused, no re-attach" : "surface was rebuilt (first attach ended \(original?.ended == true), cached keys \(store.terminals.keys.joined(separator: " ")), reconnects \(store.terminalReconnects.keys.joined(separator: " ")))")
        if let remote = pick(local: false, runtime: "codex") ?? config.units.first(where: { $0.host != local }) {
            start = now
            select(remote, terminal: true)
            let far = await firstBytes(remote, timeout: 30)
            record("terminal.remote.attach", ok: far != nil, ms: far.map { _ in (now - start) * 1000 }, budget: 3000,
                   detail: remote.label + " · first bytes over ssh")
            let pane = await paneShown(remote, timeout: 30)
            record("terminal.remote.content", ok: pane.ms != nil, ms: pane.ms.map { _ in (now - start) * 1000 }, budget: 4000,
                   detail: pane.ms != nil ? "surface shows the remote pane (\"" + pane.marker + "\" also in airship peek)" : "surface never showed pane text such as \"" + pane.marker + "\": " + String(screen(remote).suffix(120)))
        }
    }

    func chats() async {
        for unit in config.units {
            let runtime = self.unit(unit)?.runtime ?? ""
            let start = now
            select(unit, terminal: false)
            let loaded = await chatLoaded(unit)
            let elapsed = (now - start) * 1000
            let shown = store.chat.history.items.map(\.event)
            let expected = Array(await transcript(unit).suffix(ChatHistory.limit))
            var problems: [String] = []
            if loaded == nil { problems.append("did not load: " + (store.chat.failure?.error?.message ?? store.chat.unavailable ?? "timeout")) }
            if shown.map(\.id) != expected.map(\.id) { problems.append("row ids differ (\(shown.count) shown, \(expected.count) from the CLI)") }
            if shown.map(\.kind) != expected.map(\.kind) { problems.append("row kinds differ") }
            if shown.map({ $0.tool?.title }) != expected.map({ $0.tool?.title }) { problems.append("tool titles differ") }
            let tools = shown.filter { $0.kind == "tool" }
            let untitled = tools.filter { ["", "exec", "shell", "tool"].contains(($0.tool?.title ?? "").lowercased()) }
            if !untitled.isEmpty { problems.append("\(untitled.count) tool rows without a real title") }
            if !shown.contains(where: { $0.kind == "user" }) || !shown.contains(where: { $0.kind == "assistant" }) { problems.append("no user or assistant rows") }
            let kinds = Dictionary(grouping: shown, by: { $0.kind ?? "?" }).map { "\($0.key) \($0.value.count)" }.sorted().joined(separator: ", ")
            let sample = tools.last?.tool?.title.map { " · last tool \"" + String($0.prefix(48)) + "\"" } ?? ""
            record("chat.rows." + unit.label, ok: problems.isEmpty, ms: elapsed, budget: unit.host == local ? 1500 : 3000,
                   detail: problems.isEmpty ? runtime + " · " + kinds + sample : problems.joined(separator: "; "))
            await pause(0.3)
            snapshot("chat-" + unit.host + "-" + runtime)
        }
    }

    func compose(_ text: String, on unit: LiveUnit, expecting reply: String, name: String, replyTimeout: Double = 150) async -> Bool {
        guard let target = store.terminal, target.id == unit.id else { record(name + ".accepted", ok: false, detail: "thread is not selected"); return false }
        store.chat.draft = text
        guard await wait(10, { store.chat.canSubmit(target, store: store) }) != nil else {
            record(name + ".accepted", ok: false, detail: "composer refused: canCompose \(store.canCompose(target)) canSend \(store.canSend(target)) sending \(store.chat.sending) uncertain \(store.chat.sendUncertain)")
            store.chat.draft = ""
            return false
        }
        let start = now
        let prior = store.chat.inputs.count
        store.chat.send(target, store: store)
        let accepted = await wait(30) {
            if store.chat.sendFailure != nil { return true }
            guard store.chat.inputs.count > prior || store.chat.draft.isEmpty, let input = store.chat.inputs.last else { return false }
            return [.accepted, .queued, .attempted, .delivered].contains(input.phase)
        }
        let failure = store.chat.sendFailure?.error?.message
        record(name + ".accepted", ok: accepted != nil && failure == nil, ms: accepted, budget: unit.host == local ? 2500 : 4000,
               detail: failure ?? unit.label + " · " + (store.chat.inputs.last?.phase.rawValue ?? "no input"))
        guard accepted != nil, failure == nil else { return false }
        let answered = await wait(replyTimeout, every: 0.05) { assistantSaid(reply) }
        record(name + ".reply", ok: answered != nil, ms: answered.map { _ in (now - start) * 1000 }, budget: 60000,
               detail: answered == nil ? "no assistant row containing " + reply + " (" + String(store.chat.history.items.count) + " rows, ended \(store.chat.ended))" : "assistant row arrived through the follower")
        return answered != nil
    }

    func sends() async {
        if let unit = pick(local: true, runtime: "codex") {
            select(unit, terminal: false)
            _ = await chatLoaded(unit)
            let word = "LIVE" + token
            let before = store.chat.history.items.count
            if await compose("Run the shell command: echo \(word)-$((6*7)) and then reply with its output only.", on: unit, expecting: word + "-42", name: "send.local") {
                let tools = store.chat.history.items.dropFirst(before).filter { $0.event.kind == "tool" }
                let titled = tools.contains { ($0.event.tool?.title ?? "").contains("echo") }
                record("send.local.tool_row", ok: titled, detail: tools.last?.event.tool?.title.map { "tool row \"" + String($0.prefix(60)) + "\"" } ?? "no tool row for the command")
                await pause(0.3)
                snapshot("chat-after-send")
            }
        } else { record("send.local.accepted", ok: false, detail: "no local Codex unit") }
        if let unit = pick(local: false, runtime: "claude") {
            select(unit, terminal: false)
            _ = await chatLoaded(unit)
            let word = "FAR" + token
            _ = await compose("Reply with exactly: " + word, on: unit, expecting: word, name: "send.remote")
        } else { record("send.remote.accepted", ok: false, detail: "no remote Claude unit") }
    }
}
