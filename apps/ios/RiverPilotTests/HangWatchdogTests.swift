#if DEBUG
    import Testing

    @testable import RiverPilot

    struct HangWatchdogTests {
        @Test func aLatePingIsAStall() {
            #expect(HangWatchdog.finish(late: 0.25, spanned: false, wroteOpen: false) == .stall(ms: 250))
            #expect(HangWatchdog.finish(late: 1.5, spanned: false, wroteOpen: true) == .stall(ms: 1500))
            #expect(HangWatchdog.finish(late: 0.05, spanned: false, wroteOpen: false) == .nothing)
        }

        /// A ping answered once the app went to or came back from the
        /// background is no stall; one that already wrote open lines withdraws them.
        @Test func aPingThatSpannedTheBackgroundIsNoStall() {
            #expect(HangWatchdog.finish(late: 3, spanned: true, wroteOpen: true) == .dropped)
            #expect(HangWatchdog.finish(late: 0.5, spanned: true, wroteOpen: false) == .nothing)
        }
    }
#endif
