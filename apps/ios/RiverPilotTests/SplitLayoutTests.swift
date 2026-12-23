import CoreGraphics
import RiverPilotKit
import Testing
import UIKit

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
        fold.extraTop = 0
        #expect(fold.topClearance == 28)
    }

    @Test func topBarOcclusionClearanceIgnoresSideStatusAreasAndDetailPaneCutouts() {
        // iPhone Duo unfolded landscape: 951x669, right safe area 84pt holds the status strip at (867, 0, 84, 124).
        let duoWideSize = CGSize(width: 951, height: 669)
        let duoWideSafe = UIEdgeInsets(top: 0, left: 0, bottom: 34, right: 84)
        let rightStatusStrip = CGRect(x: 867, y: 0, width: 84, height: 124)
        let detailCameraCutout = CGRect(x: 677.33, y: 21, width: 58, height: 37)
        #expect(
            SplitLogic.topBarOcclusionClearance(
                windowSize: duoWideSize, safeArea: duoWideSafe,
                occlusions: [rightStatusStrip, detailCameraCutout],
                twoPane: true, listWidth: 340
            ) == 0,
            "Right-edge status strip inside safeArea.right and detail-pane camera must not push the sidebar bar down"
        )
        #expect(
            SplitLogic.topBarCornerClearance(windowSize: duoWideSize, safeArea: duoWideSafe) == 28,
            "Unfolded Duo wide clears the top-leading rounded corner without excess gap"
        )

        // Leading-edge safe-area occlusion (e.g. rotated side status bar or landscape Dynamic Island).
        let leadingSafe = UIEdgeInsets(top: 0, left: 84, bottom: 34, right: 0)
        #expect(
            SplitLogic.topBarOcclusionClearance(
                windowSize: duoWideSize, safeArea: leadingSafe,
                occlusions: [CGRect(x: 0, y: 0, width: 84, height: 124)],
                twoPane: true, listWidth: 340
            ) == 0
        )
        #expect(SplitLogic.topBarCornerClearance(windowSize: duoWideSize, safeArea: leadingSafe) == 0)

        // iPhone Duo closed (466x678, right safe area 84pt) and unfolded tall (669x951, top safe area 82pt).
        let duoClosedSize = CGSize(width: 466, height: 678)
        let duoClosedSafe = UIEdgeInsets(top: 0, left: 0, bottom: 34, right: 84)
        #expect(
            SplitLogic.topBarOcclusionClearance(
                windowSize: duoClosedSize, safeArea: duoClosedSafe,
                occlusions: [CGRect(x: 399.67, y: 29.33, width: 37, height: 37), CGRect(x: 382, y: 0, width: 84, height: 174)],
                twoPane: false, listWidth: 340
            ) == 0
        )
        #expect(SplitLogic.topBarCornerClearance(windowSize: duoClosedSize, safeArea: duoClosedSafe) == 0)

        let duoTallSize = CGSize(width: 669, height: 951)
        let duoTallSafe = UIEdgeInsets(top: 82, left: 0, bottom: 34, right: 0)
        #expect(
            SplitLogic.topBarOcclusionClearance(
                windowSize: duoTallSize, safeArea: duoTallSafe,
                occlusions: [CGRect(x: 525, y: 0, width: 144, height: 82)],
                twoPane: false, listWidth: 340
            ) == 0
        )
        #expect(SplitLogic.topBarCornerClearance(windowSize: duoTallSize, safeArea: duoTallSafe) == 0)

        // An active cutout that genuinely overlaps the root top bar inside the safe area still adds clearance.
        let overlappingCutout = CGRect(x: 120, y: 10, width: 30, height: 30)
        #expect(
            SplitLogic.topBarOcclusionClearance(
                windowSize: duoWideSize, safeArea: duoWideSafe,
                occlusions: [overlappingCutout],
                twoPane: true, listWidth: 340
            ) == 44
        )
    }

    @Test func keyboardCoverageRejectsPhantomZeroHeightAndOffscreenFrames() {
        let duoWide = CGRect(x: 0, y: 0, width: 951, height: 669)
        let duoTall = CGRect(x: 0, y: 0, width: 669, height: 951)
        let duoClosed = CGRect(x: 0, y: 0, width: 466, height: 678)

        // Real docked software keyboards and hardware shortcut bars cover the bottom.
        #expect(SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 405, width: 951, height: 264), in: duoWide))
        #expect(SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 374, width: 466, height: 304), in: duoClosed))
        #expect(SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 977, width: 1376, height: 55), in: CGRect(x: 0, y: 0, width: 1376, height: 1032)))

        // Phantom iOS 27 Duo notifications on rotation / fold transitions must not hide the dock.
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 669, width: 951, height: 0), in: duoWide))
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 273, y: -24, width: 662.43, height: 0), in: duoWide))
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 951, width: 669, height: 0), in: duoTall))
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 1926, width: 653.64, height: 0), in: duoClosed))
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 1733.37, width: 929.03, height: 192.63), in: duoClosed))

        // Dismissed (below window), tiny edge overlaps (< 24pt), and mid-screen floating keyboards do not cover the bottom dock.
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 669, width: 951, height: 264), in: duoWide))
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 0, y: 660, width: 951, height: 264), in: duoWide))
        #expect(!SplitLogic.keyboardCoversBottom(frame: CGRect(x: 500, y: 300, width: 320, height: 250), in: CGRect(x: 0, y: 0, width: 1376, height: 1032)))
    }

    @Test func foldReaderIgnoresPhantomKeyboardWillShowAndTracksRealKeyboard() {
        let fold = FoldState()
        let reader = FoldReaderView(fold: fold)
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 951, height: 669))
        reader.frame = window.bounds
        window.addSubview(reader)
        window.layoutIfNeeded()
        defer { reader.removeFromSuperview() }

        // Phantom zero-height keyboardWillShow on Duo unfold/rotation leaves dock visible.
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 273, y: -24, width: 662.43, height: 0))])
        #expect(!fold.keyboardCoversBottom)

        // Real docked keyboard hides the dock.
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 405, width: 951, height: 264))])
        #expect(fold.keyboardCoversBottom)

        // A subsequent phantom zero-height show or hide clears keyboard coverage.
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 669, width: 951, height: 0))])
        #expect(!fold.keyboardCoversBottom)

        // Floating keyboard positioned only over the right detail pane does not hide the left sidebar's dock.
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 500, y: 450, width: 380, height: 219))])
        #expect(!fold.keyboardCoversBottom)

        // Real show followed by normal hide + UIKit's trailing didChangeFrame at screen bottom
        // must not falsely re-hide the dock when the window subsequently grows taller (e.g. fold or rotate).
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 405, width: 951, height: 264))])
        #expect(fold.keyboardCoversBottom)
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillHideNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 669, width: 951, height: 264))])
        NotificationCenter.default.post(
            name: UIResponder.keyboardDidHideNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 669, width: 951, height: 264))])
        NotificationCenter.default.post(
            name: UIResponder.keyboardDidChangeFrameNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 669, width: 951, height: 264))])
        #expect(!fold.keyboardCoversBottom)

        // Growing taller into Duo tall (669x951) after an offscreen show or hide must keep the dock visible.
        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 669, width: 951, height: 264))])
        window.frame = CGRect(x: 0, y: 0, width: 669, height: 951)
        reader.frame = window.bounds
        reader.setNeedsLayout()
        window.layoutIfNeeded()
        #expect(!fold.keyboardCoversBottom)
    }

    @Test func listWidthChangesNotifyFoldReader() {
        let fold = FoldState()
        var notifications = 0
        fold.onListWidthChange = { notifications += 1 }
        fold.listWidth = SplitLogic.defaultListWidth
        #expect(notifications == 0)
        fold.listWidth = 420
        #expect(notifications == 1)
    }
}
