import PhotosUI
import RiverPilotKit
import SwiftUI
import UniformTypeIdentifiers

struct ThreadView: View {
    let model: AppModel
    let key: ThreadKey
    /// Single entry point for pairing an unpaired owning host; defaults to `model.pairHost`.
    var onPairHost: ((String, String?) -> Void)?
    @State private var voice = Dictation()
    @AppStorage(ReadingSize.key) private var readingSize = ReadingSize.standard
    private var uploading: Bool { store.composers[key]?.isUploading == true }
    private var draft: ComposerDraft {
        get { store.composers[key]?.draft ?? ComposerDraft() }
        nonmutating set { if thread != nil { store.editComposer(key).draft = newValue } }
    }
    private var draftBinding: Binding<ComposerDraft> { Binding(get: { draft }, set: { draft = $0 }) }
    @State private var attacher = ComposerAttacher()
    @State private var stopAction = ActionSubmission()
    @State private var atBottom = true
    @State private var rowRegistry = EntryFrameRegistry()
    @State private var workMemo = WorkSummaryMemo()
    @State private var follower = BottomFollowBox()
    @State private var throttledTranscript = ThrottledTranscriptBox()
    @State private var arrivals = LiveArrivalTracker()
    @State private var showingModelSheet = false
    @FocusState private var composerFocused: Bool
    /// The find bar, while it is open.
    @State private var find: FindState?
    @FocusState private var findFocused: Bool
    @State private var actions = ThreadActions()
    /// How the thread notifies: the ⋯ menu shows and sets it.
    @State private var notify = ThreadNotify.standard
    /// The plan the thread is working through, as last listed and read.
    @State private var activePlan: ActivePlan?
    /// The plan whose strip the user put away for this thread.
    @State private var openedPullRequest: HostedPR?
    @State private var clipboard = ClipboardImages()
    /// The reply that was newest when the user last read the conversation's foot.
    @State private var replySeen: String?
    @State private var nowMinute = Date()
    @Environment(\.dismiss) private var dismiss
    /// Shown beside the list on a wide screen: there is nothing to go back to.
    @Environment(\.inSplitDetail) private var inSplitDetail
    @Environment(\.isTabActive) private var isTabActive

    private func questionDraft(for requestID: String) -> ComposerDraft {
        store.composers[key]?.questionDraft(for: requestID) ?? ComposerDraft()
    }

    private func isRequestPending(_ requestID: String) -> Bool {
        guard let snapshot = host?.snapshot else { return false }
        return DockedRequests.pending(threadID: key.thread, snapshot: snapshot, shown: effectiveTranscript.shown)
            .contains { $0.id == requestID }
    }

    private var activeComposerAnswerID: String? {
        guard let snapshot = host?.snapshot else { return nil }
        let pending = DockedRequests.pending(threadID: key.thread, snapshot: snapshot, shown: effectiveTranscript.shown)
        let target = DockedRequests.resolve(
            pending: pending,
            selectedID: store.composers[key]?.selectedDockedRequestID,
            isCollapsed: store.composers[key]?.isDockedCollapsed ?? false
        )?.composerTarget
        return target?.singleQuestion == nil ? nil : target?.id
    }

    private func questionDraftBinding(for requestID: String) -> Binding<ComposerDraft> {
        Binding(
            get: { questionDraft(for: requestID) },
            set: {
                guard thread != nil, isRequestPending(requestID) else { return }
                store.editComposer(key).setQuestionDraft($0, for: requestID)
            }
        )
    }

    private var store: ThreadStore { model.store }
    private var slice: ObservedThreadSlice { store.observedSlice(for: key) }
    private var host: HostState? {
        _ = slice.hostThreadRevision
        return store.nonReactiveHost(key.host)
    }
    private var thread: RiverPilotThread? { host?.thread(key.thread) }
    private var effectiveTranscript: TranscriptState {
        throttledTranscript.effectiveForRender(
            pendingCount: slice.pending.count,
            fallback: { slice.transcript })
    }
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

    /// The thread's open pull requests: O(1) cached lookup keyed by dashboard, membership & availability revisions.
    private var pullRequests: [HostedPR] {
        model.dashboard.pullRequests(for: key, store: store)
    }

    // In parts: as one chain of modifiers, Xcode 26 gives up type-checking it.
    var body: some View {
        lived
        .photosPicker(
            isPresented: $attacher.pickingPhotos,
            selection: $attacher.selectedPhotos,
            maxSelectionCount: 10,
            matching: .any(of: [.images, .videos])
        )
        .onChange(of: attacher.selectedPhotos) { _, picked in
            guard !picked.isEmpty else { return }
            attacher.uploadPhotos(picked, host: key.host, store: store, session: store.editComposer(key))
        }
        .fileImporter(
            isPresented: $attacher.pickingFiles,
            allowedContentTypes: [.item],
            allowsMultipleSelection: true
        ) { result in
            attacher.uploadFiles(result, host: key.host, store: store, session: store.editComposer(key))
        }
    }

    private var page: some View {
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
        .background(Theme.Palette.canvas)
        // The bar has no fill of its own: the transcript scrolls under it and fades out there.
        .toolbarBackground(.hidden, for: .navigationBar)
        .navigationTitle(thread?.title ?? fallbackTitle ?? "Thread")
        .navigationBarTitleDisplayMode(.inline)
        .navigationBarBackButtonHidden(inSplitDetail)
        .toolbar {
            ToolbarItem(placement: .principal) {
                // Constant-geometry principal container so UINavigationBar never re-centers, narrows, or wiggles
                // horizontally when `syncLabel` or trailing items settle during the push transition.
                Color.clear
                    .frame(minWidth: 0, idealWidth: 1200, maxWidth: .infinity, minHeight: 36, maxHeight: 36)
                    .overlay(alignment: .leading) {
                        if let thread {
                            let currentTranscript = effectiveTranscript
                            let label = ThreadTitle.syncLabel(
                                store: store,
                                host: host,
                                key: key,
                                transcript: currentTranscript,
                                isTranscriptLoading: slice.isTranscriptLoading)
                            ThreadTitle(
                                thread: thread, project: project(thread), family: familyQuery(thread), snapshot: host?.snapshot,
                                silentAt: store.silentAt[key.host], online: host?.online == true,
                                connection: ThreadIndicators.connectionLabelNonReactive(store: store, host: key.host),
                                computer: ThreadHostAvailability.cleanHostDisplayName(host?.name), syncLabel: label,
                                offlineCached: host?.online != true && host?.error == nil && !currentTranscript.items.isEmpty,
                                hubCopy: currentTranscript.hubCopy)
                                .id(key)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .clipped()
                    .transaction { $0.animation = nil }
            }
            ToolbarItemGroup(placement: .topBarTrailing) {
                if host?.error != nil {
                    Button("Retry", systemImage: "arrow.clockwise") { store.resync(host: key.host) }
                        .labelStyle(.iconOnly)
                        .disabled(host?.online != true)
                        .accessibilityIdentifier("retry-thread")
                }
                if let thread {
                    Button("Find in thread", systemImage: "magnifyingglass") {
                        if find == nil { find = FindState() } else { closeFind() }
                    }
                    .labelStyle(.iconOnly)
                    .accessibilityIdentifier("find-in-thread")
                    threadMenu(thread)
                }
            }
        }
    }

    private var watched: some View {
        page
        .sheet(item: $openedPullRequest) { opened in
            PullRequestDetailSheet(model: model, opened: opened).reportsScreen(.pullRequest, to: model)
        }
        .onChange(of: notify) { _, choice in
            guard choice != ThreadNotify.of(key, in: model.defaults) else { return }
            ThreadNotify.set(choice, for: key, in: model.defaults)
            (UIApplication.shared.delegate as? AppDelegate)?.notifier.preferencesChanged()
        }
        // The thread's plans are listed when it opens and when a turn starts or ends.
        .task(id: PlanWatch(online: isTabActive && host?.online == true, running: isTabActive && thread?.isRunning == true)) {
            guard isTabActive else { return }
            await readPlan(listing: true)
        }
        // While it works, the plan is read again as work arrives: a step at a time, not a message.
        .task(id: effectiveTranscript.entries.count / 12) {
            if isTabActive, thread?.isRunning == true, activePlan != nil { await readPlan(listing: false) }
        }
        .watching(clipboard)
        .modifier(ThreadActionDialogs(model: model, key: key, title: thread?.title ?? "", actions: $actions, place: place))
        .onChange(of: thread?.status) { _, status in
            if status?.isBusy != true { stopAction.reconcile(effectConfirmed: true) }
        }
    }

    private var lived: some View {
        watched
        .sheet(isPresented: $showingModelSheet) {
            if let thread {
                ModelSheet(store: store, key: key, thread: thread)
                    .presentationBackground(Theme.Palette.page)
            }
        }
        .onAppear {
            voice.onStart = { [usage = model.usage] in usage.track(.dictationStarted) }
            seedFixtureDraft()
            throttledTranscript.sync(slice.transcript, running: thread?.isRunning == true, immediate: true)
            if !atBottom, let settled = follower.settledEntryID {
                store.setTranscriptAnchor(key, entryID: settled)
            }
            if isTabActive {
                store.ensureTranscript(key)
            }
            notify = ThreadNotify.of(key, in: model.defaults)
        }
        .onChange(of: isTabActive) { _, active in
            if active {
                throttledTranscript.sync(slice.transcript, running: thread?.isRunning == true, immediate: true)
                store.ensureTranscript(key)
                if let thread { acknowledge(thread: thread) }
            } else {
                composerFocused = false
                voice.interrupt()
                throttledTranscript.cancelPending()
                store.releaseTranscript(key)
            }
        }
        .background {
            if isTabActive {
                TranscriptThrottleBridge(
                    slice: slice,
                    key: key,
                    running: thread?.isRunning == true,
                    pendingCount: slice.pending.count,
                    box: throttledTranscript)
            }
        }
        .onChange(of: host?.syncGeneration) { _, _ in
            if isTabActive { store.ensureTranscript(key) }
            stopAction.reconcile(effectConfirmed: thread?.isRunning != true)
        }
        // Back, by button or swipe, puts the keyboard away as the page starts to leave.
        .background(leavingWatch)
        .onDisappear {
            follower.isActivelyScrolling = false
            throttledTranscript.setDeferWhileScrolling(false)
            throttledTranscript.cancelPending()
            store.composers[key]?.uploadError = nil
            store.releaseTranscript(key)
        }
        .environment(voice)
        .environment(\.attachmentSource, AttachmentSource(store: store, host: key.host, cwd: thread?.cwd))
        // Sheets can cover the controls without making the thread disappear.
        .onChange(of: showingModelSheet || attacher.pickingFiles || attacher.pickingPhotos) { voice.interrupt() }
        .onChange(of: model.offeredLink != nil || model.showingOffline || model.showingAddComputer) { voice.interrupt() }
        .task(id: isTabActive) {
            guard isTabActive else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(60))
                guard !Task.isCancelled else { break }
                nowMinute = Date()
            }
        }
        .task(id: isTabActive ? effectiveTranscript.entries.count : -1) {
            guard isTabActive else { return }
            // Pre-warm syntax-highlighted diffs for visible work runs off the main thread so
            // opening a large work block renders immediately without staggered async layout jumps.
            let current = slice.transcript
            let editItems = current.items.suffix(160).filter {
                $0.kind == .tool && ($0.tool.map { ToolKind($0.name) == .edit } ?? false)
            }
            for editItem in editItems where !Task.isCancelled {
                if CodeHighlight.cachedPrebuiltDiffs(editItem, limit: 40) == nil {
                    _ = await CodeHighlight.prebuiltDiffs(editItem, limit: 40)
                }
            }
        }
    }

