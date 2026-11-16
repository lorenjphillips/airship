import Foundation

struct FuzzyText: Equatable, Sendable {
    let folded: [UInt8]
    let boundaries: [Bool]

    init(_ text: String) {
        var folded: [UInt8] = []
        var boundaries: [Bool] = []
        folded.reserveCapacity(text.utf8.count)
        boundaries.reserveCapacity(text.utf8.count)
        var previous: UInt8 = 47
        for byte in text.utf8 {
            let upper = byte >= 65 && byte <= 90
            let lower = upper ? byte + 32 : byte
            let previousSeparator = FuzzyText.separator(previous)
            let previousLower = previous >= 97 && previous <= 122
            boundaries.append(previousSeparator || (upper && previousLower))
            folded.append(lower)
            previous = byte
        }
        self.folded = folded
        self.boundaries = boundaries
    }

    static func separator(_ byte: UInt8) -> Bool {
        byte == 47 || byte == 45 || byte == 95 || byte == 46 || byte == 32 || byte == 58 || byte == 126
    }
}

struct FuzzyQuery: Equatable, Sendable {
    let tokens: [[UInt8]]

    init(_ text: String) {
        tokens = text.split(whereSeparator: { $0 == " " || $0 == "\t" }).map { token in
            token.utf8.map { $0 >= 65 && $0 <= 90 ? $0 + 32 : $0 }
        }
    }

    var isEmpty: Bool { tokens.isEmpty }
}

enum FuzzyMatch {
    static func score(_ query: FuzzyQuery, in fields: [FuzzyText], weights: [Int]) -> Int? {
        var total = 0
        for token in query.tokens {
            var best: Int?
            for (index, field) in fields.enumerated() {
                guard let value = score(token, in: field) else { continue }
                let weighted = value + (index < weights.count ? weights[index] : 0)
                if best.map({ weighted > $0 }) ?? true { best = weighted }
            }
            guard let best else { return nil }
            total += best
        }
        return total
    }

    static func score(_ query: String, in text: String) -> Int? {
        let parsed = FuzzyQuery(query)
        guard !parsed.isEmpty else { return 0 }
        return score(parsed, in: [FuzzyText(text)], weights: [0])
    }

    static func score(_ needle: [UInt8], in text: FuzzyText) -> Int? {
        let hay = text.folded
        let count = needle.count
        guard count > 0 else { return 0 }
        guard count <= hay.count else { return nil }
        var position = 0
        var end = -1
        for index in hay.indices where hay[index] == needle[position] {
            position += 1
            if position == count { end = index; break }
        }
        guard end >= 0 else { return nil }
        var best = Int.min
        var candidate = end
        var attempts = 0
        while candidate >= 0, attempts < 4 {
            if let value = scoreEnding(at: candidate, needle: needle, text: text), value > best { best = value }
            attempts += 1
            guard let next = nextEnd(after: candidate, last: needle[count - 1], hay: hay) else { break }
            candidate = next
        }
        return best == Int.min ? nil : best
    }

    private static func nextEnd(after index: Int, last: UInt8, hay: [UInt8]) -> Int? {
        var cursor = index + 1
        while cursor < hay.count {
            if hay[cursor] == last { return cursor }
            cursor += 1
        }
        return nil
    }

    private static func scoreEnding(at end: Int, needle: [UInt8], text: FuzzyText) -> Int? {
        let hay = text.folded
        var position = needle.count - 1
        var cursor = end
        var score = 0
        var previousMatch = -2
        var run = 0
        var start = end
        while position >= 0 {
            guard cursor >= 0 else { return nil }
            if hay[cursor] == needle[position] {
                score += 16
                if text.boundaries[cursor] { score += 14 }
                if previousMatch == cursor + 1 { run += 1; score += 8 + min(run, 4) * 2 } else { run = 0 }
                previousMatch = cursor
                start = cursor
                position -= 1
            }
            cursor -= 1
        }
        let span = end - start + 1
        score -= (span - needle.count) * 2
        if start == 0 { score += 12 }
        if span == hay.count { score += 20 }
        score -= min(hay.count, 80) / 8
        return score
    }
}
