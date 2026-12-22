import Foundation

public enum MobileTab: Hashable, Sendable { case sessions, needs, history, usage }

public struct SessionLink: Hashable, Sendable {
    public let target: UnitReference
    private let launch: String?
    private let started: Double?

    init?(_ target: UnitReference, _ unit: UnitStatus) {
        guard (unit.launch_id?.utf8.count ?? 0) <= 64 else { return nil }
        self.target = target
        launch = unit.launch_id
        started = unit.started
    }
}

public enum MobileRoute: Hashable, Sendable {
    case host(String), session(SessionLink), newThread
    case needs, decision(DecisionReference), blocker(SessionLink)
    case history, archive(host: String, id: String)

    var tab: MobileTab {
        switch self {
        case .host, .session, .newThread: .sessions
        case .decision, .blocker, .needs: .needs
        case .history, .archive: .history
        }
    }
}

public struct QuickLink: Identifiable, Sendable {
    public let id: MobileRoute
    public let title: String
    public let subtitle: String
    fileprivate let generation: UUID
}

public enum NavigationChoice: Sendable {
    case alert(UUID), link(QuickLink)
}

extension MobileStore {
    public func quickLinks(matching query: String) -> [QuickLink] {
        let text = query.trimmingCharacters(in: .whitespacesAndNewlines)
        var links: [QuickLink] = []
        func add(_ route: MobileRoute, _ title: String, _ subtitle: String) {
            links.append(QuickLink(id: route, title: title, subtitle: subtitle, generation: generation))
        }
        for (route, title) in [(MobileRoute.newThread, "New Thread"), (.needs, "Needs you"), (.history, "History")]
            where text.isEmpty || title.localizedCaseInsensitiveContains(text) {
            add(route, title, "")
        }
        var list = SessionListState()
        list.query = text
        for section in list.sections(in: directory) {
            guard case .host(let host) = section.id, validHost(host) else { continue }
            if text.isEmpty || section.host.displayName.localizedCaseInsensitiveContains(text)
                || host.localizedCaseInsensitiveContains(text) {
                add(.host(host), section.host.displayName, "Host · \(host)")
            }
            for item in section.sessions + section.lanes {
                if let link = SessionLink(item.id, item.unit) {
                    add(.session(link), item.unit.visibleTitle, item.unit.subtitle(on: host))
                }
            }
        }
        let needs = inbox(matching: text)
        for card in needs.asks + needs.proposals {
            if let ref = card.reference {
                add(.decision(ref), card.decision.question ?? "Decision", "Needs you · \(ref.host)")
            }
        }
        for item in needs.blocked {
            if let link = SessionLink(item.id, item.unit) {
                add(.blocker(link), item.unit.visibleTitle, "Needs you · \(item.id.host)")
            }
        }
        for host in reportHosts {
            for row in history(on: host, matching: text) {
                add(.archive(host: host, id: row.record.id), row.title, "History · \(host)")
            }
        }
        return links
    }

    public func open(_ choice: NavigationChoice) -> Bool {
        guard isEstablished, isForeground else { return false }
        let route: MobileRoute
        switch choice {
        case .alert(let id):
            guard let alert = alerts.items.first(where: { $0.id == id }) else { return false }
            alerts.remove(id)
            route = alert.route
        case .link(let link):
            guard generation == link.generation else { return false }
            route = link.id
        }
        return go(to: route)
    }

    @discardableResult
    public func openSession(_ target: UnitReference) -> Bool {
        guard isEstablished, isForeground, let status = unit(target),
              let link = SessionLink(target, status) else { return false }
        return go(to: .session(link))
    }

    private func go(to route: MobileRoute) -> Bool {
        guard let current = resolve(route) else { return false }
        tab = current.tab
        pendingRoute = current
        return true
    }

    public func takeRoute(for tab: MobileTab) -> MobileRoute? {
        guard self.tab == tab, let route = pendingRoute, route.tab == tab else { return nil }
        pendingRoute = nil
        return resolve(route)
    }

    private func resolve(_ route: MobileRoute) -> MobileRoute? {
        switch route {
        case .host(let id):
            guard host(id) != nil else { return nil }
        case .session(let link), .blocker(let link):
            let target = link.target
            guard let status = unit(target), let ref = status.reference(on: target.host),
                  let current = SessionLink(ref, status), current == link else { return nil }
            if case .blocker = route {
                guard directory.blocked.contains(where: { $0.id == ref }) else { return nil }
                return .blocker(current)
            }
            return .session(current)
        case .decision(let ref):
            guard decision(ref) != nil else { return nil }
        case .archive(let host, let id):
            guard history(on: host).contains(where: { $0.record.id == id }) else { return nil }
        case .history, .needs, .newThread: break
        }
        return route
    }
}
