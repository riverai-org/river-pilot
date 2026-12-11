import RiverPilotKit
import SwiftUI

struct ThreadView: View {
    let model: AppModel
    let key: ThreadKey
    /// Single entry point for pairing an unpaired owning host; defaults to `model.pairHost`.
    var onPairHost: ((String, String?) -> Void)?
    @State private var draft = ComposerDraft()
    @State private var stopAction = ActionSubmission()
    @State private var atBottom = true
    @State private var visibleEntryID: String?
    @State private var keeper = RowKeeper()
    @State private var userScrolling = false
    @State private var selectedWork: WorkSelection?
    @FocusState private var composerFocused: Bool
    /// The docked question's answers so far; a message typed in the box answers it too.
    @State private var dockedAnswers: [String: Answer] = [:]
    @State private var answering = false
    @State private var answerFailed = false

    private var store: ThreadStore { model.store }
    private var host: HostState? { store.host(key.host) }
    private var thread: RiverPilotThread? { host?.thread(key.thread) }
    private var isUnpairedHost: Bool {
        ThreadHostAvailability.isUnpairedHost(
            hostId: key.host,
            hosts: store.hosts,
            pairedHostIds: Set(model.pairings.map(\.hostId)),
            connection: store.connection)
    }
    private var ownerHostName: String? {
        ThreadHostAvailability.ownerHostName(
            hostId: key.host,
            threadId: key.thread,
            hosts: store.hosts,
            pairedName: model.pairing(for: key.host)?.hostName)
    }
    private var fallbackTitle: String? {
        ThreadHostAvailability.threadTitle(threadId: key.thread, hosts: store.hosts)
    }
    enum UnavailableState: Equatable {
        case unavailable
        case hostNotPaired(hostId: String, hostName: String?)
        case waitingForHost
        case loading
        case gone

        var title: String {
            switch self {
            case .unavailable: "Thread unavailable"
            case .hostNotPaired: "Computer not paired"
            case .waitingForHost: "Waiting for this thread's host…"
            case .loading: "Loading…"
            case .gone: "This thread no longer exists."
            }
        }

        var description: String? {
            switch self {
            case .hostNotPaired(_, let hostName):
                "This thread is on \(hostName ?? "another computer"), which isn’t paired with this phone."
            case .unavailable, .waitingForHost, .loading, .gone:
                nil
            }
        }

        var actionTitle: String? {
            switch self {
            case .hostNotPaired: "Add this computer"
            case .unavailable, .waitingForHost, .loading, .gone: nil
            }
        }
    }

    var unavailableState: UnavailableState {
        if host?.error != nil { return .unavailable }
        if isUnpairedHost { return .hostNotPaired(hostId: key.host, hostName: ownerHostName) }
        if host == nil { return .waitingForHost }
        if host?.snapshot == nil { return .loading }
        return .gone
    }

    func triggerPairHost(hostId: String, hostName: String?) {
        if let onPairHost {
            onPairHost(hostId, hostName)
        } else {
            model.pairHost(hostId: hostId, hostName: hostName)
        }
    }

    /// The thread's open pull request: the one checked last, when it has several.
    private var pullRequest: DashboardPR? {
        model.dashboard.pullRequests(store: store).filter { $0.threadKey == key }
            .max { ($0.pr.lastCheckedAt ?? "") < ($1.pr.lastCheckedAt ?? "") }?.pr
    }

