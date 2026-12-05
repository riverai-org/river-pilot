import Foundation
import Testing

@testable import RiverPilotKit

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct CacheBaselineTests {
    @Test func reopeningAThreadKeepsItsLoadedMessagesWithoutWaiting() async throws {
        let socket = ScriptedSocket()
        socket.responder = FakeHost.responder()
        let opener = ScriptedOpener()
        opener.enqueue(socket)
        let store = ThreadStore(relay: makeRelay(opener))
        store.start()
        defer { store.stop() }
        #expect(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let loaded = store.transcript(key).items
        store.releaseTranscript(key)
        store.ensureTranscript(key)
        #expect(store.transcript(key).loaded)
        #expect(store.transcript(key).items == loaded)
    }
}
