import Foundation
import Synchronization
import Darwin

final class ExplorerWatcher: Sendable {
    private struct State {
        var failed: Set<String> = []
        var opening: Set<String> = []
        var sources: [String: DispatchSourceFileSystemObject] = [:]
        var paths: Set<String> = []
        var priority: Set<String> = []
        var dirty: Set<String> = []
        var delivery: DispatchWorkItem?
        var fallback: DispatchSourceTimer?
        var fallbackIndex = 0
    }
    private let state = Mutex(State())
    private let queue = DispatchQueue(label: "airship.explorer.events", qos: .utility)
    private let openQueue = DispatchQueue(label: "airship.explorer.watch-open", qos: .utility, attributes: .concurrent)
    private let openFile: @Sendable (String) -> Int32
    private let notifyAdded: Bool
    private let changed: @Sendable (Set<String>) -> Void

    init(notifyAdded: Bool = true, openFile: @escaping @Sendable (String) -> Int32 = { open($0, O_EVTONLY | O_NONBLOCK | O_CLOEXEC) }, changed: @escaping @Sendable (Set<String>) -> Void) {
        self.notifyAdded = notifyAdded; self.openFile = openFile; self.changed = changed
    }

    deinit {
        state.withLock { state in
            state.delivery?.cancel(); state.fallback?.cancel()
            for source in state.sources.values { source.cancel() }
        }
    }

    func configure(_ paths: Set<String>, priority: Set<String> = []) {
        queue.async { [weak self] in
            guard let self else { return }
            self.state.withLock { state in
                let added = paths.subtracting(state.paths)
                state.failed.formIntersection(paths)
                state.paths = paths
                state.priority = priority
                let admitted = Set(self.ordered(state).prefix(128))
                for path in state.sources.keys where !admitted.contains(path) { state.sources.removeValue(forKey: path)?.cancel() }
                for path in state.sources.keys where !paths.contains(path) { state.sources.removeValue(forKey: path)?.cancel() }
                self.install(&state)
                if self.notifyAdded { self.changedSoon(added, state: &state) }
            }
        }
    }

    private func ordered(_ state: State) -> [String] {
        state.paths.sorted { lhs, rhs in
            let a = state.priority.contains(lhs), b = state.priority.contains(rhs)
            return a == b ? lhs < rhs : a
        }
    }

    private func install(_ state: inout State) {
        for path in ordered(state).prefix(128) where state.sources[path] == nil && !state.opening.contains(path) && !state.failed.contains(path) && state.opening.count < 2 {
            state.opening.insert(path)
            let openFile = self.openFile
            openQueue.async { [weak self] in
                let descriptor = openFile(path)
                guard let self else { if descriptor >= 0 { close(descriptor) }; return }
                self.queue.async {
                    self.state.withLock { state in
                        state.opening.remove(path)
                        guard descriptor >= 0 else { state.failed.insert(path); self.install(&state); return }
                        guard state.paths.contains(path), state.sources[path] == nil else { close(descriptor); self.install(&state); return }
                        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: descriptor, eventMask: [.write, .extend, .attrib, .delete, .rename, .revoke], queue: self.queue)
                        source.setCancelHandler { close(descriptor) }
                        source.setEventHandler { [weak self] in
                            guard let self else { return }
                            self.state.withLock { state in
                                guard let source = state.sources[path] else { return }
                                if !source.data.intersection([.delete, .rename, .revoke]).isEmpty {
                                    state.sources.removeValue(forKey: path)?.cancel()
                                    self.install(&state)
                                }
                                self.changedSoon([path], state: &state)
                            }
                        }
                        state.sources[path] = source
                        source.resume()
                        self.install(&state)
                    }
                }
            }
        }
        if state.paths.count > state.sources.count, state.fallback == nil {
            let timer = DispatchSource.makeTimerSource(queue: queue)
            timer.schedule(deadline: .now() + 30, repeating: 30, leeway: .seconds(3))
            timer.setEventHandler { [weak self] in
                guard let self else { return }
                self.state.withLock { state in
                    let missing = state.paths.subtracting(state.sources.keys).sorted()
                    guard !missing.isEmpty else { return }
                    let batch = (0..<min(32, missing.count)).map { missing[(state.fallbackIndex + $0) % missing.count] }
                    state.fallbackIndex = (state.fallbackIndex + batch.count) % missing.count
                    self.changedSoon(Set(batch), state: &state)
                    state.failed = []
                    self.install(&state)
                }
            }
            state.fallback = timer
            timer.resume()
        } else if state.paths.count == state.sources.count {
            state.fallback?.cancel(); state.fallback = nil
        }
        if state.paths.isEmpty { state.delivery?.cancel(); state.delivery = nil; state.dirty = [] }
    }

    private func changedSoon(_ paths: Set<String>, state: inout State) {
        state.dirty.formUnion(paths.intersection(state.paths))
        guard !state.dirty.isEmpty, state.delivery == nil else { return }
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            let paths = self.state.withLock { state in
                let paths = state.dirty.intersection(state.paths)
                state.dirty = []; state.delivery = nil
                return paths
            }
            if !paths.isEmpty { self.changed(paths) }
        }
        state.delivery = work
        queue.asyncAfter(deadline: .now() + .milliseconds(50), execute: work)
    }
}
