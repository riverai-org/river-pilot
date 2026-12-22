import XCTest

/// Tier 3: the app against `river-pilot-fake-host`, which serves it as a River Pilot
/// daemon does, over TLS pinned by a pairing link. `scripts/ios-test.sh e2e`
/// starts it on loopback ports it picks, passes its control URL in
/// `RIVER_PILOT_E2E_CONTROL`, and runs on a new simulator, so the first test pairs
/// through the pairing screen and the others find the app paired.
final class RiverPilotUITests: XCTestCase {
    static let ship = "11111111-1111-4111-8111-111111111111"
    static let review = "22222222-2222-4222-8222-222222222222"
    static let janitor = "33333333-3333-4333-8333-333333333333"

    private var launched: XCUIApplication?
    /// The launched app; a test that reaches this without setUp finishing is
    /// a test-harness bug, reported as a failure rather than a trap.
    var app: XCUIApplication {
        if let launched { return launched }
        XCTFail("setUp did not launch the app")
        return MainActor.assumeIsolated { XCUIApplication() }
    }
    var control = URL(string: "http://127.0.0.1:0")!

    override func setUpWithError() throws {
        continueAfterFailure = false
        let environment = ProcessInfo.processInfo.environment
        guard let control = environment["RIVER_PILOT_E2E_CONTROL"].flatMap(URL.init(string:)) else {
            throw XCTSkip("RIVER_PILOT_E2E_CONTROL is unset; run through scripts/ios-test.sh e2e")
        }
        self.control = control
        try post("reset")
        try post("connect")
        let pairing = FakeHostPairing(control: control)
        launched = try MainActor.assumeIsolated {
            let app = XCUIApplication()
            app.launchArguments += ["-dictation-test", "-ui-testing"]
            app.launch()
            try pairing.pairIfAsked(app)
            Self.showThreads(in: app)
            return app
        }
    }

    /// The app opens on Threads.
    @MainActor
    static func showThreads(in app: XCUIApplication) {
        let tab = app.buttons["tab-threads"].firstMatch
        XCTAssertTrue(tab.waitForExistence(timeout: 15), "the tab bar shows once the app is paired")
        if !tab.isSelected { tab.tap() }
    }

    @MainActor
    func showThreads() {
        Self.showThreads(in: app)
    }

    override func tearDownWithError() throws {
        let app = launched
        launched = nil
        MainActor.assumeIsolated { app?.terminate() }
    }

    @discardableResult
    func post(_ path: String, body: Data? = nil) throws -> Data {
        var request = URLRequest(url: control.appendingPathComponent(path))
        request.httpMethod = "POST"
        request.httpBody = body
        return try send(request)
    }

    func calls() throws -> [[String: Any]] {
        let data = try send(URLRequest(url: control.appendingPathComponent("calls")))
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
    }

    private func send(_ request: URLRequest) throws -> Data {
        let done = expectation(description: request.url!.path)
        let box = ResultBox()
        URLSession.shared.dataTask(with: request) { data, response, error in
            if let error {
                box.set(.failure(error))
            } else if let data, (response as? HTTPURLResponse)?.statusCode == 200 {
                box.set(.success(data))
            } else {
                box.set(.failure(URLError(.badServerResponse)))
            }
            done.fulfill()
        }.resume()
        wait(for: [done], timeout: 5)
        return try box.get()
    }

    func waitForCall(_ name: String, timeout: TimeInterval = 10, where predicate: ([String: Any]) -> Bool = { _ in true }) throws -> [String: Any] {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if let call = try calls().first(where: { $0["call"] as? String == name && predicate($0) }) { return call }
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
        XCTFail("no matching \(name) call reached the fake host within \(timeout)s; calls: \(try calls().map { "\($0["call"] ?? "") \($0["args"] ?? "")" })")
        throw XCTSkip("unreachable")
    }

