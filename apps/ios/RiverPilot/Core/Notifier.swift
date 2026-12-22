import RiverPilotKit
import SwiftUI
import UserNotifications

/// What the user chose to be told about, kept with the app's own settings.
enum NotifyPreference: String, CaseIterable {
    case needsYou = "notifyNeedsYou"
    case unread = "notifyUnread"
    case badge = "badgeAppIcon"

    /// Each is on until the user turns it off.
    func isOn(in defaults: UserDefaults) -> Bool { defaults.object(forKey: rawValue) as? Bool ?? true }
}

/// What one thread tells the user, beside the app's own switches. Kept on this phone,
/// and only for a thread that is not left at the default.
nonisolated enum ThreadNotify: String, CaseIterable, Identifiable, Sendable {
    /// As the switches in Settings say.
    case standard = "default"
    /// Whatever the switches say.
    case always
    case muted

    static let key = "threadNotify"

    var id: String { rawValue }

    var name: String {
        switch self {
        case .standard: "Default"
        case .always: "Always notify"
        case .muted: "Mute"
        }
    }

    var symbol: String {
        switch self {
        case .standard: "bell"
        case .always: "bell.badge.fill"
        case .muted: "bell.slash"
        }
    }

    private static func name(_ thread: ThreadKey) -> String { "\(thread.host)/\(thread.thread)" }

    /// Every choice that is not the default, by thread.
    static func all(in defaults: UserDefaults) -> [String: String] {
        defaults.dictionary(forKey: key) as? [String: String] ?? [:]
    }

    static func of(_ thread: ThreadKey, among choices: [String: String]) -> ThreadNotify {
        choices[name(thread)].flatMap(ThreadNotify.init(rawValue:)) ?? .standard
    }

    static func of(_ thread: ThreadKey, in defaults: UserDefaults) -> ThreadNotify { of(thread, among: all(in: defaults)) }

    static func set(_ choice: ThreadNotify, for thread: ThreadKey, in defaults: UserDefaults) {
        var choices = all(in: defaults)
        choices[name(thread)] = choice == .standard ? nil : choice.rawValue
        defaults.set(choices, forKey: key)
    }
}

/// One notification to show, as the app says it: what a test reads in the system's place.
nonisolated struct LocalNote: Equatable, Sendable {
    /// One of a kind a thread: a later one takes the earlier one's place.
    var id: String
    var title: String
    var subtitle = ""
    var body: String
    /// The buttons it carries (`NotificationCategory`), if any.
    var category: String?
    var key: ThreadKey
    /// The pending question or approval its buttons act on.
    var item: String?
    /// Shown even while its thread is on screen: an action that was not sent.
    var notSent = false

    static let itemKey = "item"
    static let notSentKey = "notSent"
}

/// Where notifications and the badge go: the system's notification center, or a test's own.
protocol NotificationPosting: AnyObject {
    /// Whether notifications may be shown. It never asks: Settings does, when the user chooses to.
    func allowed() async -> Bool
    func post(_ note: LocalNote) async
    func setBadge(_ count: Int) async
}

/// The system's notification center. Nothing reaches it from outside the phone.
final class SystemNotifications: NotificationPosting {
    private let center: UNUserNotificationCenter

    init(center: UNUserNotificationCenter = .current()) {
        self.center = center
    }

    func allowed() async -> Bool { await Notifier.allowed(center: center, asking: false) }

    func post(_ note: LocalNote) async {
        let content = UNMutableNotificationContent()
        content.title = note.title
        content.subtitle = note.subtitle
        content.body = note.body
        content.sound = .default
        content.threadIdentifier = "\(note.key.host)/\(note.key.thread)"
        if let category = note.category { content.categoryIdentifier = category }
        var info: [String: Any] = ["host": note.key.host, "thread": note.key.thread]
        if let item = note.item { info[LocalNote.itemKey] = item }
        if note.notSent { info[LocalNote.notSentKey] = true }
        content.userInfo = info
        try? await center.add(UNNotificationRequest(identifier: note.id, content: content, trigger: nil))
    }

    func setBadge(_ count: Int) async {
        try? await center.setBadgeCount(count)
    }
}

