import AppKit
import SwiftUI
import GhosttyTerminal

extension LiveCheck {
    func makeFile(_ word: String) -> URL? {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("airship-live-" + token, isDirectory: true)
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let url = directory.appendingPathComponent("drop-" + word.lowercased() + ".txt")
        do { try Data((word + "\n").utf8).write(to: url, options: .atomic); return url } catch { return nil }
    }

    func drop(_ url: URL) -> Bool {
        let board = NSPasteboard(name: NSPasteboard.Name("party.airship.live-check." + UUID().uuidString))
        board.clearContents()
        board.writeObjects([url as NSURL])
        defer { board.releaseGlobally() }
        guard store.fileDrops.entered(board) == .copy else { return false }
        return store.fileDrops.perform(board)
    }

    func drops() async {
        if let unit = pick(local: true, runtime: "claude") { await terminalDrop(unit, name: "drop.terminal.local") }
        if let unit = pick(local: false, runtime: "codex") { await terminalDrop(unit, name: "drop.terminal.remote") }
        if let unit = pick(local: true, runtime: "codex") { await chatDrop(unit, name: "drop.chat.local") }
        if let unit = pick(local: false, runtime: "claude") { await chatDrop(unit, name: "drop.chat.remote") }
    }

    private func terminalDrop(_ unit: LiveUnit, name: String) async {
        let word = "PASTE" + token + (unit.host == local ? "L" : "R")
        guard let file = makeFile(word) else { record(name, ok: false, detail: "could not write the test file"); return }
        select(unit, terminal: true)
        guard await firstBytes(unit) != nil else { record(name, ok: false, detail: "terminal did not attach"); return }
        guard let before = await transcript(unit, tail: 20) else { return }
        let start = now
        guard drop(file) else { record(name, ok: false, detail: "drop was refused by the forwarder"); return }
        let leaf = file.lastPathComponent
        let shown = await wait(40, every: 0.1) { screen(unit).contains(leaf) }
        let elapsed = (now - start) * 1000
        await pause(2)
        let lines = await peek(unit)
        let row = lines.last { $0.contains(leaf) } ?? ""
        let after = await transcript(unit, tail: 20)
        let activity = self.unit(unit)?.activity ?? "?"
        var problems: [String] = []
        if shown == nil { problems.append("path never reached the Ghostty surface") }
        if row.isEmpty { problems.append("path is not in the pane") }
        if let after {
            func lastUser(_ events: [TranscriptEvent]) -> String? { events.last { $0.kind == "user" }?.id }
            if lastUser(after) != lastUser(before) || activity == "working" { problems.append("the drop was submitted (activity \(activity))") }
        } else {
            problems.append("could not verify whether the drop was submitted")
        }
        if unit.host != local, row.contains(file.deletingLastPathComponent().path) { problems.append("the local path was pasted on a remote thread") }
        if let transfer = store.fileTransfers[unit.id], transfer.failed { problems.append(transfer.message) }
        record(name, ok: problems.isEmpty, ms: elapsed, budget: unit.host == local ? 1500 : 6000,
               detail: problems.isEmpty ? "pasted, not submitted: " + row.trimmingCharacters(in: .whitespaces).suffix(90) : problems.joined(separator: "; "))
        _ = attached(unit)?.view.sendKey(.u, modifiers: .ctrl)
        var cleared = await wait(4, every: 0.2) { !screen(unit).contains(leaf) }
        if cleared == nil {
            for _ in 0..<(row.count + 8) { _ = attached(unit)?.view.sendKey(.backspace) }
            cleared = await wait(6, every: 0.2) { !screen(unit).contains(leaf) }
        }
        record(name + ".cleanup", ok: cleared != nil, detail: cleared != nil ? "typed path removed with terminal keys" : "typed path is still in the input line")
    }

