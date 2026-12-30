import AppKit

@MainActor final class OrchestratorSummaries {
    var tree: @MainActor (String, AirshipStore) -> SessionTree = SidebarTree.tree
    private var cached: [(HostedUnit, Int)]?

    func invalidate() { cached = nil }

    func rows(in store: AirshipStore) -> [(HostedUnit, Int)] {
        if let cached { return cached }
        let rows = store.hosts.flatMap { tree($0, store).orchestrators }
        cached = rows
        return rows
    }
}

extension AirshipStore {
    func apply(_ line: FeedLine) {
        applyFeedLine(line)
        finishFeedBatch()
    }

    func finishFeedBatch(now: Date = Date()) {
        updateHealth(now: now)
        PowerWatch.updateAssertion(store: self)
    }

    func updateHealth(now: Date = Date()) {
        healthTime = now
        if !mock {
            let n = needsYouCount
            let badge = n > 0 ? String(n) : hosts.contains(where: { isStale($0) }) ? "!" : nil
            if NSApp.dockTile.badgeLabel != badge { NSApp.dockTile.badgeLabel = badge }
        }
        for host in hosts { notifier.unreachable(host, label: label(host), stale: isStale(host), seen: lastSeen[host], now: now) }
        let rows = completions.rows(in: self).map { member, running in
            (host: member.host, label: label(member.host), unit: member.unit, running: running)
        }
        notifier.orchestrators(rows, now: now)
        notifier.advance(now: now)
    }
}
