import SwiftUI
import AppKit

@MainActor enum ShellActions {
    static func visualUnits(_ s: AirshipStore) -> [(String, Unit)] { SidebarTree.visibleUnits(s) }

    static func currentUnit(_ s: AirshipStore) -> (String, Unit)? {
        if case .unit(let host, let name)? = ShellState.shared.selection {
            if let target = s.terminal, target.host == host, target.target == name, let unit = s.unitForDisplay(target) { return (host, unit) }
            if let unit = s.units.first(where: { $0.0 == host && $0.1.displayName == name }) { return unit }
        }
        if let target = s.terminal, let unit = s.unitForDisplay(target) { return (target.host, unit) }
        return nil
    }
    static func currentHost(_ s: AirshipStore) -> String? {
        switch ShellState.shared.selection {
        case .host(let h)?: return h
        case .unit(let h, _)?, .pane(let h, _)?, .history(let h, _)?: return h
        default: break
        }
        if let u = currentUnit(s) { return u.0 }
        if let t = s.terminal { return t.host }
        return s.hosts.count == 1 ? s.hosts.first : nil
    }
    static func currentDecision(_ s: AirshipStore) -> (String, Decision)? {
        if case .decision(let id)? = ShellState.shared.selection, let d = s.decisions.first(where: { $0.1.id == id }) { return d }
        return s.decisions.first
    }
    static func currentItemID(_ s: AirshipStore) -> String? {
        if case .decision(let id)? = ShellState.shared.selection, s.decisions.contains(where: { $0.1.id == id }) { return "decision-" + id }
        return NeedsYou.items(s).first?.id
    }