    private func chatDrop(_ unit: LiveUnit, name: String) async {
        let word = "CHIP" + token + (unit.host == local ? "L" : "R")
        guard let file = makeFile(word) else { record(name, ok: false, detail: "could not write the test file"); return }
        select(unit, terminal: false)
        guard await chatLoaded(unit) != nil else { record(name + ".chip", ok: false, detail: "chat did not load"); return }
        let start = now
        let accepted = drop(file)
        let chip = await wait(5) { store.chat.draftAttachments.contains { $0.name == file.lastPathComponent } }
        record(name + ".chip", ok: accepted && chip != nil, ms: chip.map { _ in (now - start) * 1000 }, budget: 300,
               detail: accepted ? "\(store.chat.draftAttachments.count) attachment chip" : "drop was refused by the forwarder")
        guard chip != nil else { return }
        await pause(0.3)
        snapshot("chat-attachment-" + unit.host)
        _ = await compose("Reply with exactly the one word written in the attached file.", on: unit, expecting: word, name: name)
    }

    func sessions() async {
        ShellState.shared.activate(RowID.page(.needsYou).key, store)
        var start = now
        ShellActions.perform(.new, store)
        let opened = (now - start) * 1000
        guard let draft = store.pendingSession else { record("new.open", ok: false, detail: "no draft"); return }
        let snapshot = store.launchCatalog.snapshot
        let populated = liveHosts.filter { snapshot.host($0)?.agents?.isEmpty == false && snapshot.accounts[$0]?.isEmpty == false }
        record("new.open", ok: !draft.target.host.isEmpty && !draft.target.runtime.isEmpty && populated.count == liveHosts.count, ms: opened, budget: 50,
               detail: "defaults \(draft.target.runtime) on \(draft.target.host) in \(ProjectPath.abbreviated(draft.target.cwd)); catalog ready for \(populated.joined(separator: ", "))")
        await pause(0.5)
        self.snapshot("new")
        start = now
        let hits = store.projectIndex.search(config.query, current: draft.target.host)
        let search = (now - start) * 1000
        let found = liveHosts.filter { host in hits.prefix(8).contains { $0.host == host } }
        record("new.finder", ok: found.count == liveHosts.count, ms: search, budget: 30,
               detail: "\"\(config.query)\" → " + hits.prefix(4).map { ($0.host ?? "") + ":" + ProjectPath.abbreviated($0.path ?? "") }.joined(separator: ", "))
        NotificationCenter.default.post(name: .airshipSessionChip, object: ComposerChipKey.place.rawValue)
        await pause(0.8)
        self.snapshot("new-finder")
        NotificationCenter.default.post(name: .airshipSessionChip, object: ComposerChipKey.place.rawValue)
        await pause(0.4)
        for session in config.sessions { await launchSession(session) }
    }

