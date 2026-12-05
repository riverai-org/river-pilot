import Foundation
import Testing

@testable import RiverPilotKit

struct ConnectionNoticeTests {
    let start = Date(timeIntervalSince1970: 1_000)

    @Test func briefReconnectsDoNotShowAConnectionWarning() {
        var notice = ConnectionNotice()
        notice.update(available: false, at: start)
        #expect(!notice.isVisible(at: start.addingTimeInterval(7.9)))
        notice.update(available: true, at: start.addingTimeInterval(5))
        #expect(!notice.isVisible(at: start.addingTimeInterval(20)))
    }

    @Test func sustainedFailureShowsOnceWithoutRestartingOnRetries() {
        var notice = ConnectionNotice()
        notice.update(available: false, at: start)
        notice.update(available: false, at: start.addingTimeInterval(5))
        #expect(notice.isVisible(at: start.addingTimeInterval(8)))
        notice.update(available: false, at: start.addingTimeInterval(30))
        #expect(notice.unavailableSince == start)
    }

    @Test func briefHandshakesDoNotHideAnUnstableConnectionForever() {
        var notice = ConnectionNotice()
        notice.update(available: false, at: start)
        notice.update(available: true, at: start.addingTimeInterval(4))
        notice.update(available: false, at: start.addingTimeInterval(6))
        #expect(notice.isVisible(at: start.addingTimeInterval(8)))
        notice.update(available: true, at: start.addingTimeInterval(10))
        notice.update(available: false, at: start.addingTimeInterval(45))
        #expect(!notice.isVisible(at: start.addingTimeInterval(46)))
        #expect(notice.isVisible(at: start.addingTimeInterval(53)))
    }
}