    @ViewBuilder
    private func conversation(host: HostState, snapshot: Snapshot, thread: RiverPilotThread) -> some View {
        let transcript = effectiveTranscript
        let queued = snapshot.queued.filter { $0.threadId == key.thread && $0.isOwnPrompt }
        let steering = queued.filter(\.isSteering)
        let queueControl = store.queueControl(key)
        let afterTurn = queued.filter { !$0.isSteering && !queueControl.deleting.contains($0.id) }
        let pending = slice.pending
        let sendingNow = pending.filter { $0.command == nil }
        let outboxed = pending.filter { $0.command != nil }
        let queuedIds = Set(queued.map(\.id))
        let entries = queuedIds.isEmpty ? transcript.shown : ArraySlice(transcript.shown.filter { entry in
            if case .item(let item) = entry { return item.kind != .user || !queuedIds.contains(item.id) }
            return true
        })
        let pendingRequests = DockedRequests.pending(threadID: key.thread, snapshot: snapshot, shown: entries)
        let pendingRequestIDs = Set(pendingRequests.map(\.id))
        let dockedSelection = DockedRequests.resolve(
            pending: pendingRequests,
            selectedID: store.composers[key]?.selectedDockedRequestID,
            isCollapsed: store.composers[key]?.isDockedCollapsed ?? false
        )
        let replyStart = Self.latestReplyStart(entries)
        let byId = Self.workItems(entries, in: transcript.items)
        // Show the standalone "Thinking" card ONLY before the turn's first `.work` or `.assistant`
        // entry arrives. Once a `.work` block sits at the tail of an active turn, that `.work` block
        // itself stays live continuously (never greying out or spawning a second Thinking block below).
        let working: Bool = {
            guard thread.status == .running, dockedSelection == nil else { return false }
            if steering.isEmpty, pending.isEmpty, case .work? = entries.last {
                return false
            }
            let hasActiveEntry = entries.contains { entry in
                switch entry {
                case .work(_, _, let running):
                    return running
                case .item(let item):
                    return item.state == .running || item.state == .pending || item.isPendingRequest
                }
            }
            if hasActiveEntry { return false }
            if steering.isEmpty, pending.isEmpty, case .item(let tail)? = entries.last, tail.kind == .assistant {
                return false
            }
            return true
        }()
        let summaries: Set<String> =
            transcript.loaded ? [] : Set(transcript.items.filter { $0.kind == .tool && $0.tool == nil }.map(\.id))
        let conclusions = Self.conclusions(entries)
        let turnTotals = TurnTotals.footers(entries: entries, work: byId, running: thread.isRunning)
        let references = ReferenceContext(model: model, key: key, cwd: thread.cwd)
        let latestNotification = entries.last { entry in
            if case .item(let item) = entry { return item.notification == true }
            return false
        }?.id
        // Resolve `from` titles lazily ONLY for visible items that actually carry `item.from != nil`
        // instead of allocating & merging all 3,500+ `snapshot.retiredTitles` on every frame.
        let fromTitles: [String: String] = {
            var needed: [String: String] = [:]
            for entry in entries {
                if case .item(let item) = entry, let from = item.from, needed[from] == nil,
                   let title = snapshot.title(for: from)
                {
                    needed[from] = title
                }
            }
            return needed
        }()
        let currentEarlier = EntryFrameRegistry.Earlier(before: transcript.before, hidden: transcript.shown.startIndex)
        let _ = follower.noteEarlier(currentEarlier)
        let _ = arrivals.sync(
            entries: entries,
            loaded: transcript.loaded,
            earlier: currentEarlier,
            working: working,
            steeringIDs: steering.map(\.id),
            pendingIDs: pending.map(\.id))
        let tailSignature = TailArrivalSignature(
            lastEntryID: entries.last?.id,
            entryCount: entries.count,
            working: working,
            steeringCount: steering.count,
            pendingCount: pending.count)

        if find != nil {
            FindBar(find: Binding(get: { find ?? FindState() }, set: { if find != nil { find = $0 } }), focused: $findFocused, onDone: closeFind)
                .transition(.move(edge: .top).combined(with: .opacity))
        }
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 0) {
                    PrependScrollAnchorLock(
                        prependToken: follower.prependToken,
                        revealRequest: WorkExpansion.shared.revealRequest?.key == key ? WorkExpansion.shared.revealRequest : nil,
                        onReadyCoordinator: { follower.scrollCoordinator = $0 }
                    )
                    .frame(width: 0, height: 0)
                    TranscriptEntriesStack(
                        model: model,
                    key: key,
                    transcriptRenderRevision: transcript.renderRevision,
                    hidesEarlier: transcript.hidesEarlier,
                    before: transcript.before,
                    loading: transcript.loading,
                    loaded: transcript.loaded,
                    itemsEmpty: transcript.items.isEmpty,
                    transcriptError: transcript.error,
                    hostOnline: host.online,
                    threadStatus: thread.status,
                    threadIsRunning: thread.isRunning,
                    threadCwd: thread.cwd,
                    entries: Array(entries),
                    byId: byId,
                    summaries: summaries,
                    conclusions: conclusions,
                    turnTotals: turnTotals,
                    pendingRequestIDs: pendingRequestIDs,
                    fromTitles: fromTitles,
                    working: working,
                    steering: steering,
                    sendingNow: sendingNow,
                    outboxed: outboxed,
                    readingSize: readingSize,
                    nowMinute: nowMinute,
                    findCurrent: find?.current,
                    findAnswered: find?.answered,
                    arrivals: arrivals,
                    rowRegistry: rowRegistry,
                    workMemo: workMemo,
                    references: references,
                    pendingWaiting: { store.isWaiting($0, in: key) },
                    connectionOpen: store.connectionState(for: key.host) == .open,
                    canQueueSends: store.queuesSends(key),
                    draftBusy: !draft.isEmpty || uploading,
                    composerSubmissions: store.composers[key]?.submissions ?? [:],
                    hasCurrentSnapshot: store.hasCurrentSnapshot(key.host),
                    onRestoreDraft: { text, atts in restoreDraft(text, attachments: atts) }
                )
                .equatable()
                .environment(\.inlineTextSelectable, false)
                .environment(\.referenceContext, references)
                }
            }
            // The transcript runs under the message box and fades toward the screen's foot. At its head it
            // runs under the bar, which has no fill: the system's soft edge blurs it there.
            // The transcript runs under the message box and fades toward the screen's foot, and runs under
            // the bar and fades out behind it. The fade is the thread's own, so the system's edge is off.
            .fadesTowardHeadAndFoot()
            .noSystemTopScrollEdge()
            // Opens at the latest message from its first frame, so the bar's soft edge is there at once
            // and does not wait for the scroll to the foot.
            .defaultScrollAnchor(.bottom, for: .initialOffset)
            .overlay(alignment: .bottomTrailing) {
                if !atBottom {
                    JumpControls(
                        showsNewReply: replyStart != nil && replyStart != replySeen,
                        toNewReply: { if let replyStart { jumpToReply(replyStart, proxy) } },
                        toLatest: { jumpToLatest(proxy) })
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .transition(.scale.combined(with: .opacity))
                }
            }
            .overlay(alignment: .trailing) {
                TurnScrubber(
                    source: TurnScrubber.Source(count: transcript.entries.count, first: transcript.entries.first?.id),
                    entries: { [slice] in slice.transcript.entries },
                    onScrub: { scrub(to: $0, proxy) })
                    .equatable()
            }
            .environment(\.quoteInChat, QuoteAction { text, source in quote(text, from: source) })
            .onChange(of: replyStart) { _, start in if atBottom { replySeen = start } }
            .animation(.snappy(duration: 0.2), value: atBottom)
            .onChange(of: WorkExpansion.shared.userToggleEpoch) { _, _ in
                // Keep the tapped work/thinking block header stationary on screen when expanding in place.
                follower.state.leaveBottom()
                follower.suppressScrollUntil = CACurrentMediaTime() + 0.5
                syncAtBottom()
            }
            .onScrollGeometryChange(for: QuantizedScrollState.self) { QuantizedScrollState($0) } action: { old, current in
                let effect = follower.state.geometryChanged(from: old.raw, to: current.raw)
                syncAtBottom()
                if !follower.state.atBottom {
                    follower.userHasScrolledUp = true
                }
                if effect == .scrollToBottom {
                    // Gently glide upward as streaming text wraps onto new lines instead of snapping instantaneously!
                    scrollDown(proxy, gentleLineGrowth: thread.isRunning)
                } else if !follower.state.atBottom, current.inAutoLoadZone {
                    autoLoadEarlierIfReady(
                        transcript: transcript,
                        hostOnline: host.online,
                        atTopBoundary: current.nearTopEdge)
                }
            }
            .onScrollPhaseChange { old, phase, context in
                let nowScrolling = phase == .tracking || phase == .interacting || phase == .decelerating
                follower.isActivelyScrolling = nowScrolling
                if nowScrolling, !BottomFollow.isNearBottom(context.geometry) {
                    follower.userHasScrolledUp = true
                }
                let effect = follower.state.phaseChanged(from: old, to: phase, geometry: context.geometry)
                throttledTranscript.setDeferWhileScrolling(nowScrolling && !follower.state.atBottom)
                syncAtBottom()
                if effect == .scrollToBottom { scrollDown(proxy) }
                if phase == .idle {
                    if follower.state.atBottom {
                        follower.settledEntryID = nil
                        store.setTranscriptAnchor(key, entryID: nil)
                    } else if let topID = rowRegistry.topVisibleEntryID() {
                        follower.settledEntryID = topID
                        store.setTranscriptAnchor(key, entryID: topID)
                    }
                    let q = QuantizedScrollState(context.geometry)
                    if !follower.state.atBottom, q.inAutoLoadZone {
                        autoLoadEarlierIfReady(
                            transcript: transcript,
                            hostOnline: host.online,
                            atTopBoundary: true)
                    }
                }
            }
            .onChange(of: atBottom) { _, bottom in
                if bottom {
                    throttledTranscript.setDeferWhileScrolling(false)
                    follower.settledEntryID = nil
                    replySeen = replyStart
                    store.setTranscriptAnchor(key, entryID: nil)
                } else {
                    throttledTranscript.setDeferWhileScrolling(follower.isActivelyScrolling)
                    if let settled = follower.settledEntryID {
                        store.setTranscriptAnchor(key, entryID: settled)
                    }
                }
            }
            .onChange(of: transcript.scrollAnchor) { _, anchor in
                if !atBottom, let anchor { follower.settledEntryID = anchor.entryID }
            }
            .scrollDismissesKeyboard(.interactively)
            .onChange(of: tailSignature) { old, next in
                let grewAtTail = next.entryCount > old.entryCount
                    || (next.lastEntryID != nil && next.lastEntryID != old.lastEntryID && next.entryCount >= old.entryCount)
                    || (!old.working && next.working)
                    || next.steeringCount > old.steeringCount
                    || next.pendingCount > old.pendingCount
                if grewAtTail {
                    scrollDown(proxy, force: next.pendingCount > old.pendingCount, animated: true)
                }
            }
            .onChange(of: [transcript.renderRevision, queued.count]) { _, _ in
                reconcileFollowingWindow()
                scrollDown(proxy, gentleLineGrowth: thread.isRunning)
            }
            .onChange(of: pending.count) { old, next in
                if next > old {
                    scrollDown(proxy, force: true, animated: true)
                } else {
                    scrollDown(proxy)
                }
            }
            .onChange(of: transcript.loaded) { _, loaded in
                if loaded {
                    scrollToExactBottomOnOpen(proxy)
                    acknowledge(thread: thread)
                }
            }
            .onChange(of: find?.target) { _, target in
                if let target { show(match: target.entry, proxy) }
            }
            // Every loaded message is searched, off the main thread, once typing pauses and when one arrives.
            .task(id: FindRequest(query: find?.query, entries: transcript.entries.count)) {
                guard let query = find?.query else { return }
                let entries = transcript.entries
                try? await Task.sleep(for: .milliseconds(120))
                guard !Task.isCancelled else { return }
                let found = await Task.detached { ThreadFind.matches(query, in: entries) }.value
                guard !Task.isCancelled, find?.query == query else { return }
                find?.take(found, for: query)
            }
            .onChange(of: latestNotification) { _, _ in acknowledge(thread: thread) }
            .onChange(of: thread.unread) { _, unread in if unread { acknowledge(thread: thread) } }
            .onAppear {
                scrollToExactBottomOnOpen(proxy)
                acknowledge(thread: thread)
                replySeen = replyStart
            }
            // The thread's plan and pull request float over the top of the transcript, which scrolls under them.
            .safeAreaInset(edge: .top, spacing: 0) { chipsRow }
            // The docked request and the message box float over the transcript, with no ground of their own.
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: 8) {
                    if let dockedSelection {
                        let currentID = dockedSelection.current.id
                        let qDraft = questionDraft(for: currentID)
                        let qSession = qDraft.generation
                        DockedRequestPanel(
                            selection: dockedSelection,
                            hostId: key.host,
                            store: store,
                            written: questionDraftBinding(for: currentID).text(for: qSession),
                            composerFocused: composerFocused,
                            actionsDisabled: !transcript.loaded && !host.online,
                            onClearWritten: { clearQuestionDraftIfUnchanged(for: currentID, session: qSession, matchingTrimmed: $0) },
                            onCollapse: {
                                withAnimation(.snappy(duration: 0.22)) {
                                    store.editComposer(key).isDockedCollapsed = true
                                }
                            },
                            onExpand: {
                                composerFocused = false
                                withAnimation(.snappy(duration: 0.22)) {
                                    store.editComposer(key).isDockedCollapsed = false
                                }
                            },
                            onStep: { delta in
                                let nextID = DockedRequests.steppedID(from: dockedSelection, delta: delta)
                                withAnimation(.snappy(duration: 0.2)) {
                                    store.editComposer(key).selectedDockedRequestID = nextID
                                }
                            }
                        )
                        .id(currentID)
                    }
                    ForEach(afterTurn) { message in
                        QueuedPill(
                            message: message, control: queueControl,
                            canEdit: queueControl.editing == nil && draft.isEmpty && !uploading && dockedSelection == nil,
                            online: host.online,
                            sendNow: { store.sendQueuedNow(key, id: message.id) },
                            edit: {
                                store.beginQueuedEdit(key, message: message)
                                composerFocused = true
                            },
                            delete: { store.deleteQueued(key, id: message.id) },
                            release: { store.releaseQueuedEdit(key, id: message.id) })
                    }
                    if let notice = queueControl.notice {
                        QueueNotice(text: notice) { store.dismissQueueNotice(key) }
                    }
                    if queueControl.editing != nil {
                        QueuedEditBar(saving: queueControl.saving) { store.cancelQueuedEdit(key) }
                    }
                    composer(host: host, thread: thread, docked: dockedSelection?.composerTarget)
                }
                .padding(.horizontal, 12)
                .padding(.top, 6)
                .padding(.bottom, 6)
                .animation(.snappy(duration: 0.22), value: dockedSelection?.isCollapsed)
                .animation(.snappy(duration: 0.22), value: composerFocused)
            }
        }
    }

    /// Where the newest reply starts: the first entry after the user's last
    /// message. `nil` when nothing follows it. It walks back from the end, and so stops within the last turn.
    private static func latestReplyStart(_ shown: ArraySlice<TranscriptEntry>) -> String? {
        var start: String?
        for entry in shown.reversed() {
            if case .item(let item) = entry, item.kind == .user, item.from == nil { break }
            start = entry.id
        }
        return start
    }

    /// The replies that end a run of work, which a hairline sets off from it.
    private static func conclusions(_ shown: ArraySlice<TranscriptEntry>) -> Set<String> {
        var found: Set<String> = []
        var afterWork = false
        for entry in shown {
            if case .work = entry { afterWork = true; continue }
            if afterWork, case .item(let item) = entry, item.kind == .assistant { found.insert(item.id) }
            afterWork = false
        }
        return found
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

    /// Only idle and delegating threads can show a descendant's state. Use
    /// the sidebar's resolved tree, including reviewers on other computers.
    private func familyQuery(_ thread: RiverPilotThread) -> ThreadFamilyQuery? {
        guard thread.status == .idle || thread.status == .delegating else { return nil }
        _ = store.sidebarRevision
        return ThreadFamilyQuery(
            key: key, hosts: store.nonReactiveHosts, orderingHost: model.isUnifiedSidebar ? nil : model.orderingHost,
            preferredOrderingHost: model.unifiedOrderingHost, liveHosts: ThreadIndicators.liveHostsNonReactive(store))
    }

    private func project(_ thread: RiverPilotThread) -> String? {
        guard let warp = thread.warp, let host else { return nil }
        return host.warps.first { $0.id == warp }?.name
    }

    private func canOfferModelPicker(host: HostState?, thread: RiverPilotThread) -> Bool {
        host?.snapshot?.capabilities?.modelSettings == true && host?.hasFullRow(thread.id) == true
    }

    private func canChooseModel(host: HostState?, thread: RiverPilotThread) -> Bool {
        host != nil && store.canSetModel(host: key.host, threadId: thread.id)
    }

    private func threadMenu(_ thread: RiverPilotThread) -> some View {
        let transcript = effectiveTranscript
        let earlier: EarlierHistory =
            transcript.hidesEarlier ? .hidden : transcript.before == nil ? .none : transcript.loading ? .loading : .onComputer
        return ThreadMenu(
            model: model, key: key, thread: thread,
            pullRequest: pullRequests.max { ($0.pr.lastCheckedAt ?? "") < ($1.pr.lastCheckedAt ?? "") }?.pr.gitHubURL, earlier: earlier,
            notify: notify, chooseNotify: { notify = $0 }, actions: $actions, place: place)
            .equatable()
    }

    /// Moves the thread. A retired thread has no conversation left to show, so this leaves it.
    private func place(_ edit: PlacementEdit) {
        Task {
            do {
                try await store.applyPlacement(edit)
                if edit.to == .retired { dismiss() }
            } catch {
                actions.failure = PlacementEdit.failure(error)
            }
        }
    }

    /// A UI test's draft with media in it. Its own function: inside the body's chain of modifiers
    /// it cost the type checker more than an older compiler allows.
    private func seedFixtureDraft() {
        #if DEBUG && targetEnvironment(simulator)
            let asked: Bool = CommandLine.arguments.contains("-dictation-media-draft")
            let current: ComposerDraft = draft
            let untouched: Bool = current.isEmpty && current.generation == 0
            guard asked, untouched else { return }
            let movie = Attachment(path: "/fixtures/movie.mp4", name: "movie.mp4", mediaType: "video/mp4")
            let photo = Attachment(path: "/fixtures/photo.png", name: "photo.png", mediaType: "image/png")
            draft = ComposerDraft(text: "typed", attachments: [movie, photo])
        #endif
    }

    private var leavingWatch: some View {
        LeavingPage {
            composerFocused = false
            findFocused = false
        }
    }

    @ViewBuilder private var chipsRow: some View {
        let prs = pullRequests
        if find == nil, activePlan != nil || !prs.isEmpty {
            ThreadChips(
                plan: activePlan, pullRequests: prs, model: model, openPlan: openPlan,
                openPullRequest: { openedPullRequest = $0 })
                .shadow(color: .black.opacity(0.08), radius: 6, y: 2)
                .padding(.horizontal, Theme.Metrics.reading)
                .padding(.vertical, 2)
        }
    }

    private func openPlan() {
        guard let activePlan else { return }
        model.push(.plan(hostId: key.host, id: activePlan.id))
    }

    /// Finds the thread's plan among the ones its computer lists, and reads
    /// it for the step in hand. Offline, what was listed before still shows.
    private func readPlan(listing: Bool) async {
        let documents = model.documents
        let canAsk = host?.online == true && host?.snapshot?.capabilities?.documents == true
            && store.connectionState(for: key.host) == .open
        if listing, canAsk { await documents.refresh(store: store) }
        guard !Task.isCancelled else { return }
        var plan = ActivePlan.of(thread: key.thread, among: documents.plans(hosts: [key.host]).map(\.doc))
        if let listed = plan {
            let ref = DocRef(host: key.host, id: listed.id)
            let detail = canAsk ? (try? await documents.readPlan(ref, store: store)) ?? documents.planDetail(ref) : documents.planDetail(ref)
            guard !Task.isCancelled else { return }
            if let detail { plan = listed.read(detail) }
        }
        if activePlan != plan { activePlan = plan }
    }

    private func closeFind() {
        findFocused = false
        find = nil
    }

    /// Brings a found message into view, and stops following the newest while it is read.
    private func show(match id: String, _ proxy: ScrollViewProxy) {
        follower.state.leaveBottom()
        // The window widens to hold the anchored entry, where it lies above what is shown.
        follower.settledEntryID = id
        store.setTranscriptAnchor(key, entryID: id)
        syncAtBottom()
        DispatchQueue.main.async {
            withAnimation(.snappy(duration: 0.2)) {
                proxy.scrollTo(id, anchor: .center)
                // Within a long message, to the block that holds the text.
                proxy.scrollTo(FindMark.anchor, anchor: .center)
            }
        }
    }

    /// Goes to one of the user's turns as the scrubber passes it: at once, and no longer following the newest.
    private func scrub(to id: String, _ proxy: ScrollViewProxy) {
        follower.state.leaveBottom()
        follower.settledEntryID = id
        store.setTranscriptAnchor(key, entryID: id)
        syncAtBottom()
        DispatchQueue.main.async { proxy.scrollTo(id, anchor: .top) }
    }

    /// Scrolls to where the newest reply starts, to read it from its first line.
    private func jumpToReply(_ id: String, _ proxy: ScrollViewProxy) {
        replySeen = id
        follower.state.leaveBottom()
        follower.settledEntryID = id
        store.setTranscriptAnchor(key, entryID: id)
        syncAtBottom()
        DispatchQueue.main.async {
            withAnimation(.snappy(duration: 0.2)) { proxy.scrollTo(id, anchor: .top) }
        }
    }

    /// Adds a passage to the message box as a quote, after what it holds, ready to reply under.
    private func quote(_ text: String, from source: String?) {
        guard thread != nil else { return }
        QuoteRequest(key: key, text: text, source: source).prefill(store)
        composerFocused = true
    }

    private func syncAtBottom() {
        if atBottom != follower.state.atBottom {
            atBottom = follower.state.atBottom
        }
    }

    private func jumpToLatest(_ proxy: ScrollViewProxy) {
        follower.suppressScrollUntil = 0
        follower.isActivelyScrolling = false
        throttledTranscript.setDeferWhileScrolling(false)
        follower.state.jumpToBottom()
        syncAtBottom()
        follower.settledEntryID = nil
        if follower.scrollCoordinator?.forceJumpToBottom() == true {
            return
        }
        withAnimation(.snappy) { proxy.scrollTo("bottom", anchor: .bottom) }
    }

    /// Pins to the true bottom both immediately and on the next layout turn so newly-loaded
    /// messages and `.safeAreaInset(edge: .bottom)` composer height never strand the view 15–30 pt high.
    private func scrollToExactBottomOnOpen(_ proxy: ScrollViewProxy) {
        follower.state.jumpToBottom()
        syncAtBottom()
        follower.settledEntryID = nil
        proxy.scrollTo("bottom", anchor: .bottom)
        DispatchQueue.main.async {
            guard follower.state.atBottom, !follower.state.userScrolling else { return }
            proxy.scrollTo("bottom", anchor: .bottom)
        }
    }

    /// Keeps the rendered transcript bounded to `TranscriptState.window` while
    /// following the bottom across sustained arrivals.
    private func reconcileFollowingWindow() {
        guard follower.state.atBottom, !follower.state.userScrolling,
              slice.transcript.shown.count > TranscriptState.window
        else { return }
        store.setTranscriptAnchor(key, entryID: nil)
    }

    private func autoLoadEarlierIfReady(transcript: TranscriptState, hostOnline: Bool, atTopBoundary: Bool) {
        guard follower.userHasScrolledUp else { return }
        let now = CACurrentMediaTime()
        guard now - follower.lastAutoLoadTime >= 0.4 else { return }
        if transcript.hidesEarlier {
            guard !follower.isActivelyScrolling || atTopBoundary else { return }
            follower.lastAutoLoadTime = now
            store.revealEarlier(key)
        } else if transcript.before != nil, !transcript.loading, hostOnline {
            follower.lastAutoLoadTime = now
            store.loadEarlier(key)
        }
    }

    private func scrollDown(
        _ proxy: ScrollViewProxy,
        force: Bool = false,
        animated: Bool = false,
        gentleLineGrowth: Bool = false
    ) {
        if !force, CACurrentMediaTime() < follower.suppressScrollUntil { return }
        guard follower.state.atBottom || force else { return }
        if force { follower.pendingForce = true }
        if animated {
            follower.pendingAnimated = true
            // Keep follow-up geometry/inset scroll adjustments smooth throughout the slide-in
            // window so an 8ms-later `onScrollGeometryChange` never cancels the animation with a hard snap!
            follower.animatingUntil = CACurrentMediaTime() + 0.36
        }
        if gentleLineGrowth { follower.pendingGentleLine = true }
        guard !follower.scrollScheduled else { return }
        follower.scrollScheduled = true
        DispatchQueue.main.async {
            let forced = follower.pendingForce
            let smooth = follower.pendingAnimated || CACurrentMediaTime() < follower.animatingUntil
            let gentle = follower.pendingGentleLine
            follower.scrollScheduled = false
            follower.pendingForce = false
            follower.pendingAnimated = false
            follower.pendingGentleLine = false
            guard forced || (follower.state.atBottom && !follower.state.userScrolling) else { return }
            if smooth || gentle {
                let duration = smooth ? 0.28 : 0.18
                if follower.scrollCoordinator?.glideToBottom(duration: duration) == true {
                    return
                }
                withAnimation(.spring(duration: duration, bounce: 0)) {
                    proxy.scrollTo("bottom", anchor: .bottom)
                }
            } else {
                proxy.scrollTo("bottom", anchor: .bottom)
            }
        }
    }

    private func acknowledge(thread: RiverPilotThread) {
        guard isTabActive, store.transcript(key).loaded, thread.unread, !actions.keptUnread else { return }
        Task { await store.act(host: key.host, .setUnread(threadId: key.thread, unread: false)) }
    }

    private func sendMessage(_ delivery: SendDelivery = .steer) {
        guard !uploading else { return }
        // The box holds a queued message's text: Send saves it over that message.
        if store.queueControl(key).editing != nil {
            if store.saveQueuedEdit(key) != nil { composerFocused = false }
            return
        }
        guard let submission = draft.takeSubmission() else { return }
        composerFocused = false
        follower.isActivelyScrolling = false
        throttledTranscript.setDeferWhileScrolling(false)
        follower.state.jumpToBottom()
        syncAtBottom()
        follower.settledEntryID = nil
        store.send(
            host: key.host,
            threadId: key.thread,
            prompt: submission.prompt,
            attachments: submission.attachments,
            delivery: delivery
        )
    }

    private func clearQuestionDraftIfUnchanged(for requestID: String, session: Int, matchingTrimmed text: String) {
        guard store.composers[key]?.clearQuestionDraftIfUnchanged(for: requestID, session: session, matchingTrimmed: text) == true else { return }
        if activeComposerAnswerID == requestID {
            composerFocused = false
        }
    }

    private func restoreDraft(_ text: String, attachments: [Attachment] = []) {
        draft.restore(text, attachments: attachments)
        composerFocused = false
    }

    /// The message box: the input takes the full first row; attach, the model
    /// and the actions share the second. Send joins a running turn or answers
    /// the single docked question.
    @ViewBuilder
    private func composer(host: HostState, thread: RiverPilotThread, docked: Item?) -> some View {
        // While the box holds a queued message's text it answers nothing: Send saves the edit.
        let question = store.queueControl(key).editing == nil ? docked?.singleQuestion : nil
        // Only a single question redirects the message box. An approval can arrive mid-sentence.
        let answerID = question == nil ? nil : docked?.id
        let activeDraft = answerID.map { questionDraft(for: $0) } ?? draft
        let activeBinding = answerID.map { questionDraftBinding(for: $0) } ?? draftBinding
        let text = activeDraft.trimmedText
        let answering = answerID.map { store.composers[key]?.submission(for: $0).isSending == true } ?? false
        let canAttach = question == nil && host.snapshot?.capabilities?.attachments == true
        let hasContent = question == nil ? draft.hasSendableContent : !text.isEmpty
        let sendable = hasContent && !answering && !uploading && (host.online || store.queuesSends(key))
        let session = activeDraft.generation
        let fieldIdentity = "\(answerID ?? "message")-\(session)"
        let destination = Dictation.Destination(text: activeBinding.text(for: session)) {
            [store, key, questionID = question?.id] in
            guard let snapshot = store.host(key.host)?.snapshot else { return false }
            let pending = DockedRequests.pending(threadID: key.thread, snapshot: snapshot, shown: store.transcript(key).shown)
            let live = DockedRequests.resolve(
                pending: pending,
                selectedID: store.composers[key]?.selectedDockedRequestID,
                isCollapsed: store.composers[key]?.isDockedCollapsed ?? false
            )?.composerTarget
            guard let current = live?.singleQuestion else { return answerID == nil }
            return live?.id == answerID && current.id == questionID
        }
        let showsModelButton = question == nil && canOfferModelPicker(host: host, thread: thread)
        let shape = Theme.shape(Theme.Radius.composer)
        let editingQueued = question == nil && store.queueControl(key).editing != nil
        // Holding Send offers to wait for the turn, where the computer can.
        let queues = question == nil && !editingQueued && thread.isRunning && store.canQueueAfterTurn(key)
        let placeholder = question != nil
            ? "Or answer in your own words…"
            : editingQueued ? "Edit the queued message…"
            : queues ? "Steer this turn, or hold Send to queue…"
            : thread.isRunning ? "Steer this turn…" : "Message thread…"

        VStack(alignment: .leading, spacing: 6) {
            ComposerAttachmentsStrip(
                attachments: draft.attachments,
                locked: uploading || question != nil,
                onRemove: { target in draft.attachments.removeAll { $0 == target } }
            )
            if question == nil, let attachStatus = store.composers[key]?.uploadError ?? (uploading ? "Attaching…" : nil) {
                Text(attachStatus)
                    .font(.footnote)
                    .foregroundStyle(store.composers[key]?.uploadError != nil ? Theme.Palette.error : Theme.Palette.muted)
                    .padding(.horizontal, 6)
                    .accessibilityIdentifier("attach-status")
            }
            modelChangeFeedback(showPendingLine: !showsModelButton)
            DictationBar(destination: destination, generation: session, requestID: answerID) {
                TextField(
                    placeholder,
                    text: activeBinding.text(for: session),
                    axis: .vertical
                )
                .lineLimit(1...5)
                .frame(maxWidth: .infinity, minHeight: 24, alignment: .leading)
                .focused($composerFocused)
                .accessibilityIdentifier("composer")
                .id(fieldIdentity)
                .layoutValue(key: ComposerSlotKey.self, value: .input)

                if canAttach {
                    attachButton(host: host)
                        .layoutValue(key: ComposerSlotKey.self, value: .attach)
                }

                if showsModelButton {
                    modelButton(host: host, thread: thread)
                        .layoutValue(key: ComposerSlotKey.self, value: .model)
                }
            } stop: {
                if thread.isRunning { stopButton }
            } submit: {
                sendButton(
                    docked: docked,
                    question: question,
                    session: session,
                    hasContent: hasContent,
                    sendable: sendable && store.queueControl(key).saving == false,
                    running: thread.isRunning,
                    queues: queues,
                    saves: editingQueued
                )
            }
            .id(key)
            .background(Theme.Palette.panel, in: shape)
            .overlay(shape.stroke(Theme.Palette.border, lineWidth: 1).allowsHitTesting(false))
        }
    }

    private func attachButton(host: HostState) -> some View {
        Menu {
            Button("Photo Library", systemImage: "photo.on.rectangle") {
                attacher.pickingPhotos = true
            }
            .accessibilityIdentifier("attach-photos")
            Button("Choose Files…", systemImage: "doc") {
                attacher.pickingFiles = true
            }
            .accessibilityIdentifier("attach-files")
            if clipboard.available {
                Button("Paste", systemImage: "doc.on.clipboard") {
                    attacher.uploadPasted(host: key.host, store: store, session: store.editComposer(key))
                }
                .accessibilityIdentifier("attach-paste")
            }
        } label: {
            ComposerCircle(fill: Theme.Palette.inset) {
                Image(systemName: "plus")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(host.online && !uploading ? Color.primary : Theme.Palette.subtle)
            }
        }
        .disabled(!host.online || uploading)
        .accessibilityLabel("Attach")
        .accessibilityIdentifier("attach")
    }

    private var stopButton: some View {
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
            ComposerCircle(fill: Theme.Palette.error.opacity(0.14)) {
                if stopAction.feedback == .pending || stopAction.feedback == .unknown {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "stop.fill").font(.system(size: 12, weight: .bold)).foregroundStyle(Theme.Palette.error)
                }
            }
        }
        .buttonStyle(.plain)
        .disabled(!stopAction.feedback.canSubmit)
        .accessibilityLabel(stopAction.feedback.title("Stop", pending: "Stopping"))
        .accessibilityHint(stopAction.feedback.help)
        .accessibilityIdentifier("stop")
    }

    private func sendButton(
        docked: Item?,
        question: Question?,
        session: Int,
        hasContent: Bool,
        sendable: Bool,
        running: Bool,
        queues: Bool,
        saves: Bool
    ) -> some View {
        let submit = {
            if let docked, let question {
                let current = questionDraft(for: docked.id).trimmedText
                guard !current.isEmpty else { return }
                answer(docked, question: question, session: session, text: current)
                return
            }
            sendMessage()
        }
        let label = ComposerCircle(fill: hasContent ? Theme.Palette.accent : Theme.Palette.inset) {
            Image(systemName: saves ? "checkmark" : "arrow.up")
                .font(.system(size: 14, weight: .bold))
                .foregroundStyle(hasContent ? Theme.Palette.canvas : Theme.Palette.subtle)
        }
        return Group {
            if queues {
                // A tap steers, as ever; holding it offers to wait for the turn.
                Menu {
                    Button("Send after current turn", systemImage: "clock") { sendMessage(.afterTurn) }
                        .accessibilityIdentifier("send-after-turn")
                    Button("Steer now", systemImage: "arrow.up") { sendMessage(.steer) }
                        .accessibilityIdentifier("send-steer-now")
                } label: {
                    label
                } primaryAction: {
                    submit()
                }
                .menuOrder(.fixed)
                .buttonStyle(.plain)
            } else {
                Button(action: submit) { label }
                    .buttonStyle(.plain)
            }
        }
        .disabled(!sendable)
        .accessibilityIdentifier("send")
        .accessibilityLabel(question != nil ? "Answer" : saves ? "Save queued message" : "Send")
        .accessibilityHint(queues ? "Joins the running turn. Hold to send after the turn instead." : running ? "Joins the running turn" : "")
    }

    @ViewBuilder
    private func modelButton(host: HostState, thread: RiverPilotThread) -> some View {
        let changeState = store.modelChanges[key]
        let isPending: Bool = {
            switch changeState {
            case .saving, .unconfirmed: true
            case .refused, .none: false
            }
        }()
        let label = ModelSelectionPresentation.label(
            thread: thread,
            changeState: changeState
        )
        let enabled = canChooseModel(host: host, thread: thread)

        Button {
            composerFocused = false
            showingModelSheet = true
        } label: {
            HStack(spacing: 4) {
                if isPending {
                    ProgressView().controlSize(.mini)
                }
                Text(label)
                    .font(.caption.weight(.medium))
                    .lineLimit(1)
                    .truncationMode(.middle)
                if enabled { Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)) }
            }
            .foregroundStyle(Theme.Palette.subtle)
            .padding(.horizontal, 4)
            .frame(minHeight: 36)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .accessibilityLabel(label)
        .accessibilityHint("Choose model and reasoning effort")
        .accessibilityIdentifier("composer-model")
    }

    @ViewBuilder
    private func modelChangeFeedback(showPendingLine: Bool) -> some View {
        switch store.modelChanges[key] {
        case .saving where showPendingLine:
            HStack(spacing: 6) {
                ProgressView().controlSize(.mini)
                Text("Saving…")
                    .font(.footnote)
                    .foregroundStyle(Theme.Palette.muted)
            }
            .padding(.horizontal, 6)
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Saving…")
            .accessibilityIdentifier("model-change-status")
        case .unconfirmed where showPendingLine:
            HStack(spacing: 6) {
                ProgressView().controlSize(.mini)
                Text("Refreshing…")
                    .font(.footnote)
                    .foregroundStyle(Theme.Palette.muted)
            }
            .padding(.horizontal, 6)
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Refreshing…")
            .accessibilityIdentifier("model-change-status")
        case .refused(_, let message):
            HStack(spacing: 6) {
                Text(message)
                    .font(.footnote)
                    .foregroundStyle(Theme.Palette.error)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("model-change-error")
                Spacer(minLength: 0)
                Button {
                    store.clearModelChangeNotice(key)
                } label: {
                    Image(systemName: "xmark")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(width: 24, height: 24)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Dismiss model error")
                .accessibilityIdentifier("dismiss-model-error")
            }
            .padding(.horizontal, 6)
        default:
            EmptyView()
        }
    }

    /// Answers the docked question with what its draft holds, and the option chosen, if any.
    private func answer(_ item: Item, question: Question, session: Int, text: String) {
        guard let token = store.editComposer(key).beginSubmission(for: item.id, submittedText: text) else { return }
        let answer = (store.composers[key]?.answers[item.id]?[question.id] ?? Answer()).written(text)
        Task {
            do {
                try await store.answer(host: key.host, threadId: item.threadId, id: item.id, answers: [question.id: answer])
                // Only what was sent for this request and session is cleared; newer text stays.
                clearQuestionDraftIfUnchanged(for: item.id, session: session, matchingTrimmed: text)
            } catch {
                store.error = "Answering a question failed: \(error.localizedDescription)"
                store.editComposer(key).failQuestionSubmission(for: item.id, token: token)
            }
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
/// Zero-SwiftUI-state UIKit row-frame registry replacing 100–300 per-row `onGeometryChange`
/// observers and `tracksRowFrames` toggles: each entry mounts a hidden 0×0 `UIView` once and
/// queries live UIKit frames in <0.03 ms only when scrolling settles to `.idle`.
@MainActor
private final class EntryFrameRegistry {
    struct Earlier: Equatable {
        let before: Int?
        let hidden: Int

        func prepends(after previous: Earlier) -> Bool {
            if hidden < previous.hidden { return true }
            guard let older = previous.before, before != older else { return false }
            return before.map { $0 < older } ?? true
        }
    }

    private struct WeakProbe {
        weak var view: EntryProbeUIView?
    }

    private var probes: [String: WeakProbe] = [:]

    func register(_ entryID: String, view: EntryProbeUIView) {
        probes[entryID] = WeakProbe(view: view)
    }

    func unregister(_ entryID: String, view: EntryProbeUIView) {
        if probes[entryID]?.view === view {
            probes.removeValue(forKey: entryID)
        }
    }

    func topVisibleEntryID() -> String? {
        var scrollView: UIScrollView?
        for (_, weakProbe) in probes {
            if let v = weakProbe.view, v.window != nil, let sv = v.enclosingScrollView() {
                scrollView = sv
                break
            }
        }
        guard let sv = scrollView else { return nil }
        let visibleTop = sv.bounds.minY + sv.adjustedContentInset.top
        let visibleHeight = max(1, sv.bounds.height - sv.adjustedContentInset.top - sv.adjustedContentInset.bottom)

        var coveringCandidate: (id: String, minY: CGFloat)?
        var belowCandidate: (id: String, minY: CGFloat)?

        for (id, weakProbe) in probes {
            guard let probe = weakProbe.view, probe.window != nil, let rowView = probe.superview else { continue }
            let rect = sv.convert(rowView.bounds, from: rowView)
            let relMinY = rect.minY - visibleTop
            let relMaxY = rect.maxY - visibleTop
            if relMinY <= 0, relMaxY > 0, abs(rect.height - visibleHeight) >= 1 {
                if coveringCandidate == nil || relMinY > coveringCandidate!.minY {
                    coveringCandidate = (id, relMinY)
                }
            } else if relMinY > 0, relMinY < visibleHeight {
                if belowCandidate == nil || relMinY < belowCandidate!.minY {
                    belowCandidate = (id, relMinY)
                }
            }
        }
        return coveringCandidate?.id ?? belowCandidate?.id
    }
}

private final class EntryProbeUIView: UIView {
    var entryID: String = ""
    weak var registry: EntryFrameRegistry?
    private weak var cachedScrollView: UIScrollView?

    func enclosingScrollView() -> UIScrollView? {
        if let cachedScrollView, cachedScrollView.window != nil { return cachedScrollView }
        var cur: UIView? = superview
        while let v = cur {
            if let sv = v as? UIScrollView, sv.alwaysBounceVertical || sv.contentSize.height >= sv.bounds.height || sv.superview != nil {
                cachedScrollView = sv
                return sv
            }
            cur = v.superview
        }
        return nil
    }
}

private struct EntryFrameProbe: UIViewRepresentable {
    let entryID: String
    let registry: EntryFrameRegistry

    func makeUIView(context: Context) -> EntryProbeUIView {
        let view = EntryProbeUIView(frame: .zero)
        view.isHidden = true
        view.isUserInteractionEnabled = false
        view.entryID = entryID
        view.registry = registry
        registry.register(entryID, view: view)
        return view
    }

    func updateUIView(_ uiView: EntryProbeUIView, context: Context) {
        if uiView.entryID != entryID {
            registry.unregister(uiView.entryID, view: uiView)
            uiView.entryID = entryID
        }
        uiView.registry = registry
        registry.register(entryID, view: uiView)
    }

    static func dismantleUIView(_ uiView: EntryProbeUIView, coordinator: ()) {
        uiView.registry?.unregister(uiView.entryID, view: uiView)
    }
}

/// Per-work-block memo cache so historical `.work` blocks resolve `WorkSummary` and `WorkArtifact`s
/// in O(1) without allocating `[Item]` arrays or scanning hundreds of KB of tool outputs on streaming ticks.
@MainActor
private final class WorkSummaryMemo {
    struct Entry {
        let itemsRevision: Int
        let live: Bool
        let summary: WorkSummary
        let artifacts: [WorkArtifact]
    }

    private var cache: [String: Entry] = [:]

    func resolve(
        workID: String,
        itemIDs: [String],
        byId: [String: Item],
        live: Bool
    ) -> Entry {
        var hasher = Hasher()
        hasher.combine(itemIDs.count)
        for id in itemIDs {
            hasher.combine(id)
            if let item = byId[id] {
                hasher.combine(item.state)
                hasher.combine(item.seq)
                hasher.combine(item.at)
                hasher.combine(item.doneAt)
                hasher.combine(item.textBytes)
                hasher.combine(item.display)
                hasher.combine(item.notification)
                hasher.combine(item.text.utf8.count)
                hasher.combine(item.text.prefix(64))
                hasher.combine(item.text.suffix(64))
                hasher.combine(item.tool != nil)
                hasher.combine(item.tool?.name)
                hasher.combine(item.tool?.arguments)
                if let out = item.tool?.output {
                    hasher.combine(out.utf8.count)
                    hasher.combine(out.prefix(64))
                    hasher.combine(out.suffix(64))
                } else {
                    hasher.combine(-1)
                }
            }
        }
        let rev = hasher.finalize()
        if let hit = cache[workID], hit.itemsRevision == rev, hit.live == live {
            return hit
        }
        let items = itemIDs.compactMap { byId[$0] }
        let summary = WorkSummary(items: items, activeTurn: live)
        let artifacts = live ? [] : WorkArtifact.found(in: items)
        let built = Entry(itemsRevision: rev, live: live, summary: summary, artifacts: artifacts)
        if cache.count > 256 { cache.removeAll(keepingCapacity: true) }
        cache[workID] = built
        return built
    }
}

/// Tracks whether the transcript follows the newest message at the bottom.
///
/// Content or bottom-inset growth (streamed replies, composer or keyboard expansion,
/// docked cards) increases `contentSize.height` or `contentInsets.bottom` before
/// `scrollDown` runs. Only user scrolling (or an upward offset jump such as tapping
/// the status bar) unfollows the bottom; growth while following stays pinned and
/// asks the view to scroll to `"bottom"`.
struct BottomFollow: Equatable {
    static let tolerance: CGFloat = 24

    enum Effect: Equatable {
        case none
        case scrollToBottom
    }

    private(set) var atBottom = true
    private(set) var jumpingToBottom = false
    private(set) var userScrolling = false

    static func isNearBottom(_ geometry: ScrollGeometry) -> Bool {
        // What shows above the message box, not what runs under it.
        geometry.visibleRect.maxY - geometry.contentInsets.bottom >= geometry.contentSize.height - tolerance
    }

    static func isAtExactBottom(_ geometry: ScrollGeometry) -> Bool {
        geometry.visibleRect.maxY - geometry.contentInsets.bottom >= geometry.contentSize.height - 1.5
    }

    /// The view went to a message of its own choosing, as a found one: what arrives
    /// below no longer pulls it down.
    mutating func leaveBottom() {
        atBottom = false
        jumpingToBottom = false
    }

    /// The user tapped "Jump to the latest" or sent a message.
    mutating func jumpToBottom() {
        atBottom = true
        jumpingToBottom = true
        userScrolling = false
    }

    mutating func phaseChanged(from old: ScrollPhase, to phase: ScrollPhase, geometry: ScrollGeometry) -> Effect {
        let wasUser = old == .tracking || old == .interacting || old == .decelerating
        userScrolling = phase == .interacting || phase == .decelerating

        if phase == .tracking || phase == .interacting {
            jumpingToBottom = false
            if !Self.isNearBottom(geometry) {
                atBottom = false
            }
            return .none
        }

        if phase == .idle {
            let near = Self.isNearBottom(geometry)
            if jumpingToBottom {
                jumpingToBottom = false
                if near {
                    atBottom = true
                    return .none
                }
                // Layout changed (for example streaming or pinToNewest) mid-jump: finish the scroll.
                return .scrollToBottom
            }
            if near {
                atBottom = true
            } else if wasUser {
                atBottom = false
            }
        }

        return .none
    }

    mutating func geometryChanged(from old: ScrollGeometry, to new: ScrollGeometry) -> Effect {
        let near = Self.isNearBottom(new)
        if near {
            let wasFollowing = atBottom && !userScrolling && !jumpingToBottom
            atBottom = true
            jumpingToBottom = false
            // If content or the bottom composer inset grew slightly (e.g. by 10–23 pt on open)
            // leaving a small gap inside the 24 pt `tolerance`, still finish scrolling to exact bottom!
            let layoutGrew = new.contentSize.height > old.contentSize.height + 0.5
                || new.contentInsets.bottom > old.contentInsets.bottom + 0.5
                || new.containerSize.height < old.containerSize.height - 0.5
            if wasFollowing, layoutGrew, !Self.isAtExactBottom(new) {
                return .scrollToBottom
            }
            return .none
        }

        if userScrolling {
            atBottom = false
            jumpingToBottom = false
            return .none
        }

        if jumpingToBottom {
            return .none
        }

        // Not near bottom, not user-dragging, not jumping to bottom.
        // Distinguish an upward scroll (such as a status-bar tap) from content or
        // bottom-inset changes beneath a stationary viewport (including top-trimming
        // when pinToNewest drops older rows above).
        let contentHeightChanged = abs(new.contentSize.height - old.contentSize.height) > 0.5
        if new.contentOffset.y < old.contentOffset.y - 1 && new.contentSize.height >= old.contentSize.height - 0.5 {
            atBottom = false
            return .none
        }

        let layoutShifted =
            contentHeightChanged
            || new.contentInsets.bottom > old.contentInsets.bottom + 0.5
            || new.containerSize.height < old.containerSize.height - 0.5
        if atBottom && layoutShifted {
            return .scrollToBottom
        }

        return .none
    }
}

/// Quantizes `ScrollGeometry` so `onScrollGeometryChange` wakes `@MainActor` ONLY when crossing
/// the bottom zone or when content/composer dimensions change — 0 callbacks/frame during mid-chat scrolling.
private nonisolated struct QuantizedScrollState: Equatable, Sendable {
    let nearBottom: Bool
    let exactBottom: Bool
    let contentHeightHalfPt: Int
    let bottomInsetHalfPt: Int
    let containerHeightHalfPt: Int
    let nearTopEdge: Bool
    let inAutoLoadZone: Bool
    let raw: ScrollGeometry

    init(_ geometry: ScrollGeometry) {
        let maxVisibleY = geometry.visibleRect.maxY - geometry.contentInsets.bottom
        self.nearBottom = maxVisibleY >= geometry.contentSize.height - 24
        self.exactBottom = maxVisibleY >= geometry.contentSize.height - 1.5
        self.contentHeightHalfPt = Int((geometry.contentSize.height * 2).rounded())
        self.bottomInsetHalfPt = Int((geometry.contentInsets.bottom * 2).rounded())
        self.containerHeightHalfPt = Int((geometry.containerSize.height * 2).rounded())
        self.nearTopEdge = geometry.contentOffset.y <= -geometry.contentInsets.top + 8
        self.inAutoLoadZone = geometry.contentOffset.y <= -geometry.contentInsets.top + 140
        self.raw = geometry
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.nearBottom == rhs.nearBottom
            && lhs.exactBottom == rhs.exactBottom
            && lhs.contentHeightHalfPt == rhs.contentHeightHalfPt
            && lhs.bottomInsetHalfPt == rhs.bottomInsetHalfPt
            && lhs.containerHeightHalfPt == rhs.containerHeightHalfPt
            && lhs.nearTopEdge == rhs.nearTopEdge
            && lhs.inAutoLoadZone == rhs.inAutoLoadZone
    }
}

/// Non-observable holder for `BottomFollow` and scroll coalescing so per-frame
/// scroll-geometry updates never invalidate `ThreadView.body`.
@MainActor
private final class BottomFollowBox {
    var state = BottomFollow()
    var settledEntryID: String?
    var scrollScheduled = false
    var pendingForce = false
    var pendingAnimated = false
    var pendingGentleLine = false
    var animatingUntil: CFTimeInterval = 0
    var suppressScrollUntil: CFTimeInterval = 0
    weak var scrollCoordinator: PrependScrollAnchorLock.Coordinator?
    var isActivelyScrolling = false
    var userHasScrolledUp = false
    var lastAutoLoadTime: CFTimeInterval = 0
    var previousEarlier: EntryFrameRegistry.Earlier?
    var prependToken = 0

    func noteEarlier(_ current: EntryFrameRegistry.Earlier) {
        if let prev = previousEarlier, current.prepends(after: prev) {
            prependToken += 1
        }
        previousEarlier = current
    }
}

/// Locks the currently visible scroll viewport when older entries are prepended above it:
/// observes the enclosing `UIScrollView`'s `contentSize` synchronously inside UIKit's layout pass
/// and shifts `contentOffset.y += (newHeight - oldHeight)` before Core Animation commits the frame,
/// so newly loaded history sits strictly above the current view (`0 px` jump).
private struct PrependScrollAnchorLock: UIViewRepresentable {
    let prependToken: Int
    var revealRequest: ExpandedRevealRequest?
    var onReadyCoordinator: ((Coordinator) -> Void)?

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> AnchorProbeView {
        let view = AnchorProbeView()
        view.isUserInteractionEnabled = false
        view.onAttachScrollView = { [weak coordinator = context.coordinator] sv in
            coordinator?.attach(to: sv)
        }
        context.coordinator.appliedToken = prependToken
        onReadyCoordinator?(context.coordinator)
        return view
    }

    func updateUIView(_ uiView: AnchorProbeView, context: Context) {
        uiView.attachIfNeeded()
        onReadyCoordinator?(context.coordinator)
        context.coordinator.updateToken(prependToken)
        if let req = revealRequest {
            context.coordinator.handleReveal(req, probeView: uiView)
        }
    }

    final class AnchorProbeView: UIView {
        var onAttachScrollView: ((UIScrollView) -> Void)?
        private weak var attachedScrollView: UIScrollView?

        override func didMoveToWindow() {
            super.didMoveToWindow()
            attachIfNeeded()
        }

        func attachIfNeeded() {
            var cur: UIView? = superview
            while let v = cur {
                if let sv = v as? UIScrollView, sv.alwaysBounceVertical || sv.contentSize.height >= sv.bounds.height || sv.superview != nil {
                    if attachedScrollView !== sv {
                        attachedScrollView = sv
                        onAttachScrollView?(sv)
                    }
                    return
                }
                cur = v.superview
            }
        }
    }

    @MainActor
    final class Coordinator: NSObject {
        var appliedToken = 0
        var appliedRevealEpoch = 0
        private weak var scrollView: UIScrollView?
        private var contentSizeObservation: NSKeyValueObservation?
        private var lastSteadyHeight: CGFloat = 0
        private var lastSteadyOffsetY: CGFloat = 0
        private var armedBaselineHeight: CGFloat?
        private var armedBaseOffsetY: CGFloat = 0
        private var armedUntil: CFTimeInterval = 0
        private var isAdjusting = false

        func attach(to sv: UIScrollView) {
            guard scrollView !== sv else { return }
            scrollView = sv
            lastSteadyHeight = sv.contentSize.height
            lastSteadyOffsetY = sv.contentOffset.y
            contentSizeObservation = sv.observe(\.contentSize, options: [.old, .new]) { [weak self] sv, change in
                MainActor.assumeIsolated {
                    self?.handleContentSizeChange(
                        sv: sv,
                        oldHeight: change.oldValue?.height ?? 0,
                        newHeight: change.newValue?.height ?? sv.contentSize.height)
                }
            }
        }

        func updateToken(_ token: Int) {
            guard token != appliedToken else {
                if let sv = scrollView, CACurrentMediaTime() >= armedUntil {
                    lastSteadyHeight = sv.contentSize.height
                    lastSteadyOffsetY = sv.contentOffset.y
                }
                return
            }
            appliedToken = token
            guard let sv = scrollView else { return }
            let topInset = sv.adjustedContentInset.top
            let currentH = sv.contentSize.height
            // If `contentSize` already grew in this transaction before `updateUIView` ran, compensate immediately;
            // otherwise arm for the upcoming `layoutSubviews()` `setContentSize:` pass in this transaction.
            if lastSteadyHeight > 1, currentH > lastSteadyHeight + 1 {
                let delta = currentH - lastSteadyHeight
                let baseY = max(-topInset, lastSteadyOffsetY)
                applyShift(sv: sv, targetY: baseY + delta)
                lastSteadyHeight = currentH
                lastSteadyOffsetY = sv.contentOffset.y
                armedBaselineHeight = currentH
                armedBaseOffsetY = sv.contentOffset.y
                armedUntil = CACurrentMediaTime() + 0.08
            } else {
                armedBaselineHeight = currentH
                armedBaseOffsetY = max(-topInset, sv.contentOffset.y)
                armedUntil = CACurrentMediaTime() + 0.25
            }
        }

        private func handleContentSizeChange(sv: UIScrollView, oldHeight: CGFloat, newHeight: CGFloat) {
            guard !isAdjusting else { return }
            let now = CACurrentMediaTime()
            if let baseline = armedBaselineHeight, now <= armedUntil {
                let delta = newHeight - baseline
                if abs(delta) > 0.5 {
                    let targetY = armedBaseOffsetY + delta
                    applyShift(sv: sv, targetY: targetY)
                    armedBaselineHeight = newHeight
                    armedBaseOffsetY = sv.contentOffset.y
                }
            } else {
                armedBaselineHeight = nil
                lastSteadyHeight = newHeight
                lastSteadyOffsetY = sv.contentOffset.y
            }
        }

        private func applyShift(sv: UIScrollView, targetY: CGFloat) {
            isAdjusting = true
            defer { isAdjusting = false }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            sv.setContentOffset(CGPoint(x: sv.contentOffset.x, y: targetY), animated: false)
            CATransaction.commit()
        }

        /// Additive `.beginFromCurrentState` + `.allowUserInteraction` glide to exact bottom
        /// so consecutive streaming line wraps blend velocities gently and yield immediately to touch.
        func glideToBottom(duration: TimeInterval) -> Bool {
            guard let sv = scrollView, sv.bounds.height > 1, sv.contentSize.height > 1 else { return false }
            guard !sv.isTracking, !sv.isDragging else { return true }
            sv.layoutIfNeeded()
            let minOffset = -sv.adjustedContentInset.top
            let maxOffset = max(minOffset, sv.contentSize.height + sv.adjustedContentInset.bottom - sv.bounds.height)
            let delta = maxOffset - sv.contentOffset.y
            guard abs(delta) > 0.5 else { return true }
            UIView.animate(
                withDuration: duration,
                delay: 0,
                options: [.curveEaseOut, .beginFromCurrentState, .allowUserInteraction]
            ) {
                sv.contentOffset = CGPoint(x: sv.contentOffset.x, y: maxOffset)
            }
            return true
        }

        /// Immediately stops active momentum deceleration or pan dragging and scrolls to the bottom.
        func forceJumpToBottom() -> Bool {
            guard let sv = scrollView, sv.bounds.height > 1, sv.contentSize.height > 1 else { return false }
            if sv.panGestureRecognizer.state == .began || sv.panGestureRecognizer.state == .changed {
                sv.panGestureRecognizer.isEnabled = false
                sv.panGestureRecognizer.isEnabled = true
            }
            if sv.isDecelerating {
                sv.setContentOffset(sv.contentOffset, animated: false)
            }
            sv.layoutIfNeeded()
            let minOffset = -sv.adjustedContentInset.top
            let maxOffset = max(minOffset, sv.contentSize.height + sv.adjustedContentInset.bottom - sv.bounds.height)
            sv.setContentOffset(CGPoint(x: sv.contentOffset.x, y: maxOffset), animated: true)
            return true
        }

        func handleReveal(_ req: ExpandedRevealRequest, probeView: UIView) {
            guard req.epoch != appliedRevealEpoch else { return }
            appliedRevealEpoch = req.epoch
            guard let sv = scrollView else { return }
            // Wait one runloop turn so `UIScrollView.contentSize` reflects the newly expanded block height.
            DispatchQueue.main.async { [weak sv, weak probeView] in
                guard let sv else { return }
                sv.layoutIfNeeded()
                let frameInSV = probeView?.window.map { $0.convert(req.globalFrame, to: sv) } ?? sv.convert(req.globalFrame, from: nil)
                let visibleTop = sv.contentOffset.y + sv.adjustedContentInset.top
                let visibleBottom = sv.contentOffset.y + sv.bounds.height - sv.adjustedContentInset.bottom
                let viewportHeight = max(1, visibleBottom - visibleTop)
                let currentlyVisible = visibleBottom - frameInSV.minY
                let desiredReveal = min(frameInSV.height + 12, min(220, viewportHeight * 0.55))
                guard currentlyVisible < desiredReveal else { return }
                let needed = desiredReveal - currentlyVisible
                let maxKeepHeaderVisible = max(0, (frameInSV.minY - 16) - visibleTop)
                let maxScrollable = max(0, sv.contentSize.height + sv.adjustedContentInset.bottom - sv.bounds.height - sv.contentOffset.y)
                let nudge = min(needed, min(maxKeepHeaderVisible, maxScrollable))
                guard nudge > 8 else { return }
                sv.setContentOffset(CGPoint(x: sv.contentOffset.x, y: sv.contentOffset.y + nudge), animated: true)
            }
        }
    }
}

/// Coalesces rapid in-place streaming revisions (`~30 Hz`) while delivering structural
/// arrivals, initial loads, anchors, and turn completions immediately (`0 ms`).
@MainActor
@Observable
private final class ThrottledTranscriptBox {
    private(set) var displayed: TranscriptState?
    @ObservationIgnored private var pendingState: TranscriptState?
    @ObservationIgnored private var flushTask: Task<Void, Never>?
    @ObservationIgnored private var lastFlushTime: CFTimeInterval = 0
    @ObservationIgnored private var lastPendingCount: Int = -1
    @ObservationIgnored private var deferWhileScrolling = false
    private static let minInterval: CFTimeInterval = 0.032

    /// Returns `displayed` without reading `fallback()` (`slice.transcript`) during steady-state
    /// rendering so `ThreadView` only wakes at the throttled cadence (and `0` times mid-scroll),
    /// while pulling `fallback()` synchronously on initial mount or when `pendingCount` changes
    /// (`0`-frame user prompt handoff).
    func effectiveForRender(pendingCount: Int, fallback: () -> TranscriptState) -> TranscriptState {
        if displayed == nil || pendingCount != lastPendingCount {
            lastPendingCount = pendingCount
            return fallback()
        }
        return displayed!
    }

    func setDeferWhileScrolling(_ shouldDefer: Bool) {
        guard deferWhileScrolling != shouldDefer else { return }
        deferWhileScrolling = shouldDefer
        if !shouldDefer, let next = pendingState {
            flushTask?.cancel()
            flushTask = nil
            pendingState = nil
            lastFlushTime = CACurrentMediaTime()
            displayed = next
        }
    }

    func sync(_ incoming: TranscriptState, running: Bool, immediate: Bool = false) {
        guard let current = displayed else {
            displayed = incoming
            // Leave `lastFlushTime = 0` on initial seed so the very first in-place update
            // flushes on the leading edge in 0 ms, coalescing only rapid back-to-back bursts.
            lastFlushTime = 0
            return
        }
        guard incoming.revision != current.revision else { return }

        // While the user is actively dragging/decelerating away from the bottom, buffer background
        // arrivals so the 100–300-row `VStack` never invalidates mid-flick. User-initiated prepends
        // (`before` / `hidesEarlier` / `loaded`) still apply immediately for `autoLoadEarlier`.
        let userPrependOrLoad = immediate
            || incoming.loaded != current.loaded
            || incoming.loading != current.loading
            || incoming.error != current.error
            || incoming.before != current.before
            || incoming.hidesEarlier != current.hidesEarlier

        if deferWhileScrolling, !userPrependOrLoad {
            flushTask?.cancel()
            flushTask = nil
            pendingState = incoming
            return
        }

        let structuralChange = userPrependOrLoad
            || !running
            || incoming.shown.count != current.shown.count
            || incoming.shown.first?.id != current.shown.first?.id
            || incoming.shown.last?.id != current.shown.last?.id

        let now = CACurrentMediaTime()
        if structuralChange || (now - lastFlushTime) >= Self.minInterval {
            flushTask?.cancel()
            flushTask = nil
            pendingState = nil
            lastFlushTime = now
            displayed = incoming
            return
        }

        pendingState = incoming
        guard flushTask == nil else { return }
        let waitSeconds = max(0.010, Self.minInterval - (now - lastFlushTime))
        flushTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(Int((waitSeconds * 1000).rounded(.up))))
            guard let self, !Task.isCancelled else { return }
            self.flushTask = nil
            guard !self.deferWhileScrolling else { return }
            if let next = self.pendingState {
                self.pendingState = nil
                self.lastFlushTime = CACurrentMediaTime()
                self.displayed = next
            }
        }
    }

    func reset(to incoming: TranscriptState) {
        cancelPending()
        deferWhileScrolling = false
        displayed = incoming
        lastFlushTime = 0
    }

    func cancelPending() {
        flushTask?.cancel()
        flushTask = nil
        pendingState = nil
    }
}

private struct TranscriptThrottleBridge: View {
    let slice: ObservedThreadSlice
    let key: ThreadKey
    let running: Bool
    let pendingCount: Int
    let box: ThrottledTranscriptBox

    var body: some View {
        let live = slice.transcript
        Color.clear
            .frame(width: 0, height: 0)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
            .onAppear { box.sync(live, running: running, immediate: true) }
            .onChange(of: key) { _, _ in box.reset(to: slice.transcript) }
            .onChange(of: live.revision) { _, _ in box.sync(slice.transcript, running: running) }
            .onChange(of: pendingCount) { _, _ in
                // Flush immediately whenever `pending` changes so a sent user prompt hands off
                // seamlessly from `PendingSend` to its echoed `Item` with zero frame gap or delay.
                box.sync(slice.transcript, running: running, immediate: true)
            }
            .onChange(of: running) { _, nowRunning in
                if !nowRunning { box.sync(storeTranscript, running: false, immediate: true) }
            }
    }

    private var storeTranscript: TranscriptState { slice.transcript }
}

private struct TailArrivalSignature: Equatable {
    let lastEntryID: String?
    let entryCount: Int
    let working: Bool
    let steeringCount: Int
    let pendingCount: Int
}

/// Tracks which transcript rows existed on initial load or `"Load earlier"` prepends
/// vs genuinely new live tail items that should glide in smoothly.
@MainActor
private final class LiveArrivalTracker {
    private var seededLoaded = false
    private var previousEarlier: EntryFrameRegistry.Earlier?
    private var hadWorkingCard = false
    private var seenIDs: Set<String> = []
    private var liveInsertedIDs: Set<String> = []
    private var animatedPendingIDs: Set<String> = []

    func sync(
        entries: ArraySlice<TranscriptEntry>,
        loaded: Bool,
        earlier: EntryFrameRegistry.Earlier,
        working: Bool,
        steeringIDs: [String],
        pendingIDs: [String]
    ) {
        let prepended = previousEarlier.map { earlier.prepends(after: $0) } ?? false
        previousEarlier = earlier
        let replacedWorkingWithWork: Bool = {
            guard hadWorkingCard, !working, case .work? = entries.last else { return false }
            return true
        }()
        hadWorkingCard = working

        let entryIDs: [String] = entries.map(\.id)
        var currentIDs = entryIDs
        if working { currentIDs.append("__working__") }
        for id in steeringIDs { currentIDs.append(id) }
        for id in pendingIDs { currentIDs.append(id) }

        // Initial appearance, initial history load, or prepending older history:
        // record IDs without entrance animation so opening or paging back never bounces.
        if seenIDs.isEmpty || (!seededLoaded && loaded) || prepended {
            if loaded { seededLoaded = true }
            seenIDs.formUnion(currentIDs)
            return
        }

        // Track optimistic `PendingSend` / `steering` user prompts so they glide in immediately on Send (`t = 0`),
        // and when the host echoes the matching `Item(id: request)` into `entries`, do NOT animate it a second time!
        for id in pendingIDs + steeringIDs {
            if seenIDs.insert(id).inserted {
                liveInsertedIDs.insert(id)
                animatedPendingIDs.insert(id)
            }
        }
        let activePendingSet = Set(pendingIDs + steeringIDs)
        for id in entryIDs where animatedPendingIDs.contains(id) && !activePendingSet.contains(id) {
            // The optimistic send already animated into view; swap in the echoed transcript row seamlessly!
            liveInsertedIDs.remove(id)
        }

        // Only mark items near the tail (`suffix(6)`) as live-inserted so window shifts never animate old history.
        // If a new `.work` block directly took the place of the initial `"Thinking"` pill, swap it in seamlessly in place!
        let tailCandidates = Set(currentIDs.suffix(6))
        for id in currentIDs where seenIDs.insert(id).inserted {
            if replacedWorkingWithWork, id == entries.last?.id {
                continue
            }
            if tailCandidates.contains(id) {
                liveInsertedIDs.insert(id)
            }
        }
    }

    func shouldAnimate(_ id: String) -> Bool {
        liveInsertedIDs.contains(id)
    }
}

private struct LiveArrivalModifier: ViewModifier {
    @State private var revealed: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(active: Bool) {
        _revealed = State(initialValue: !active)
    }

    func body(content: Content) -> some View {
        // Constant structural view identity (never switching `_ConditionalContent` branches)
        // so rows never flash when mounting or transitioning from optimistic PendingSend to echoed Item.
        let hidden = !revealed && !reduceMotion
        content
            .opacity(hidden ? 0 : 1)
            .offset(y: hidden ? 12 : 0)
            .onAppear {
                guard !revealed else { return }
                withAnimation(.spring(duration: 0.32, bounce: 0)) {
                    revealed = true
                }
            }
    }
}

/// Isolated `Equatable` transcript content stack so typing in the composer or activity on
/// unrelated background threads on the same host skips re-evaluating all 100 entries in O(1).
private struct TranscriptEntriesStack: View, Equatable {
    let model: AppModel
    let key: ThreadKey
    let transcriptRenderRevision: Int
    let hidesEarlier: Bool
    let before: Int?
    let loading: Bool
    let loaded: Bool
    let itemsEmpty: Bool
    let transcriptError: String?
    let hostOnline: Bool
    let threadStatus: ThreadStatus
    let threadIsRunning: Bool
    let threadCwd: String?
    let entries: [TranscriptEntry]
    let byId: [String: Item]
    let summaries: Set<String>
    let conclusions: Set<String>
    let turnTotals: [String: TurnTotals]
    let pendingRequestIDs: Set<String>
    let fromTitles: [String: String]
    let working: Bool
    let steering: [QueuedMessage]
    let sendingNow: [PendingSend]
    let outboxed: [PendingSend]
    let readingSize: Double
    let nowMinute: Date
    let findCurrent: String?
    let findAnswered: String?
    let arrivals: LiveArrivalTracker
    let rowRegistry: EntryFrameRegistry
    let workMemo: WorkSummaryMemo
    let references: ReferenceContext
    let pendingWaiting: (PendingSend) -> Bool
    let connectionOpen: Bool
    let canQueueSends: Bool
    let draftBusy: Bool
    let composerSubmissions: [String: RequestSubmission]
    let hasCurrentSnapshot: Bool
    let onRestoreDraft: (String, [Attachment]) -> Void

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.key == rhs.key
            && lhs.transcriptRenderRevision == rhs.transcriptRenderRevision
            && lhs.entries.count == rhs.entries.count
            && lhs.entries.first?.id == rhs.entries.first?.id
            && lhs.entries.last?.id == rhs.entries.last?.id
            && lhs.byId.count == rhs.byId.count
            && lhs.turnTotals.count == rhs.turnTotals.count
            && lhs.summaries.count == rhs.summaries.count
            && lhs.hidesEarlier == rhs.hidesEarlier
            && lhs.before == rhs.before
            && lhs.loading == rhs.loading
            && lhs.loaded == rhs.loaded
            && lhs.itemsEmpty == rhs.itemsEmpty
            && lhs.transcriptError == rhs.transcriptError
            && lhs.hostOnline == rhs.hostOnline
            && lhs.threadStatus == rhs.threadStatus
            && lhs.threadIsRunning == rhs.threadIsRunning
            && lhs.threadCwd == rhs.threadCwd
            && lhs.pendingRequestIDs == rhs.pendingRequestIDs
            && lhs.fromTitles == rhs.fromTitles
            && lhs.working == rhs.working
            && lhs.steering == rhs.steering
            && lhs.sendingNow == rhs.sendingNow
            && lhs.outboxed == rhs.outboxed
            && lhs.readingSize == rhs.readingSize
            && lhs.nowMinute == rhs.nowMinute
            && lhs.findCurrent == rhs.findCurrent
            && lhs.findAnswered == rhs.findAnswered
            && lhs.connectionOpen == rhs.connectionOpen
            && lhs.canQueueSends == rhs.canQueueSends
            && lhs.draftBusy == rhs.draftBusy
            && lhs.composerSubmissions == rhs.composerSubmissions
            && lhs.hasCurrentSnapshot == rhs.hasCurrentSnapshot
    }

    private enum StreamRow: Identifiable {
        case entry(TranscriptEntry)
        case working
        case steering(QueuedMessage)
        case pendingSend(PendingSend)

        var id: String {
            switch self {
            case .entry(let entry): entry.id
            case .working: "__working__"
            case .steering(let msg): msg.id
            case .pendingSend(let send): send.id
            }
        }
    }

    private var unifiedStreamRows: [StreamRow] {
        var rows: [StreamRow] = []
        rows.reserveCapacity(entries.count + steering.count + sendingNow.count + outboxed.count + 1)
        for entry in entries {
            // Skip a server-echoed pending request while `sendingNow`/`outboxed` still holds it under
            // the exact same `id == send.request`: keeping one unified `ForEach` element with stable `id`
            // ensures the row never unmounts or flashes when the server confirms the prompt!
            if case .item(let item) = entry, pendingRequestIDs.contains(item.id) {
                continue
            }
            rows.append(.entry(entry))
        }
        if working {
            rows.append(.working)
        }
        for message in steering {
            rows.append(.steering(message))
        }
        for send in sendingNow {
            rows.append(.pendingSend(send))
        }
        for send in outboxed {
            rows.append(.pendingSend(send))
        }
        return rows
    }

    var body: some View {
        let store = model.store
        let streamRows = unifiedStreamRows
        let tailActiveWorkID: String? = {
            guard threadStatus == .running, pendingRequestIDs.isEmpty,
                  steering.isEmpty, sendingNow.isEmpty, outboxed.isEmpty,
                  case .work(let id, _, _)? = entries.last
            else { return nil }
            return id
        }()
        VStack(alignment: .leading, spacing: 0) {
            // Not LazyVStack: on a long, busy thread its layout never settles once the user scrolls up, and the app hangs.
            VStack(alignment: .leading, spacing: Theme.Metrics.entryGap) {
            if hidesEarlier || before != nil {
                let fetching = loading && !hidesEarlier
                Button {
                    if hidesEarlier { store.revealEarlier(key) } else { store.loadEarlier(key) }
                } label: {
                    HStack(spacing: 6) {
                        if fetching { ProgressView().controlSize(.mini) }
                        Text(fetching ? "Loading earlier…" : "Load earlier")
                    }
                    .font(.footnote)
                    .foregroundStyle(Theme.Palette.muted)
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.plain)
                .disabled(fetching)
                .accessibilityIdentifier("load-earlier")
            }
            if !loaded, itemsEmpty, loading {
                Text("Loading messages…").foregroundStyle(.secondary).frame(maxWidth: .infinity)
            }
            if transcriptError != nil {
                Button(loaded ? "Refresh messages" : "Retry loading messages") { store.resync(host: key.host) }
                    .font(.footnote)
                    .disabled(!hostOnline)
                    .accessibilityIdentifier("retry-messages")
            }
            ForEach(streamRows) { row in
                let rowID = row.id
                let isLiveArrival = arrivals.shouldAnimate(rowID)
                Group {
                    switch row {
                    case .entry(let entry):
                        Group {
                            switch entry {
                            case .item(let item):
                                VStack(alignment: .leading, spacing: 6) {
                                    Group {
                                        if item.kind == .approval || item.kind == .question {
                                            MessageView(
                                                item: item, hostId: key.host, store: store, fromTitle: item.from.flatMap { fromTitles[$0] },
                                                concludes: conclusions.contains(item.id),
                                                onOpenThread: { model.open(host: key.host, thread: $0) })
                                                .environment(\.inlineTextSelectable, true)
                                        } else {
                                            MessageView(
                                                item: item, hostId: key.host, store: store, fromTitle: item.from.flatMap { fromTitles[$0] },
                                                concludes: conclusions.contains(item.id),
                                                onOpenThread: { model.open(host: key.host, thread: $0) })
                                                .equatable()
                                        }
                                    }
                                    .disabled(item.isPendingRequest && !loaded && !hostOnline)
                                    // Turn metrics and relative arrival age ("just now", "1h ago") under completed output messages.
                                    let arrivedAt: Date? = (item.kind == .assistant && item.state == .complete)
                                        ? (ISODate.parse(item.doneAt) ?? item.date)
                                        : nil
                                    if turnTotals[entry.id] != nil || arrivedAt != nil {
                                        TurnFooter(totals: turnTotals[entry.id], arrivedAt: arrivedAt, now: nowMinute)
                                    }
                                }
                            case .work(let id, let itemIDs, let running):
                                let isDisabled = itemIDs.contains(where: summaries.contains)
                                let isOpen = !isDisabled && WorkExpansion.shared.isOpen(key, "work-\(id)")
                                let isLiveWork = (running && threadIsRunning) || (id == tailActiveWorkID)
                                let resolved = workMemo.resolve(
                                    workID: id,
                                    itemIDs: itemIDs,
                                    byId: byId,
                                    live: isLiveWork)
                                WorkEntryRow(
                                    model: model,
                                    key: key,
                                    id: id,
                                    summary: resolved.summary,
                                    artifacts: resolved.artifacts,
                                    itemsRevision: resolved.itemsRevision,
                                    itemCount: itemIDs.count,
                                    loadItems: { itemIDs.compactMap { byId[$0] } },
                                    live: isLiveWork,
                                    disabled: isDisabled,
                                    isOpen: isOpen,
                                    cwd: threadCwd)
                                    .equatable()
                            }
                        }
                        .background(EntryFrameProbe(entryID: entry.id, registry: rowRegistry))
                        // The message found: a bar in the margin beside it, and its words marked.
                        .overlay(alignment: .leading) {
                            if findCurrent == entry.id {
                                Capsule().fill(Theme.Palette.warning).frame(width: 3).offset(x: -10)
                                    .accessibilityIdentifier("find-match")
                            }
                        }
                        .environment(\.findQuery, findCurrent == entry.id ? findAnswered : nil)
                    case .working:
                        WorkLine(summary: WorkSummary(items: []), live: true)
                            .accessibilityIdentifier("working")
                    case .steering(let message):
                        UserBubble(
                            text: message.prompt,
                            note: message.isSending ? "Sending…" : "Joining turn",
                            attachments: message.attachments ?? []
                        )
                        .padding(.top, Theme.Metrics.turnGap)
                        .accessibilityHint("Joins this turn")
                        .accessibilityIdentifier("steering-\(message.id)")
                    case .pendingSend(let send):
                        pendingSendRow(send)
                    }
                }
                .id(rowID)
                .modifier(LiveArrivalModifier(active: isLiveArrival))
            }
            if threadStatus == .failed || threadStatus == .disconnected {
                StoppedBanner(disconnected: threadStatus == .disconnected)
            }
            }
            .scrollTargetLayout()
            .font(ReadingSize.font(readingSize))
            .padding(.horizontal, Theme.Metrics.reading)
            .padding(.top, 10)
            .padding(.bottom, 6)
            // Put `"bottom"` flush with the bottom of the scroll content (outside `.padding(.bottom)`)
            // so `proxy.scrollTo("bottom", anchor: .bottom)` lands at the exact `0 pt` bottom.
            Color.clear.frame(height: 1).id("bottom")
        }
    }

    @ViewBuilder
    private func pendingSendRow(_ send: PendingSend) -> some View {
        let store = model.store
        VStack(alignment: .trailing, spacing: 4) {
            let waiting = pendingWaiting(send)
            let away = waiting && (!hostOnline || !connectionOpen)
            UserBubble(
                text: send.item.text,
                note: send.error != nil
                    ? nil
                    : away ? "Queued — sends when connected"
                    : waiting ? nil
                    : send.delivery == .afterTurn ? "Queuing after this turn…" : "Sending…",
                attachments: send.item.attachments ?? []
            )
            .padding(.top, Theme.Metrics.turnGap)
            .help(waiting ? "Waiting to send" : "")
            .accessibilityIdentifier("pending-\(send.id)")
            if let reason = send.error {
                Text(reason)
                    .font(.caption)
                    .foregroundStyle(Theme.Palette.muted)
                    .multilineTextAlignment(.trailing)
                    .lineLimit(3)
                    .padding(.leading, 56)
                    .accessibilityIdentifier("send-failure-\(send.id)")
                HStack(spacing: 14) {
                    Text("Not sent").fontWeight(.semibold).foregroundStyle(Theme.Palette.error)
                    Button("Retry") { store.retry(key, id: send.id) }
                        .disabled(send.command == nil && !(hostOnline || canQueueSends))
                        .accessibilityIdentifier("retry-send")
                    if send.command == nil {
                        Button("Restore") {
                            onRestoreDraft(send.item.text, send.item.attachments ?? [])
                            store.discardPending(key, id: send.id)
                        }
                        .disabled(draftBusy)
                        .accessibilityIdentifier("restore-send")
                    }
                    Button("Delete") { store.discardPending(key, id: send.id) }
                        .accessibilityIdentifier("delete-send")
                }
                .font(.footnote)
                .tint(Theme.Palette.accent)
            }
        }
    }
}