/// Tells the user, by a notification and the app icon's badge, of a thread that
/// starts to wait on them or finishes a reply. It works from what the store
/// already holds, while River Pilot runs, for a short while after the user leaves
/// it, and when iOS lets it refresh in the background (`BackgroundRefresh`):
/// nothing is sent to it from outside, so there is no push service to hear from.
@MainActor
final class Notifier: NSObject, UNUserNotificationCenterDelegate {
    /// What of a thread a change is measured against.
    struct Seen: Equatable {
        var needsYou: Bool
        var unread: Bool
        /// A turn was running.
        var working = false
        /// The last message its agent sent the user (`ThreadNotice.item`), told or not.
        var notice: String?
        /// When that message was read before the unread mark it leaves: the mark is no more news.
        var marks: Date?
        /// When a reply was told of with no message to go by: a message just after it is that reply.
        var replied: Date?
    }

    /// One thing to tell the user.
    struct Alert: Equatable {
        enum Kind: String {
            case needsYou, unread
            /// A turn ended and left nothing unread: told only of a thread set to always notify.
            case finished
        }

        /// What the thread asks, where a notification's buttons can answer it.
        enum Ask: Equatable {
            case question(item: String)
            /// `whole` when the notification shows all of the request: only then may it be allowed from there.
            case approval(item: String, whole: Bool)
        }

        let key: ThreadKey
        let kind: Kind
        let title: String
        let subtitle: String
        let body: String
        /// Nil for a need no button answers, as a pull request to approve or an alert: it still needs the user.
        var ask: Ask?
        /// An unread mark first met in a snapshot the phone asked for, with no event to say what
        /// left it: a reply, or a message its agent sent with a priority no snapshot repeats.
        var unseen = false

        var note: LocalNote {
            let thread = "\(key.host)/\(key.thread)"
            var note = LocalNote(
                // A turn that ended and the reply it left are one piece of news.
                id: "\(kind == .needsYou ? "needsYou" : "unread")/\(thread)", title: title, subtitle: subtitle, body: body, key: key)
            switch ask {
            case .question(let item):
                note.category = NotificationCategory.question
                note.item = item
            case .approval(let item, let whole):
                note.category = whole ? NotificationCategory.approval : NotificationCategory.approvalDenyOnly
                note.item = item
            case nil: break
            }
            return note
        }
    }

    /// The most of a request, or of an agent's message, a notification shows.
    static let bodyLimit = 240
    /// How long after an agent's message its unread mark may follow and still be that message's.
    /// A computer sends the mark a moment later, with its other changes to the list.
    static let markWait: TimeInterval = 30
    /// How long after a reply was told of an agent's message is taken for that same reply.
    static let replyWait: TimeInterval = 5
    /// How long a computer has to say what left an unread mark before its alert is given up.
    static let confirmWait: Duration = .seconds(5)

    private let model: AppModel
    private let poster: any NotificationPosting
    private let appActive: () -> Bool
    private(set) lazy var actions = NotificationActionHandler(gate: ModelActionGate(model: model), poster: poster)
    /// The threads of each computer as last looked at; a computer not here yet has told nothing new.
    private var seen: [String: [String: Seen]] = [:]
    /// Each computer's snapshot as last looked at (`HostState.syncGeneration`).
    private var synced: [String: Int] = [:]
    private var lastBadgeCount: Int?
    private var activeTellTask: Task<Void, Never>?
    private var looking = false
    private var started = false

    init(
        model: AppModel, poster: any NotificationPosting = SystemNotifications(),
        appActive: @escaping () -> Bool = { UIApplication.shared.applicationState == .active }
    ) {
        self.model = model
        self.poster = poster
        self.appActive = appActive
        super.init()
    }

