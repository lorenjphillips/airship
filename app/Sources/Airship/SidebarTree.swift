import AppKit

enum SidebarGroup { case host(String), parent(String), panes(String) }

@MainActor enum SidebarTree {
    static func isOpen(_ group: SidebarGroup, _ s: AirshipStore) -> Bool {
        let shell = ShellState.shared
        if s.filterActive { return true }
        switch group {
        case .host(let host): return !shell.collapsedHosts.contains(host)
        case .parent(let key): return shell.expandedParents.contains(key)
        case .panes(let host): return shell.openPanes.contains(host)
        }
    }
    static func setOpen(_ group: SidebarGroup, _ open: Bool, _ s: AirshipStore) {
        let shell = ShellState.shared
        guard !s.filterActive else { return }
        switch group {
        case .host(let host): if open { shell.collapsedHosts.remove(host) } else { shell.collapsedHosts.insert(host) }
        case .parent(let key): if open { shell.expandedParents.insert(key) } else { shell.expandedParents.remove(key) }
        case .panes(let host): if open { shell.openPanes.insert(host) } else { shell.openPanes.remove(host) }
        }
    }
    static func toggle(_ group: SidebarGroup, _ s: AirshipStore) { setOpen(group, !isOpen(group, s), s) }
    static func tree(_ host: String, _ s: AirshipStore) -> SessionTree {
        SessionTree(units: s.frames[host]?.units ?? [], host: host, roll: s.laneRoll)
    }
    static func rows(_ host: String, _ s: AirshipStore) -> [SessionTree.Row] {
        tree(host, s).rows(expanded: ShellState.shared.expandedParents,
                          matching: s.filterActive ? { s.matchesFilter(any: [$0.displayName, $0.visibleTitle]) } : nil)
    }
    static func panes(_ host: String, _ s: AirshipStore) -> [OtherPane] {
        (s.frames[host]?.other ?? []).filter { s.matchesFilter($0.title) }
    }
    static func visibleHosts(_ s: AirshipStore) -> [String] {
        s.hosts.filter { !s.filterActive || !rows($0, s).isEmpty || !panes($0, s).isEmpty }
    }
    static func handleDisclosure(_ event: NSEvent, _ s: AirshipStore) -> Bool {
        guard ShellState.shared.sidebarFocused, Mods(event.modifierFlags).isEmpty,
              event.keyCode == 123 || event.keyCode == 124 else { return false }
        return disclose(event.keyCode == 124, s)
    }
    static func disclose(_ expanded: Bool, _ s: AirshipStore) -> Bool {
        let shell = ShellState.shared
        switch shell.selection {
        case .host(let host)?:
            setOpen(.host(host), expanded, s)
            return true
        case .unit(let host, let name)?:
            let key = host + ":" + name, home = s.laneRoll.homes[key] ?? host, tree = tree(home, s)
            if let row = rows(home, s).first(where: { $0.key == key }), row.childCount > 0,
               expanded || isOpen(.parent(key), s) {
                setOpen(.parent(key), expanded, s)
                return true
            }
            if !expanded, let parent = tree.units.first(where: { $0.key == tree.parent(of: key) }) {
                shell.activate(RowID.unit(host: parent.host, name: parent.unit.displayName).key, s, focusTerminal: false)
                return true
            }
        case .pane(let host, _)?:
            setOpen(.panes(host), expanded, s)
            return true
        default: break
        }
        return false
    }
    static func reveal(_ host: String, _ name: String, _ s: AirshipStore) {
        let key = host + ":" + name
        let home = s.laneRoll.homes[key] ?? host, tree = tree(home, s)
        guard tree.units.contains(where: { $0.key == key }) else { return }
        setOpen(.host(home), true, s)
        if tree.isInLanesGroup(key) { setOpen(.parent(tree.lanesKey), true, s) }
        var parent = tree.parent(of: key)
        while let owner = parent {
            setOpen(.parent(owner), true, s)
            parent = tree.parent(of: owner)
        }
    }
    static func visibleUnits(_ s: AirshipStore) -> [(String, Unit)] {
        s.hosts.flatMap { host in
            isOpen(.host(host), s) ? rows(host, s).map { ($0.host, $0.unit) } : []
        }
    }
    static func shortcutNumbers(_ s: AirshipStore) -> [RowID: Int] {
        Dictionary(visibleUnits(s).prefix(9).enumerated().map { index, pair in
            (.unit(host: pair.0, name: pair.1.displayName), index + 1)
        }, uniquingKeysWith: { first, _ in first })
    }
    static func order(_ s: AirshipStore) -> [String] {
        s.hosts.flatMap { host -> [String] in
            guard isOpen(.host(host), s) else { return [] }
            var keys = rows(host, s).map { RowID.unit(host: $0.host, name: $0.unit.displayName).key }
            if isOpen(.panes(host), s) {
                keys += panes(host, s).map { RowID.pane(host: host, ref: $0.paneRef).key }
            }
            return keys
        }
    }
}