    private func launchSession(_ session: LiveSession) async {
        let name = "new." + session.host + "." + session.runtime
        if store.pendingSession == nil || store.pendingSession?.opened != nil { ShellActions.perform(.new, store) }
        guard let draft = store.pendingSession else { record(name + ".start", ok: false, detail: "no draft"); return }
        let parent = (session.cwd as NSString).deletingLastPathComponent
        let completion = FolderCompletion()
        var begun = now
        completion.load(host: session.host, directory: parent, runner: store.cli)
        let listed = await wait(15) { completion.entries(host: session.host, query: parent + "/").page != nil || completion.entries(host: session.host, query: parent + "/").failure != nil }
        let rows = completion.entries(host: session.host, query: parent + "/").rows
        record(name + ".folder", ok: rows.contains { $0.path == session.cwd }, ms: listed, budget: session.host == local ? 500 : 2000,
               detail: "\(rows.count) folders listed under " + ProjectPath.abbreviated(parent))
        store.editDraft(draft) { $0.host = session.host; $0.cwd = session.cwd; $0.worktree = false }
        store.editDraft(draft) { $0.runtime = session.runtime; $0.account = "" }
        let word = "NEW" + token + String(session.runtime.prefix(2)).uppercased()
        draft.text = "Reply with exactly: " + word
        begun = now
        await store.launchDraft(draft)
        let started = (now - begun) * 1000
        guard let target = draft.opened else {
            record(name + ".start", ok: false, ms: started, detail: draft.failure?.error?.message ?? "start did not open a thread"); return
        }
        var unit = LiveUnit(host: target.host, name: target.target)
        created.append(unit)
        record(name + ".start", ok: store.terminal?.id == target.id, ms: started, budget: session.host == local ? 2500 : 5000,
               detail: unit.label + " opened in " + (store.showsTerminal(target) ? "Terminal" : "Chat"))
        let opensTerminal = store.showsTerminal(target)
        func replied() -> Bool {
            if let row = self.unit(unit), let last = row.last_message, last.contains(word), row.activity != "working" { return true }
            return opensTerminal && screen(unit).split(separator: "\n").contains { $0.drop(while: { !$0.isLetter && !$0.isNumber }).trimmingCharacters(in: .whitespaces) == word }
        }
        let asked = await wait(60, every: 0.1) { self.unit(unit)?.blocked?.kind == "trust" || replied() }
        if let blocked = self.unit(unit)?.blocked, blocked.kind == "trust" {
            let needs = NeedsYou.items(store).contains { if case .dialog(let host, let name, _, _, _, _) = $0 { return host == unit.host && name == unit.name }; return false }
            let answerable = !blocked.terminalOnly && blocked.fingerprint != nil && !(blocked.options ?? []).isEmpty
            await pause(0.4)
            await clearSelection()
            snapshot("new-trust-" + session.runtime)
            record(name + ".trust.shown", ok: needs && answerable && (!opensTerminal || attached(unit) == nil), ms: asked.map { _ in (now - begun) * 1000 }, budget: 8000,
                   detail: "\(blocked.options?.count ?? 0) one-click options on the thread and in Needs You: " + (blocked.options ?? []).joined(separator: " | ").prefix(90))
            let options = blocked.options ?? []
            let choice = (options.firstIndex { $0.localizedCaseInsensitiveContains("(recommended)") } ?? options.firstIndex { $0.localizedCaseInsensitiveContains("yes") } ?? 0) + 1
            let clicked = now
            await store.chooseDialog(host: unit.host, target: unit.name, blocked: blocked, choice: choice)
            let cleared = await wait(20) { self.unit(unit)?.blocked == nil }
            record(name + ".trust.answer", ok: cleared != nil, ms: cleared.map { _ in (now - clicked) * 1000 }, budget: 3000,
                   detail: cleared != nil ? "one click chose option \(choice)" : "dialog still open: " + (store.toast?.message ?? self.unit(unit)?.blocked?.text ?? "").prefix(120))
        } else {
            record(name + ".trust.shown", ok: asked != nil, detail: asked != nil ? "no folder-trust dialog from this runtime (host permission mode \(store.permissions(unit.host)?.mode ?? "unknown")); the reply arrived directly" : "neither a trust dialog nor a reply appeared")
        }
        if opensTerminal {
            let bytes = await firstBytes(unit)
            record(name + ".terminal", ok: bytes != nil, ms: bytes.map { _ in (now - begun) * 1000 }, budget: (TerminalGate.limit + 8) * 1000,
                   detail: "new thread terminal attached once the runtime settled, " + String(format: "%.1f", now - begun) + " s after the start request")
        }
        let answered = await wait(150, every: 0.1) { replied() }
        record(name + ".reply", ok: answered != nil, ms: answered.map { _ in (now - begun) * 1000 }, budget: 45000,
               detail: answered != nil ? "first reply " + (opensTerminal ? "visible on the terminal surface" : "reported by the unit") : "no reply containing " + word + " (activity \(self.unit(unit)?.activity ?? "gone"))")
        let toggled = now
        select(unit, terminal: false)
        let shown = await wait(30, every: 0.05) { store.terminal?.id == unit.id && assistantSaid(word) }
        record(name + ".reply.chat", ok: shown != nil, ms: shown.map { _ in (now - toggled) * 1000 }, budget: unit.host == local ? 1500 : 3000,
               detail: shown != nil ? "toggle to Chat shows the same reply" : store.chat.unavailable ?? store.chat.failure?.error?.message ?? "\(store.chat.history.items.count) rows, none with the reply")
        await pause(0.3)
        await clearSelection()
        snapshot("new-thread-" + session.runtime)
        await chip(unit, name: name)
        await model(unit, name: name)
        unit = await rename(unit, name: name)
        await retire(unit, name: name)
    }

