import CoreGraphics
import RiverPilotKit
import Testing

@testable import RiverPilot

@MainActor
struct SplitLayoutTests {
    @Test func aWindowIsTwoPanesFromEightHundredPoints() {
        #expect(SplitLogic.mode(width: 799.5) == .single)
        #expect(SplitLogic.mode(width: 800) == .twoPane)
        // The Duo: closed, unfolded tall, unfolded wide.
        #expect(SplitLogic.mode(width: 466) == .single)
        #expect(SplitLogic.mode(width: 669) == .single)
        #expect(SplitLogic.mode(width: 951) == .twoPane)
    }

    @Test func theListStaysBetweenItsLimitsAndLeavesThePaneBesideItRoom() {
        #expect(SplitLogic.clamp(100, total: 951) == 300)
        #expect(SplitLogic.clamp(400, total: 951) == 400)
        #expect(SplitLogic.clamp(900, total: 951) == 485)
        // 800 wide: the pane beside the list keeps 320.
        #expect(SplitLogic.clamp(900, total: 800) == 480)
        #expect(SplitLogic.clamp(900, total: 500) == 300)
    }

    @Test func theDividerSnapsAtTheDefaultAndAtTheSeam() {
        #expect(SplitLogic.detents(total: 951, seam: nil) == [340])
        #expect(SplitLogic.detents(total: 951, seam: 475) == [340, 475])
        // A seam the list cannot reach, or one on the default, adds nothing.
        #expect(SplitLogic.detents(total: 951, seam: 600) == [340])
        #expect(SplitLogic.detents(total: 951, seam: 200) == [340])
        #expect(SplitLogic.detents(total: 951, seam: 340.5) == [340])

        let free = SplitLogic.resolve(400, total: 951, seam: 475)
        #expect(free.width == 400 && free.detent == nil)
        let standard = SplitLogic.resolve(346, total: 951, seam: 475)
        #expect(standard.width == 340 && standard.detent == 340)
        let seam = SplitLogic.resolve(468, total: 951, seam: 475)
        #expect(seam.width == 475 && seam.detent == 475)
        let past = SplitLogic.resolve(484, total: 951, seam: 475)
        #expect(past.width == 484 && past.detent == nil)
        let noSeam = SplitLogic.resolve(470, total: 951, seam: nil)
        #expect(noSeam.width == 470 && noSeam.detent == nil)
        #expect(SplitLogic.resolve(10, total: 951, seam: nil).width == 300)
    }

    @Test func unfoldingOpensTheLastThreadThenTheChiefThenNothing() {
        let last = ThreadKey(host: "h", thread: "last")
        let chief = ThreadKey(host: "h", thread: "chief")
        #expect(SplitLogic.unfoldTarget(lastActive: last, chief: chief) { _ in true } == last)
        #expect(SplitLogic.unfoldTarget(lastActive: last, chief: chief) { $0 == chief } == chief)
        #expect(SplitLogic.unfoldTarget(lastActive: nil, chief: chief) { _ in true } == chief)
        #expect(SplitLogic.unfoldTarget(lastActive: last, chief: chief) { _ in false } == nil)
        #expect(SplitLogic.unfoldTarget(lastActive: nil, chief: nil) { _ in true } == nil)
        #expect(SplitLogic.decode(SplitLogic.encode(last)) == last)
        #expect(SplitLogic.decode("no key") == nil)
        #expect(SplitLogic.decode(nil) == nil)
    }

    @Test func aRowOfTheListReplacesThePageBesideItAndThePageItselfPushes() {
        let a = Route.thread(ThreadKey(host: "h", thread: "a"))
        let b = Route.thread(ThreadKey(host: "h", thread: "b"))
        #expect(SplitLogic.replacing(old: [a], new: [a, b], fromList: true) == [b])
        #expect(SplitLogic.replacing(old: [a], new: [a, b], fromList: false) == nil)
        // The first page opened, a pop, and a replacement are left alone.
        #expect(SplitLogic.replacing(old: [], new: [a], fromList: true) == nil)
        #expect(SplitLogic.replacing(old: [a, b], new: [a], fromList: true) == nil)
        #expect(SplitLogic.replacing(old: [a], new: [b], fromList: true) == nil)
    }

    @Test func topClearanceTakesMaxOfRoundedCornerAndCameraOcclusion() {
        let fold = FoldState()
        fold.cornerTop = 12
        fold.extraTop = 26
        #expect(fold.topClearance == 26)
        fold.cornerTop = 28
        #expect(fold.topClearance == 28)
    }
}