    static func enabled(_ id: ShortcutID, _ s: AirshipStore) -> Bool {
        if Shortcuts.find(id).scope == .viewer { return ViewerCommands.enabled(id, s) }
        if ViewerCommands.owns(s) {
            if [.sessionNext, .sessionPrevious, .pickWhere, .pickAgent, .pickModel, .chatSend].contains(id) { return false }
            if id == .filter { return ViewerCommands.enabled(.viewerFind, s) }
            if id == .findNext { return ViewerCommands.enabled(.viewerNextMatch, s) }
            if id == .findPrevious { return ViewerCommands.enabled(.viewerPreviousMatch, s) }
        }
        let st = ShellState.shared
        let listLive = st.listFocused(s) && !st.terminalFocused && !st.explorerFocused && !ViewerCommands.owns(s)
        let terminalDetail = s.terminal.map { s.showsTerminal($0) } == true && !st.sidebarFocused
        switch id {
        case .stop, .closeToHistory, .rename, .restart, .autoNudges, .refreshContext, .move, .interruptTurn:
            guard let (host, _) = currentUnit(s), s.canMutate(host) else { return false }
        case .reap, .evacuate:
            guard let host = currentHost(s), s.canMutate(host) else { return false }
        default: break
        }
        switch id {
        case .reconnect: return true
        case .savedDrafts: return true
        case .close, .closeWindow, .palette, .shortcuts, .settings, .new, .addHost, .toggleTerminal, .fontBigger, .fontSmaller, .fontReset, .focusList, .historySearch, .appearance: return true
        case .filter: return !st.terminalFocused && (!terminalDetail || st.filterFocused)
        case .findNext, .findPrevious: return chatLive(s) && s.chat.find.open && !st.sidebarFocused && (!st.fieldFocused || s.chat.find.fieldFocused) && !s.chat.find.matches.isEmpty
        case .findClose: return chatLive(s) && s.chat.find.open && s.chat.find.fieldFocused
        case .tour: return s.onboarding == nil
        case .snoozeEvacuate: return s.evacuateOffer != nil
        case .undoAction: return s.toast?.undo != nil && (s.toast?.undoTakesFocus == true || (!st.fieldFocused && !st.terminalFocused && !st.explorerFocused))
        case .chatMode, .focusComposer: return draftOpen(s) || s.terminal.map { !$0.isPane } == true
        case .interruptTurn: return s.terminal.map { s.canCompose($0) } == true && chatLive(s) && s.historyHit == nil && s.chat.contextSession == nil && !s.chat.interrupting && currentUnit(s)?.1.activity == "working" && currentUnit(s)?.1.interrupt_supported != false
        case .chatSend: return (draftOpen(s) && s.pendingSession?.hasText == true) || s.terminal.map { s.chat.canSubmit($0, store: s) } == true && chatLive(s)
        case .chatLatest: return chatLive(s) && !s.chat.loading
        case .chatEarlier: return chatLive(s) && s.chat.history.canPage && !s.chat.paging
        case .copyLastReply: return chatLive(s) && lastReply(s) != nil
        case .toolToggle: return chatLive(s) && s.chat.history.items.contains { $0.event.kind == "tool" }
        case .sessionNext, .sessionPrevious: return draftOpen(s) || chatLive(s) && s.terminal.flatMap { s.unitForDisplay($0) } != nil
        case .pickWhere, .pickAgent, .pickModel: return draftOpen(s) || chatLive(s) && !st.sidebarFocused && s.terminal.flatMap { s.unitForDisplay($0) } != nil
        case .focusTerminal, .toggleExplorer: return s.terminal != nil
        case .copyCommand: return !st.terminalFocused && s.toast?.command != nil
        case .nextUnit, .previousUnit, .unitN: return s.sheet == nil && !s.settingsOpen && !PreviewWindow.ownsScopedKeys && !s.units.isEmpty
        case .hostN: return s.sheet == nil && !s.settingsOpen && !PreviewWindow.ownsScopedKeys && !s.hosts.isEmpty
        case .nextDecision, .previousDecision: return !st.terminalFocused && !s.decisions.isEmpty
        case .acceptAll: return !st.terminalFocused && recommendations(s).count >= 2
        case .accept: return listLive && s.sheet == nil && canAcceptCurrent(s) && !isUnitSelected
        case .details:
            let pane: Bool = { if case .pane? = st.selection { return true }; return false }()
            return listLive && !st.fieldFocused && s.sheet == nil && (pane || currentUnit(s) != nil)
        case .openShell: return s.sheet == nil && currentUnit(s) != nil
        case .openTerminal:
            let pane: Bool = { if case .pane? = st.selection { return true }; return false }()
            return listLive && s.sheet == nil && (pane || currentUnit(s) != nil)
        case .stop: return !terminalDetail && (listLive || chatLive(s)) && s.sheet == nil && currentUnit(s) != nil
        case .closeToHistory: return !terminalDetail && (listLive || (chatLive(s) && !st.fieldFocused)) && s.sheet == nil && currentUnit(s) != nil
        case .rename: return st.mainWindowIsKey && s.sheet == nil && !s.settingsOpen && !s.paletteOpen && !st.explorerFocused && currentUnit(s) != nil
        case .sendMessage, .restart, .copyName, .modelContext: return listLive && s.sheet == nil && currentUnit(s) != nil
        case .autoNudges: return listLive && s.sheet == nil && currentUnit(s)?.1.caps?.canToggleAuto == true
        case .refreshContext: return listLive && s.sheet == nil && currentUnit(s)?.1.caps?.refresh == true
        case .move: return s.movesEnabled && listLive && s.sheet == nil && currentUnit(s)?.1.isDraggable == true && s.hosts.count > 1
        case .removeHost: return listLive && s.sheet == nil && currentHost(s).map { h in s.inventory.first { $0.id == h }?.isLocal != true } == true
        case .permissions, .hostModels, .doctor, .reap, .evacuate: return listLive && s.sheet == nil && currentHost(s) != nil
        default: return false
        }
    }
    static func draftOpen(_ s: AirshipStore) -> Bool {
        s.pendingSession.map { $0.opened == nil && !$0.busy } == true && s.sheet == nil && !s.settingsOpen && !PreviewWindow.ownsScopedKeys
    }
    static func chatLive(_ s: AirshipStore) -> Bool {
        s.terminal != nil && !s.terminal!.isPane && !s.showsTerminal(s.terminal!) && s.sheet == nil && !s.settingsOpen && !PreviewWindow.ownsScopedKeys
    }
    static func lastReply(_ s: AirshipStore) -> String? {
        s.chat.history.items.last { $0.event.kind == "assistant" && $0.event.text?.isEmpty == false }?.event.text
    }
    private static var isUnitSelected: Bool { if case .unit? = ShellState.shared.selection { return true }; return false }
    static func recommendations(_ s: AirshipStore) -> [(String, Decision)] { s.decisions.filter { s.canMutate($0.0) && $0.1.action == nil && !$0.1.isMoving && !$0.1.isDeliveryUnknown && $0.1.recommendation?.isEmpty == false } }