    private func chip(_ unit: LiveUnit, name: String) async {
        guard let row = self.unit(unit) else { record(name + ".chip", ok: false, detail: "unit is gone"); return }
        let agent = store.launchCatalog.snapshot.host(unit.host)?.agent(runtime: row.runtime ?? "", account: row.account ?? "")
        let efforts = ModelRows.efforts(agent: agent, model: row.model ?? agent?.default_model ?? "")
        guard let effort = efforts.first(where: { $0 != row.effort && ["low", "medium", "high"].contains($0) }) ?? efforts.first(where: { $0 != row.effort }) else {
            record(name + ".chip", ok: true, detail: "not exercised: this host's roster offers no effort levels for " + (row.runtime ?? "this runtime") + " (the chip shows none)"); return
        }
        let start = now
        let result = await store.applyUnitSetting(["--effort", effort], unit: row, host: unit.host, now: false, done: effort.capitalized + " effort")
        let shown = await wait(15) { self.unit(unit)?.effort == effort || self.unit(unit)?.pending?["effort"]?.string == effort }
        record(name + ".chip", ok: result.succeeded && shown != nil, ms: shown.map { _ in (now - start) * 1000 }, budget: 3000,
               detail: result.succeeded ? "effort \(row.effort ?? "default") → \(effort) accepted and shown on the chip" + (self.unit(unit)?.hasPending == true ? " as pending" : "") : (result.error?.message ?? "set failed"))
        guard result.succeeded, shown != nil else { return }
        let applied = await wait(120, every: 0.1) { self.unit(unit)?.effort == effort && self.unit(unit)?.hasPending != true }
        record(name + ".chip.applied", ok: applied != nil, ms: applied.map { _ in (now - start) * 1000 }, budget: 45000,
               detail: applied != nil ? "the unit now runs with \(effort) effort" : "still pending: " + (self.unit(unit)?.pending?.display ?? "nothing pending") + " · activity " + (self.unit(unit)?.activity ?? "gone"))
    }

    private func model(_ unit: LiveUnit, name: String) async {
        guard let row = self.unit(unit) else { record(name + ".model", ok: false, detail: "unit is gone"); return }
        let agent = store.launchCatalog.snapshot.host(unit.host)?.agent(runtime: row.runtime ?? "", account: row.account ?? "")
        let current = row.model ?? agent?.default_model ?? ""
        guard let next = (agent?.models ?? []).first(where: { $0.hidden != true && $0.id?.hasPrefix("<") == false && $0.id != current })?.id else {
            record(name + ".model", ok: true, detail: "not exercised: this host's roster offers no other model for " + (row.runtime ?? "this runtime")); return
        }
        let start = now
        let result = await store.applyUnitSetting(["--model", next], unit: row, host: unit.host, now: false, done: ModelDisplay.readable(next))
        let shown = await wait(15) { self.unit(unit)?.model == next || self.unit(unit)?.pending?["model"]?.string == next }
        record(name + ".model", ok: result.succeeded && shown != nil, ms: shown.map { _ in (now - start) * 1000 }, budget: 3000,
               detail: result.succeeded ? "model \(current.isEmpty ? "default" : current) → \(next) accepted" + (self.unit(unit)?.hasPending == true ? " as pending" : "") : (result.error?.message ?? "set failed"))
        guard result.succeeded, shown != nil else { return }
        let applied = await wait(120, every: 0.1) { self.unit(unit)?.model == next && self.unit(unit)?.hasPending != true }
        record(name + ".model.applied", ok: applied != nil, ms: applied.map { _ in (now - start) * 1000 }, budget: 45000,
               detail: applied != nil ? "the unit now runs \(next)" + (self.unit(unit)?.model_warning.map { " · warning: " + $0 } ?? "") : "still pending: " + (self.unit(unit)?.pending?.display ?? "nothing pending") + " · activity " + (self.unit(unit)?.activity ?? "gone"))
    }