/// When the thread's plans are listed again.
private struct PlanWatch: Equatable {
    let online: Bool
    let running: Bool
}

/// What a search of the thread answers: the text typed, over the messages loaded.
private struct FindRequest: Equatable {
    let query: String?
    let entries: Int
}

/// One of the message box's round controls: a small disc in a target a finger can hit.
struct ComposerCircle<Content: View>: View {
    let fill: Color
    @ViewBuilder let content: Content

    var body: some View {
        content
            .frame(width: 30, height: 30)
            .background(fill, in: Circle())
            .frame(width: 36, height: 40)
            .contentShape(Rectangle())
    }
}

/// The user's message, and under it when it was sent or what it waits for.
struct UserBubble: View {
    let text: String
    var note: String?
    var attachments: [Attachment] = []

    var body: some View {
        VStack(alignment: .trailing, spacing: attachments.isEmpty ? 4 : 6) {
            if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || attachments.isEmpty {
                MarkdownView(text: text, fills: false)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
                    .background(Theme.Palette.userBubble, in: Theme.bubble)
            }
            MessageAttachmentsView(attachments: attachments, text: text)
            if let note {
                Text(note).font(.caption.monospacedDigit()).foregroundStyle(Theme.Palette.subtle)
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 56)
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
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(Theme.Palette.userBubble, in: Theme.bubble)
        .contentShape(Rectangle())
        .onTapGesture { expanded.toggle() }
        .accessibilityAddTraits(.isButton)
        .accessibilityHint(expanded ? "Shortens the question" : "Shows the whole question")
        .frame(maxWidth: .infinity, alignment: .trailing)
        .padding(.leading, 56)
    }
}

struct MessageView: View, Equatable {
    let item: Item
    let hostId: String
    let store: ThreadStore
    let fromTitle: String?
    /// It ends a run of work: a hairline parts them.
    var concludes = false
    let onOpenThread: (String) -> Void

