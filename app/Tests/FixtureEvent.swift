import Foundation

struct FixtureEvent: Sendable {
    private let channel = AsyncStream<ContinuousClock.Instant>.makeStream(bufferingPolicy: .bufferingOldest(1))

    @MainActor static func waitUntil(by deadline: ContinuousClock.Instant = .now + .seconds(15), _ ready: () -> Bool) async throws -> Bool {
        while !ready() {
            guard ContinuousClock.now < deadline else { return false }
            try await Task.sleep(for: .milliseconds(5))
        }
        return ContinuousClock.now <= deadline
    }

    @MainActor static func followersExited(in directory: URL, legacy: URL? = nil, _ children: () -> [Int32]) async throws -> Bool {
        let exited = try await waitUntil(by: .now + .seconds(4)) {
            let pids = children()
            return !pids.isEmpty && pids.allSatisfy { $0 > 0 && kill($0, 0) == -1 && errno == ESRCH }
        }
        return exited && [directory, legacy].compactMap { $0 }.allSatisfy {
            !FileManager.default.fileExists(atPath: $0.appendingPathComponent("late-exit").path)
        }
    }

    func signal() {
        channel.continuation.yield(.now)
        channel.continuation.finish()
    }

    @discardableResult
    func wait(_ name: String, file: StaticString = #fileID, line: UInt = #line) async -> ContinuousClock.Instant {
        let timeout = Task {
            try await Task.sleep(for: .seconds(15))
            channel.continuation.finish()
        }
        defer { timeout.cancel() }
        for await instant in channel.stream { return instant }
        preconditionFailure("Timed out after 15 s waiting for \(name)", file: file, line: line)
    }
}

struct FixtureMarker {
    let path: URL

    func waitWhileStallingMainActor(_ start: () -> Void) throws {
        try Data().write(to: path)
        let file = try FileHandle(forReadingFrom: path)
        let written = DispatchSemaphore(value: 0)
        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: file.fileDescriptor, eventMask: .extend, queue: .global())
        source.setEventHandler { written.signal() }
        source.setRegistrationHandler {
            if let count = try? file.seekToEnd(), count > 0 { written.signal() }
        }
        source.setCancelHandler { try? file.close() }
        source.activate()
        defer { source.cancel() }
        start()
        precondition(written.wait(timeout: .now() + 15) == .success, "No fixture write to \(path.lastPathComponent)")
    }
}