    @MainActor
    func openShip() {
        showThreads()
        let row = app.buttons["thread-\(Self.ship)"].firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 10), "the fixture thread list loads")
        row.tap()
        XCTAssertTrue(app.textFields["composer"].firstMatch.waitForExistence(timeout: 5))
    }

    /// "Prompt 2" is in the turns the fake host serves from
    /// `crates/sync/fixtures` and in no transcript page.
    @MainActor
    func testAThreadShowsItsCachedTurnsWhenItsTranscriptCannotLoadAndAfterARelaunch() throws {
        try post("fail/transcript_page")
        openShip()
        _ = try waitForCall("transcript_page")
        XCTAssertTrue(
            app.staticTexts["Prompt 2"].firstMatch.waitForExistence(timeout: 10),
            "the thread shows the turns its host's cache holds while its transcript cannot load")

        app.terminate()
        try post("reset")
        for call in ["transcript_page", "directory", "sync", "turns"] { try post("fail/\(call)") }
        app.launch()
        openShip()
        _ = try waitForCall("transcript_page")
        XCTAssertTrue(
            app.staticTexts["Prompt 2"].firstMatch.waitForExistence(timeout: 10),
            "after a relaunch the turns come from the cache file: the host answers no call that carries them")
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "turns" }, "a cache that holds a thread's turns asks for none")
    }

    /// The host refuses every socket while the app launches again, so the
    /// second launch never connects.
    @MainActor
    func testALaunchWithNoConnectionListsTheLastSidebarAndOpensAThreadFromTheCache() throws {
        _ = try waitForCall("snapshot")
        try post("fail/transcript_page")
        openShip()
        XCTAssertTrue(app.staticTexts["Prompt 2"].firstMatch.waitForExistence(timeout: 10), "the cache holds the thread's turns")

        app.terminate()
        try post("disconnect")
        app.launch()
        showThreads()
        let rows = [Self.ship, Self.review, Self.janitor].map { app.buttons["thread-\($0)"].firstMatch }
        XCTAssertTrue(rows[2].waitForExistence(timeout: 5), "the list shows with no connection")
        XCTAssertTrue(app.staticTexts["River Pilot"].firstMatch.exists, "the warp section header")
        XCTAssertLessThan(rows[0].frame.minY, rows[1].frame.minY, "the desktop's order")
        XCTAssertLessThan(rows[1].frame.minY, rows[2].frame.minY, "the desktop's order")
        openShip()
        XCTAssertTrue(
            app.staticTexts["Prompt 2"].firstMatch.waitForExistence(timeout: 10), "a thread opened before opens from the cache")
    }

    @MainActor
    func testConnectListsThreadsAndLoadsTheTranscript() throws {
        XCTAssertTrue(app.buttons["thread-\(Self.ship)"].firstMatch.waitForExistence(timeout: 10))
        XCTAssertTrue(app.staticTexts["River Pilot"].firstMatch.exists, "the warp section header")
        _ = try waitForCall("snapshot")
        openShip()
        _ = try waitForCall("transcript_page")
        XCTAssertTrue(app.staticTexts["Port the mobile web client to Swift."].firstMatch.waitForExistence(timeout: 5), "the transcript page renders")
        let queued = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Queued")).firstMatch
        XCTAssertTrue(queued.waitForExistence(timeout: 5), "the queued message shows")
    }

    @MainActor
    func testWorkExpandsInPlaceWithoutReloadingTheCachedTranscript() throws {
        openShip()
        _ = try waitForCall("transcript_page")
        let work = app.buttons["work-r1"].firstMatch
        XCTAssertTrue(work.waitForExistence(timeout: 5))
        XCTAssertTrue(app.descendants(matching: .any)["assistant-a1"].firstMatch.exists, "the reply shows in the conversation")
        XCTAssertFalse(app.buttons["reasoning-r1"].firstMatch.exists)
        work.tap()
        let reasoningStep = app.buttons["reasoning-r1"].firstMatch
        XCTAssertTrue(reasoningStep.waitForExistence(timeout: 5), "the work expands directly in place")
        XCTAssertFalse(app.buttons["work-show-all"].firstMatch.exists, "work stays inline without a separate work-details page")
        reasoningStep.tap()
        let thoughtText = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "Reading relay.ts first.")).firstMatch
        XCTAssertTrue(thoughtText.waitForExistence(timeout: 5))
        XCTAssertTrue(app.textFields["composer"].firstMatch.exists)
        work.tap()
        XCTAssertTrue(reasoningStep.waitForNonExistence(timeout: 5))
        XCTAssertTrue(app.descendants(matching: .any)["assistant-a1"].firstMatch.exists)
        XCTAssertTrue(app.textFields["composer"].firstMatch.isHittable)
        let pages = try calls().filter { $0["call"] as? String == "transcript_page" }
        XCTAssertEqual(pages.count, 1)
        try post("events/10")
        XCTAssertTrue(app.descendants(matching: .any)["assistant-n1"].firstMatch.waitForExistence(timeout: 5))
    }

    /// Hittable and below the navigation bar, which XCUITest counts as
    /// hittable though a tap there lands on the bar.
    @MainActor
    func onScreen(_ element: XCUIElement) -> Bool {
        element.exists && element.isHittable && element.frame.minY >= app.navigationBars.firstMatch.frame.maxY
    }

    /// Lets a swipe's coasting end, so a tap lands on a still view instead of stopping it.
    func settle() {
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
    }

    /// Serves the fixture thread as 400 replies with no snapshot items, and
    /// drops the app's socket so the snapshot it takes on reconnecting drops
    /// the fixture's.
    @MainActor
    func serveHistory() throws {
        try post("history/400")
        try reconnect()
    }

    @MainActor
    private func reconnect() throws {
        let snapshots = try calls().filter { $0["call"] as? String == "snapshot" }.count
        try post("disconnect")
        try post("connect")
        let deadline = Date().addingTimeInterval(30)
        while try calls().filter({ $0["call"] as? String == "snapshot" }).count <= snapshots, Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
        XCTAssertGreaterThan(try calls().filter { $0["call"] as? String == "snapshot" }.count, snapshots, "the app took a fresh snapshot")
    }

    /// Each "Load earlier" puts 40 older replies above; the reply on top of
    /// the screen when it was tapped stays where it was, and the button is
    /// reached again by scrolling up.
    @MainActor
    func testLoadEarlierKeepsTheTopReplyInPlace() throws {
        try serveHistory()
        openShip()
        let transcript = app.scrollViews.firstMatch
        let earlier = app.buttons["load-earlier"].firstMatch
        for page in 1...5 {
            for _ in 0..<60 where !onScreen(earlier) { transcript.swipeDown() }
            settle()
            XCTAssertTrue(onScreen(earlier), "page \(page): scrolling up reaches Load earlier")
            let oldest = 400 - 40 * page + 1
            let top = app.descendants(matching: .any)["assistant-h-\(oldest)"].firstMatch
            XCTAssertTrue(top.waitForExistence(timeout: 5), "page \(page): the oldest loaded reply is on top")
            let before = top.frame.minY
            earlier.tap()
            _ = try waitForCall("transcript_page") { ($0["args"] as? [String: Any])?["before"] as? Double == Double(oldest) }
            let landed = app.descendants(matching: .any)["assistant-h-\(oldest - 40)"].firstMatch
            let inserted = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in !earlier.isHittable || !top.isHittable }, object: nil)
            wait(for: [inserted], timeout: 5)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            XCTAssertTrue(top.isHittable, "page \(page): the reply that was on top is still on screen")
            XCTAssertEqual(top.frame.minY, before, accuracy: 3, "page \(page): the reply that was on top did not move")
            XCTAssertFalse(landed.exists && landed.isHittable, "page \(page): the view did not jump to the new top")
        }
    }

    /// Tapping "Jump to the latest" from a scrolled-up position in a long thread
    /// lands at the newest message, both from an off-center tap inside the circle
    /// and after widening the transcript with "Load earlier".
    @MainActor
    func testJumpToLatestScrollsToTheLatestMessageInALongThread() throws {
        try serveHistory()
        openShip()
        let transcript = app.scrollViews.firstMatch
        let composer = app.textFields["composer"].firstMatch
        let latest = app.descendants(matching: .any)["assistant-h-400"].firstMatch
        let jump = app.buttons["jump-to-latest"].firstMatch
        XCTAssertTrue(latest.waitForExistence(timeout: 10), "the latest reply loads")
        XCTAssertTrue(onScreen(latest), "opening a long thread starts at the latest reply")

        for _ in 0..<5 { transcript.swipeDown() }
        settle()
        XCTAssertFalse(onScreen(latest), "swiping up moves the latest reply off screen")
        XCTAssertTrue(jump.waitForExistence(timeout: 5) && jump.isHittable, "jump-to-latest shows while scrolled up")
        XCTAssertGreaterThanOrEqual(jump.frame.width, 39, "jump-to-latest hit target fills its circular button")
        XCTAssertGreaterThanOrEqual(jump.frame.height, 39, "jump-to-latest hit target fills its circular button")

        // Tap off-center inside the 40x40 circle to verify the full circle hit target.
        jump.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.5)).tap()
        XCTAssertTrue(jump.waitForNonExistence(timeout: 5), "jump-to-latest hides after jumping to the bottom")
        let reachedLatest = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in self.onScreen(latest) && latest.frame.maxY < composer.frame.minY }, object: nil)
        wait(for: [reachedLatest], timeout: 5)

        // Load two older pages (120 replies > the 100-entry window) so tapping jump
        // exercises pinToNewest shrinking the rendered transcript back to the newest 100.
        let earlier = app.buttons["load-earlier"].firstMatch
        for (beforeCursor, oldestLoaded) in [(361, 360), (321, 320)] {
            for _ in 0..<60 where !onScreen(earlier) { transcript.swipeDown() }
            settle()
            XCTAssertTrue(onScreen(earlier), "scrolling up reaches Load earlier before \(beforeCursor)")
            earlier.tap()
            _ = try waitForCall("transcript_page") { ($0["args"] as? [String: Any])?["before"] as? Double == Double(beforeCursor) }
            XCTAssertTrue(app.descendants(matching: .any)["assistant-h-\(oldestLoaded)"].firstMatch.waitForExistence(timeout: 5))
        }
        XCTAssertTrue(jump.waitForExistence(timeout: 5) && jump.isHittable)
        jump.tap()
        XCTAssertTrue(jump.waitForNonExistence(timeout: 5), "jump-to-latest hides after jumping from a widened window")
        let reachedAfterEarlier = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in self.onScreen(latest) && latest.frame.maxY < composer.frame.minY }, object: nil)
        wait(for: [reachedAfterEarlier], timeout: 5)
    }

    /// Tapping "Jump to the latest" while a long thread is actively streaming
    /// lands at the newest reply and keeps following subsequent streamed replies.
    @MainActor
    func testJumpToLatestScrollsToTheLatestMessageWhileStreaming() throws {
        func emitReply(id: String, seq: Int, state: String, text: String) throws {
            let payload: [String: Any] = [
                "kind": "item", "threadId": Self.ship,
                "item": [
                    "id": id, "threadId": Self.ship, "kind": "assistant", "display": "reply",
                    "text": text, "state": state, "seq": seq,
                ],
            ]
            let body = try JSONSerialization.data(withJSONObject: ["event": "river-pilot-event", "payload": payload])
            try post("event", body: body)
        }

        try post("replay")
        openShip()
        XCTAssertTrue(app.descendants(matching: .any)["assistant-r01696"].firstMatch.waitForExistence(timeout: 10), "the newest page shows")
        try post("replay/120")

        let transcript = app.scrollViews.firstMatch
        let composer = app.textFields["composer"].firstMatch
        let jump = app.buttons["jump-to-latest"].firstMatch
        for _ in 0..<5 { transcript.swipeDown() }
        settle()

        let streamedBeforeTap = app.descendants(matching: .any)["assistant-r01705"].firstMatch
        XCTAssertTrue(streamedBeforeTap.waitForExistence(timeout: 15), "a streamed reply arrives while scrolled up")
        XCTAssertFalse(onScreen(streamedBeforeTap), "streaming while scrolled up does not yank the view down")
        XCTAssertTrue(jump.waitForExistence(timeout: 5) && jump.isHittable, "jump-to-latest shows while scrolled up")

        jump.tap()
        XCTAssertTrue(jump.waitForNonExistence(timeout: 5), "jump-to-latest hides once tapped")

        // Stream tall replies after tapping jump-to-latest; the view must stay pinned to the latest.
        let tallDelta = (1...5).map { "Streamed paragraph \($0) extending the transcript while following the bottom." }.joined(separator: "\n\n")
        try emitReply(id: "stream-jump-1", seq: 20_000_001, state: "running", text: tallDelta)
        let first = app.descendants(matching: .any)["assistant-stream-jump-1"].firstMatch
        XCTAssertTrue(first.waitForExistence(timeout: 5))
        let sawFirst = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in self.onScreen(first) && first.frame.maxY < composer.frame.minY }, object: nil)
        wait(for: [sawFirst], timeout: 5)

        try emitReply(id: "stream-jump-1", seq: 20_000_001, state: "complete", text: tallDelta + "\n\n" + tallDelta)
        try emitReply(id: "stream-jump-2", seq: 20_000_002, state: "complete", text: "Final streamed reply after jumping to latest.")
        let finalReply = app.descendants(matching: .any)["assistant-stream-jump-2"].firstMatch
        XCTAssertTrue(finalReply.waitForExistence(timeout: 5))
        let sawFinal = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in self.onScreen(finalReply) && finalReply.frame.maxY < composer.frame.minY }, object: nil)
        wait(for: [sawFinal], timeout: 5)
        XCTAssertFalse(jump.exists, "jump-to-latest stays hidden while following streamed replies")
    }

    /// A busy thread of a heavy user's shape, scrolled up while replies
    /// stream in, keeps the app answering: a main thread stuck in layout
    /// fails the next query.
    @MainActor
    func testABusyThreadStaysResponsiveWhileScrolledUpAndStreaming() throws {
        try post("replay")
        openShip()
        XCTAssertTrue(app.descendants(matching: .any)["assistant-r01696"].firstMatch.waitForExistence(timeout: 10), "the newest page shows")
        try post("replay/60")
        let transcript = app.scrollViews.firstMatch
        let composer = app.textFields["composer"].firstMatch
        for swipe in 1...3 {
            transcript.swipeDown(velocity: .fast)
            XCTAssertTrue(composer.exists, "swipe \(swipe) up: the app still answers")
        }
        XCTAssertTrue(app.descendants(matching: .any)["assistant-r01705"].firstMatch.waitForExistence(timeout: 20), "a streamed reply arrives")
        transcript.swipeUp(velocity: .fast)
        XCTAssertTrue(composer.exists, "after swiping back down: the app still answers")
    }

    /// A page that arrives after the user scrolled keeps the reply they
    /// moved to in place, not the one on top when they tapped.
    @MainActor
    func testALateLoadEarlierKeepsTheReplyTheUserMovedTo() throws {
        try serveHistory()
        openShip()
        let transcript = app.scrollViews.firstMatch
        let earlier = app.buttons["load-earlier"].firstMatch
        for _ in 0..<60 where !onScreen(earlier) { transcript.swipeDown() }
        settle()
        let tapped = app.descendants(matching: .any)["assistant-h-361"].firstMatch
        XCTAssertTrue(tapped.waitForExistence(timeout: 5))
        let tappedAt = tapped.frame.minY
        try post("hold/transcript_page")
        earlier.tap()
        transcript.swipeUp()
        transcript.swipeUp()
        settle()
        let replies = (361...400).map { app.descendants(matching: .any)["assistant-h-\($0)"].firstMatch }
        let reading = try XCTUnwrap(
            replies.first { $0.exists && $0.isHittable && $0.frame.minY >= transcript.frame.minY }, "a reply is on screen after the swipes")
        let readingAt = reading.frame.minY
        XCTAssertFalse(tapped.isHittable && abs(tapped.frame.minY - tappedAt) < 3, "the swipes moved the view")
        _ = try waitForCall("transcript_page") { ($0["args"] as? [String: Any])?["before"] as? Double == 361 }
        try post("release")
        RunLoop.current.run(until: Date().addingTimeInterval(2))
        XCTAssertTrue(reading.isHittable, "the reply the user moved to is still on screen")
        XCTAssertEqual(reading.frame.minY, readingAt, accuracy: 3, "the reply the user moved to did not move")
        let older = app.descendants(matching: .any)["assistant-h-360"].firstMatch
        for _ in 0..<30 where !(older.exists && older.isHittable) { transcript.swipeDown(velocity: .slow) }
        XCTAssertTrue(older.isHittable, "the late page was applied above")
    }

    @MainActor
    func testSendShowsPendingThenEchoedMessage() throws {
        openShip()
        let composer = app.textFields["composer"].firstMatch
        XCTAssertTrue(composer.waitForExistence(timeout: 5))
        composer.tap()
        composer.typeText("hello from the phone")
        app.buttons["send"].firstMatch.tap()
        let steerCall = try waitForCall("command") { ($0["args"] as? [String: Any]).flatMap { ($0["action"] as? [String: Any])?["action"] as? String } == "send" }
        let steerAction = try XCTUnwrap((steerCall["args"] as? [String: Any])?["action"] as? [String: Any])
        XCTAssertEqual(steerAction["prompt"] as? String, "hello from the phone")
        XCTAssertEqual(steerAction["id"] as? String, Self.ship)
        XCTAssertEqual(steerAction["delivery"] as? String, "steer")
        XCTAssertTrue(app.staticTexts["hello from the phone"].firstMatch.waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts["Sending…"].firstMatch.waitForExistence(timeout: 2), "the host echoed the message")
    }

    @MainActor
    func testMidTurnSendClearsComposerDuringStreamingEvents() throws {
        openShip()
        let send = app.buttons["send"].firstMatch
        XCTAssertTrue(app.buttons["stop"].firstMatch.waitForExistence(timeout: 5), "the fixture thread is running")

        func emit(_ payload: [String: Any]) throws {
            let body = try JSONSerialization.data(withJSONObject: ["event": "river-pilot-event", "payload": payload])
            try post("event", body: body)
        }

        func focusComposer() -> XCUIElement {
            let focused = NSPredicate(format: "hasKeyboardFocus == true")
            for _ in 1...5 {
                let field = app.textFields["composer"].firstMatch
                if field.waitForExistence(timeout: 5) { field.tap() }
                let wait = XCTNSPredicateExpectation(predicate: focused, object: field)
                if XCTWaiter().wait(for: [wait], timeout: 3) == .completed { return field }
            }
            XCTFail("the composer never took keyboard focus")
            return app.textFields["composer"].firstMatch
        }

        func assertComposerCleared(_ context: String) {
            let disabled = XCTNSPredicateExpectation(predicate: NSPredicate(format: "isEnabled == false"), object: send)
            wait(for: [disabled], timeout: 5)
            let field = app.textFields["composer"].firstMatch
            XCTAssertTrue(field.waitForExistence(timeout: 5), "\(context): composer exists")
            guard let value = field.value as? String else {
                XCTFail("\(context): expected String accessibility value, got \(String(describing: field.value))")
                return
            }
            XCTAssertTrue(
                value.isEmpty || value == "Message…",
                "\(context): expected empty/placeholder composer value, got \(value)")
        }

        let first = focusComposer()
        first.typeText("first mid-turn steer")
        try post("events/5")
        send.tap()

        _ = try waitForCall("command") {
            let action = ($0["args"] as? [String: Any])?["action"] as? [String: Any]
            return action?["action"] as? String == "send"
                && action?["prompt"] as? String == "first mid-turn steer"
                && action?["delivery"] as? String == "steer"
        }
        assertComposerCleared("immediately after first mid-turn send")

        // Stream additional thinking + reply deltas after Send so ThreadView re-renders
        // mid-turn and verify the composer stays empty across those updates.
        try emit([
            "kind": "item", "threadId": Self.ship,
            "item": [
                "id": "r-post-send-1", "threadId": Self.ship, "kind": "reasoning",
                "text": "Continuing mid-turn work after steer.", "state": "running", "seq": 1050,
            ],
        ])
        try emit([
            "kind": "item", "threadId": Self.ship,
            "item": [
                "id": "a-post-send-1", "threadId": Self.ship, "kind": "assistant", "display": "reply",
                "text": "Picked up the first steer.", "state": "running", "seq": 1051,
            ],
        ])
        XCTAssertTrue(
            app.descendants(matching: .any)["assistant-a-post-send-1"].firstMatch.waitForExistence(timeout: 5),
            "post-send streaming delta rendered")
        assertComposerCleared("after post-send streaming deltas")

        let second = focusComposer()
        second.typeText("second mid-turn steer")
        send.tap()

        _ = try waitForCall("command") {
            let action = ($0["args"] as? [String: Any])?["action"] as? [String: Any]
            return action?["action"] as? String == "send"
                && action?["prompt"] as? String == "second mid-turn steer"
                && action?["delivery"] as? String == "steer"
        }
        try emit([
            "kind": "item", "threadId": Self.ship,
            "item": [
                "id": "a-post-send-2", "threadId": Self.ship, "kind": "assistant", "display": "reply",
                "text": "Picked up the second steer.", "state": "running", "seq": 1052,
            ],
        ])
        XCTAssertTrue(
            app.descendants(matching: .any)["assistant-a-post-send-2"].firstMatch.waitForExistence(timeout: 5),
            "second post-send streaming delta rendered")
        assertComposerCleared("after second mid-turn send and streaming delta")
    }

    /// The fixture host lists `commands`, so a send to it goes through the
    /// outbox: it shows at once with the host away, survives a relaunch,
    /// and reaches the host once it returns.
    @MainActor
    func testASendWithTheHostAwayShowsAtOnceAndIsDeliveredAfterARelaunch() throws {
        openShip()
        try post("disconnect")
        let composer = app.textFields["composer"].firstMatch
        composer.tap()
        composer.typeText("sent while away")
        let send = app.buttons["send"].firstMatch
        let enabled = XCTNSPredicateExpectation(predicate: NSPredicate(format: "isEnabled == true"), object: send)
        wait(for: [enabled], timeout: 12)
        send.tap()
        XCTAssertTrue(app.staticTexts["sent while away"].firstMatch.waitForExistence(timeout: 2), "the message shows at once")
        XCTAssertFalse(app.staticTexts["Sending…"].firstMatch.exists, "waiting to send is a tooltip, not a note")
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "command" })

        app.terminate()
        try post("reset")
        app.launch()
        try post("connect")
        let call = try waitForCall("command", timeout: 30)
        let args = try XCTUnwrap(call["args"] as? [String: Any])
        XCTAssertNotNil((args["command"] as? [String: Any])?["id"] as? String)
        XCTAssertEqual((args["action"] as? [String: Any])?["prompt"] as? String, "sent while away")
        openShip()
        XCTAssertTrue(app.staticTexts["sent while away"].firstMatch.waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts["Sending…"].firstMatch.waitForExistence(timeout: 2), "the host echoed the message")
    }

    @MainActor
    func testDictationOnARunningThreadPreviewsThenSteersOnlyOnSend() throws {
        openShip()
        let field = app.textFields["composer"].firstMatch
        let stop = app.buttons["stop"].firstMatch
        let mic = app.buttons["mic"].firstMatch
        let send = app.buttons["send"].firstMatch
        XCTAssertTrue(stop.waitForExistence(timeout: 5) && mic.waitForExistence(timeout: 5))
        XCTAssertTrue(stop.isHittable && mic.isHittable && !send.isEnabled)
        field.tap()
        field.typeText("typed")
        XCTAssertTrue(stop.isHittable && mic.isHittable && send.isEnabled)
        XCTAssertLessThanOrEqual(stop.frame.maxX, mic.frame.minX)
        XCTAssertLessThanOrEqual(mic.frame.maxX, send.frame.minX)
        let micFrame = mic.frame
        mic.tap()
        let preview = app.staticTexts["dictation-preview"].firstMatch
        XCTAssertTrue(preview.waitForExistence(timeout: 5))
        XCTAssertEqual(preview.label, "live words")
        XCTAssertEqual(field.value as? String, "typed")
        XCTAssertFalse(send.isEnabled)
        try post("events/5")
        let approval: [String: Any] = [
            "id": "new-approval", "threadId": Self.ship, "kind": "approval", "state": "pending", "seq": 1060,
            "text": "Run the tests", "request": ["id": "ask", "question": false],
        ]
        let payload: [String: Any] = ["kind": "item", "threadId": Self.ship, "item": approval]
        try post("event", body: JSONSerialization.data(withJSONObject: ["event": "river-pilot-event", "payload": payload]))
        XCTAssertTrue(app.buttons["approve"].firstMatch.waitForExistence(timeout: 5))
        XCTAssertTrue(preview.exists, "an approval does not redirect the draft")
        let finish = app.buttons["finish-dictation"].firstMatch
        XCTAssertEqual(finish.frame.midX, micFrame.midX, accuracy: 1)
        finish.doubleTap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5), "double-tapping Done must not reopen the microphone")
        XCTAssertFalse(preview.exists)
        XCTAssertEqual(field.value as? String, "typed dictated words")
        XCTAssertTrue(stop.isHittable && mic.isHittable)
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "command" })
        send.tap()
        let call = try waitForCall("command")
        let action = try XCTUnwrap((call["args"] as? [String: Any])?["action"] as? [String: Any])
        XCTAssertEqual(action["prompt"] as? String, "typed dictated words")
        XCTAssertEqual(action["id"] as? String, Self.ship)
        XCTAssertEqual(action["delivery"] as? String, "steer")
    }

    @MainActor
    func testDictationHoldSlideAndIndependentStop() throws {
        openShip()
        let field = app.textFields["composer"].firstMatch
        let mic = app.buttons["mic"].firstMatch
        let stop = app.buttons["stop"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5) && stop.isHittable)
        mic.press(forDuration: 0.6)
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        XCTAssertEqual(field.value as? String, "dictated words")
        let center = mic.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        center.press(forDuration: 0.6, thenDragTo: center.withOffset(CGVector(dx: -110, dy: 0)))
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        XCTAssertEqual(field.value as? String, "dictated words")
        XCTAssertFalse(try calls().contains { ($0["args"] as? [String: Any]).flatMap { ($0["action"] as? [String: Any])?["action"] as? String } == "stop" })
        mic.tap()
        XCTAssertTrue(app.staticTexts["dictation-preview"].firstMatch.waitForExistence(timeout: 5))
        stop.tap()
        _ = try waitForCall("act") { ($0["args"] as? [String: Any]).flatMap { ($0["action"] as? [String: Any])?["action"] as? String } == "stop" }
        try post("thread/\(Self.ship)/status/idle")
        XCTAssertTrue(stop.waitForNonExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts["dictation-preview"].firstMatch.exists)
        app.buttons["cancel-dictation"].firstMatch.tap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5) && mic.isHittable)
        XCTAssertEqual(field.value as? String, "dictated words")
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "command" })
    }

    @MainActor
    func testDictationUnavailableOrDeniedKeepsKeyboardAndStop() throws {
        for reason in ["unsupported", "denied"] {
            app.terminate()
            app.launchArguments = ["-dictation-test", "-ui-testing", "-dictation-\(reason)"]
            app.launch()
            openShip()
            let field = app.textFields["composer"].firstMatch
            field.tap()
            field.typeText("typed")
            let mic = app.buttons["mic"].firstMatch
            if reason == "unsupported" {
                XCTAssertFalse(mic.waitForExistence(timeout: 2))
            } else {
                XCTAssertTrue(mic.waitForExistence(timeout: 5))
                mic.tap()
                let problem = app.staticTexts["dictation-problem"].firstMatch
                XCTAssertTrue(problem.waitForExistence(timeout: 5))
                XCTAssertTrue(problem.label.contains("Settings"))
                XCTAssertTrue(mic.isHittable)
                field.typeText(" more")
                XCTAssertTrue(problem.waitForNonExistence(timeout: 5))
            }
            XCTAssertEqual(field.value as? String, reason == "unsupported" ? "typed" : "typed more")
            XCTAssertTrue(app.buttons["send"].firstMatch.isEnabled && app.buttons["stop"].firstMatch.isHittable)
        }
    }

    @MainActor
    func testDictationRejectionDoesNotMoveStopUnderTheMicrophone() throws {
        app.terminate()
        app.launchArguments = ["-dictation-test", "-ui-testing", "-dictation-rejected"]
        app.launch()
        openShip()
        let mic = app.buttons["mic"].firstMatch
        let stop = app.buttons["stop"].firstMatch
        let send = app.buttons["send"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5) && stop.isHittable)
        let before = (stop.frame, mic.frame, send.frame)
        mic.tap()
        XCTAssertTrue(mic.waitForNonExistence(timeout: 5))
        XCTAssertEqual(stop.frame, before.0)
        XCTAssertEqual(send.frame, before.2)
        XCTAssertFalse(stop.frame.intersects(before.1))
    }

    @MainActor
    func testSentVideoInterruptsDictation() throws { try openSentMedia("movie.mp4", type: "video/mp4") }

    @MainActor
    func testSentPictureInterruptsDictation() throws { try openSentMedia("photo.png", type: "image/png") }

    @MainActor
    func testDraftVideoInterruptsDictation() throws { try openDraftMedia("Play video movie.mp4") }

    @MainActor
    func testDraftPictureInterruptsDictation() throws { try openDraftMedia("photo.png") }

    @MainActor
    private func openSentMedia(_ name: String, type: String) throws {
        openShip()
        XCTAssertTrue(app.buttons["work-r1"].firstMatch.waitForExistence(timeout: 5))
        let item: [String: Any] = [
            "id": "media", "threadId": Self.ship, "kind": "user", "state": "complete", "seq": 1060,
            "text": "Media", "attachments": [["name": name, "path": "/fixtures/\(name)", "mediaType": type]],
        ]
        let payload: [String: Any] = ["kind": "item", "threadId": Self.ship, "item": item]
        try post("event", body: JSONSerialization.data(withJSONObject: ["event": "river-pilot-event", "payload": payload]))
        try checkMediaInterruption(app.buttons.matching(NSPredicate(format: "label CONTAINS %@", name)).firstMatch)
        XCTAssertFalse(app.buttons["send"].firstMatch.isEnabled)
    }

    @MainActor
    private func openDraftMedia(_ label: String) throws {
        app.terminate()
        app.launchArguments += ["-dictation-media-draft"]
        app.launch()
        openShip()
        try checkMediaInterruption(app.buttons.matching(NSPredicate(format: "label == %@", label)).firstMatch)
        XCTAssertEqual(app.textFields["composer"].firstMatch.value as? String, "typed")
    }

    @MainActor
    private func checkMediaInterruption(_ tile: XCUIElement) throws {
        let mic = app.buttons["mic"].firstMatch
        let preview = app.staticTexts["dictation-preview"].firstMatch
        XCTAssertTrue(tile.waitForExistence(timeout: 5))
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        mic.tap()
        XCTAssertTrue(preview.waitForExistence(timeout: 5))
        tile.tap()
        let close = app.buttons["Close"].firstMatch
        XCTAssertTrue(close.waitForExistence(timeout: 5))
        close.tap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts["dictation-problem"].firstMatch.waitForExistence(timeout: 5))
        XCTAssertFalse(preview.exists)
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "command" })
    }

    @MainActor
    func testBackgroundingDoesNotRestartDictation() throws {
        openShip()
        let mic = app.buttons["mic"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        mic.tap()
        let preview = app.staticTexts["dictation-preview"].firstMatch
        XCTAssertTrue(preview.waitForExistence(timeout: 5))
        XCUIDevice.shared.press(.home)
        XCTAssertTrue(app.wait(for: .runningBackground, timeout: 5) || app.state == .runningBackgroundSuspended)
        app.activate()
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        XCTAssertFalse(preview.exists)
        XCTAssertFalse(app.buttons["send"].firstMatch.isEnabled)
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "command" })
    }

    @MainActor
    func testReconnectKeepsDictationLocalUntilDone() throws {
        openShip()
        let mic = app.buttons["mic"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        mic.tap()
        let preview = app.staticTexts["dictation-preview"].firstMatch
        XCTAssertTrue(preview.waitForExistence(timeout: 5))
        try reconnect()
        XCTAssertTrue(preview.exists)
        app.buttons["finish-dictation"].firstMatch.tap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        XCTAssertEqual(app.textFields["composer"].firstMatch.value as? String, "dictated words")
        XCTAssertFalse(try calls().contains { $0["call"] as? String == "command" })
    }

    @MainActor
    func testExpandingWorkInlinePreservesActiveDictation() throws {
        openShip()
        let mic = app.buttons["mic"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        mic.tap()
        let preview = app.staticTexts["dictation-preview"].firstMatch
        XCTAssertTrue(preview.waitForExistence(timeout: 5))
        app.buttons["work-r1"].firstMatch.tap()
        XCTAssertTrue(app.buttons["reasoning-r1"].firstMatch.waitForExistence(timeout: 5))
        XCTAssertTrue(preview.exists)
        app.buttons["finish-dictation"].firstMatch.tap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
    }

    @MainActor
    func testModelSheetInterruptsDictationWithoutChangingTheDraft() throws {
        openShip()
        let field = app.textFields["composer"].firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("typed")
        let mic = app.buttons["mic"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        mic.tap()
        let preview = app.staticTexts["dictation-preview"].firstMatch
        XCTAssertTrue(preview.waitForExistence(timeout: 5))
        app.buttons["composer-model"].firstMatch.tap()
        let cancel = app.buttons["model-cancel"].firstMatch
        XCTAssertTrue(cancel.waitForExistence(timeout: 5))
        cancel.tap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        XCTAssertFalse(preview.exists)
        XCTAssertEqual(field.value as? String, "typed")
    }

    @MainActor
    func testDictationCannotCrossIntoANewQuestionAndKeepsItsSelection() throws {
        openShip()
        let mic = app.buttons["mic"].firstMatch
        XCTAssertTrue(mic.waitForExistence(timeout: 5))
        mic.tap()
        XCTAssertTrue(app.staticTexts["dictation-preview"].firstMatch.waitForExistence(timeout: 5))
        let question: [String: Any] = ["id": "q1", "multiple": false, "options": ["Roots", "Leaf"], "question": "Which?"]
        let item: [String: Any] = [
            "id": "new-question", "threadId": Self.ship, "kind": "question", "state": "pending", "seq": 1060, "text": "Which?",
            "request": ["id": "new-request", "question": true, "questions": [question]],
        ]
        let payload: [String: Any] = ["kind": "item", "threadId": Self.ship, "item": item]
        try post("event", body: JSONSerialization.data(withJSONObject: ["event": "river-pilot-event", "payload": payload]))
        let option = app.buttons["option-Roots"].firstMatch
        XCTAssertTrue(option.waitForExistence(timeout: 5))
        XCTAssertTrue(mic.waitForExistence(timeout: 5), "the prior dictation is not the answer")
        XCTAssertTrue(app.staticTexts["dictation-problem"].firstMatch.waitForExistence(timeout: 5))
        option.tap()
        let cardAnswer = app.buttons["answer"].firstMatch
        XCTAssertTrue(cardAnswer.isEnabled)
        mic.tap()
        XCTAssertTrue(app.staticTexts["dictation-preview"].firstMatch.waitForExistence(timeout: 5))
        let send = app.buttons["send"].firstMatch
        XCTAssertFalse(cardAnswer.isEnabled)
        XCTAssertFalse(send.isEnabled)
        app.buttons["finish-dictation"].firstMatch.tap()
        XCTAssertTrue(mic.waitForExistence(timeout: 5) && send.isEnabled && cardAnswer.isEnabled)
        send.tap()
        let call = try waitForCall("answer_question")
        let answers = try XCTUnwrap((call["args"] as? [String: Any])?["answers"] as? [String: Any])
        let answer = try XCTUnwrap(answers["q1"] as? [String: Any])
        XCTAssertEqual(answer["selected"] as? [String], ["Roots"])
        XCTAssertEqual(answer["text"] as? String, "dictated words")
    }

    @MainActor
    func testStopSendsStopForARunningThread() throws {
        openShip()
        let stop = app.buttons["stop"].firstMatch
        XCTAssertTrue(stop.waitForExistence(timeout: 5), "the fixture thread is running")
        stop.tap()
        let call = try waitForCall("act") { ($0["args"] as? [String: Any]).flatMap { ($0["action"] as? [String: Any])?["action"] as? String } == "stop" }
        XCTAssertEqual(((call["args"] as? [String: Any])?["action"] as? [String: Any])?["id"] as? String, Self.ship)
        try post("thread/\(Self.ship)/status/idle")
        XCTAssertTrue(stop.waitForNonExistence(timeout: 5), "Stop disappears once the host reports idle")
    }

    @MainActor
    func testAnswerQuestion() throws {
        let row = app.buttons["thread-\(Self.review)"].firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 10))
        row.tap()
        let option = app.buttons["option-Roots"].firstMatch
        XCTAssertTrue(option.waitForExistence(timeout: 5))
        option.tap()
        app.buttons["answer"].firstMatch.tap()
        let call = try waitForCall("answer_question")
        let args = try XCTUnwrap(call["args"] as? [String: Any])
        XCTAssertEqual(args["threadId"] as? String, Self.review)
        let answers = try XCTUnwrap(args["answers"] as? [String: Any])
        XCTAssertEqual((answers["q1"] as? [String: Any])?["selected"] as? [String], ["Roots"])
    }

    @MainActor
    func testCollapseDecisionPanelFreesComposerAndStepsMultiple() throws {
        let row = app.buttons["thread-\(Self.review)"].firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 10))
        row.tap()

        let option = app.buttons["option-Roots"].firstMatch
        XCTAssertTrue(option.waitForExistence(timeout: 5), "question starts expanded")

        // Type a draft answer for request 1, then collapse: normal composer starts clean without leaking it.
        let composer = app.textFields["composer"].firstMatch
        XCTAssertTrue(composer.waitForExistence(timeout: 5))
        composer.tap()
        composer.typeText("answer draft for q1")
        XCTAssertTrue(
            app.descendants(matching: .any)["docked-compact-answer"].firstMatch.waitForExistence(timeout: 5),
            "focusing composer on a single question compacts the card into the answering bar"
        )

        let collapse = app.buttons["collapse-docked-request"].firstMatch
        XCTAssertTrue(collapse.waitForExistence(timeout: 5))
        collapse.tap()

        let pill = app.buttons["docked-request-pill"].firstMatch
        XCTAssertTrue(pill.waitForExistence(timeout: 5), "collapsing shows the one-line pill")
        XCTAssertTrue(option.waitForNonExistence(timeout: 5), "options fold away when collapsed")

        // Collapsed panel frees the composer for normal messages (restoring attach and model selector)
        // and isolates the normal draft from the question's draft.
        let attach = app.buttons["attach"].firstMatch
        XCTAssertTrue(attach.waitForExistence(timeout: 5), "attach button returns while collapsed")
        let normalValue = composer.value as? String ?? ""
        XCTAssertTrue(
            normalValue.isEmpty || normalValue == "Message…",
            "collapsing does not leak the question draft into normal composer, got \(normalValue)"
        )
        composer.tap()
        XCTAssertTrue(
            app.buttons["composer-model"].firstMatch.waitForExistence(timeout: 5),
            "model selector returns while collapsed"
        )
        composer.typeText("steer while collapsed")
        app.buttons["send"].firstMatch.tap()
        let steerCall = try waitForCall("command") {
            ($0["args"] as? [String: Any]).flatMap { ($0["action"] as? [String: Any])?["action"] as? String } == "send"
        }
        let sentAction = try XCTUnwrap((steerCall["args"] as? [String: Any])?["action"] as? [String: Any])
        XCTAssertEqual(sentAction["prompt"] as? String, "steer while collapsed")

        // Collapse state persists per thread across navigating back and returning.
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(row.waitForExistence(timeout: 10))
        row.tap()
        XCTAssertTrue(pill.waitForExistence(timeout: 5), "collapsed state persists per thread")
        XCTAssertFalse(option.exists)

        // A second pending request increments the pill count and reveals the 1/2 stepper once expanded.
        let approval: [String: Any] = [
            "id": "ap-second", "threadId": Self.review, "kind": "approval", "state": "pending",
            "seq": 1090, "text": "python tools/publish.py", "at": "2029-01-01T00:00:00Z",
            "request": ["id": "req-second", "question": false],
        ]
        let payload: [String: Any] = ["kind": "item", "threadId": Self.review, "item": approval]
        try post("event", body: JSONSerialization.data(withJSONObject: ["event": "river-pilot-event", "payload": payload]))

        let twoWaiting = NSPredicate(format: "value CONTAINS '2 waiting'")
        let badgeExpectation = XCTNSPredicateExpectation(predicate: twoWaiting, object: pill)
        XCTAssertEqual(XCTWaiter().wait(for: [badgeExpectation], timeout: 5), .completed)

        pill.tap()
        XCTAssertTrue(option.waitForExistence(timeout: 5), "tapping the pill expands back to the card")
        XCTAssertEqual(composer.value as? String, "answer draft for q1", "question draft is preserved after collapsing and expanding")
        let position = app.staticTexts["docked-request-position"].firstMatch
        XCTAssertTrue(position.waitForExistence(timeout: 5))
        XCTAssertEqual(position.label, "1/2")

        app.buttons["docked-request-next"].firstMatch.tap()
        XCTAssertTrue(app.buttons["approve"].firstMatch.waitForExistence(timeout: 5), "stepping forward opens the second request")
        XCTAssertEqual(position.label, "2/2")
    }

    @MainActor
    func testApprove() throws {
        let row = app.buttons["thread-\(Self.janitor)"].firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 10))
        row.tap()
        let approve = app.buttons["approve"].firstMatch
        XCTAssertTrue(approve.waitForExistence(timeout: 5))
        // The card names the computer it would run on, though only one is paired.
        let computer = app.staticTexts["approval-computer"].firstMatch
        XCTAssertTrue(computer.waitForExistence(timeout: 5))
        XCTAssertEqual(computer.label, "On Fixture Mac")
        approve.tap()
        let call = try waitForCall("act") { ($0["args"] as? [String: Any]).flatMap { ($0["action"] as? [String: Any])?["action"] as? String } == "approve" }
        let action = try XCTUnwrap((call["args"] as? [String: Any])?["action"] as? [String: Any])
        XCTAssertEqual(action["request"] as? String, "req-ap1")
        XCTAssertEqual(action["allow"] as? Bool, true)
    }

    /// Allow and Deny need the computer that asked: they turn off while it is
    /// away and back on once its snapshot is current again.
    @MainActor
    func testApprovalButtonsWaitForTheComputer() throws {
        let row = app.buttons["thread-\(Self.janitor)"].firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 10))
        row.tap()
        let approve = app.buttons["approve"].firstMatch
        let deny = app.buttons["deny"].firstMatch
        XCTAssertTrue(approve.waitForExistence(timeout: 5))
        func enabled(_ value: Bool) -> [XCTNSPredicateExpectation] {
            [approve, deny].map { XCTNSPredicateExpectation(predicate: NSPredicate(format: "isEnabled == %@", NSNumber(value: value)), object: $0) }
        }
        wait(for: enabled(true), timeout: 5)
        try post("disconnect")
        wait(for: enabled(false), timeout: 12)
        XCTAssertTrue(approve.exists, "the request stays on screen while the computer is away")
        try post("reset")
        try post("connect")
        // The app tries again after its backoff, which reaches 10 seconds.
        wait(for: enabled(true), timeout: 30)
    }

    @MainActor
    func testSustainedHostOutageKeepsRowsAndUsesToolbarStatus() throws {
        XCTAssertTrue(app.buttons["thread-\(Self.ship)"].firstMatch.waitForExistence(timeout: 10))
        try post("disconnect")
        let settings = app.buttons["settings"].firstMatch
        let offline = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label CONTAINS %@", "Offline"), object: settings)
        wait(for: [offline], timeout: 12)
        XCTAssertTrue(app.buttons["thread-\(Self.ship)"].firstMatch.exists, "offline hosts keep their threads")
        XCTAssertFalse(app.otherElements["banner-no-hosts"].exists, "connection status never inserts a banner")
        try post("reset")
        try post("connect")
        // The app tries again after its backoff, which reaches 10 seconds.
        let recovered = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Settings"), object: settings)
        wait(for: [recovered], timeout: 30)
        _ = try waitForCall("snapshot", timeout: 30)
    }

    /// A warp's header puts its threads away and brings them back.
    @MainActor
    func testAWarpFoldsItsThreadsAway() throws {
        let ship = app.buttons["thread-\(Self.ship)"].firstMatch
        XCTAssertTrue(ship.waitForExistence(timeout: 10))
        let fold = app.buttons.matching(NSPredicate(format: "identifier BEGINSWITH 'collapse-' AND label == 'River Pilot threads'")).firstMatch
        XCTAssertTrue(fold.waitForExistence(timeout: 5))
        fold.tap()
        XCTAssertTrue(ship.waitForNonExistence(timeout: 5), "the warp's threads are put away")
        fold.tap()
        XCTAssertTrue(ship.waitForExistence(timeout: 5), "a second tap brings them back")
    }

    /// A name typed while Done's save is on its way is saved too, and Done
    /// closes the sheet only once the Mac has it: closing over a save still
    /// on its way would hide a refusal of it.
    @MainActor
    func testDoneClosesOnlyOnceTheMacHasANameTypedWhileItSaves() throws {
        let warp = "a1b2c3d4-0001-4000-8000-000000000001"
        let header = app.staticTexts["River Pilot"].firstMatch
        XCTAssertTrue(header.waitForExistence(timeout: 10), "the warp section header")
        _ = try waitForCall("snapshot")
        header.press(forDuration: 1)
        let arrange = app.buttons["Arrange warps…"].firstMatch
        XCTAssertTrue(arrange.waitForExistence(timeout: 5), "a long press on the header offers Arrange warps")
        arrange.tap()
        let field = app.textFields["warp-name-\(warp)"].firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5), "a long press on the header opens the arrange sheet")
        field.tap()
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 12) + "Alpha")
        try post("hold/act")
        app.buttons["arrange-done"].firstMatch.tap()
        func renamed(_ name: String) -> ([String: Any]) -> Bool {
            { call in
                let action = (call["args"] as? [String: Any])?["action"] as? [String: Any]
                return action?["action"] as? String == "update_warp" && action?["warp"] as? String == warp && action?["name"] as? String == name
            }
        }
        _ = try waitForCall("act", where: renamed("Alpha"))
        // The fake host holds that save until the test releases it, so Done is still saving
        // however long a look at the field takes: read the field's state once, with no wait
        // whose clock could run out before a slow look finishes.
        XCTAssertTrue(NSPredicate(format: "hasKeyboardFocus == true").evaluate(with: field), "the name keeps the keyboard while Done saves")
        field.typeText(" Beta")
        try post("release")
        _ = try waitForCall("act", where: renamed("Alpha Beta"))
        let sheet = app.descendants(matching: .any)["arrange-warps"].firstMatch
        let leaves = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: sheet)
        XCTAssertEqual(XCTWaiter().wait(for: [leaves], timeout: 2), .timedOut, "Done keeps the sheet open while the newer name is on its way")
        try post("release")
        let closed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: sheet)
        XCTAssertEqual(XCTWaiter().wait(for: [closed], timeout: 10), .completed, "Done closes once the Mac has the newer name")
    }

    /// A name typed while Done waits for a move on its way is saved too, and
    /// Done closes only once the Mac has it.
    @MainActor
    func testDoneClosesOnlyOnceTheMacHasANameTypedWhileAMoveIsOnItsWay() throws {
        let field = try moveTheSecondWarpWithItsAnswerHeld()
        app.buttons["arrange-done"].firstMatch.tap()
        field.tap()
        field.typeText(" Ops")
        try post("release")
        _ = try waitForCall("act") { call in
            let action = (call["args"] as? [String: Any])?["action"] as? [String: Any]
            return action?["action"] as? String == "update_warp" && action?["name"] as? String == "River Pilot Ops"
        }
        let sheet = app.descendants(matching: .any)["arrange-warps"].firstMatch
        let leaves = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: sheet)
        XCTAssertEqual(XCTWaiter().wait(for: [leaves], timeout: 2), .timedOut, "Done keeps the sheet open while the name is on its way")
        try post("release")
        let closed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: sheet)
        XCTAssertEqual(XCTWaiter().wait(for: [closed], timeout: 10), .completed, "Done closes once the Mac has the name")
    }

    /// A rename sent by Return while Done waits for a move, and typed back
    /// to the name the Mac has: Done waits for that rename too, and then
    /// sends the name the field shows.
    @MainActor
    func testDoneWaitsForARenameSentByReturnEvenWhenTheNameIsTypedBack() throws {
        let field = try moveTheSecondWarpWithItsAnswerHeld()
        app.buttons["arrange-done"].firstMatch.tap()
        field.tap()
        field.typeText(" Ops\n")
        func renamed(_ name: String) -> ([String: Any]) -> Bool {
            { call in
                let action = (call["args"] as? [String: Any])?["action"] as? [String: Any]
                return action?["action"] as? String == "update_warp" && action?["name"] as? String == name
            }
        }
        _ = try waitForCall("act", where: renamed("River Pilot Ops"))
        field.tap()
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 4))
        XCTAssertEqual(field.value as? String, "River Pilot", "the name is typed back")
        // The move is answered; the rename is still on its way.
        try post("release/1")
        let sheet = app.descendants(matching: .any)["arrange-warps"].firstMatch
        let leaves = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: sheet)
        XCTAssertEqual(XCTWaiter().wait(for: [leaves], timeout: 2), .timedOut, "Done keeps the sheet open while the rename is on its way")
        try post("release")
        _ = try waitForCall("act", where: renamed("River Pilot"))
        try post("release")
        let closed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: sheet)
        XCTAssertEqual(XCTWaiter().wait(for: [closed], timeout: 10), .completed, "Done closes once the Mac has the name the field shows")
    }

    /// Adds a second warp with a thread in it, as the desktop sends them,
    /// opens the arrange sheet, holds the host's `act` answers, and moves
    /// that warp above the first: the move is then on its way. Returns the
    /// first warp's name field.
    @MainActor
    private func moveTheSecondWarpWithItsAnswerHeld() throws -> XCUIElement {
        let riverPilot = "a1b2c3d4-0001-4000-8000-000000000001"
        let infra = "a1b2c3d4-0002-4000-8000-000000000002"
        XCTAssertTrue(app.staticTexts["River Pilot"].firstMatch.waitForExistence(timeout: 10), "the warp section header")
        _ = try waitForCall("snapshot")
        func event(_ name: String, _ payload: Any) throws {
            try post("event", body: try JSONSerialization.data(withJSONObject: ["event": name, "payload": payload]))
        }
        try event("river-pilot-warps", [["id": riverPilot, "name": "River Pilot", "color": 3], ["id": infra, "name": "Infra", "color": 7]])
        let row: [String: Any] = [
            "id": "55555555-5555-4555-8555-555555555555", "host": "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e", "title": "Rotate the deploy keys",
            "placement": "active", "position": 3, "warp": infra, "parent": NSNull(), "status": "idle", "unread": false, "compacting": false,
        ]
        try event("river-pilot-event", ["kind": "sidebar", "threadId": "", "sidebar": [["id": row["id"]!, "thread": row]]])
        XCTAssertTrue(app.staticTexts["Infra"].firstMatch.waitForExistence(timeout: 10), "the second warp's header")
        app.staticTexts["River Pilot"].firstMatch.press(forDuration: 1)
        let arrange = app.buttons["Arrange warps…"].firstMatch
        XCTAssertTrue(arrange.waitForExistence(timeout: 5), "a long press on the header offers Arrange warps")
        arrange.tap()
        let field = app.textFields["warp-name-\(riverPilot)"].firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5), "a long press on the header opens the arrange sheet")
        XCTAssertTrue(app.textFields["warp-name-\(infra)"].firstMatch.exists, "the sheet lists both warps")
        try post("hold/act")
        let handles = app.buttons.matching(NSPredicate(format: "label BEGINSWITH[c] %@", "Reorder"))
        XCTAssertGreaterThanOrEqual(handles.count, 2, "each warp has a reorder handle: \(app.debugDescription)")
        handles.element(boundBy: 1).press(forDuration: 0.6, thenDragTo: handles.element(boundBy: 0))
        _ = try waitForCall("act") { ((($0["args"] as? [String: Any])?["action"] as? [String: Any])?["action"] as? String) == "move_warp" }
        return field
    }

    @MainActor
    func testTheAppOpensOnThreadsBesidePullRequestsAndSearch() throws {
        XCTAssertTrue(app.buttons["thread-\(Self.ship)"].firstMatch.waitForExistence(timeout: 10))
        XCTAssertTrue(app.buttons["tab-threads"].isSelected, "the app opens on Threads")
        for tab in ["pullRequests", "search"] {
            XCTAssertTrue(app.buttons["tab-\(tab)"].exists, "the \(tab) tab")
        }
        XCTAssertTrue(app.buttons["new-message"].exists, "New thread beside the tab bar")
        // The fixture host runs no Chief of Staff, so its mark is not in the bar.
        XCTAssertFalse(app.buttons["chief-card"].exists)
    }

    /// Docs lists its documents before it has read any, reads each one its
    /// grid shows once, and opens the one tapped.
    @MainActor
    func testDocsShowsAPageForEachDocumentAndOpensIt() throws {
        try post("hold/plan")
        let tab = app.buttons["tab-docs"].firstMatch
        XCTAssertTrue(tab.waitForExistence(timeout: 10))
        tab.tap()
        let plan = app.buttons["plan-plan-steps"].firstMatch
        XCTAssertTrue(plan.waitForExistence(timeout: 10), "the plan shows while its page is read")
        XCTAssertTrue(plan.label.hasPrefix("Fix the loss spike, Fix loss spike, 1 of 3"), plan.label)
        _ = try waitForCall("plan") { ($0["args"] as? [String: Any])?["id"] as? String == "plan-steps" }
        add(named: "docs-plans-reading")
        try post("release")
        sleep(1)
        add(named: "docs-plans")

        app.buttons["Briefs"].firstMatch.tap()
        let brief = app.buttons["brief-brief-text"].firstMatch
        XCTAssertTrue(brief.waitForExistence(timeout: 5))
        XCTAssertTrue(brief.label.hasPrefix("Why the loss spiked, Fix loss spike"), brief.label)
        _ = try waitForCall("read_brief") { ($0["args"] as? [String: Any])?["id"] as? String == "brief-text" }
        sleep(1)
        add(named: "docs-briefs")

        // A page already read shows again without being asked for.
        app.buttons["Plans"].firstMatch.tap()
        XCTAssertTrue(plan.waitForExistence(timeout: 5))
        sleep(1)
        XCTAssertEqual(try calls().filter { $0["call"] as? String == "plan" }.count, 1)
        plan.tap()
        // The host holds answers to `plan` until each is released.
        let deadline = Date().addingTimeInterval(10)
        while try calls().filter({ $0["call"] as? String == "plan" }).count < 2, Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
        try post("release")
        XCTAssertTrue(app.staticTexts["Lower the warmup"].firstMatch.waitForExistence(timeout: 10), "the plan opens")
    }

    /// Search finds briefs and plans beside threads, and opens the one tapped.
    @MainActor
    func testSearchFindsThreadsBriefsAndPlans() throws {
        let tab = app.buttons["tab-search"].firstMatch
        XCTAssertTrue(tab.waitForExistence(timeout: 10))
        tab.tap()
        let field = app.searchFields["search-field"].firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("loss")
        let brief = app.buttons["found-brief-text"].firstMatch
        XCTAssertTrue(brief.waitForExistence(timeout: 10), "a brief by its title")
        XCTAssertTrue(app.buttons["found-plan-steps"].firstMatch.exists, "a plan by its title")
        add(named: "search-documents")
        XCTAssertTrue(field.exists, "the bar stays")
        // Only the brief's summary says "shard".
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 4) + "shard")
        XCTAssertTrue(app.buttons["found-plan-steps"].firstMatch.waitForNonExistence(timeout: 5))
        brief.tap()
        XCTAssertTrue(app.staticTexts["Router norms rise first"].firstMatch.waitForExistence(timeout: 10), "the brief opens")
    }

    @MainActor
    private func add(named name: String) {
        let shot = XCTAttachment(screenshot: app.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }

    @MainActor
    func testLiveEventsUpdateTheList() throws {
        XCTAssertTrue(app.buttons["thread-\(Self.ship)"].firstMatch.waitForExistence(timeout: 10))
        _ = try waitForCall("snapshot")
        let janitor = app.buttons["thread-\(Self.janitor)"].firstMatch
        let waiting = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label CONTAINS %@", "needs you"), object: janitor)
        wait(for: [waiting], timeout: 5)
        try post("thread/\(Self.janitor)/status/failed")
        let failed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label CONTAINS %@", "failed"), object: janitor)
        wait(for: [failed], timeout: 5)
    }

    /// Choosing a model while a thread runs shows "Saving…" until confirmed,
    /// lets Send steer immediately while the change is pending, never stops
    /// the running turn, and displays the saved selection in Row 2 once confirmed.
    @MainActor
    func testModelPickerAppliesWhileBusyAndSendSteersWhileSaving() throws {
        openShip()
        let stop = app.buttons["stop"].firstMatch
        XCTAssertTrue(stop.waitForExistence(timeout: 5), "the fixture thread is running")
        let composer = app.textFields["composer"].firstMatch
        XCTAssertTrue(composer.waitForExistence(timeout: 5))
        let modelButton = app.buttons["composer-model"].firstMatch
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5), "the model shows before the box has focus")

        // Model does not live in the top-right thread menu.
        app.buttons["thread-menu"].firstMatch.tap()
        let menuModel = app.buttons.matching(NSPredicate(format: "label == %@ AND identifier != %@", "Model", "composer-model")).firstMatch
        XCTAssertFalse(menuModel.waitForExistence(timeout: 1), "the box's own model button is not the menu's")
        // Dismiss the menu popover first, then tap composer to focus.
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.35)).tap()
        composer.tap()
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5), "the model stays while the box has focus")

        // Hold `act` (`set_model`) while letting `command` (`send`) go straight through.
        try post("hold/act")

        modelButton.tap()

        let defaultModel = app.buttons["model-gpt-6-astra"].firstMatch
        XCTAssertTrue(defaultModel.waitForExistence(timeout: 10), "the host's catalog loaded")
        let apply = app.buttons["model-apply"].firstMatch
        XCTAssertFalse(apply.isEnabled, "Apply waits for a change")

        app.buttons["model-claude-opus-5"].firstMatch.tap()
        app.buttons["effort-xhigh"].firstMatch.tap()
        app.buttons["window-1000000"].firstMatch.tap()
        XCTAssertTrue(apply.isEnabled)

        // Capture a live screenshot of the open model sheet for review evidence.
        XCTContext.runActivity(named: "model-sheet-open") { activity in
            let shot = XCTAttachment(screenshot: app.screenshot())
            shot.name = "model-sheet-open"
            shot.lifetime = .keepAlways
            activity.add(shot)
        }

        apply.tap()

        // The model button says "Saving…" as soon as the sheet goes, with no focus on the box.
        let savingInRow = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label CONTAINS %@", "Saving…"), object: modelButton)
        wait(for: [savingInRow], timeout: 5)
        _ = try waitForCall("act") { (($0["args"] as? [String: Any])?["action"] as? [String: Any])?["action"] as? String == "set_model" }

        // While set_model is still held, Send steers immediately.
        composer.tap()
        composer.typeText("steer while saving model")
        app.buttons["send"].firstMatch.tap()
        let steerCall = try waitForCall("command") {
            let action = ($0["args"] as? [String: Any])?["action"] as? [String: Any]
            return action?["action"] as? String == "send" && action?["prompt"] as? String == "steer while saving model"
        }
        let steerAction = try XCTUnwrap((steerCall["args"] as? [String: Any])?["action"] as? [String: Any])
        XCTAssertEqual(steerAction["delivery"] as? String, "steer")

        // Release set_model and confirm wire format + saved selection display in Row 2.
        try post("release")
        XCTAssertTrue(stop.exists, "changing the next-turn model never stops the running turn")

        composer.tap()
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5))
        let saved = XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "label == %@", "claude-opus-5 · xhigh · 1M"),
            object: modelButton
        )
        wait(for: [saved], timeout: 5)

        let setModelCall = try waitForCall("act") {
            (($0["args"] as? [String: Any])?["action"] as? [String: Any])?["action"] as? String == "set_model"
        }
        let setModelAction = try XCTUnwrap((setModelCall["args"] as? [String: Any])?["action"] as? [String: Any])
        XCTAssertEqual(setModelAction["id"] as? String, Self.ship)
        XCTAssertEqual(setModelAction["model"] as? String, "claude-opus-5")
        XCTAssertEqual(setModelAction["effort"] as? String, "xhigh")
        XCTAssertEqual(setModelAction["contextWindow"] as? Double, 1_000_000)
    }

    /// A refused `set_model` reconciles back to the host's authoritative row and says so.
    @MainActor
    func testModelPickerRefusalReconcilesToCurrentRowAndShowsError() throws {
        openShip()
        let composer = app.textFields["composer"].firstMatch
        let modelButton = app.buttons["composer-model"].firstMatch
        XCTAssertTrue(composer.waitForExistence(timeout: 5))

        // First confirm a known saved model on the thread.
        composer.tap()
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5))
        modelButton.tap()
        XCTAssertTrue(app.buttons["model-claude-opus-5"].firstMatch.waitForExistence(timeout: 10))
        app.buttons["model-claude-opus-5"].firstMatch.tap()
        app.buttons["effort-high"].firstMatch.tap()
        app.buttons["model-apply"].firstMatch.tap()

        // Confirm saved row after re-expanding.
        composer.tap()
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5))
        wait(for: [XCTNSPredicateExpectation(
            predicate: NSPredicate(format: "label == %@", "claude-opus-5 · high"),
            object: modelButton
        )], timeout: 5)

        // Now refuse `act` and try switching to glm-5.3 · max.
        try post("fail/act")
        modelButton.tap()
        XCTAssertTrue(app.buttons["model-glm-5.3"].firstMatch.waitForExistence(timeout: 10))
        app.buttons["model-glm-5.3"].firstMatch.tap()
        app.buttons["effort-max"].firstMatch.tap()
        app.buttons["model-apply"].firstMatch.tap()

        let errorText = app.staticTexts["model-change-error"].firstMatch
        XCTAssertTrue(errorText.waitForExistence(timeout: 5), "the refusal message appears inline")

        composer.tap()
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5))
        XCTAssertEqual(modelButton.label, "claude-opus-5 · high", "reconciled back to the thread's authoritative row")
    }

    /// The message box is two rows at rest and in use: the input across the
    /// whole first row, the model and the actions under it. The model gives
    /// way while a single question is docked.
    @MainActor
    func testComposerKeepsItsTwoRowsAndOffersTheModel() throws {
        openShip()
        let composer = app.textFields["composer"].firstMatch
        let send = app.buttons["send"].firstMatch
        let modelButton = app.buttons["composer-model"].firstMatch
        XCTAssertTrue(composer.waitForExistence(timeout: 5))
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5), "the model shows before the box has focus")
        XCTAssertLessThanOrEqual(composer.frame.maxY, send.frame.minY + 4, "the input stays above the controls")
        let width = composer.frame.width

        composer.tap()
        composer.typeText("hello two-row composer")
        XCTAssertEqual(composer.frame.width, width, accuracy: 1, "focus and text leave the input's width alone")
        send.tap()
        XCTAssertTrue(modelButton.waitForExistence(timeout: 5), "the model stays after a send")

        // On a thread with a single docked question, focusing does not offer the model selector.
        app.navigationBars.buttons.element(boundBy: 0).tap()
        let reviewRow = app.buttons["thread-\(Self.review)"].firstMatch
        XCTAssertTrue(reviewRow.waitForExistence(timeout: 10))
        reviewRow.tap()
        XCTAssertTrue(app.buttons["option-Roots"].firstMatch.waitForExistence(timeout: 5))
        XCTAssertTrue(composer.waitForExistence(timeout: 5))
        composer.tap()
        XCTAssertFalse(modelButton.waitForExistence(timeout: 1), "model selector stays hidden while answering a single question")
    }
}

