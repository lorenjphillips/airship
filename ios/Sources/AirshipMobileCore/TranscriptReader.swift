import Foundation
import Observation

@MainActor @Observable
final class TranscriptReader {
    var timeline = ConversationTimeline()
    private(set) var issue: MobileError?
    private(set) var binding: TranscriptBinding?
    private let reads: MobileStore.Reads
    @ObservationIgnored private var active: TranscriptRead?
    @ObservationIgnored private var histories = TimelineCache()

    init(reads: MobileStore.Reads) { self.reads = reads }

    func cancel() {
        guard let target = binding?.target else { return }
        reads.cancel(host: target.host, kind: .transcript, request: .transcript(target))
    }

    func interrupt() {
        guard let target = binding?.target, reads.loading.contains(.transcript(target)) else { return }
        if let active { markFailed(active) }
        cancel()
    }

    func clear() {
        activate(nil)
        histories = TimelineCache()
    }

    func activate(_ next: TranscriptBinding?) {
        guard binding != next else { return }
        cancel()
        if let binding { histories.save(timeline, for: binding) }
        binding = next
        timeline = next.map { histories.take($0) } ?? ConversationTimeline()
        issue = nil
    }

    func start(_ initial: TranscriptRead, client: MobileClient, scheduled: Bool,
               current: @escaping @MainActor () -> Bool) -> MobileStore.Reads.Ticket? {
        guard let key = binding else { return nil }
        let session = timeline.session
        if !reads.loading.contains(.transcript(key.target)) { active = initial }
        let ticket = reads.start(host: key.target.host, kind: .transcript, request: .transcript(key.target),
                                 scheduled: scheduled) { [weak self] in
            var read = initial
            while !Task.isCancelled {
                let selected = read == .tail ? nil : session
                do {
                    let result = try await client.transcript(key, read, session: selected)
                    guard let self, !Task.isCancelled, current(), self.binding == key else { return }
                    try self.timeline.apply(result.value, for: read)
                    self.markFailed(read)
                    self.issue = result.partial.map {
                        MobileError(.server, $0.message ?? "Incomplete conversation", hint: $0.hint, code: $0.code)
                    }
                    return
                } catch {
                    guard let self, !Task.isCancelled, current(), self.binding == key else { return }
                    let issue = error as? MobileError ?? MobileError(.offline, "Conversation unavailable.")
                    if let recovery = self.timeline.recover(from: read, issue: issue) {
                        read = recovery
                        continue
                    }
                    self.fail(read, issue)
                    return
                }
            }
        }
        if ticket == nil && !scheduled {
            fail(initial, MobileError(.server, "Other reads are in progress. Refresh again shortly."))
        }
        return ticket
    }

    private func fail(_ read: TranscriptRead, _ issue: MobileError) {
        self.issue = issue
        markFailed(read)
    }

    private func markFailed(_ read: TranscriptRead) {
        if case .full(let id) = read, timeline.events.contains(where: { $0.id == id && $0.truncated == true }) {
            timeline.failedFull.insert(id)
        }
    }
}

extension MobileStore {
    public var timeline: ConversationTimeline { transcripts.timeline }
    public var timelineError: MobileError? { transcripts.issue }
    public var loadingTimeline: Bool { timelineTarget.map { reads.loading.contains(.transcript($0)) } ?? false }
    public var timelineTarget: UnitReference? { transcripts.binding?.target }

    public func browseTimeline(at anchor: String) {
        transcripts.timeline.browse(at: anchor)
    }

    public func loadEarlier(anchor: String) async {
        guard let read = timeline.earlier, timeline.events.contains(where: { $0.id == ToolRun.event(anchor) }) else { return }
        transcripts.timeline.browse(at: anchor)
        await perform(read)
    }

    public func loadFullMessage(_ id: String) async {
        guard timeline.events.contains(where: { $0.id == id && $0.truncated == true }) else { return }
        await perform(.full(id))
    }

    public func jumpToLatest() async { await perform(.tail) }

    public func resumeLive() async {
        guard !Task.isCancelled, let read = transcripts.timeline.resumeLive() else { return }
        await perform(read)
    }

    private func perform(_ read: TranscriptRead) async {
        guard !Task.isCancelled else { return }
        transcripts.cancel()
        if let ticket = requestTranscript(read, scheduled: false) { await reads.wait(for: ticket) }
    }

    func refreshSelection(scheduled: Bool) -> Reads.Ticket? {
        guard let target = selectedUnit else { return nil }
        if unit(target)?.isCommand == true {
            transcripts.activate(nil)
            cancelOutput(target)
            return nil
        }
        guard prefersTimeline, capabilities.contains(.transcript), let status = unit(target),
              let current = status.reference(on: target.host) else {
            transcripts.activate(nil)
            return requestOutput(target, scheduled: scheduled)
        }
        if timelineTarget != target { cancelOutput(target) }
        let key = TranscriptBinding(current, status)
        transcripts.activate(key)
        guard availability(of: .transcript, on: target.host) == .available else {
            transcripts.interrupt()
            return nil
        }
        guard !loadingTimeline, let read = timeline.refresh else { return nil }
        return requestTranscript(read, scheduled: scheduled)
    }

    func requestTranscript(_ initial: TranscriptRead, scheduled: Bool) -> Reads.Ticket? {
        guard let target = timelineTarget, let client, !Task.isCancelled,
              availability(of: .transcript, on: target.host) == .available else { return nil }
        let current = generation
        return transcripts.start(initial, client: client, scheduled: scheduled) { [weak self] in
            self?.generation == current
        }
    }
}
