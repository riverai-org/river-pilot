/// The shape of a heavy user's River Pilot store, measured read-only on one
/// host in November 2026: counts and byte lengths only. `SyntheticHost`
/// builds a store of this shape from invented text.
///
/// Byte quantiles are at `points`. `body` is the item's stored JSON,
/// `text` its `text`, `output` a tool call's `tool.output`.
public enum SyntheticShape {
    public static let points: [Double] = [0, 0.10, 0.25, 0.50, 0.75, 0.90, 0.95, 0.99, 0.999, 1]

    /// Items in each active or backlog thread, largest first.
    public static let liveItems: [Int] = [
        64067, 12895, 9465, 5918, 4341, 2361, 2004, 1877, 1589, 1361, 1356, 1282, 1142, 1111, 1106,
        1095, 1083, 1055, 732, 617, 419, 419, 232, 167, 83, 57, 28, 24, 0,
    ]
    public static let backlog = 1
    public static let retired = 1765
    public static let warps = 43
    /// Items in a retired thread, at `points`.
    public static let retiredItems: [Int] = [0, 34, 64, 146, 353, 920, 1722, 5918, 27852, 64067]

    public struct Kind: Sendable {
        public let name: String
        public let share: Double
        public let body: [Int]
        public let text: [Int]
        public let output: [Int]?
    }

    public static let kinds: [Kind] = [
        Kind(
            name: "tool", share: 0.481, body: [247, 1044, 1794, 3748, 8583, 18718, 28903, 43704, 105838, 1960438],
            text: [5, 381, 744, 1697, 4037, 8835, 13739, 20307, 50716, 947378],
            output: [0, 50, 115, 663, 2915, 7920, 12585, 20169, 49327, 947282]),
        Kind(
            name: "reasoning", share: 0.2741, body: [205, 246, 364, 521, 848, 1509, 2561, 6638, 16404, 98292],
            text: [0, 0, 135, 290, 614, 1276, 2322, 6379, 16040, 97547], output: nil),
        Kind(
            name: "assistant", share: 0.173, body: [217, 268, 291, 355, 505, 994, 1549, 3390, 7516, 32500],
            text: [0, 21, 41, 108, 254, 718, 1255, 3080, 7213, 30912], output: nil),
        Kind(
            name: "peer", share: 0.0502, body: [287, 480, 690, 865, 1310, 2219, 2963, 4921, 9519, 31969],
            text: [6, 158, 333, 415, 888, 1764, 2485, 4446, 9025, 30912], output: nil),
        Kind(
            name: "user", share: 0.0178, body: [208, 301, 406, 777, 2317, 4067, 6223, 11207, 23656, 57578],
            text: [0, 40, 84, 261, 1003, 1861, 2934, 5409, 11507, 28460], output: nil),
        Kind(
            name: "compaction", share: 0.0023, body: [240, 240, 240, 258, 281, 281, 281, 314, 314, 314],
            text: [17, 17, 17, 17, 17, 17, 17, 17, 17, 17], output: nil),
        Kind(
            name: "question", share: 0.001, body: [529, 800, 942, 1231, 1696, 2206, 2638, 3975, 6867, 6867],
            text: [15, 112, 176, 300, 531, 727, 889, 1465, 3149, 3149], output: nil),
        Kind(
            name: "error", share: 0.0006, body: [261, 298, 341, 418, 515, 518, 542, 1023, 1023, 1023],
            text: [48, 85, 123, 204, 266, 266, 291, 751, 751, 751], output: nil),
    ]

    /// Items that are assistant messages marked `notification`.
    public static let notificationShare = 0.0019

    /// Live `river-pilot-event` traffic: events a minute at p50, p90 and p99 of
    /// a day's minutes.
    public static let eventsPerMinute = (p50: 146, p90: 429, p99: 1112)

    /// The kinds of `river-pilot-event` payloads, with their share of events and
    /// mean bytes.
    public static let events: [(kind: String, share: Double, bytes: Int)] = [
        ("item", 0.378, 2113), ("modelItem", 0.146, 2545), ("tools", 0.116, 134), ("usage", 0.114, 131),
        ("retry", 0.058, 112), ("context", 0.056, 369), ("call", 0.056, 1692), ("command", 0.029, 764),
        ("placeholderItem", 0.016, 297), ("status", 0.015, 93),
    ]

    /// Open PRs in the host's index, and the rows a `dashboard` sends at most.
    public static let openPRs = 18
    public static let dashboardRows = 100
    /// `outstandingRequests` in a snapshot, and the bytes of each.
    public static let outstandingRequests = (count: 30, bytes: 395)
}