final class ResultBox: @unchecked Sendable {
    private let lock = NSLock()
    private var result: Result<Data, any Error> = .failure(URLError(.unknown))
    func set(_ value: Result<Data, any Error>) { lock.withLock { result = value } }
    func get() throws -> Data { try lock.withLock { result }.get() }
}

/// Pairs the app with `river-pilot-fake-host` the way a user does: the link the
/// host mints, with a fresh code and its certificate's pin, typed into the
/// pairing screen.
struct FakeHostPairing {
    let control: URL

    /// Pairs when the app shows the pairing screen, which it does on its
    /// first launch on the run's fresh simulator; an app already paired
    /// shows its tabs and is left alone.
    @MainActor
    func pairIfAsked(_ app: XCUIApplication) throws {
        let field = app.descendants(matching: .any)["pairing-link"].firstMatch
        // The app draws its own tab bar; the system's stays hidden.
        let tabs = app.buttons["tab-threads"].firstMatch
        let deadline = Date().addingTimeInterval(60)
        // The welcome, step 1, and, where the simulator has a camera, the scanner stand before the link.
        let onward = ["pairing-start", "pairing-next", "pairing-use-link"].map { app.buttons[$0].firstMatch }
        while !field.exists, !tabs.exists, Date() < deadline {
            if let button = onward.first(where: { $0.exists && $0.isHittable }) { button.tap() }
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        }
        guard field.exists, !tabs.exists else {
            if !tabs.exists { record(app, "neither-pairing-nor-tabs") }
            XCTAssertTrue(tabs.exists, "the app shows its pairing screen or its tabs")
            return
        }
        let link = try XCTUnwrap(
            (JSONSerialization.jsonObject(with: try get("link")) as? [String: Any])?["link"] as? String,
            "the fake host mints a pairing link")
        guard focus(field) else {
            record(app, "pairing-field-never-focused")
            XCTFail("the pairing field never took keyboard focus")
            return
        }
        field.typeText(link)
        app.buttons["pairing-connect"].firstMatch.tap()
        guard tabs.waitForExistence(timeout: 60) else {
            record(app, "pairing-did-not-finish")
            let said = ["pairing-error", "pairing-offline"].map { app.descendants(matching: .any)[$0].firstMatch }
                .filter(\.exists).map(\.label)
            XCTFail("the app did not pair with the fake host\(said.isEmpty ? "" : ": \(said.joined(separator: "; "))")")
            return
        }
    }