    var body: some View {
        VStack(spacing: 0) {
            if let host, let snapshot = host.snapshot, let thread {
                conversation(host: host, snapshot: snapshot, thread: thread)
            } else {
                let state = unavailableState
                switch state {
                case .unavailable:
                    ContentUnavailableView(state.title, systemImage: "arrow.clockwise")
                case .hostNotPaired(let hostId, let hostName):
                    ContentUnavailableView {
                        Label(state.title, systemImage: "desktopcomputer")
                    } description: {
                        if let description = state.description {
                            Text(description)
                        }
                    } actions: {
                        if let actionTitle = state.actionTitle {
                            Button(actionTitle) { triggerPairHost(hostId: hostId, hostName: hostName) }
                                .buttonStyle(InkButtonStyle())
                                .accessibilityIdentifier("add-thread-computer")
                        }
                    }
                    .accessibilityIdentifier("thread-host-not-paired")
                case .waitingForHost, .loading, .gone:
                    ContentUnavailableView(state.title, systemImage: "clock")
                }
            }
        }
        .background(Theme.Palette.page)
        .toolbarBackground(Theme.Palette.page, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .navigationTitle(thread?.title ?? fallbackTitle ?? "Thread")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .principal) {
                if let thread {
                    let transcript = store.transcript(key)
                    let hostReady = store.isSynced(host: key.host)
                    let transcriptCurrent = !store.isTranscriptLoading(key)
                        && transcript.error == nil
                        && (transcript.loaded || host?.error != nil || host?.owns(key.thread) != true)
                        && (host.map { transcript.generation >= $0.syncGeneration } ?? true)
                    let lag = store.syncLag(host: key.host)
                    let label: String? = {
                        if let host, host.error != nil { return "Sync error" }
                        if host?.online != true { return nil }
                        if transcript.error != nil { return "Sync error" }
                        if !hostReady || host?.snapshot == nil { return "Resyncing…" }
                        if !transcriptCurrent { return "Syncing…" }
                        if lag > 0 { return "Syncing · \(lag) behind" }
                        return nil
                    }()
                    ThreadTitle(thread: thread, state: state(thread), project: project(thread), syncLabel: label)
                }
            }
            ToolbarItem(placement: .topBarTrailing) {
                if host?.error != nil {
                    Button("Retry", systemImage: "arrow.clockwise") { store.resync(host: key.host) }
                        .labelStyle(.iconOnly)
                        .disabled(host?.online != true)
                        .accessibilityIdentifier("retry-thread")
                }
            }
            ToolbarItem(placement: .topBarTrailing) {
                if let thread { threadMenu(thread) }
            }
        }
        .onChange(of: thread?.status) { _, status in
            if status?.isBusy != true { stopAction.reconcile(effectConfirmed: true) }
        }
        .sheet(item: $selectedWork, onDismiss: {
            store.setTranscriptAnchor(key, entryID: atBottom ? nil : visibleEntryID)
        }) { work in
            NavigationStack {
                TranscriptWorkView(model: model, key: key, workID: work.id, itemIDs: work.itemIDs)
                    .toolbar {
                        ToolbarItem(placement: .topBarTrailing) {
                            Button { selectedWork = nil } label: { Image(systemName: "xmark") }
                                .accessibilityLabel("Done")
                        }
                    }
            }
            .presentationDetents([.medium, .large])
            .presentationBackground(Theme.Palette.card)
        }
        .onAppear {
            if !atBottom { store.setTranscriptAnchor(key, entryID: visibleEntryID) }
            store.ensureTranscript(key)
        }
        .onChange(of: host?.syncGeneration) { _, _ in
            store.ensureTranscript(key)
            stopAction.reconcile(effectConfirmed: thread?.isRunning != true)
        }
        .onDisappear { store.releaseTranscript(key) }
    }

    @ViewBuilder
    private func conversation(host: HostState, snapshot: Snapshot, thread: RiverPilotThread) -> some View {
        let transcript = store.transcript(key)
        let queued = snapshot.queued.filter { $0.threadId == key.thread && $0.isOwnPrompt }
        let steering = queued.filter(\.isSteering)
        let afterTurn = queued.filter { !$0.isSteering }
        let pending = store.pending[key] ?? []
        let pendingSteers = pending.filter { $0.delivery == .steer && $0.command == nil }
        let pendingQueued = pending.filter { !($0.delivery == .steer && $0.command == nil) }
        let titles = snapshot.titles
        let queuedIds = Set(queued.map(\.id))
        let entries = queuedIds.isEmpty ? transcript.shown : ArraySlice(transcript.shown.filter { entry in
            if case .item(let item) = entry { return item.kind != .user || !queuedIds.contains(item.id) }
            return true
        })
        let docked = dockedRequest(snapshot: snapshot, shown: entries)
        let byId = Self.workItems(entries, in: transcript.items)
        let working = thread.isRunning && docked == nil && !entries.contains { entry in
            if case .work(_, _, let running) = entry { return running }
            if case .item(let item) = entry { return item.isPendingRequest }
            return false
        }
        let summaries: Set<String> =
            transcript.loaded ? [] : Set(transcript.items.filter { $0.kind == .tool && $0.tool == nil }.map(\.id))
        let latestNotification = entries.last { entry in
            if case .item(let item) = entry { return item.notification == true }
            return false
        }?.id

        if let pullRequest {
            PullRequestStrip(pr: pullRequest)
                .padding(.horizontal, Theme.Metrics.margin)
                .padding(.vertical, 6)
        }
        ScrollViewReader { proxy in
            ScrollView {
                // Not LazyVStack: on a long, busy thread its layout never settles once the user scrolls up, and the app hangs.
                VStack(alignment: .leading, spacing: 12) {
                    if transcript.hidesEarlier || transcript.before != nil {
                        let fetching = transcript.loading && !transcript.hidesEarlier
                        Button(fetching ? "Loading…" : "Load earlier") {
                            if transcript.hidesEarlier { store.revealEarlier(key) } else { store.loadEarlier(key) }
                        }
                            .disabled(fetching)
                            .font(.footnote)
                            .frame(maxWidth: .infinity)
                            .accessibilityIdentifier("load-earlier")
                    }
                    if !transcript.loaded, transcript.items.isEmpty, transcript.loading {
                        Text("Loading messages…").foregroundStyle(.secondary).frame(maxWidth: .infinity)
                    }
                    if transcript.error != nil {
                        Button(transcript.loaded ? "Refresh messages" : "Retry loading messages") { store.resync(host: key.host) }
                            .font(.footnote)
                            .disabled(!host.online)
                            .accessibilityIdentifier("retry-messages")
                    }
                    ForEach(entries) { entry in
                        Group {
                        switch entry {
                        case .item(let item) where item.id == docked?.id:
                            Color.clear.frame(height: 0).id(item.id)
                        case .item(let item):
                            MessageView(item: item, hostId: key.host, store: store, fromTitle: item.from.flatMap { titles[$0] }, onOpenThread: { model.open(host: key.host, thread: $0) })
                                .disabled(item.isPendingRequest && !transcript.loaded && !host.online)
                                .id(item.id)
                        case .work(let id, let itemIDs, let running):
                            Button {
                                store.setTranscriptAnchor(key, entryID: entry.id)
                                selectedWork = WorkSelection(id: id, itemIDs: itemIDs)
                            } label: {
                                WorkLine(
                                    summary: WorkSummary(items: itemIDs.compactMap { byId[$0] }),
                                    live: running && thread.isRunning)
                            }
                            .buttonStyle(.plain)
                            .disabled(itemIDs.contains(where: summaries.contains))
                            .accessibilityIdentifier("work-\(id)")
                            .accessibilityHint("Open work details")
                            .id(entry.id)
                        }
                        }
                        .background {
                            Color.clear.onGeometryChange(for: CGRect.self) { $0.frame(in: .scrollView) } action: { frame in
                                if let anchor = keeper.moved(entry.id, to: frame) { proxy.scrollTo(entry.id, anchor: anchor) }
                            }
                        }
                        .onDisappear { keeper.gone(entry.id) }
                    }
                    if working {
                        WorkLine(summary: WorkSummary(items: []), live: true).accessibilityIdentifier("working")
                    }
                    ForEach(steering) { message in
                        UserBubble(text: message.prompt, note: message.isSending ? "Sending…" : "Joining turn")
                            .accessibilityHint("Joins this turn")
                            .accessibilityIdentifier("steering-\(message.id)")
                    }
                    ForEach(pendingSteers) { send in
                        pendingRow(send, host: host)
                    }
                    ForEach(afterTurn) { message in
                        UserBubble(text: message.prompt, note: message.isEditing ? "Being edited" : "Queued")
                            .accessibilityHint(message.isEditing ? "Being edited on another device" : "Goes after this turn")
                            .accessibilityIdentifier("queued-\(message.id)")
                    }
                    ForEach(pendingQueued) { send in
                        pendingRow(send, host: host)
                    }
                    if thread.status == .failed || thread.status == .disconnected {
                        StoppedBanner(disconnected: thread.status == .disconnected)
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .scrollTargetLayout()
                .font(Theme.Typeface.reading)
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
            }
            // The transcript runs under the message box and fades toward the screen's foot.
            .fadesTowardFoot()
            .overlay(alignment: .bottomTrailing) {
                if !atBottom {
                    Button {
                        atBottom = true
                        keeper.cancel()
                        withAnimation(.snappy) { proxy.scrollTo("bottom", anchor: .bottom) }
                    } label: {
                        Image(systemName: "arrow.down")
                            .font(.body.weight(.semibold))
                            .foregroundStyle(.primary)
                            .frame(width: 40, height: 40)
                    }
                    .buttonStyle(.plain)
                    .riverPilotGlass(Circle(), interactive: true)
                    .padding(16)
                    .accessibilityLabel("Jump to the latest")
                    .accessibilityIdentifier("jump-to-latest")
                    .transition(.scale.combined(with: .opacity))
                }
            }
            .animation(.snappy(duration: 0.2), value: atBottom)
            .scrollPosition(id: $visibleEntryID, anchor: .top)
            .onScrollGeometryChange(for: ScrollGeometry.self) { $0 } action: { _, geometry in
                keeper.scrolled(geometry, byUser: userScrolling)
            }
            .onScrollPhaseChange { _, phase, context in
                userScrolling = phase == .interacting || phase == .decelerating
                if phase == .interacting { keeper.cancel() }
                if phase == .idle { keeper.scrolled(context.geometry, byUser: true) }
            }
            .onChange(of: RowKeeper.Earlier(before: transcript.before, hidden: transcript.shown.startIndex)) { previous, now in
                guard now.prepends(after: previous), !userScrolling, let (id, anchor) = keeper.inserted() else { return }
                proxy.scrollTo(id, anchor: anchor)
                DispatchQueue.main.asyncAfter(deadline: .now() + 1) { keeper.forget(id) }
            }
            .onScrollGeometryChange(for: Bool.self) { geometry in
                // What shows above the message box, not what runs under it.
                geometry.visibleRect.maxY - geometry.contentInsets.bottom >= geometry.contentSize.height - 24
            } action: { _, bottom in
                atBottom = bottom
            }
            .onChange(of: visibleEntryID) { _, entryID in
                if selectedWork == nil, !atBottom, let entryID { store.setTranscriptAnchor(key, entryID: entryID) }
            }
            .onChange(of: atBottom) { _, bottom in
                if selectedWork == nil { store.setTranscriptAnchor(key, entryID: bottom ? nil : visibleEntryID) }
            }
            .onChange(of: transcript.scrollAnchor) { _, anchor in
                if selectedWork == nil, !atBottom, let anchor { visibleEntryID = anchor.entryID }
            }
            .scrollDismissesKeyboard(.interactively)
            .onChange(of: [transcript.revision, queued.count]) { _, _ in scrollDown(proxy) }
            .onChange(of: pending.count) { _, _ in scrollDown(proxy, force: true) }
            .onChange(of: transcript.loaded) { _, loaded in
                if loaded {
                    proxy.scrollTo("bottom", anchor: .bottom)
                    acknowledge(thread: thread)
                }
            }
            .onChange(of: latestNotification) { _, _ in acknowledge(thread: thread) }
            .onChange(of: thread.unread) { _, unread in if unread { acknowledge(thread: thread) } }
            .onAppear {
                proxy.scrollTo("bottom", anchor: .bottom)
                acknowledge(thread: thread)
            }
            // The docked request and the message box float over the transcript, with no ground of their own.
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 8) {
                    if let docked {
                        Group {
                            if docked.kind == .question {
                                // The card scrolls a long question itself and keeps Skip and Answer in view.
                                QuestionCard(
                                    item: docked, hostId: key.host, store: store, placement: .docked,
                                    answers: $dockedAnswers, written: $draft.text(for: draft.generation),
                                    onClearWritten: { clearDraftIfUnchanged(matchingTrimmed: $0) })
                            } else {
                                ScrollView { ApprovalCard(item: docked, hostId: key.host, store: store, placement: .docked) }
                                    .scrollBounceBehavior(.basedOnSize)
                                    .frame(maxHeight: 340)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        .disabled(!transcript.loaded && !host.online)
                        .id(docked.id)
                        if answerFailed {
                            Text("Your answer was not sent. Check the connection and try again.")
                                .font(.footnote).foregroundStyle(Theme.Palette.error)
                        }
                    }
                    composer(host: host, thread: thread, docked: docked)
                }
                .padding(.horizontal, 12)
                .padding(.top, 6)
                .padding(.bottom, 6)
                .onChange(of: docked?.id) { _, _ in
                    dockedAnswers = [:]
                    answerFailed = false
                }
            }
        }
    }

    /// The oldest question or approval that waits in this thread: docked
    /// above the message box, so it is never lost in the scroll. The
    /// snapshot lists every request that waits; the shown entries add one
    /// the snapshot does not carry yet.
    private func dockedRequest(snapshot: Snapshot, shown: ArraySlice<TranscriptEntry>) -> Item? {
        let waiting = snapshot.items.filter { $0.threadId == key.thread && $0.isPendingRequest }
        let loaded = shown.compactMap { entry -> Item? in
            if case .item(let item) = entry, item.isPendingRequest, !waiting.contains(where: { $0.id == item.id }) { return item }
            return nil
        }
        return (waiting + loaded).min { ($0.at ?? "") < ($1.at ?? "") }
    }

    /// The items of the shown work entries, by ID, for their summaries.
    /// Shown entries hold the newest items, so the search walks back from
    /// the end and stops once it has them all: a render costs what it
    /// shows, not what is loaded.
    private static func workItems(_ shown: ArraySlice<TranscriptEntry>, in items: [Item]) -> [String: Item] {
        var needed = Set<String>()
        for case .work(_, let ids, _) in shown { needed.formUnion(ids) }
        var found: [String: Item] = [:]
        for item in items.reversed() {
            if needed.isEmpty { break }
            if needed.remove(item.id) != nil { found[item.id] = item }
        }
        return found
    }

    private func state(_ thread: RiverPilotThread) -> FleetState {
        let items = host?.snapshot?.items ?? []
        let needsYou = items.contains { $0.threadId == thread.id && $0.isPendingRequest } || (host?.snapshot?.alerts[thread.id] ?? 0) > 0
        return FleetState(thread, needsYou: needsYou)
    }

    private func project(_ thread: RiverPilotThread) -> String? {
        guard let warp = thread.warp, let host else { return nil }
        return host.warps.first { $0.id == warp }?.name
    }

    @ViewBuilder
    private func threadMenu(_ thread: RiverPilotThread) -> some View {
        Menu {
            Button(thread.unread ? "Mark as read" : "Mark as unread", systemImage: thread.unread ? "checkmark.circle" : "circle.fill") {
                Task { await store.act(host: key.host, .setUnread(threadId: key.thread, unread: !thread.unread)) }
            }
            if host?.snapshot?.capabilities?.documents == true {
                Button("Plans & Briefs", systemImage: "doc.text") {
                    model.push(.docs(key.host))
                }
            }
            if let url = pullRequest?.gitHubURL {
                Link(destination: url) { Label("Open pull request", systemImage: "arrow.triangle.pull") }
            }
            if thread.isRunning {
                Divider()
                Button("Force stop", systemImage: "xmark.octagon", role: .destructive) {
                    Task { await store.act(host: key.host, .killThread(threadId: key.thread)) }
                }
            }
        } label: {
            Label("Thread actions", systemImage: "ellipsis").labelStyle(.iconOnly)
        }
        .accessibilityIdentifier("thread-menu")
    }

    private func scrollDown(_ proxy: ScrollViewProxy, force: Bool = false) {
        guard atBottom || force else { return }
        DispatchQueue.main.async { proxy.scrollTo("bottom", anchor: .bottom) }
    }

    private func acknowledge(thread: RiverPilotThread) {
        guard store.transcript(key).loaded, thread.unread else { return }
        Task { await store.act(host: key.host, .setUnread(threadId: key.thread, unread: false)) }
    }

    @ViewBuilder
    private func pendingRow(_ send: PendingSend, host: HostState) -> some View {
        VStack(alignment: .trailing, spacing: 4) {
            let waiting = store.isWaiting(send, in: key)
            UserBubble(text: send.item.text, note: send.error == nil && !waiting ? "Sending…" : nil)
                .help(waiting ? "Waiting to send" : "")
            if send.error != nil {
                HStack(spacing: 14) {
                    Text("Not sent").fontWeight(.semibold).foregroundStyle(Theme.Palette.error)
                    if send.command != nil || send.delivery == .steer {
                        Button("Retry") { store.retry(key, id: send.id) }
                            .disabled(send.command == nil && !(host.online || store.queuesSends(key)))
                            .accessibilityIdentifier("retry-send")
                    }
                    if send.command == nil {
                        Button("Restore") {
                            restoreDraft(send.item.text)
                            store.discardPending(key, id: send.id)
                        }
                        .disabled(!draft.isEmpty)
                    }
                    Button("Delete") { store.discardPending(key, id: send.id) }
                }
                .font(.footnote)
                .tint(Theme.Palette.accent)
            }
        }
    }

    private func sendMessage(delivery: Delivery) {
        guard let text = draft.takeForSend() else { return }
        composerFocused = false
        atBottom = true
        keeper.cancel()
        store.send(host: key.host, threadId: key.thread, prompt: text, delivery: delivery)
    }

    private func clearDraftIfUnchanged(matchingTrimmed text: String) {
        if draft.clearIfUnchanged(matchingTrimmed: text) {
            composerFocused = false
        }
    }

    private func restoreDraft(_ text: String) {
        draft.restore(text)
        composerFocused = false
    }

    /// The message box: a glass capsule, Stop as a plain square while the
    /// thread works, Send in ink once there is a draft. Send always joins the
    /// running turn, as Enter does on the desktop. With a single question
    /// docked, a message answers it.
    @ViewBuilder
    private func composer(host: HostState, thread: RiverPilotThread, docked: Item?) -> some View {
        let text = draft.trimmedText
        let question = docked.flatMap { $0.kind == .question && ($0.request?.questions?.count ?? 0) == 1 ? $0.request?.questions?.first : nil }
        let sendable = !text.isEmpty && !answering && (host.online || store.queuesSends(key))
        let session = draft.generation
        HStack(alignment: .bottom, spacing: 4) {
            TextField(
                question == nil ? "Message…" : "Or answer in your own words…",
                text: $draft.text(for: session),
                axis: .vertical
            )
            .lineLimit(1...6)
            .padding(.vertical, 8)
            .padding(.leading, 12)
            .frame(minHeight: 40)
            .focused($composerFocused)
            .accessibilityIdentifier("composer")
            .id(session)
            if thread.isRunning {
                Button {
                    guard let request = stopAction.begin() else { return }
                    Task {
                        do {
                            try await store.performAction(host: key.host, .stop(threadId: key.thread))
                        } catch {
                            if stopAction.fail(request, error: error) { store.resync(host: key.host) }
                        }
                    }
                } label: {
                    Group {
                        if stopAction.feedback == .pending || stopAction.feedback == .unknown {
                            ProgressView()
                        } else {
                            Image(systemName: "stop.fill").font(.system(size: 15, weight: .semibold))
                        }
                    }
                    .foregroundStyle(.primary)
                    .frame(width: 40, height: 40)
                    .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .disabled(!stopAction.feedback.canSubmit)
                .accessibilityLabel(stopAction.feedback.title("Stop", pending: "Stopping"))
                .accessibilityHint(stopAction.feedback.help)
                .accessibilityIdentifier("stop")
            }
            Button {
                if let docked, let question {
                    let current = draft.trimmedText
                    guard !current.isEmpty else { return }
                    answer(docked, question: question, text: current)
                    return
                }
                sendMessage(delivery: thread.sendDelivery)
            } label: {
                Image(systemName: "arrow.up")
                    .font(.system(size: 16, weight: .bold))
                    .foregroundStyle(text.isEmpty ? Theme.Palette.subtle : Theme.Palette.page)
                    .frame(width: 40, height: 40)
                    .background(text.isEmpty ? Color.primary.opacity(0.07) : Theme.Palette.accent, in: Circle())
            }
            .buttonStyle(.plain)
            .disabled(!sendable)
            .accessibilityIdentifier("send")
            .accessibilityLabel(question == nil ? "Send" : "Answer")
            .accessibilityHint(store.canSteer(key) ? "Joins the running turn" : "")
        }
        .padding(5)
        .riverPilotGlass(RoundedRectangle(cornerRadius: 25, style: .continuous), interactive: true)
    }

    /// Answers the docked question with what the box holds, and the option chosen, if any.
    private func answer(_ item: Item, question: Question, text: String) {
        guard !answering else { return }
        let answer = (dockedAnswers[question.id] ?? Answer()).written(text)
        answering = true
        answerFailed = false
        Task {
            do {
                try await store.answer(host: key.host, threadId: item.threadId, id: item.id, answers: [question.id: answer])
                // Only what was sent is cleared; words typed since stay.
                clearDraftIfUnchanged(matchingTrimmed: text)
            } catch {
                store.error = "Answering a question failed: \(error.localizedDescription)"
                answerFailed = true
            }
            answering = false
        }
    }
}

extension Binding where Value == ComposerDraft {
    /// A `TextField` binding tied to one editing `session`. Once `ComposerDraft.clear()`
    /// or `restore(_:)` advances `generation`, reads return empty and late writes from
    /// the dismantled field are dropped.
    @MainActor
    func text(for session: Int) -> Binding<String> {
        Binding<String>(
            get: { wrappedValue.text(for: session) },
            set: { _ = wrappedValue.update($0, from: session) }
        )
    }
}

/// Keeps the row the user is reading where it is on screen when rows are
/// put above it, as "Load earlier" does; iOS 27's scroll view otherwise
/// stays at the content's top, and iOS 26's drifts. Rows report their frames in the scroll view's space,
/// whose 0 is the visible top. While the user scrolls, `reading` notes the
/// row at the screen's top and how far below the top it sits, a negative
/// distance inside a row taller than the screen. When rows are put above
/// the window, the row is scrolled to the anchor that puts it back, and
/// again while the rows above it settle from estimated to measured heights.
@MainActor
private final class RowKeeper {
    /// Changes exactly when rows are put above the window's top: a page
    /// fetched (`before`) or loaded rows revealed (`hidden`).
    struct Earlier: Equatable {
        let before: Int?
        let hidden: Int

        /// Rows went above the window's top, not out of it.
        func prepends(after previous: Earlier) -> Bool {
            if hidden < previous.hidden { return true }
            guard let older = previous.before, before != older else { return false }
            return before.map { $0 < older } ?? true
        }
    }

    private struct Row {
        let id: String
        let below: CGFloat
    }

    private var visibleHeight: CGFloat = 0
    private var frames: [String: CGRect] = [:]
    private var reading: Row?
    private var kept: Row?
    private var corrections = 0

    func scrolled(_ geometry: ScrollGeometry, byUser: Bool) {
        visibleHeight = geometry.containerSize.height
        guard byUser else { return }
        let covering = frames.first { $0.value.minY <= 0 && $0.value.maxY > 0 && abs($0.value.height - visibleHeight) >= 1 }
        let row = covering ?? frames.filter { $0.value.minY > 0 && $0.value.minY < visibleHeight }.min { $0.value.minY < $1.value.minY }
        reading = row.map { Row(id: $0.key, below: $0.value.minY) }
    }

    func inserted() -> (id: String, anchor: UnitPoint)? {
        guard let row = reading else { return nil }
        kept = row
        corrections = 0
        return (row.id, anchor(row, height: frames[row.id]?.height ?? 0))
    }

    func moved(_ id: String, to frame: CGRect) -> UnitPoint? {
        frames[id] = frame
        guard let row = kept, row.id == id, abs(frame.minY - row.below) > 0.5, corrections < 8 else { return nil }
        corrections += 1
        return anchor(row, height: frame.height)
    }

    /// The user moved the view, or sent and follows the newest row: nothing is put back.
    func cancel() {
        kept = nil
        reading = nil
    }

    func forget(_ id: String) {
        if kept?.id == id { kept = nil }
    }

    func gone(_ id: String) {
        frames[id] = nil
    }

    /// A row of height h at anchor y sits y × (visible height − h) below
    /// the visible top, which is above it for a row taller than the screen.
    /// No anchor places a row as tall as the screen, so `scrolled` keeps
    /// the row below one instead.
    private func anchor(_ row: Row, height: CGFloat) -> UnitPoint {
        let span = visibleHeight - height
        return UnitPoint(x: 0.5, y: abs(span) < 1 ? 0 : row.below / span)
    }
}

private struct WorkSelection: Identifiable {
    let id: String
    let itemIDs: [String]
}

struct UserBubble: View {
    let text: String
    var note: String?

    var body: some View {
        VStack(alignment: .trailing, spacing: 2) {
            MarkdownView(text: text)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Theme.Palette.userBubble, in: Theme.shape(Theme.Radius.bubble))
            if let note {
                Text(note).font(.caption).foregroundStyle(Theme.Palette.muted)
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 40)
    }
}

/// An answer message: what the user chose, then the question it answers,
/// cut to two lines until tapped.
struct AnswerBubble: View {
    let answers: [AnsweredQuestion]
    @State var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Reply to question", systemImage: "arrowshape.turn.up.left")
                .font(.caption).foregroundStyle(.secondary)
            ForEach(answers) { answer in
                VStack(alignment: .leading, spacing: 4) {
                    Text(answer.answer)
                        .fixedSize(horizontal: false, vertical: true)
                    Text(answer.question)
                        .font(.caption).foregroundStyle(.secondary)
                        .lineLimit(expanded ? nil : 2)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(Theme.Palette.userBubble, in: Theme.shape(Theme.Radius.bubble))
        .contentShape(Rectangle())
        .onTapGesture { expanded.toggle() }
        .accessibilityAddTraits(.isButton)
        .accessibilityHint(expanded ? "Shortens the question" : "Shows the whole question")
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 40)
    }
}

struct MessageView: View {
    let item: Item
    let hostId: String
    let store: ThreadStore
    let fromTitle: String?
    let onOpenThread: (String) -> Void

    var body: some View {
        switch item.kind {
        case .user, .peer, .assistant:
            VStack(alignment: .leading, spacing: 4) {
                if let from = item.from {
                    Button {
                        onOpenThread(from)
                    } label: {
                        Text("From \(fromTitle ?? "unavailable thread")").font(.caption).foregroundStyle(.secondary)
                    }
                    .disabled(fromTitle == nil)
                }
                if item.kind == .assistant {
                    MarkdownView(text: item.text)
                        .accessibilityIdentifier("assistant-\(item.id)")
                } else if let answers = item.answers {
                    AnswerBubble(answers: answers)
                        .accessibilityIdentifier("answer-\(item.id)")
                } else if item.from != nil {
                    MarkdownView(text: item.text)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                        .background(Theme.Palette.card, in: Theme.shape(Theme.Radius.bubble))
                        .overlay(Theme.shape(Theme.Radius.bubble).stroke(Theme.Palette.border, lineWidth: 0.5))
                } else if let page = item.message?.pageReply {
                    Text("From \(page.fileName)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    UserBubble(text: page.text)
                } else {
                    UserBubble(text: item.text)
                }
            }
        case .question:
            QuestionCard(item: item, hostId: hostId, store: store)
        case .approval:
            ApprovalCard(item: item, hostId: hostId, store: store)
        case .error:
            Label("This turn stopped with an error.", systemImage: "exclamationmark.circle")
                .font(.footnote)
                .foregroundStyle(Theme.Palette.error)
                .contextMenu {
                    Button("Copy the error", systemImage: "doc.on.doc") { UIPasteboard.general.string = item.text }
                }
                .accessibilityIdentifier("error-\(item.id)")
        case .compaction:
            Text("Context compacted").font(.caption).foregroundStyle(.secondary)
        case .system, .reasoning, .tool:
            Text(item.text).font(.caption).foregroundStyle(.secondary)
        }
    }
}

/// The thread's title, and under it its state and project as one quiet line.
/// The thread's pull request under the header: its number, then as many of
/// its pills (draft, checks, review, queue) as fit. A tap opens it on GitHub.
struct PullRequestStrip: View {
    let pr: DashboardPR
    @Environment(\.openURL) private var openURL

    var body: some View {
        Group {
            if let url = pr.gitHubURL {
                Button { openURL(url) } label: { strip(chevron: true) }
                    .buttonStyle(.plain)
                    .accessibilityHint("Opens it on GitHub")
            } else {
                strip(chevron: false)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(([pr.number.map { "Pull request \($0)" } ?? "Pull request"] + pr.badges.map(\.text)).joined(separator: ", "))
        .accessibilityIdentifier("thread-pr")
    }

    private func strip(chevron: Bool) -> some View {
        let badges = pr.badges
        return HStack(spacing: 8) {
            Image(systemName: "arrow.triangle.pull")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(pr.stage.tint)
            Text(verbatim: pr.number.map { "#\($0)" } ?? "Pull request")
                .font(.subheadline.weight(.semibold))
            ViewThatFits(in: .horizontal) {
                pills(badges[...])
                pills(badges.prefix(2))
                pills(badges.prefix(1))
                Color.clear.frame(width: 0, height: 0)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if chevron {
                Image(systemName: "chevron.right")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(Theme.Palette.subtle)
            }
        }
        .padding(.horizontal, 12)
        .frame(height: 38)
        .overlay(Capsule().strokeBorder(Theme.Palette.border, lineWidth: 1))
        .contentShape(Capsule())
    }

    private func pills(_ badges: ArraySlice<PullRequestBadge>) -> some View {
        HStack(spacing: 6) {
            ForEach(badges, id: \.self) { Pill(badge: $0) }
        }
        .fixedSize()
    }
}

struct ThreadTitle: View {
    let thread: RiverPilotThread
    let state: FleetState
    let project: String?
    var syncLabel: String?

    var body: some View {
        VStack(spacing: 1) {
            Text(thread.title.isEmpty ? "Untitled" : thread.title)
                .font(.headline)
                .lineLimit(1)
            HStack(spacing: 4) {
                StatusMark(mark: ThreadMark(status: thread.status, unread: false, needsYou: state == .needsYou, compacting: thread.compacting == true))
                    .scaleEffect(0.75)
                    .frame(width: 12, height: 12)
                Text([word, project].compactMap { $0 }.joined(separator: " · "))
                    .font(.caption)
                    .foregroundStyle(Theme.Palette.muted)
                    .lineLimit(1)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private var word: String {
        if let syncLabel { return syncLabel }
        switch thread.status {
        case .failed: return "Stopped"
        case .disconnected: return "Disconnected"
        case .killed: return "Stopped"
        default:
            switch state {
            case .needsYou: return "Needs you"
            case .working: return "Working"
            case .finished: return "Finished"
            case .stopped: return "Stopped"
            case .quiet: return "Idle"
            }
        }
    }
}

/// A run of work as one line: what it did and how long it took. While it
/// runs, its newest step shows in place, with how long so far.
struct WorkLine: View {
    let summary: WorkSummary
    let live: Bool

    var body: some View {
        if live {
            TimelineView(.periodic(from: .now, by: 10)) { context in
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        StatusMark(mark: ThreadMark(status: .running, unread: false))
                        Text(summary.current?.verb ?? "Thinking").font(.subheadline.weight(.semibold)).foregroundStyle(.primary)
                        if let object = summary.current?.object, !object.isEmpty {
                            Text(object).font(Theme.Typeface.codeSmall).foregroundStyle(Theme.Palette.muted).lineLimit(1)
                        }
                        Spacer(minLength: 0)
                    }
                    if summary.started != nil {
                        HStack(spacing: 3) {
                            Text(summary.label(now: context.date))
                            Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                        }
                        .font(.caption)
                        .foregroundStyle(Theme.Palette.muted)
                        .padding(.leading, 24)
                    }
                }
                .padding(.horizontal, 13)
                .padding(.vertical, 11)
                .frame(maxWidth: .infinity, alignment: .leading)
                .overlay(Theme.shape(16).stroke(Theme.Palette.border, lineWidth: 1))
                .contentShape(Rectangle())
            }
        } else {
            HStack(spacing: 6) {
                Image(systemName: "checkmark").font(.caption.weight(.semibold))
                Text(summary.label())
                Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                Spacer(minLength: 0)
            }
            .font(.footnote)
            .foregroundStyle(Theme.Palette.muted)
            .padding(.vertical, 6)
            .contentShape(Rectangle())
        }
    }
}

/// Says the thread stopped before it finished, and what picks it up again.
struct StoppedBanner: View {
    let disconnected: Bool

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            StatusMark(mark: ThreadMark(status: .failed, unread: false)).padding(.top, 1)
            VStack(alignment: .leading, spacing: 3) {
                Text(disconnected ? "This thread lost its connection" : "This thread stopped before it finished")
                    .font(.subheadline.weight(.semibold))
                Text("Send a message to pick up where it left off.")
                    .font(.footnote)
                    .foregroundStyle(Theme.Palette.muted)
            }
            Spacer(minLength: 0)
        }
        .padding(14)
        .background(Theme.Palette.error.opacity(0.09), in: Theme.shape(16))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("stopped-banner")
    }
}
