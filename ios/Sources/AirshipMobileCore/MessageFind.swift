import Foundation

public struct MessageFind {
    public struct Match: Equatable {
        public let id: String
        public let excerpt: AttributedString
        fileprivate let range: NSRange

        func passesExcerpt(of event: TranscriptEvent) -> Bool {
            let tool = event.tool
            var start = [event.text, tool?.title ?? tool?.name].compactMap { $0 }.reduce(0) { $0 + $1.utf16.count + 1 }
            for text in [tool?.result?.text, tool?.result?.diff].compactMap({ $0 }) {
                let end = start + text.utf16.count
                let hidden = start + ChatCode.excerpt(text).utf16.count
                if NSMaxRange(range) > hidden, range.location < end { return true }
                start = end + 1
            }
            return false
        }
    }

    private var scanned: [TranscriptEvent]?
    public private(set) var query = ""
    public private(set) var matches: [Match] = []
    public private(set) var index = 0
    public var current: Match? { matches.isEmpty ? nil : matches[index] }
    public var countLabel: String {
        matches.isEmpty ? "No matches" : "\(index + 1) of \(matches.count)" + (matches.count == 1000 ? "+" : "")
    }

    public init() {}

    public mutating func update(_ text: String, events: [TranscriptEvent]?, lines: [String]?) {
        let sameQuery = query.utf8.elementsEqual(text.utf8)
        let previous = sameQuery ? current : nil
        var skip = 0
        if sameQuery, let events, let scanned, events.starts(with: scanned) {
            skip = scanned.count
        } else {
            matches = []
            index = 0
        }
        query = text
        scanned = text.isEmpty ? nil : events
        guard !text.isEmpty else { return }
        if let events {
            for event in events.dropFirst(skip) {
                guard matches.count < 1000 else { break }
                let tool = event.tool
                let fields = [event.text, tool?.title ?? tool?.name, tool?.result?.text, tool?.result?.diff]
                collect(event.id, fields.compactMap { $0 }.joined(separator: "\n"))
            }
        } else {
            for (line, value) in (lines ?? []).enumerated() where matches.count < 1000 {
                collect(String(line), value)
            }
        }
        if skip == 0, let previous {
            index = matches.firstIndex { $0.id == previous.id && $0.range.location == previous.range.location } ?? 0
        }
    }

    public mutating func step(backward: Bool) {
        guard !matches.isEmpty else { return }
        index = (index + (backward ? matches.count - 1 : 1)) % matches.count
    }

    private mutating func collect(_ id: String, _ text: String) {
        let source = text as NSString
        var offset = 0
        while offset < source.length && matches.count < 1000 {
            let range = source.range(of: query, options: [.literal, .caseInsensitive],
                                     range: NSRange(location: offset, length: source.length - offset))
            guard range.length > 0 else { break }
            offset = NSMaxRange(range)
            let start = source.rangeOfComposedCharacterSequence(at: max(0, range.location - 28)).location
            let end = NSMaxRange(source.rangeOfComposedCharacterSequence(at: min(source.length, offset + 28) - 1))
            var excerpt = AttributedString(source.substring(with: NSRange(location: start, length: range.location - start)))
            var match = AttributedString(String(source.substring(with: range).prefix(80)))
            match.inlinePresentationIntent = .stronglyEmphasized
            excerpt += match
            excerpt += AttributedString(source.substring(with: NSRange(location: offset, length: end - offset)))
            matches.append(Match(id: id, excerpt: excerpt, range: range))
        }
    }
}