    nonisolated static func == (lhs: MessageView, rhs: MessageView) -> Bool {
        lhs.item == rhs.item
            && lhs.hostId == rhs.hostId
            && lhs.fromTitle == rhs.fromTitle
            && lhs.concludes == rhs.concludes
    }

    private var sent: String? { item.kind == .user ? item.date.map { Theme.sentTime($0) } : nil }

    var body: some View {
        switch item.kind {
        case .user, .peer, .assistant:
            VStack(alignment: .leading, spacing: 4) {
                if let from = item.from, item.kind == .assistant || item.answers != nil {
                    Button {
                        onOpenThread(from)
                    } label: {
                        Text("From \(fromTitle ?? "unavailable thread")").font(.caption).foregroundStyle(.secondary)
                    }
                    .disabled(fromTitle == nil)
                }
                if item.kind == .assistant {
                    if concludes {
                        Rectangle().fill(Theme.Palette.border).frame(height: 1).padding(.bottom, 10)
                    }
                    StreamingMarkdownView(
                        text: item.text,
                        isStreaming: item.state == .running || item.state == .pending
                    )
                        // A long press is the message's menu; a code block keeps its own selection.
                        .textSelection(.disabled)
                        .contentShape(Rectangle())
                        .modifier(MessageQuoteMenu(text: item.text, source: "Assistant", id: item.id))
                        .accessibilityIdentifier("assistant-\(item.id)")
                    MessageAttachmentsView(attachments: item.attachments ?? [], text: item.text, received: true)
                } else if let answers = item.answers {
                    AnswerBubble(answers: answers)
                        .accessibilityIdentifier("answer-\(item.id)")
                } else if item.from != nil {
                    PeerMessageCard(item: item, fromTitle: fromTitle, onOpenThread: onOpenThread)
                        .equatable()
                        .textSelection(.disabled)
                        .modifier(MessageQuoteMenu(text: item.text, source: fromTitle ?? "Another thread", id: item.id))
                } else if let page = item.message?.pageReply {
                    Text("From \(page.fileName)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    UserBubble(text: page.text, note: sent, attachments: item.attachments ?? [])
                        .textSelection(.disabled)
                        .modifier(MessageQuoteMenu(text: page.text, source: "Your message", id: item.id))
                } else {
                    UserBubble(text: item.text, note: sent, attachments: item.attachments ?? [])
                        .textSelection(.disabled)
                        .modifier(MessageQuoteMenu(text: item.text, source: "Your message", id: item.id))
                }
            }
            .environment(\.pictureStreaming, item.state == .running)
            .padding(.top, item.kind == .user ? Theme.Metrics.turnGap : 0)
        case .question:
            QuestionCard(item: item, hostId: hostId, store: store)
        case .approval:
            ApprovalCard(item: item, hostId: hostId, store: store)
        case .error:
            NoticeCard(item: item)
        case .compaction:
            Text("Context compacted").font(.caption).foregroundStyle(.secondary)
        case .system where !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty:
            NoticeCard(item: item)
        case .reasoning:
            StandaloneReasoningBlock(item: item)
        case .system, .tool:
            Text(item.text).font(.caption).foregroundStyle(.secondary)
        }
    }
}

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

/// The thread's title, and under it its mark, warp and computer as one quiet
/// line. The line says the state in words only when it is not the usual one.
struct ThreadTitle: View {
    let thread: RiverPilotThread
    let project: String?
    var family: ThreadFamilyQuery?
    @State private var childWork: ChildWork?
    var snapshot: Snapshot?
    var silentAt: Date?
    var online = true
    var connection: String?
    var computer: String?
    var syncLabel: String?
    /// The computer is away and what shows is the transcript kept on the phone.
    var offlineCached = false
    /// That transcript is the copy another computer keeps, which may be behind.
    var hubCopy = false