    private func rename(_ unit: LiveUnit, name: String) async -> LiveUnit {
        guard let row = self.unit(unit) else { return unit }
        let next = LiveUnit(host: unit.host, name: "acc-live-" + (row.runtime ?? "x") + "-" + token.lowercased())
        select(unit, terminal: true)
        let start = now
        let result = await store.rename(row, host: unit.host, to: next.name)
        let listed = await wait(15) { self.unit(next) != nil }
        let followed = await wait(5) { store.terminal?.id == next.id }
        record(name + ".rename", ok: result.succeeded && listed != nil && followed != nil, ms: listed.map { _ in (now - start) * 1000 }, budget: 4000,
               detail: !result.succeeded ? result.error?.message ?? "rename failed" : followed != nil ? "thread stayed open as " + next.name : "the open thread did not follow the rename (showing \(store.terminal?.target ?? "nothing"))")
        guard result.succeeded, listed != nil else { return unit }
        created.removeAll { $0 == unit }
        created.append(next)
        return next
    }

    private func retire(_ unit: LiveUnit, name: String) async {
        guard let row = self.unit(unit) else { record(name + ".stop", ok: false, detail: "unit is gone"); return }
        var start = now
        await UnitActions.run(unit.host, row, store, closing: false)
        let stopped = await wait(25) { self.unit(unit).map { !$0.isAlive } ?? true }
        record(name + ".stop", ok: stopped != nil, ms: stopped.map { _ in (now - start) * 1000 }, budget: 5000, detail: self.unit(unit)?.activity ?? "gone")
        start = now
        await UnitActions.run(unit.host, self.unit(unit) ?? row, store, closing: true)
        let closed = await wait(25) { self.unit(unit) == nil }
        record(name + ".close", ok: closed != nil, ms: closed.map { _ in (now - start) * 1000 }, budget: 5000,
               detail: closed != nil ? "closed to History" : "unit is still listed: " + (store.toast?.message ?? "no message"))
        if closed != nil { created.removeAll { $0 == unit } }
    }

    func killChild(matching words: [String]) async -> Int {
        let targets = await LiveMetrics.children().filter { child in words.allSatisfy { child.command.contains($0) } }
        for target in targets { kill(target.pid, SIGKILL) }
        return targets.count
    }

