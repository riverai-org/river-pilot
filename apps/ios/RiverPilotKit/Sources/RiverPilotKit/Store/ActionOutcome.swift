public enum ActionOutcome: Equatable, Sendable {
    case refused, notSent, unknown

    public init(error: any Error) {
        if case RelayError.notConnected = error {
            self = .notSent
        } else {
            self = .unknown
        }
    }
}