    @MainActor
    static func syncLabel(
        store: ThreadStore,
        host: HostState?,
        key: ThreadKey,
        transcript: TranscriptState? = nil,
        isTranscriptLoading: Bool? = nil
    ) -> String? {
        if let host, host.error != nil { return "Sync error" }
        if host?.online != true { return nil }
        let resolvedTranscript = transcript ?? store.transcript(key)
        if resolvedTranscript.error != nil { return "Sync error" }
        if !store.isSynced(host: key.host) || host?.snapshot == nil { return "Resyncing…" }
        let loading = isTranscriptLoading ?? store.isTranscriptLoading(key)
        let transcriptCurrent = !loading
            && (resolvedTranscript.loaded || host?.owns(key.thread) != true)
            && (host.map { resolvedTranscript.generation >= $0.syncGeneration } ?? true)
        // Only display "Syncing…" when an uncached/empty thread is waiting for its initial messages,
        // avoiding a 60ms "Syncing…" flash and title-bar width shift when opening warm cached threads.
        if !transcriptCurrent, resolvedTranscript.items.isEmpty { return "Syncing…" }
        return nil
    }

    var body: some View {
        AtDeadline(date: silentAt) { silent in
            title(ThreadIndicators(thread: thread, row: nil, snapshot: snapshot, silent: silent, connection: connection, children: childWork))
        }
        .task(id: family) {
            guard let family else { childWork = nil; return }
            let work = await Task.detached { family.resolve() }.value
            if !Task.isCancelled { childWork = work }
        }
    }