    func recovery() async {
        guard let near = pick(local: true, runtime: "claude") else { record("recovery.wake", ok: false, detail: "no local unit"); return }
        let far = pick(local: false, runtime: "codex")
        if let far { select(far, terminal: true); _ = await firstBytes(far, timeout: 30) }
        select(near, terminal: true)
        _ = await firstBytes(near)
        let kept = attached(near)
        var mark = Date()
        store.wake()
        var fresh = await wait(30) { store.feedUp && store.connection == .connected && liveHosts.allSatisfy { (store.lastSeen[$0] ?? .distantPast) > mark } }
        await pause(1)
        let alive = attached(near).map { !$0.ended && $0.view.window != nil } ?? false
        record("recovery.wake", ok: fresh != nil && alive, ms: fresh, budget: 5000,
               detail: (alive ? (attached(near) === kept ? "selected terminal kept" : "selected terminal re-attached") : "selected terminal lost") + "; background remote surfaces released \(far.map { attached($0) == nil } ?? true)")
        if let far {
            let start = now
            select(far, terminal: true)
            let bytes = await firstBytes(far, timeout: 30)
            record("recovery.wake.remote_terminal", ok: bytes != nil, ms: bytes.map { _ in (now - start) * 1000 }, budget: 3000, detail: far.label + " re-attached after wake")
        }
        select(near, terminal: true)
        mark = Date()
        let killed = await killChild(matching: ["status", "--watch"])
        let down = await wait(10, every: 0.005) { !store.feedUp }
        fresh = await wait(40) { store.feedUp && store.connection == .connected && liveHosts.allSatisfy { (store.lastSeen[$0] ?? .distantPast) > mark } }
        record("recovery.feed_drop", ok: killed > 0 && fresh != nil, ms: fresh.map { $0 + (down ?? 0) }, budget: 4000,
               detail: killed == 0 ? "feed process not found" : fresh != nil ? "feed restarted and every live host reported again" : "feed stayed \(store.connection.rawValue)")
        if let unit = pick(local: true, runtime: "codex") {
            select(unit, terminal: false)
            _ = await chatLoaded(unit)
            await pause(0.5)
            let followers = await killChild(matching: ["transcript", "--follow"])
            await pause(1.5)
            let word = "BACK" + token
            if followers == 0 { record("recovery.follower_drop.accepted", ok: false, detail: "follower process not found") }
            else { _ = await compose("Reply with exactly: " + word, on: unit, expecting: word, name: "recovery.follower_drop", replyTimeout: 90) }
        }
    }

    func idle() async {
        if let unit = pick(local: true, runtime: "claude") {
            select(unit, terminal: true)
            _ = await firstBytes(unit)
            await measure("idle.terminal", seconds: config.idle, cpuBudget: config.idle * 0.015, detail: "thread open in Terminal")
        }
        ShellState.shared.activate(RowID.page(.needsYou).key, store)
        await measure("idle.page", seconds: config.idle, cpuBudget: config.idle * 0.01, detail: "no thread open", settle: 35)
    }

    private func measure(_ name: String, seconds: Double, cpuBudget: Double, detail: String, settle: Double = 8) async {
        await pause(settle)
        let cpu = LiveMetrics.cpuSeconds(), memory = LiveMetrics.footprintMB()
        let before = await LiveMetrics.children()
        let probe = observeIdle()
        var series: [Double] = [memory]
        let began = now
        while now - began < seconds {
            await pause(min(5, max(0.1, seconds - (now - began))))
            series.append(LiveMetrics.footprintMB())
        }
        func median(_ values: ArraySlice<Double>) -> Double { values.sorted()[values.count / 2] }
        let half = max(1, series.count / 2)
        let used = LiveMetrics.cpuSeconds() - cpu, grown = median(series.suffix(half)) - median(series.prefix(half))
        let changes = probe.total, changed = probe.stop()
        let after = await LiveMetrics.children()
        let children = after.reduce(0.0) { total, child in total + child.cpu - (before.first { $0.pid == child.pid }?.cpu ?? 0) }
        report.metrics[name + ".cpu_s"] = (used * 1000).rounded() / 1000
        report.metrics[name + ".footprint_growth_mb"] = (grown * 100).rounded() / 100
        report.metrics[name + ".footprint_mb"] = (LiveMetrics.footprintMB() * 10).rounded() / 10
        report.metrics[name + ".children_cpu_s"] = (children * 100).rounded() / 100
        report.metrics[name + ".seconds"] = seconds
        report.metrics[name + ".observed_changes"] = Double(changes)
        record(name, ok: used <= cpuBudget * 2 && grown < 6, ms: used * 1000, budget: cpuBudget * 1000,
               detail: detail + String(format: " · %.0f s idle: app CPU %.3f s, median footprint %+.2f MB (now %.0f MB), %d child processes used %.2f s", seconds, used, grown, LiveMetrics.footprintMB(), after.count, children)
               + " · observed state changes: " + (changed.isEmpty ? "none" : changed) + " · footprint MB every 5 s: " + series.map { String(Int($0.rounded())) }.joined(separator: " "))
    }
}
