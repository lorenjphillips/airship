import Foundation
import Observation

public enum Availability: Equatable, Sendable {
    case unsupported, idle, loading, available, stale
}

@MainActor @Observable
final class ReadCoordinator<Kind: Hashable & Sendable, Request: Hashable & Sendable> {
    struct Slot: Hashable, Sendable {
        let host: String
        let kind: Kind
    }

    struct Ticket: Equatable, Sendable {
        let slot: Slot
        let id = UUID()
    }

    private struct Flight {
        let ticket: Ticket
        let request: Request
        let task: Task<Void, Never>
        var scheduled: Bool
        var waiters: [UUID: CheckedContinuation<Void, Never>] = [:]
    }

    @ObservationIgnored var didFinish: (() -> Void)?
    private var flights: [Slot: Flight] = [:]
    var loading: Set<Request> { Set(flights.values.map(\.request)) }

    var isFull: Bool { flights.count >= 2 }

    func start(host: String, kind: Kind, request: Request, scheduled: Bool = false,
               operation: @escaping @MainActor () async -> Void) -> Ticket? {
        let slot = Slot(host: host, kind: kind)
        if let current = flights[slot] {
            if current.request == request {
                if scheduled { flights[slot]?.scheduled = true }
                return current.ticket
            }
            finish(current.ticket, cancel: true)
        }
        guard !isFull else { return nil }
        let ticket = Ticket(slot: slot)
        let task = Task { [weak self] in
            if !Task.isCancelled { await operation() }
            self?.finish(ticket, cancel: false)
        }
        flights[slot] = Flight(ticket: ticket, request: request, task: task, scheduled: scheduled)
        return ticket
    }

    func wait(for ticket: Ticket) async {
        let id = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                guard let flight = flights[ticket.slot], flight.ticket == ticket, flight.waiters.count < 8 else {
                    continuation.resume()
                    return
                }
                flights[ticket.slot]?.waiters[id] = continuation
            }
        } onCancel: {
            Task { @MainActor [weak self] in self?.cancelWaiter(id, for: ticket) }
        }
    }

    func cancel(host: String, kind: Kind, request: Request) {
        if let flight = flights[Slot(host: host, kind: kind)], flight.request == request {
            finish(flight.ticket, cancel: true)
        }
    }

    func cancelAll() {
        for flight in flights.values { finish(flight.ticket, cancel: true) }
    }

    private func cancelWaiter(_ id: UUID, for ticket: Ticket) {
        guard flights[ticket.slot]?.ticket == ticket else { return }
        flights[ticket.slot]?.waiters.removeValue(forKey: id)?.resume()
        if let flight = flights[ticket.slot], flight.waiters.isEmpty, !flight.scheduled {
            finish(ticket, cancel: true)
        }
    }

    private func finish(_ ticket: Ticket, cancel: Bool) {
        guard flights[ticket.slot]?.ticket == ticket, let flight = flights.removeValue(forKey: ticket.slot) else { return }
        if cancel { flight.task.cancel() }
        for waiter in flight.waiters.values { waiter.resume() }
        if !cancel { didFinish?() }
    }
}