    private func title(_ status: ThreadIndicators) -> some View {
        let place = [project, computer].compactMap { $0 }
        let said = syncLabel ?? status.label
        return VStack(alignment: .leading, spacing: 1) {
            HStack(spacing: 4) {
                Text(thread.title.isEmpty ? "Untitled" : thread.title)
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(1)
                ThreadFlags(thread: thread)
                if status.requests > 0 { NeedsBadge(count: status.requests) }
            }
            HStack(spacing: 4) {
                StatusMark(mark: status.mark, spins: true, inHeader: true)
                    .scaleEffect(0.75)
                    .frame(width: 12, height: 12)
                if let computer {
                    HostGlyph.thread(computer, online: online, syncing: syncLabel != nil)
                }
                Text(offlineCached ? "\(computer ?? "Computer") offline · \(hubCopy ? "synced copy, may be behind" : "cached")" : ([said] + place).joined(separator: " · "))
                    .font(.caption)
                    .foregroundStyle(Theme.Palette.muted)
                    .lineLimit(1)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            ([status.accessibilityLabel, offlineCached ? (hubCopy ? "Offline, showing another computer's copy, which may be behind" : "Offline, showing the saved copy") : syncLabel].compactMap { $0 } + place)
                .joined(separator: ", "))
    }
}

/// A run of work as one quiet card: what it did and how long it took. While
/// it runs, its newest step shows in place, with how long so far.
struct WorkLine: View {
    let summary: WorkSummary
    let live: Bool
    var expanded = false
    var standalone = true

