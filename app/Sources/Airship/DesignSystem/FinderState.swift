import Foundation

enum FinderIcon: Equatable {
    case symbol(String)
    case brand(String?)
}

struct FinderItem: Identifiable, Equatable {
    var id: String
    var title: String
    var subtitle: String? = nil
    var badge: String? = nil
    var detail: String? = nil
    var icon: FinderIcon? = nil
    var checked = false
    var disabledReason: String? = nil
    var monoSubtitle = false
    var destructive = false
    var meter: Double? = nil

    var selectable: Bool { disabledReason == nil }
}

struct FinderSection: Identifiable, Equatable {
    var id: String
    var title: String? = nil
    var items: [FinderItem]
}

struct FinderKeys: OptionSet, Equatable {
    let rawValue: Int
    static let keepOpen = FinderKeys(rawValue: 1)
    static let alternate = FinderKeys(rawValue: 2)
}

struct FinderState: Equatable {
    var query = ""
    var index = 0
    var tab = 0

    static func flatten(_ sections: [FinderSection]) -> [FinderItem] { sections.flatMap(\.items) }

    mutating func settle(_ items: [FinderItem]) {
        guard !items.isEmpty else { index = 0; return }
        index = min(max(index, 0), items.count - 1)
        if !items[index].selectable, let next = items.indices.first(where: { $0 >= index && items[$0].selectable }) ?? items.indices.last(where: { items[$0].selectable }) {
            index = next
        }
    }

    mutating func move(_ delta: Int, in items: [FinderItem]) {
        guard !items.isEmpty, delta != 0 else { return }
        var cursor = index
        for _ in items.indices {
            cursor = (cursor + delta + items.count) % items.count
            if items[cursor].selectable { index = cursor; return }
        }
    }

    mutating func handleTab(_ delta: Int, count: Int, completion: String?) -> Bool {
        if let completion, completion != query {
            query = completion
            return true
        }
        guard count > 1 else { return false }
        cycleTab(delta, count: count)
        return true
    }

    mutating func cycleTab(_ delta: Int, count: Int) {
        guard count > 1 else { return }
        tab = (tab + delta + count) % count
        index = 0
    }

    static func filter(_ items: [FinderItem], query: String) -> [FinderItem] {
        let parsed = FuzzyQuery(query)
        guard !parsed.isEmpty else { return items }
        var hits: [(Int, Int)] = []
        for (offset, item) in items.enumerated() {
            let fields = [FuzzyText(item.title), FuzzyText(item.subtitle ?? ""), FuzzyText(item.badge ?? "")]
            if let score = FuzzyMatch.score(parsed, in: fields, weights: [20, 0, 0]) { hits.append((score, offset)) }
        }
        hits.sort { $0.0 != $1.0 ? $0.0 > $1.0 : $0.1 < $1.1 }
        return hits.map { items[$0.1] }
    }

    func current(_ items: [FinderItem]) -> FinderItem? {
        items.indices.contains(index) && items[index].selectable ? items[index] : nil
    }
}
