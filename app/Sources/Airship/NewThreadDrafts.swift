import Foundation

struct SavedThreadDraft: Codable, Equatable, Sendable {
    let owner: UUID?
    let target: LaunchTarget
    let text: String
    let files: [String]?
    var requestID: String?
    var attempt: LaunchAttempt?
    let awaitsFolder: Bool?
}

@MainActor final class NewThreadDrafts {
    private let writer: NewThreadWriter
    private var pending: (draft: SavedThreadDraft, timer: Task<Void, Never>)?
    var delay: Duration = .milliseconds(300)

    init(_ preferences: UserDefaults) { writer = NewThreadWriter(preferences) }

    func schedule(_ draft: SavedThreadDraft) {
        pending?.timer.cancel()
        let timer = Task { [weak self, delay] in
            do { try await Task.sleep(for: delay) } catch { return }
            guard !Task.isCancelled, let self, let draft = self.pending?.draft else { return }
            self.pending = nil
            self.writer.save(draft)
        }
        pending = (draft, timer)
    }

    func flush(_ draft: SavedThreadDraft) {
        pending?.timer.cancel()
        pending = nil
        writer.save(draft)
        writer.drain()
    }

    func settle() async {
        await pending?.timer.value
        writer.drain()
    }

    func load() -> SavedThreadDraft? {
        writer.drain()
        return writer.load()
    }

    func finish(owner: UUID, requestID: String) {
        writer.finish(owner: owner, requestID: requestID)
        writer.drain()
    }
}

private final class NewThreadWriter {
    private let preferences: UserDefaults
    private let queue = DispatchQueue(label: "airship.new-thread", qos: .utility)

    init(_ preferences: UserDefaults) { self.preferences = preferences }

    func drain() { queue.sync {} }

    func load() -> SavedThreadDraft? {
        guard let data = preferences.data(forKey: AirshipStore.draftKey) else { return nil }
        return try? JSONDecoder().decode(SavedThreadDraft.self, from: data)
    }

    func save(_ draft: SavedThreadDraft) { queue.async(execute: DispatchWorkItem { self.write(draft) }) }

    private func write(_ draft: SavedThreadDraft) {
        if let data = try? JSONEncoder().encode(draft) {
            preferences.set(data, forKey: AirshipStore.draftKey)
        }
    }

    func finish(owner: UUID, requestID: String) {
        queue.async(execute: DispatchWorkItem {
            guard var saved = self.load() else { return }
            if saved.owner == owner {
                self.preferences.removeObject(forKey: AirshipStore.draftKey)
            } else if saved.requestID == requestID {
                saved.requestID = nil
                saved.attempt = nil
                self.write(saved)
            }
        })
    }
}