    /// Starts once, from the first page or from a background refresh, whichever comes first.
    func start() {
        guard !started else { return }
        started = true
        let center = UNUserNotificationCenter.current()
        center.delegate = self
        center.setNotificationCategories(NotificationCategory.all)
        model.beforeBackgroundSuspend = { [weak self] in await self?.flush() }
        NotificationCenter.default.addObserver(
            forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.restoreUnsentReplies() }
        }
        restoreUnsentReplies()
        look()
    }

    /// Reads the threads once, and again after the next sidebar or notice change (ignoring `tools` churn).
    private func look() {
        withObservationTracking {
            _ = model.store.sidebarRevision
            _ = model.store.noticesRevision
        } onChange: { [weak self] in
            Task { @MainActor in self?.changed() }
        }
        enqueueTell()
    }

    /// Tells now of what changed, and returns once it is told: before the app is suspended
    /// again, a debounced look would come too late.
    func flush() async {
        await enqueueTell().value
    }

    /// Serializes all notification evaluations in FIFO order, reading the latest `model.store.hosts`
    /// once any in-flight evaluation completes so overlapping `look()` and `flush()` calls never
    /// overwrite `seen`, `synced`, or `lastBadgeCount` out of order.
    @discardableResult
    private func enqueueTell() -> Task<Void, Never> {
        let previous = activeTellTask
        let next = Task { @MainActor [weak self] in
            await previous?.value
            guard let self else { return }
            await self.tell(of: self.model.store.hosts)
        }
        activeTellTask = next
        return next
    }

    /// `hosts` is one reading of the store: the threads and the snapshots they came from belong together.
    /// Only live-synced authoritative snapshots (`!hubCopy && syncGeneration > 0 && snapshot != nil`)
    /// participate in `seen` tracking: excluding `SavedSidebar` disk caches (`syncGeneration == 0`) and
    /// `hubCopy` replicas prevents false baselines on launch/update, while keeping post-sync offline hosts
    /// (`syncGeneration > 0` after `MultiRelay.pause()` drains final events) preserves background-drain alerts.
    static func liveAuthoritativeHosts(_ hosts: [HostState]) -> [HostState] {
        hosts.filter { !$0.hubCopy && $0.syncGeneration > 0 && $0.snapshot != nil }
    }

    private func tell(of hosts: [HostState]) async {
        let liveHosts = Self.liveAuthoritativeHosts(hosts)
        let (liveThreads, allThreads) = await Task.detached(priority: .utility) {
            (Fleet.ownedThreads(hosts: liveHosts), Fleet.ownedThreads(hosts: hosts))
        }.value

        let generations = Dictionary(liveHosts.map { ($0.id, $0.syncGeneration) }, uniquingKeysWith: { first, _ in first })
        let resynced = Set(generations.filter { synced[$0.key] != nil && synced[$0.key] != $0.value }.keys)
        for (hostId, gen) in generations {
            synced[hostId] = gen
        }

        let onScreen = appActive() ? model.threadOnScreen : nil
        // Preserve `seen` baselines for hosts that are temporarily offline/reconnecting so a brief drop
        // never wipes `seen[hostId]` or re-notifies old threads.
        var updatedSeen = seen
        let liveHostIds = Set(liveHosts.map(\.id))
        var activeSeenSubset = updatedSeen.filter { liveHostIds.contains($0.key) }
        let rawAlerts = Self.alerts(for: liveThreads, seen: &activeSeenSubset, onScreen: onScreen, resynced: resynced)
        for (hostId, hostSeen) in activeSeenSubset {
            updatedSeen[hostId] = hostSeen
        }
        // Prune hosts that were explicitly forgotten from the store.
        let knownStoreHostIds = Set(hosts.map(\.id))
        updatedSeen = updatedSeen.filter { knownStoreHostIds.contains($0.key) }
        synced = synced.filter { knownStoreHostIds.contains($0.key) }
        seen = updatedSeen

        let wanted = Self.wanted(rawAlerts, defaults: model.defaults)
        let waiting = NotifyPreference.badge.isOn(in: model.defaults) ? Self.waiting(allThreads, defaults: model.defaults) : 0
        guard wanted.isEmpty == false || lastBadgeCount != waiting else { return }
        // Neither an alert nor the badge asks for leave to show itself.
        guard await poster.allowed() else { return }
        if lastBadgeCount != waiting {
            lastBadgeCount = waiting
            await poster.setBadge(waiting)
        }
        let confirmed = await Self.confirmed(wanted) { [weak self] key in
            await self?.endsInAReply(key) ?? false
        }
        for alert in confirmed { await poster.post(alert.note) }
    }

    /// The alerts to post: an unread mark the phone saw no event for is told only once
    /// `reply` says a reply left it. No snapshot carries the priority of an agent's message,
    /// so a mark such a message may have left stays silent, as one sent `fyi` asks.
    static func confirmed(_ alerts: [Alert], reply: (ThreadKey) async -> Bool) async -> [Alert] {
        var confirmed: [Alert] = []
        for alert in alerts {
            if alert.unseen {
                let replied = await reply(alert.key)
                if !replied { continue }
            }
            confirmed.append(alert)
        }
        return confirmed
    }

    /// Whether the newest thing the agent wrote in `items`, a thread's last page, is a reply:
    /// false when it is a message sent with `notify_user`, or when there is none.
    static func endsInAReply(_ items: [Item]) -> Bool {
        guard let last = items.last(where: { $0.kind == .assistant && $0.state == .complete }) else { return false }
        return last.notification != true
    }

    /// Asks `key`'s computer for the thread's last page. A computer that does not answer in
    /// time leaves the mark untold: the app's badge and the list still show it.
    private func endsInAReply(_ key: ThreadKey) async -> Bool {
        let store = model.store
        let call = Task { () -> TranscriptPage? in
            let reply = try? await store.call(host: key.host, "transcript_page", args: ["threadId": .string(key.thread)])
            return try? reply?.decode(TranscriptPage.self)
        }
        let limit = Task {
            try? await Task.sleep(for: Self.confirmWait)
            call.cancel()
        }
        defer { limit.cancel() }
        guard let page = await call.value, page.threadId == key.thread else { return false }
        return Self.endsInAReply(page.items)
    }

    /// Changes that arrive together are read once.
    private func changed() {
        guard !looking else { return }
        looking = true
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(250))
            looking = false
            look()
        }
    }

    /// The alerts `threads` call for against what was `seen`, which this brings up to date.
    /// A computer's first threads only set what later ones are measured against, and the
    /// thread on screen needs no alert.
    ///
    /// A message the agent sent the user (`notify_user`) is told in the agent's own words, and
    /// once: its event and the unread mark it leaves come apart, in either order, and are one
    /// piece of news. One sent as `fyi` tells nothing, and neither does its mark.
    ///
    /// `resynced` names the computers whose snapshot is new since the last look: what changed
    /// there while the phone was away came with no event, so an unread mark is `unseen`.
    static func alerts(
        for threads: [FleetThread], seen: inout [String: [String: Seen]], onScreen: ThreadKey?,
        resynced: Set<String> = [], at time: Date = Date()
    ) -> [Alert] {
        var alerts: [Alert] = []
        var next: [String: [String: Seen]] = [:]
        for thread in threads {
            let state = thread.state
            var now = Seen(
                needsYou: state == .needsYou, unread: thread.thread.unread, working: state == .working, notice: thread.notice?.item)
            defer { next[thread.hostId, default: [:]][thread.thread.id] = now }
            // A thread new to a computer already known starts from nothing waiting and nothing unread.
            guard let known = seen[thread.hostId], thread.key != onScreen else { continue }
            let before = known[thread.thread.id] ?? Seen(needsYou: false, unread: false)
            let title = thread.thread.title.isEmpty ? "Thread" : thread.thread.title
            let notice = thread.notice.flatMap { $0.item == before.notice ? nil : $0 }
            let said = notice?.text ?? ""
            let becameUnread = now.unread && !before.unread
            // The mark a message read earlier was still to leave.
            let marked = before.marks.map { time.timeIntervalSince($0) < markWait } ?? false
            if notice != nil, !now.unread {
                now.marks = time
            } else if marked, !becameUnread {
                now.marks = before.marks
            }
            if now.unread { now.replied = before.replied }
            // A message that follows the telling of its own unread mark was told of there.
            let told = before.unread && (before.replied.map { time.timeIntervalSince($0) < replyWait } ?? false)
            if now.needsYou, !before.needsYou {
                let request = thread.requests.first
                let asked = request?.text.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                var ask: Alert.Ask?
                if let request, request.kind == .question {
                    ask = .question(item: request.id)
                } else if let request, request.kind == .approval {
                    ask = .approval(item: request.id, whole: request.textBytes == nil && asked.count <= bodyLimit)
                }
                alerts.append(
                    Alert(
                        key: thread.key, kind: .needsYou, title: title, subtitle: thread.hostName,
                        body: !asked.isEmpty ? String(asked.prefix(bodyLimit)) : said.isEmpty ? "Needs you" : String(said.prefix(bodyLimit)),
                        ask: ask))
            } else if let notice, notice.alerts, !told, !now.needsYou {
                alerts.append(
                    Alert(
                        key: thread.key, kind: .unread, title: title, subtitle: thread.hostName,
                        body: said.isEmpty ? "Finished a reply" : String(said.prefix(bodyLimit))))
            } else if becameUnread, notice == nil, !marked, !now.needsYou {
                now.replied = time
                var alert = Alert(key: thread.key, kind: .unread, title: title, subtitle: thread.hostName, body: "Finished a reply")
                alert.unseen = resynced.contains(thread.hostId)
                alerts.append(alert)
            } else if before.working, !now.working, !now.needsYou {
                alerts.append(
                    Alert(
                        key: thread.key, kind: .finished, title: title, subtitle: thread.hostName,
                        body: state == .stopped ? "Stopped" : "Finished a turn"))
            }
        }
        seen = next
        return alerts
    }

    /// The alerts the user chose to hear: a muted thread tells nothing, one set to always
    /// tells whatever the switches say, a turn's end included, and any other follows the
    /// switches. Whatever needs the user follows the Needs you switch, be it a question, an
    /// approval or a pull request to approve; only a finished reply follows Finished replies.
    static func wanted(_ alerts: [Alert], defaults: UserDefaults) -> [Alert] {
        let choices = ThreadNotify.all(in: defaults)
        return alerts.filter { alert in
            switch ThreadNotify.of(alert.key, among: choices) {
            case .muted: false
            case .always: true
            case .standard:
                switch alert.kind {
                case .needsYou: NotifyPreference.needsYou.isOn(in: defaults)
                case .unread: NotifyPreference.unread.isOn(in: defaults)
                case .finished: false
                }
            }
        }
    }

    /// How many threads wait on the user, for the badge: a muted one is not counted.
    static func waiting(_ threads: [FleetThread], defaults: UserDefaults) -> Int {
        let choices = ThreadNotify.all(in: defaults)
        return threads.count { $0.state == .needsYou && ThreadNotify.of($0.key, among: choices) != .muted }
    }

    /// Sets the badge again after its switch, or a thread's own choice, changes.
    func preferencesChanged() {
        let hosts = model.store.hosts
        Task {
            let threads = await Task.detached(priority: .utility) {
                Fleet.ownedThreads(hosts: hosts)
            }.value
            let count = NotifyPreference.badge.isOn(in: model.defaults) ? Self.waiting(threads, defaults: model.defaults) : 0
            // The badge is set only once the user has allowed notifications: it never asks.
            guard await poster.allowed() else { return }
            lastBadgeCount = count
            await poster.setBadge(count)
        }
    }

    /// Puts each reply a notification could not send into its thread's box. It is kept
    /// with the app's settings until the user is in the app to see it.
    private func restoreUnsentReplies() {
        UnsentReplies.restore(into: model.store, defaults: model.defaults, forget: appActive())
    }

    /// Whether notifications may be shown, asking the user the first time when `asking`.
    static func allowed(center: UNUserNotificationCenter = .current(), asking: Bool) async -> Bool {
        switch await center.notificationSettings().authorizationStatus {
        case .authorized, .provisional, .ephemeral: return true
        case .notDetermined:
            guard asking else { return false }
            return (try? await center.requestAuthorization(options: [.alert, .sound, .badge])) ?? false
        default: return false
        }
    }

    /// What the user did with a notification: a button acts on its thread, and a tap opens it.
    func respond(action: String, key: ThreadKey, item: String?, text: String?) async {
        if let action = NotificationAction(rawValue: action) {
            // A button reaches the user's own computers before any page has started them.
            model.start()
            await actions.perform(action, key: key, item: item, text: text)
        } else if action == UNNotificationDefaultActionIdentifier {
            model.selectedTab = .threads
            model.open(host: key.host, thread: key.thread)
        }
    }

    /// Whether the user is looking at `key` now.
    private func isOnScreen(_ key: ThreadKey) -> Bool {
        appActive() && model.threadOnScreen == key
    }

    // MARK: UNUserNotificationCenterDelegate

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        let info = notification.request.content.userInfo
        if let host = info["host"] as? String, let thread = info["thread"] as? String, info[LocalNote.notSentKey] == nil,
            await isOnScreen(ThreadKey(host: host, thread: thread))
        {
            return []
        }
        return [.banner, .list, .sound]
    }

    /// The completion-handler form, not the `async` one: the system's handler here updates the
    /// app's snapshot and must be called on the main thread, and an `async` delegate method
    /// calls it from wherever it finishes, which crashed the app on every notification tapped.
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        nonisolated(unsafe) let done = completionHandler
        let info = response.notification.request.content.userInfo
        guard let host = info["host"] as? String, let thread = info["thread"] as? String else {
            DispatchQueue.main.async { done() }
            return
        }
        let item = info[LocalNote.itemKey] as? String
        let action = response.actionIdentifier
        let text = (response as? UNTextInputNotificationResponse)?.userText
        Task { @MainActor in
            await self.respond(action: action, key: ThreadKey(host: host, thread: thread), item: item, text: text)
            done()
        }
    }
}
