import XCTest

/// The hang scenario: the app against `river-pilot-fake-host --synthetic`, a host
/// with the shape of a heavy user's store. `scripts/ios-test.sh perf` runs
/// it with `RIVER_PILOT_PERF=1`; every other run skips it. The script first pairs
/// the app with the host (`testPairsWithTheFakeHost`), then launches it
/// under xctrace and marks `cold-launch` itself (`RIVER_PILOT_PERF_LAUNCHED=1`);
/// `testScenario` then takes it over. Each later step posts `/mark/<step>` to the
/// fake host as it starts, so a stall the app's hang watchdog records falls in
/// the step that caused it.
final class PerfScenario: XCTestCase {
    var control = URL(string: "http://127.0.0.1:0")!

    /// Pairs the app through its pairing screen, so that the launch xctrace
    /// makes connects with the pairing it saved.
    @MainActor
    func testPairsWithTheFakeHost() throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["RIVER_PILOT_PERF"] == "1", let control = environment["RIVER_PILOT_E2E_CONTROL"].flatMap(URL.init(string:)) else {
            throw XCTSkip("RIVER_PILOT_PERF is unset; run through scripts/ios-test.sh perf")
        }
        let app = XCUIApplication()
        app.launch()
        try FakeHostPairing(control: control).pairIfAsked(app)
        XCTAssertTrue(app.buttons["tab-threads"].firstMatch.exists, "the app is paired")
        app.terminate()
    }

    @MainActor
    func testScenario() throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["RIVER_PILOT_PERF"] == "1", let control = environment["RIVER_PILOT_E2E_CONTROL"].flatMap(URL.init(string:)) else {
            throw XCTSkip("RIVER_PILOT_PERF is unset; run through scripts/ios-test.sh perf")
        }
        self.control = control
        let ids = try XCTUnwrap(JSONSerialization.jsonObject(with: get("synthetic")) as? [String: Any])
        let largest = try XCTUnwrap(ids["largest"] as? String, "the fake host runs with --synthetic: \(ids)")
        let active = try XCTUnwrap(ids["active"] as? [String])
        let perMinute = environment["RIVER_PILOT_PERF_EVENTS_PER_MINUTE"] ?? "429"
        let app = XCUIApplication()
        app.launchArguments = ["-hang-watchdog"]
        let row = app.buttons["thread-\(largest)"].firstMatch

        if environment["RIVER_PILOT_PERF_LAUNCHED"] == "1" {
            app.activate()
        } else {
            try mark("cold-launch")
            app.launch()
        }
        let threads = app.buttons["tab-threads"].firstMatch
        XCTAssertTrue(threads.waitForExistence(timeout: 120), "the tab bar shows")
        if !threads.isSelected { threads.tap() }
        XCTAssertTrue(row.waitForExistence(timeout: 120), "the thread list shows the largest thread")

        try mark("warm-launch")
        XCUIDevice.shared.press(.home)
        sleep(2)
        app.activate()
        XCTAssertTrue(row.waitForExistence(timeout: 60), "the thread list shows after returning to the foreground")

        try mark("scroll-thread-list")
        let list = app.collectionViews.firstMatch
        let lastActive = try XCTUnwrap(active.last)
        let last = app.buttons["thread-\(lastActive)"].firstMatch
        for _ in 0..<15 where !(last.exists && last.isHittable) { list.swipeUp(velocity: .fast) }
        for _ in 0..<15 where !row.isHittable { list.swipeDown(velocity: .fast) }

        try mark("open-largest")
        row.tap()
        let shown = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier BEGINSWITH 'assistant-' OR identifier BEGINSWITH 'work-' OR identifier == 'retry-messages'"))
            .firstMatch
        XCTAssertTrue(shown.waitForExistence(timeout: 120), "the largest thread's newest page shows")
        if app.buttons["retry-messages"].exists {
            try mark("open-failed")
            XCTFail("the largest thread's newest page failed to load")
        }

        try mark("page-to-top")
        let transcript = app.scrollViews.firstMatch
        let earlier = app.buttons["load-earlier"].firstMatch
        let budget = Date().addingTimeInterval(Double(environment["RIVER_PILOT_PERF_PAGING_SECONDS"] ?? "120") ?? 120)
        let topRow = app.descendants(matching: .any)
            .matching(NSPredicate(format: "identifier BEGINSWITH 'assistant-' OR identifier BEGINSWITH 'work-'"))
            .firstMatch
        var top = ""
        var stillSwipes = 0
        while Date() < budget, stillSwipes < 3 {
            if earlier.exists, earlier.isHittable, earlier.isEnabled, earlier.label == "Load earlier" {
                earlier.tap()
                stillSwipes = 0
            } else {
                transcript.swipeDown(velocity: .fast)
                let now = topRow.exists ? "\(topRow.identifier)@\(Int(topRow.frame.minY / 50))" : ""
                stillSwipes = now == top && !earlier.exists ? stillSwipes + 1 : 0
                top = now
            }
        }
        if stillSwipes >= 3 {
            for attachment in [XCTAttachment(screenshot: app.screenshot()), XCTAttachment(string: app.debugDescription)] {
                attachment.name = "paging-stopped"
                attachment.lifetime = .keepAlways
                add(attachment)
            }
        }
        let pages = try olderPages(of: largest)
        try mark("paged-\(pages)")
        XCTAssertGreaterThan(pages, 0, "the largest thread paged back")
        XCTAssertFalse(app.buttons["retry-messages"].exists, "every page of the largest thread loaded")

        try mark("send")
        let composer = app.textFields["composer"].firstMatch
        composer.tap()
        composer.typeText("perf probe")
        app.buttons["send"].firstMatch.tap()
        XCTAssertTrue(try hostReceived(prompt: "perf probe", within: 30), "the host received the sent message")

        try mark("live-events")
        let syncs = try count("sync")
        try post("live/30/\(perMinute)")
        sleep(32)
        XCTAssertGreaterThan(try count("sync"), syncs, "the app followed the live events' sync heads")

        try mark("disconnect")
        let snapshots = try count("snapshot")
        try post("disconnect")
        sleep(5)
        try mark("reconnect")
        try post("connect")
        sleep(10)
        // The app tries again after its backoff, which reaches 10 seconds.
        let returned = Date().addingTimeInterval(30)
        while try count("snapshot") <= snapshots, Date() < returned { sleep(1) }
        XCTAssertGreaterThan(try count("snapshot"), snapshots, "the app reloaded the host after it returned")

        try mark("background-foreground")
        XCUIDevice.shared.press(.home)
        sleep(3)
        app.activate()
        XCTAssertTrue(composer.waitForExistence(timeout: 60), "the thread shows after returning to the foreground")
        sleep(5)
        try mark("end")
    }

    /// How many `name` calls reached the fake host.
    func count(_ name: String) throws -> Int {
        let calls = try XCTUnwrap(JSONSerialization.jsonObject(with: get("calls")) as? [[String: Any]])
        return calls.filter { $0["call"] as? String == name }.count
    }

    /// The distinct older pages of `thread` the app asked the fake host for.
    func olderPages(of thread: String) throws -> Int {
        let calls = try XCTUnwrap(JSONSerialization.jsonObject(with: get("calls")) as? [[String: Any]])
        let befores = calls.compactMap { call -> Int? in
            guard call["call"] as? String == "transcript_page", let args = call["args"] as? [String: Any],
                args["threadId"] as? String == thread
            else { return nil }
            return (args["before"] as? NSNumber)?.intValue
        }
        return Set(befores).count
    }

    /// Whether a send of `prompt` reached the fake host within `seconds`.
    /// The transcript may be scrolled far from the newest row, so the row
    /// itself need not exist on screen.
    func hostReceived(prompt: String, within seconds: TimeInterval) throws -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            let calls = try XCTUnwrap(JSONSerialization.jsonObject(with: get("calls")) as? [[String: Any]])
            if calls.contains(where: { (($0["args"] as? [String: Any])?["action"] as? [String: Any])?["prompt"] as? String == prompt }) {
                return true
            }
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        }
        return false
    }

    func mark(_ step: String) throws {
        try post("mark/\(step)")
    }

    @discardableResult
    func post(_ path: String) throws -> Data {
        var request = URLRequest(url: control.appendingPathComponent(path))
        request.httpMethod = "POST"
        return try send(request)
    }

    func get(_ path: String) throws -> Data {
        try send(URLRequest(url: control.appendingPathComponent(path)))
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
        wait(for: [done], timeout: 10)
        return try box.get()
    }
}
