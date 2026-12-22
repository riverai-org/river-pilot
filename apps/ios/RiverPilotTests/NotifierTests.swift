import Foundation
import RiverPilotKit
import Testing

@testable import RiverPilot

@MainActor
struct NotifierTests {
    private func thread(_ id: String, host: String = "mac", unread: Bool = false, asks: String? = nil) -> FleetThread {
        FleetThread(
            hostId: host, hostName: "Studio Mac", thread: RiverPilotThread(id: id, title: "Thread \(id)", unread: unread),
            requests: asks.map { [Item(id: "q-\(id)", threadId: id, kind: .question, text: $0, state: .pending)] } ?? [])
    }

    /// What a computer holds when it is first seen is no news.
    @Test func aComputersFirstThreadsTellNothing() {
        var seen: [String: [String: Notifier.Seen]] = [:]
        let alerts = Notifier.alerts(for: [thread("a", unread: true), thread("b", asks: "Ship it?")], seen: &seen, onScreen: nil)
        #expect(alerts.isEmpty)
        #expect(seen["mac"]?["b"] == Notifier.Seen(needsYou: true, unread: false))
    }

    @Test func aThreadThatStartsToWaitOrFinishesTellsOnce() {
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a"), thread("b")], seen: &seen, onScreen: nil)
        let changed = [thread("a", unread: true), thread("b", asks: "Ship it?")]
        let alerts = Notifier.alerts(for: changed, seen: &seen, onScreen: nil)
        #expect(alerts.map(\.kind) == [.unread, .needsYou])
        #expect(alerts.last?.body == "Ship it?")
        #expect(Notifier.alerts(for: changed, seen: &seen, onScreen: nil).isEmpty, "the same state tells nothing again")
    }

