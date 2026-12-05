import Foundation
import Testing

@testable import RiverPilotKit

struct ActionOutcomeTests {
    @Test(arguments: [
        (RelayError.insecureURL(URL(string: "ws://relay.test")!), ActionOutcome.unknown),
        (.notConnected(call: "act", host: "host"), .notSent),
        (.connectionLost(call: "act", host: "host"), .unknown),
        (.hostError(call: "act", host: "host", message: "An error from the host or relay"), .unknown),
        (.connectTimedOut(seconds: 5), .unknown),
        (.certificateRejected("fixture"), .unknown),
        (.closed, .unknown),
    ])
    func everyRelayFailureUsesTheSameClassification(error: RelayError, expected: ActionOutcome) {
        #expect(ActionOutcome(error: error) == expected)
    }

    @Test func untypedFailuresCannotProveRefusal() {
        let error = NSError(domain: "fixture", code: 1, userInfo: [NSLocalizedDescriptionKey: "hostError: refused"])
        #expect(ActionOutcome(error: error) == .unknown)
        #expect(ActionOutcome(error: CancellationError()) == .unknown)
    }
}