    var body: some View {
        if live {
            let stepKey = "\(summary.current?.verb ?? "Thinking")|\(summary.current?.object ?? "")"
            TimelineView(.periodic(from: .now, by: 1)) { context in
                VStack(alignment: .leading, spacing: 3) {
                    line {
                        HStack(spacing: 6) {
                            Text(summary.current?.verb ?? "Thinking").fontWeight(.semibold).foregroundStyle(.primary).layoutPriority(1)
                            if let object = summary.current?.object, !object.isEmpty {
                                Text(object).font(Theme.Typeface.codeSmall).foregroundStyle(Theme.Palette.muted)
                            }
                        }
                        .id(stepKey)
                        .transition(.opacity.combined(with: .offset(y: 2)))
                    }
                    // Always render the second subtitle line while `live` ("Starting…" before `started` arrives)
                    // so transitioning from `StreamRow.working` to the turn's first `.work` block causes a `0 pt` height change.
                    Text(Self.liveLabel(summary: summary, now: context.date))
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(Theme.Palette.muted)
                        .contentTransition(.numericText())
                        .padding(.leading, 15)
                }
                .animation(.snappy(duration: 0.2, extraBounce: 0), value: stepKey)
                .workLineFrame(standalone: standalone)
            }
        } else {
            line { Text(summary.label()).foregroundStyle(Theme.Palette.muted) }
                .workLineFrame(standalone: standalone)
        }
    }