    /// The thread on screen is not news, nor is it told of once the user leaves it.
    @Test func theThreadOnScreenTellsNothing() {
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil)
        let key = ThreadKey(host: "mac", thread: "a")
        #expect(Notifier.alerts(for: [thread("a", asks: "Ship it?")], seen: &seen, onScreen: key).isEmpty)
        #expect(Notifier.alerts(for: [thread("a", asks: "Ship it?")], seen: &seen, onScreen: nil).isEmpty)
    }

    /// A thread's own choice stands beside the switches: muted tells nothing, always tells whatever they say.
    @Test func aThreadsOwnChoiceOverridesTheSwitches() throws {
        let suite = "notifier-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        var seen: [String: [String: Notifier.Seen]] = [:]
        let before = [thread("a"), thread("b"), thread("c")]
        _ = Notifier.alerts(for: before, seen: &seen, onScreen: nil)
        let waiting = [thread("a", asks: "Ship it?"), thread("b", asks: "Ship it?"), thread("c", unread: true)]
        let alerts = Notifier.alerts(for: waiting, seen: &seen, onScreen: nil)
        #expect(Notifier.wanted(alerts, defaults: defaults).map(\.key.thread) == ["a", "b", "c"])

        ThreadNotify.set(.muted, for: ThreadKey(host: "mac", thread: "a"), in: defaults)
        ThreadNotify.set(.always, for: ThreadKey(host: "mac", thread: "c"), in: defaults)
        defaults.set(false, forKey: NotifyPreference.unread.rawValue)
        defaults.set(false, forKey: NotifyPreference.needsYou.rawValue)
        #expect(Notifier.wanted(alerts, defaults: defaults).map(\.key.thread) == ["c"])
        #expect(Notifier.waiting(waiting, defaults: defaults) == 1, "a muted thread is not counted on the badge")

        // Back at the default, nothing of the thread is kept.
        ThreadNotify.set(.standard, for: ThreadKey(host: "mac", thread: "a"), in: defaults)
        ThreadNotify.set(.standard, for: ThreadKey(host: "mac", thread: "c"), in: defaults)
        #expect(ThreadNotify.all(in: defaults).isEmpty)
        #expect(Notifier.waiting(waiting, defaults: defaults) == 2)
    }

    /// A thread that waits and is unread tells as one that waits; a thread new to a known computer tells too.
    @Test func aNewThreadOnAKnownComputerTells() {
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil)
        let alerts = Notifier.alerts(for: [thread("a"), thread("c", unread: true, asks: "Which one?")], seen: &seen, onScreen: nil)
        #expect(alerts.map(\.kind) == [.needsYou])
        #expect(alerts.first?.key == ThreadKey(host: "mac", thread: "c"))
    }

    private func thread(_ id: String, unread: Bool = false, says text: String, item: String = "n1", priority: String? = nil) -> FleetThread {
        FleetThread(
            hostId: "mac", hostName: "Studio Mac", thread: RiverPilotThread(id: id, title: "Thread \(id)", unread: unread),
            notice: ThreadNotice(item: item, text: text, priority: priority))
    }

    /// A message the agent sent the user is told in the agent's words, once, whether its
    /// unread mark comes with it, after it, or before it.
    @Test func anAgentsMessageTellsOnceInItsOwnWords() {
        let start = Date(timeIntervalSince1970: 1_000)
        // The message and its mark together.
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil, at: start)
        let together = [thread("a", unread: true, says: "The build is green.")]
        var alerts = Notifier.alerts(for: together, seen: &seen, onScreen: nil, at: start)
        #expect(alerts.map(\.kind) == [.unread])
        #expect(alerts.first?.body == "The build is green.")
        #expect(alerts.first?.note.id == "unread/mac/a")
        #expect(Notifier.alerts(for: together, seen: &seen, onScreen: nil, at: start + 1).isEmpty)

        // The message first, its mark a moment later.
        seen = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil, at: start)
        alerts = Notifier.alerts(for: [thread("a", says: "The build is green.")], seen: &seen, onScreen: nil, at: start)
        #expect(alerts.map(\.body) == ["The build is green."])
        #expect(Notifier.alerts(for: [thread("a", says: "The build is green.")], seen: &seen, onScreen: nil, at: start + 1).isEmpty)
        #expect(Notifier.alerts(for: together, seen: &seen, onScreen: nil, at: start + 2).isEmpty, "its mark is no more news")

        // The mark first, the message a moment later.
        seen = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil, at: start)
        alerts = Notifier.alerts(for: [thread("a", unread: true)], seen: &seen, onScreen: nil, at: start)
        #expect(alerts.map(\.body) == ["Finished a reply"])
        #expect(Notifier.alerts(for: together, seen: &seen, onScreen: nil, at: start + 1).isEmpty, "it was told of as that reply")

        // A second message to a thread still unread is news again.
        let second = [thread("a", unread: true, says: "Deployed.", item: "n2")]
        alerts = Notifier.alerts(for: second, seen: &seen, onScreen: nil, at: start + 60)
        #expect(alerts.map(\.body) == ["Deployed."])
        #expect(Notifier.alerts(for: second, seen: &seen, onScreen: nil, at: start + 61).isEmpty)
    }

    /// A message sent as `fyi` tells nothing, and neither does the unread mark it leaves; a
    /// reply that comes long after it is told as any other.
    @Test func anFyiMessageTellsNothing() {
        let start = Date(timeIntervalSince1970: 1_000)
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a"), thread("b")], seen: &seen, onScreen: nil, at: start)
        let quiet = [thread("a", says: "Notes saved.", priority: "fyi"), thread("b", unread: true, says: "Notes saved.", priority: "fyi")]
        #expect(Notifier.alerts(for: quiet, seen: &seen, onScreen: nil, at: start).isEmpty)
        let marked = [thread("a", unread: true, says: "Notes saved.", priority: "fyi"), quiet[1]]
        #expect(Notifier.alerts(for: marked, seen: &seen, onScreen: nil, at: start + 1).isEmpty)

        // A mark that never came does not hide a later reply.
        seen = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil, at: start)
        #expect(Notifier.alerts(for: [quiet[0]], seen: &seen, onScreen: nil, at: start).isEmpty)
        let later = Notifier.alerts(for: [marked[0]], seen: &seen, onScreen: nil, at: start + Notifier.markWait + 1)
        #expect(later.map(\.body) == ["Finished a reply"])
    }

    /// An unread mark first met in a new snapshot came with no event, and no snapshot says
    /// whether an agent's message asked to be kept quiet: it is told only when a reply left it.
    @Test func aMarkMetInANewSnapshotTellsOnlyOfAReply() async {
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a"), thread("b"), thread("c")], seen: &seen, onScreen: nil)
        let after = [thread("a", unread: true), thread("b", unread: true), thread("c", asks: "Ship it?")]
        var live = seen
        #expect(Notifier.alerts(for: after, seen: &live, onScreen: nil).map(\.unseen) == [false, false, false])
        let alerts = Notifier.alerts(for: after, seen: &seen, onScreen: nil, resynced: ["mac"])
        #expect(alerts.map(\.unseen) == [true, true, false], "what needs the user is told whatever left it")

        func said(_ id: String, notification: Bool) -> Item {
            Item(id: id, threadId: "a", kind: .assistant, text: "Notes saved.", state: .complete, notification: notification)
        }
        let asked = Item(id: "u", threadId: "a", kind: .user, text: "Save the notes.", state: .complete)
        #expect(!Notifier.endsInAReply([asked, said("n", notification: true)]), "a message of a priority the phone was not told")
        #expect(Notifier.endsInAReply([asked, said("n", notification: true), said("r", notification: false)]))
        #expect(!Notifier.endsInAReply([asked]))

        // Thread a ends in an agent's message, thread b in a reply; a computer that does not say tells nothing.
        var asks: [String] = []
        let told = await Notifier.confirmed(alerts) { key in
            asks.append(key.thread)
            return key.thread == "b"
        }
        #expect(told.map(\.key.thread) == ["b", "c"])
        #expect(asks == ["a", "b"], "only a mark no event came with is asked about")
        #expect(await Notifier.confirmed(alerts) { _ in false }.map(\.kind) == [.needsYou])
    }

    /// An agent's message follows Finished replies and the thread's own choice as any reply
    /// does, is cut to what a notification shows, and is not told of the thread on screen.
    @Test func anAgentsMessageFollowsTheUsersChoices() throws {
        let (defaults, suite) = try defaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a"), thread("b"), thread("c")], seen: &seen, onScreen: nil)
        let long = String(repeating: "x", count: Notifier.bodyLimit + 20)
        let said = [
            thread("a", unread: true, says: long), thread("b", unread: true, says: "Down.", priority: "urgent"),
            thread("c", unread: true, says: "Hidden."),
        ]
        let alerts = Notifier.alerts(for: said, seen: &seen, onScreen: ThreadKey(host: "mac", thread: "c"))
        #expect(alerts.map(\.key.thread) == ["a", "b"])
        #expect(alerts.first?.body.count == Notifier.bodyLimit)
        #expect(Notifier.alerts(for: said, seen: &seen, onScreen: nil).isEmpty, "nor is it told once the user leaves the thread")

        ThreadNotify.set(.muted, for: ThreadKey(host: "mac", thread: "a"), in: defaults)
        #expect(Notifier.wanted(alerts, defaults: defaults).map(\.key.thread) == ["b"])
        defaults.set(false, forKey: NotifyPreference.unread.rawValue)
        #expect(Notifier.wanted(alerts, defaults: defaults).isEmpty)
        ThreadNotify.set(.always, for: ThreadKey(host: "mac", thread: "b"), in: defaults)
        #expect(Notifier.wanted(alerts, defaults: defaults).map(\.body) == ["Down."])
    }

    /// A message that leaves a need no button answers says the need in the agent's words.
    @Test func aNeedTheAgentDeclaredSaysItsMessage() {
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a")], seen: &seen, onScreen: nil)
        let needs = FleetThread(
            hostId: "mac", hostName: "Studio Mac", thread: RiverPilotThread(id: "a", title: "Thread a", unread: true), alerts: 1,
            notice: ThreadNotice(item: "n1", text: "Pick a region before I deploy.", priority: "fyi"))
        let alerts = Notifier.alerts(for: [needs], seen: &seen, onScreen: nil)
        #expect(alerts.map(\.kind) == [.needsYou])
        #expect(alerts.first?.body == "Pick a region before I deploy.")
    }

    private func thread(_ id: String, status: ThreadStatus, unread: Bool = false) -> FleetThread {
        FleetThread(hostId: "mac", hostName: "Studio Mac", thread: RiverPilotThread(id: id, title: "Thread \(id)", status: status, unread: unread))
    }

    private func defaults() throws -> (UserDefaults, String) {
        let suite = "notifier-tests-\(UUID().uuidString)"
        return (try #require(UserDefaults(suiteName: suite)), suite)
    }

    /// A thread set to always notify tells when its turn ends, whatever Finished replies says
    /// and though nothing is left unread; any other thread's turn ends quietly.
    @Test func alwaysNotifyTellsWhenATurnFinishes() throws {
        let (defaults, suite) = try defaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(false, forKey: NotifyPreference.unread.rawValue)
        ThreadNotify.set(.always, for: ThreadKey(host: "mac", thread: "a"), in: defaults)
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a", status: .running), thread("b", status: .running), thread("c", status: .running)], seen: &seen, onScreen: nil)
        let ended = [thread("a", status: .idle), thread("b", status: .idle), thread("c", status: .idle, unread: true)]
        let alerts = Notifier.alerts(for: ended, seen: &seen, onScreen: nil)
        #expect(alerts.map(\.kind) == [.finished, .finished, .unread])
        let wanted = Notifier.wanted(alerts, defaults: defaults)
        #expect(wanted.map(\.key.thread) == ["a"])
        #expect(wanted.first?.body == "Finished a turn")
        #expect(Notifier.alerts(for: ended, seen: &seen, onScreen: nil).isEmpty, "and tells it once")

        // With Finished replies on, a turn that left nothing unread still tells only of the thread set to always.
        defaults.set(true, forKey: NotifyPreference.unread.rawValue)
        #expect(Notifier.wanted(alerts, defaults: defaults).map(\.key.thread) == ["a", "c"])
        // The reply a turn leaves and the turn's end take one place in Notification Center.
        #expect(alerts[0].note.id == "unread/mac/a")
        #expect(alerts[2].note.id == "unread/mac/c")
    }

    /// A need no button answers, as a pull request waiting for the user's approval, follows
    /// the Needs you switch and not Finished replies.
    @Test func aPullRequestToApproveFollowsNeedsYou() throws {
        let (defaults, suite) = try defaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        func pullRequest(waiting: Bool) -> FleetThread {
            FleetThread(
                hostId: "mac", hostName: "Studio Mac", thread: RiverPilotThread(id: "pr", title: "Fix the build", unread: waiting),
                alerts: waiting ? 1 : 0)
        }
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [pullRequest(waiting: false)], seen: &seen, onScreen: nil)
        let alerts = Notifier.alerts(for: [pullRequest(waiting: true)], seen: &seen, onScreen: nil)
        #expect(alerts.map(\.kind) == [.needsYou])
        #expect(alerts.first?.ask == nil)
        #expect(alerts.first?.note.category == nil, "it carries no buttons")

        defaults.set(false, forKey: NotifyPreference.unread.rawValue)
        #expect(Notifier.wanted(alerts, defaults: defaults).count == 1, "Finished replies off does not silence it")
        defaults.set(true, forKey: NotifyPreference.unread.rawValue)
        defaults.set(false, forKey: NotifyPreference.needsYou.rawValue)
        #expect(Notifier.wanted(alerts, defaults: defaults).isEmpty, "Needs you off does")
    }

    /// A muted thread tells nothing of any kind, whatever the switches say.
    @Test func aMutedThreadTellsNothing() throws {
        let (defaults, suite) = try defaults()
        defer { defaults.removePersistentDomain(forName: suite) }
        ThreadNotify.set(.muted, for: ThreadKey(host: "mac", thread: "a"), in: defaults)
        var seen: [String: [String: Notifier.Seen]] = [:]
        _ = Notifier.alerts(for: [thread("a", status: .running)], seen: &seen, onScreen: nil)
        let ended = Notifier.alerts(for: [thread("a", status: .idle)], seen: &seen, onScreen: nil)
        let unread = Notifier.alerts(for: [thread("a", unread: true)], seen: &seen, onScreen: nil)
        let asks = Notifier.alerts(for: [thread("a", unread: true, asks: "Ship it?")], seen: &seen, onScreen: nil)
        #expect((ended + unread + asks).map(\.kind) == [.finished, .unread, .needsYou])
        #expect(Notifier.wanted(ended + unread + asks, defaults: defaults).isEmpty)
        #expect(Notifier.waiting([thread("a", asks: "Ship it?")], defaults: defaults) == 0)
    }

    /// A question's notification carries Answer and Ignore, an approval's Allow once and Deny;
    /// a request too long to show whole can only be denied from it.
    @Test func aNotificationCarriesTheButtonsForWhatIsAsked() {
        func asking(_ kind: ItemKind, _ text: String) -> FleetThread {
            FleetThread(
                hostId: "mac", hostName: "Studio Mac", thread: RiverPilotThread(id: "a", title: "Thread a"),
                requests: [Item(id: "r", threadId: "a", kind: kind, text: text, state: .pending)])
        }
        func note(_ thread: FleetThread) -> LocalNote? {
            var seen: [String: [String: Notifier.Seen]] = ["mac": [:]]
            return Notifier.alerts(for: [thread], seen: &seen, onScreen: nil).first?.note
        }
        let question = note(asking(.question, "Ship it?"))
        #expect(question?.category == NotificationCategory.question)
        #expect(question?.item == "r")
        #expect(question?.id == "needsYou/mac/a")
        #expect(note(asking(.approval, "rm -rf build"))?.category == NotificationCategory.approval)
        let long = note(asking(.approval, String(repeating: "x", count: Notifier.bodyLimit + 1)))
        #expect(long?.category == NotificationCategory.approvalDenyOnly)
        #expect(long?.body.count == Notifier.bodyLimit)

        let categories = Dictionary(uniqueKeysWithValues: NotificationCategory.all.map { ($0.identifier, $0) })
        #expect(categories[NotificationCategory.question]?.actions.map(\.title) == ["Answer…", "Ignore"])
        #expect(categories[NotificationCategory.approval]?.actions.map(\.title) == ["Allow once", "Deny"])
        #expect(categories[NotificationCategory.approval]?.actions.first?.options.contains(.authenticationRequired) == true, "allowing needs the phone unlocked")
        #expect(categories[NotificationCategory.approvalDenyOnly]?.actions.map(\.title) == ["Deny"])
    }

    @Test func savedSidebarAndHubCopyNeverSeedNotifierBaselineBeforeLiveSync() {
        let savedOffline = HostState(
            id: "mac", name: "Studio Mac", online: false, lastSeen: Date(),
            snapshot: Snapshot(sidebarThreads: [SidebarThread(thread: RiverPilotThread(id: "old-q", title: "Old"), host: "mac")]),
            syncGeneration: 0)
        let hubReplica = HostState(
            id: "vm", name: "VM", online: false, lastSeen: Date(),
            snapshot: Snapshot(threads: [RiverPilotThread(id: "vm-q", title: "VM Old")]),
            syncGeneration: 1, hubCopy: true)
        #expect(Notifier.liveAuthoritativeHosts([savedOffline, hubReplica]).isEmpty)

        var seen: [String: [String: Notifier.Seen]] = [:]
        // Once the real host connects (`syncGeneration == 1`, `online == true`, `hubCopy == false`)
        // with old pending questions/alerts, it is treated as the host's first live baseline -> 0 alerts!
        let liveMac = HostState(
            id: "mac", name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "old-q", title: "Old", unread: true)],
                items: [Item(id: "q1", threadId: "old-q", kind: .question, text: "Old question?", state: .pending)],
                alerts: ["old-q": 1]),
            syncGeneration: 1)
        let authoritative = Notifier.liveAuthoritativeHosts([liveMac, hubReplica])
        #expect(authoritative.map(\.id) == ["mac"])
        let alerts = Notifier.alerts(for: Fleet.ownedThreads(hosts: authoritative), seen: &seen, onScreen: nil)
        #expect(alerts.isEmpty, "first live snapshot after SavedSidebar must never spam old questions/alerts")
        #expect(seen["mac"]?["old-q"] == Notifier.Seen(needsYou: true, unread: true))

        // After `MultiRelay.pause()` drains final events and marks the host offline (`online == false`, `syncGeneration == 1`),
        // `liveAuthoritativeHosts` still includes it so `beforeBackgroundSuspend -> notifier.flush()` posts drained questions!
        let postPauseDrainedMac = HostState(
            id: "mac", name: "Studio Mac", online: false, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [
                    RiverPilotThread(id: "old-q", title: "Old", unread: true),
                    RiverPilotThread(id: "new-q", title: "Deploy", unread: true),
                ],
                items: [
                    Item(id: "q1", threadId: "old-q", kind: .question, text: "Old question?", state: .pending),
                    Item(id: "q2", threadId: "new-q", kind: .question, text: "Approve canary?", state: .pending),
                ],
                alerts: ["old-q": 1]),
            syncGeneration: 1)
        let postDrainHosts = Notifier.liveAuthoritativeHosts([postPauseDrainedMac, savedOffline, hubReplica])
        #expect(postDrainHosts.map(\.id) == ["mac"])
        let drainAlerts = Notifier.alerts(for: Fleet.ownedThreads(hosts: postDrainHosts), seen: &seen, onScreen: nil)
        #expect(drainAlerts.map(\.key) == [ThreadKey(host: "mac", thread: "new-q")])
    }
}