    private static func currentAnswerItem(_ s: AirshipStore) -> NeedsItem? {
        guard s.terminal == nil, ShellState.shared.page == .needsYou, s.sheet == nil, !s.settingsOpen,
              !s.paletteOpen, let id = currentItemID(s) else { return nil }
        return NeedsYou.items(s).first { $0.id == id && s.canMutate($0.host) }
    }
    private static func canAcceptCurrent(_ s: AirshipStore) -> Bool {
        switch currentAnswerItem(s) {
        case .decision(_, let d)?: return !d.isDeliveryUnknown && d.recommendation?.isEmpty == false
        case .dialog(_, _, let blocked, _, let canAnswer, _)?:
            return canAnswer && !blocked.terminalOnly && blocked.fingerprint != nil && blocked.options?.isEmpty == false
        default: return false
        }
    }
    private static func answerCurrent(_ s: AirshipStore, option: Int? = nil) {
        guard let item = currentAnswerItem(s) else { return }
        switch item {
        case .decision(let host, let decision):
            guard !decision.isDeliveryUnknown else { return }
            if let option {
                let choices = (decision.options ?? []).filter { !decision.isRecommended($0) }
                guard option > 0, option <= choices.count else { return }
                let text = choices[option - 1]
                Task { await s.answer(decision, host: host, text: text) }
            } else if decision.recommendation?.isEmpty == false {
                Task { await s.answer(decision, host: host, accept: true) }
            }
        case .dialog(let host, let target, let blocked, let adoptFirst, let canAnswer, _):
            let choice = option ?? 1
            guard canAnswer, !blocked.terminalOnly, blocked.fingerprint != nil,
                  choice > 0, choice <= (blocked.options?.count ?? 0) else { return }
            Task { await s.chooseDialog(host: host, target: target, blocked: blocked, choice: choice, adoptFirst: adoptFirst) }
        }
    }

    static func confirm(_ id: ShortcutID, _ s: AirshipStore, message: String, verb: String, action: @escaping () -> Void) {
        let st = ShellState.shared
        if let a = st.armed, a.id == id, a.key == message, Date().timeIntervalSince(a.at) < Motion.arm {
            st.armed = nil; s.toast = nil; action(); return
        }
        st.armed = (id, message, Date())
        let key = Shortcuts.key(id).map { " · \($0) again" } ?? ""
        s.setToast(Toast(message: message, hint: "\(verb) confirms\(key) · esc cancels", error: false, retry: { st.armed = nil; s.toast = nil; action() }, retryLabel: verb), duration: Motion.arm)
    }
    static func disarm(_ s: AirshipStore) { if ShellState.shared.armed != nil { ShellState.shared.armed = nil; s.toast = nil } }

