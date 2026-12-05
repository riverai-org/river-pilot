import Foundation

public struct ConnectionNotice: Sendable {
    public private(set) var available = false
    public private(set) var unavailableSince: Date?
    public private(set) var recoveredAt: Date?

    public init() {}

    public mutating func update(available: Bool, at now: Date) {
        if available {
            if recoveredAt == nil { recoveredAt = now }
        } else {
            if let recoveredAt, now.timeIntervalSince(recoveredAt) >= 30 {
                unavailableSince = now
            } else if unavailableSince == nil {
                unavailableSince = now
            }
            recoveredAt = nil
        }
        self.available = available
    }

    public func isVisible(at now: Date) -> Bool {
        !available && unavailableSince.map { now.timeIntervalSince($0) >= 8 } == true
    }
}