    /// Taps `field` until it has keyboard focus, as typing needs; whether
    /// it got it. On a new simulator's first launch of the app, a tap on the
    /// pairing screen can leave the field unfocused: typing then failed with
    /// "Neither element nor any descendant has keyboard focus" in 1 of 20
    /// perf runs, and 9 of 46 pairings needed a second tap.
    @MainActor
    private func focus(_ field: XCUIElement) -> Bool {
        let focused = NSPredicate(format: "hasKeyboardFocus == true")
        for tap in 1...5 {
            field.tap()
            let wait = XCTNSPredicateExpectation(predicate: focused, object: field)
            if XCTWaiter().wait(for: [wait], timeout: 5) == .completed {
                if tap > 1 { XCTContext.runActivity(named: "the pairing field took \(tap) taps to focus") { _ in } }
                return true
            }
        }
        return false
    }

    /// Keeps a screenshot and the element tree of a pairing that went wrong.
    @MainActor
    private func record(_ app: XCUIApplication, _ name: String) {
        XCTContext.runActivity(named: name) { activity in
            for attachment in [XCTAttachment(screenshot: app.screenshot()), XCTAttachment(string: app.debugDescription)] {
                attachment.name = name
                attachment.lifetime = .keepAlways
                activity.add(attachment)
            }
        }
    }

    private func get(_ path: String) throws -> Data {
        let done = DispatchSemaphore(value: 0)
        let box = ResultBox()
        URLSession.shared.dataTask(with: URLRequest(url: control.appendingPathComponent(path))) { data, response, error in
            if let error {
                box.set(.failure(error))
            } else if let data, (response as? HTTPURLResponse)?.statusCode == 200 {
                box.set(.success(data))
            } else {
                box.set(.failure(URLError(.badServerResponse)))
            }
            done.signal()
        }.resume()
        guard done.wait(timeout: .now() + 10) == .success else { throw URLError(.timedOut) }
        return try box.get()
    }
}