    static func perform(_ id: ShortcutID, _ s: AirshipStore, n: Int = 0) {
        if Shortcuts.find(id).scope == .viewer { ViewerCommands.perform(id, s); return }
        if ViewerCommands.owns(s), s.sheet == nil, !s.paletteOpen {
            let mapped: [ShortcutID: ShortcutID] = [.close: .viewerClose, .filter: .viewerFind, .findNext: .viewerNextMatch, .findPrevious: .viewerPreviousMatch]
            if let action = mapped[id] { ViewerCommands.perform(action, s); return }
        }
        let st = ShellState.shared
        if [.focusComposer, .focusTerminal, .chatMode].contains(id) { s.viewer.showSession() }
        switch id {
        case .palette:
            if s.settingsOpen {
                s.settingsOpen = false
                if !s.mock { ShellSettingsWindow.shared.set(open: false, store: s); st.mainWindow?.makeKeyAndOrderFront(nil) }
            }
            s.paletteOpen.toggle()
        case .shortcuts: s.sheet = .shortcuts
        case .settings: s.settingsOpen = true; ShellSettingsWindow.shared.set(open: true, store: s)
        case .new: s.beginNew()
        case .addHost: s.sheet = .addHost
        case .close:
            if s.paletteOpen { s.paletteOpen = false }
            else if s.sheet != nil { s.sheet = nil }
            else if s.terminal != nil || s.pendingSession != nil { s.closeTerminal() }
            else { NSApp.keyWindow?.performClose(nil) }
        case .closeWindow: (NSApp.keyWindow ?? st.mainWindow)?.performClose(nil)
        case .copyCommand: if let c = s.toast?.command { copyText(c) }
        case .historySearch: s.sheet = .historySearch
        case .savedDrafts: s.sheet = .savedDrafts
        case .findNext: s.chat.find.step(1)
        case .findPrevious: s.chat.find.step(-1)
        case .findClose: s.chat.find.close(); NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        case .filter:
            if chatLive(s) && !st.sidebarFocused && !st.filterFocused { s.chat.find.show(s.chat.history.items) }
            else {
                if st.filterFocused { st.filterText = "" }
                NotificationCenter.default.post(name: .airshipFocusFilter, object: nil)
            }
        case .undoAction: if let undo = s.toast?.undo { s.toast = nil; undo() }
        case .reconnect: if s.onboarding != nil { Task { await s.launch() } } else { if s.terminal != nil { s.reconnectTerminal() }; s.refresh() }
        case .toggleTerminal:
            if s.terminal != nil { s.closeTerminal() }
            else if let last = st.lastTerminal { s.openTerminal(last.host, last.target, title: last.title) }
            else if let (h, u) = visualUnits(s).first { s.openTerminal(h, u.displayName) }
        case .focusComposer:
            if draftOpen(s) { st.terminalAutofocus = true; NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil); return }
            guard let target = s.terminal, !target.isPane else { return }
            st.terminalAutofocus = true; s.terminalModes[target.id] = false
            DispatchQueue.main.async { NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil) }
        case .interruptTurn: if let target = s.terminal, enabled(id, s) { s.chat.interrupt(target, store: s) }
        case .chatSend:
            if let draft = s.pendingSession, draftOpen(s) { s.beginLaunch(draft); return }
            if let target = s.terminal, enabled(id, s) { s.chat.send(target, store: s) }
        case .copyLastReply: if chatLive(s), let text = lastReply(s) { copyText(text) }
        case .chatLatest, .chatEarlier, .toolToggle:
            if enabled(id, s) {
                if id == .toolToggle, !s.chat.history.items.contains(where: { $0.id == s.chat.selectedToolID.map(ToolRun.event) && $0.event.kind == "tool" }) {
                    s.chat.selectedToolID = s.chat.history.items.last(where: { $0.event.kind == "tool" })?.id
                }
                NotificationCenter.default.post(name: .airshipChatAction, object: id)
            }
        case .sessionNext, .sessionPrevious:
            if enabled(id, s) { NotificationCenter.default.post(name: .airshipSessionChip, object: id == .sessionNext ? 1 : -1) }
        case .pickWhere, .pickAgent, .pickModel:
            if enabled(id, s), let key = ComposerChipKey.allCases.first(where: { $0.shortcut == id }) {
                NotificationCenter.default.post(name: .airshipSessionChip, object: key.rawValue)
            }
        case .chatMode:
            if let draft = s.pendingSession, draftOpen(s) { Task { await s.launchDraft(draft, terminal: true) }; return }
            if let target = s.terminal, !target.isPane { s.terminalModes[target.id] = !s.showsTerminal(target) }
        case .toggleExplorer: if s.terminal != nil { s.toggleExplorer() }
        case .fontBigger: ZoomState.shared.step(1); logZoom()
        case .fontSmaller: ZoomState.shared.step(-1); logZoom()
        case .fontReset: ZoomState.shared.set(0); logZoom()
        case .focusList:
            st.terminalAutofocus = false
            s.viewer.showSession(restoreFocus: false)
            NotificationCenter.default.post(name: .airshipFocusList, object: nil)
        case .focusTerminal: NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        case .nextUnit: step(s, 1)
        case .previousUnit: step(s, -1)
        case .unitN: let rows = visualUnits(s); if n >= 1, n <= rows.count { let (h, u) = rows[n - 1]; st.activate(RowID.unit(host: h, name: u.displayName).key, s, focusTerminal: true) }
        case .hostN: if n >= 1, n <= min(7, s.hosts.count) { st.selection = .host(s.hosts[n - 1]) }
        case .nextDecision: stepDecision(s, 1)
        case .previousDecision: stepDecision(s, -1)
        case .acceptAll:
            let rec = recommendations(s)
            confirm(.acceptAll, s, message: "Accept \(rec.count) recommendations?", verb: "Accept") { for host in Set(rec.map(\.0)) { s.perform(["answer", "--accept-all", "--operator"], host: host) } }
        case .escape:
            if s.toast != nil { s.toast = nil; st.armed = nil }
            else if !st.filterText.isEmpty { st.filterText = "" }
            else if st.selection != nil { st.selection = nil }
            else if s.evacuateOffer != nil { s.evacuateOffer = nil }
        case .tour: GuidedTour.shared.start(s)
        case .snoozeEvacuate: if s.evacuateOffer != nil { PowerWatch.snooze(store: s) }
        case .appearance: if n >= 1, n <= Appearance.allCases.count { Appearance.current = Appearance.allCases[n - 1] }
        case .openShell: if let (h, u) = currentUnit(s) { s.openShell(h, u.commandTarget, title: u.displayName) }
        case .openTerminal:
            if case .pane? = st.selection, let key = st.panel.id { st.activate(key, s, focusTerminal: true) }
            else if let (h, u) = currentUnit(s) { st.activate(RowID.unit(host: h, name: u.displayName).key, s, focusTerminal: true) }
            if let target = s.terminal { s.terminalModes[target.id] = true }
            NotificationCenter.default.post(name: .airshipFocusTerminal, object: nil)
        case .sendMessage: if let (h, u) = currentUnit(s) { s.sheet = .send(h, u) }
        case .details:
            guard !st.fieldFocused else { return }
            if case .pane? = st.selection { st.detailsRequest = st.selection }
            else if let (h, u) = currentUnit(s) { st.selection = .unit(host: h, name: u.displayName); st.detailsRequest = .unit(host: h, name: u.displayName) }
        case .modelContext: if let (h, u) = currentUnit(s) { s.showModelPicker(h, u) }
        case .refreshContext: if let (h, u) = currentUnit(s), u.caps?.refresh == true { s.perform(["refresh", u.commandTarget], host: h) }
        case .autoNudges: if let (h, u) = currentUnit(s), u.caps?.canToggleAuto == true { s.perform(["auto", u.commandTarget, u.auto == true ? "off" : "on"], host: h) }
        case .restart: if let (h, u) = currentUnit(s) { s.perform(["restart", u.commandTarget], host: h) }
        case .rename: if let (h, u) = currentUnit(s) { s.sheet = .rename(h, u) }
        case .move: if let (h, u) = currentUnit(s), let to = s.hosts.first(where: { $0 != h }) { s.sheet = .move(PendingMove(source: MoveSource(host: h, name: u.displayName, unitID: u.unit_id), to: to)) }
        case .copyName: if let (h, u) = currentUnit(s) { copyText("\(h):\(u.displayName)") }
        case .stop: if let (h, u) = currentUnit(s) { UnitActions.stop(h, u, s) }
        case .closeToHistory: if let (h, u) = currentUnit(s) { UnitActions.close(h, u, s) }
        case .selectDown: st.panel.move(1); st.terminalAutofocus = false; st.show(s)
        case .selectUp: st.panel.move(-1); st.terminalAutofocus = false; st.show(s)
        case .selectFirst: st.panel.first(); st.terminalAutofocus = false; st.show(s)
        case .selectLast: st.panel.last(); st.terminalAutofocus = false; st.show(s)
        case .permissions: if let h = currentHost(s) { s.sheet = .permissions(h) }
        case .hostModels: if let h = currentHost(s) { s.settingsModelHost = h; s.settingsTab = "Defaults"; s.settingsOpen = true }
        case .doctor: if let h = currentHost(s) { Task { let e = await s.action(["doctor"], host: h); s.sheet = .checks(e.data(as: CheckReport.self)?.checks ?? []) } }
        case .reap: if let h = currentHost(s) { s.perform(["reap"], host: h) }
        case .evacuate: if let h = currentHost(s) { s.sheet = .evacuate(h) }
        case .removeHost: if let h = currentHost(s) { s.sheet = .removeHost(h) }
        case .accept: answerCurrent(s)
        case .chooseOption: answerCurrent(s, option: n)
        default: break
        }
    }

    private static func logZoom() {
        if KeyRouter.debug { NSLog("Airship keys: zoom level %d", ZoomState.shared.level) }
    }

    static func rows(_ s: AirshipStore) -> [RowID] { ShellState.shared.panel.order.compactMap(RowID.init(key:)) }
    private static func step(_ s: AirshipStore, _ delta: Int) {
        let st = ShellState.shared
        let key = st.shownKey(s)
        if case .unit(let host, let name)? = RowID(key: key) {
            SidebarTree.reveal(host, name, s)
        }
        let units = visualUnits(s); guard !units.isEmpty else { return }
        let current = units.firstIndex { RowID.unit(host: $0.0, name: $0.1.displayName).key == key }
        let next = current.map { ($0 + delta + units.count) % units.count } ?? (delta > 0 ? 0 : units.count - 1)
        let (h, u) = units[next]
        st.activate(RowID.unit(host: h, name: u.displayName).key, s, focusTerminal: st.terminalFocused)
    }
    private static func stepDecision(_ s: AirshipStore, _ delta: Int) {
        let ds = s.decisions.compactMap(\.1.id); guard !ds.isEmpty else { return }
        let st = ShellState.shared
        st.page = .needsYou
        if s.terminal != nil { s.closeTerminal() }
        var i = 0
        if case .decision(let id)? = st.selection, let j = ds.firstIndex(of: id) { i = (j + delta + ds.count) % ds.count }
        else if delta < 0 { i = ds.count - 1 }
        st.selection = .decision(id: ds[i]); s.revealDecision(ds[i])
    }
}