    private static func liveLabel(summary: WorkSummary, now: Date) -> String {
        let lead: String
        if let started = summary.started {
            let total = max(1, Int(now.timeIntervalSince(started).rounded()))
            let hours = total / 3600
            let mins = (total % 3600) / 60
            let secs = total % 60
            let clock: String
            if hours > 0 {
                clock = "\(hours)h \(String(format: "%02d", mins))m \(String(format: "%02d", secs))s"
            } else if mins > 0 {
                clock = "\(mins)m \(String(format: "%02d", secs))s"
            } else {
                clock = "\(secs)s"
            }
            lead = "\(clock) so far"
        } else {
            lead = "Starting…"
        }
        return ([lead] + summary.parts).joined(separator: " · ")
    }

    private func line(@ViewBuilder _ text: () -> some View) -> some View {
        HStack(spacing: 8) {
            LivePulseDot(active: live).frame(width: 7, height: 7)
            text()
            Spacer(minLength: 0)
            // Thinking has no details to open yet.
            if !live || summary.started != nil {
                Image(systemName: "chevron.right")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(Theme.Palette.muted)
                    .rotationEffect(.degrees(expanded ? 90 : 0))
            }
        }
        .font(.footnote.weight(.medium).monospacedDigit())
        .lineLimit(1)
    }
}

private extension View {
    @ViewBuilder
    func workLineFrame(standalone: Bool) -> some View {
        let base = padding(.horizontal, 12)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity, minHeight: 38, alignment: .leading)
            .contentShape(Rectangle())
        if standalone {
            let shape = Theme.shape(Theme.Radius.control)
            base
                .background(Theme.Palette.panel, in: shape)
                .overlay(shape.stroke(Theme.Palette.border.opacity(0.7), lineWidth: 0.5))
        } else {
            base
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


/// Tells its page when it starts to leave the screen, before the transition
/// runs: SwiftUI's `onDisappear` comes only after it.
struct LeavingPage: UIViewControllerRepresentable {
    let leaving: () -> Void

    func makeUIViewController(context: Context) -> Watcher { Watcher() }
    func updateUIViewController(_ watcher: Watcher, context: Context) { watcher.leaving = leaving }

    final class Watcher: UIViewController {
        var leaving: (() -> Void)?

        override func viewWillDisappear(_ animated: Bool) {
            super.viewWillDisappear(animated)
            leaving?()
            view.window?.endEditing(true)
        }
    }
}
