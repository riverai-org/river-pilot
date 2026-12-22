import PhotosUI
import RiverPilotKit
import SwiftUI
import UniformTypeIdentifiers

/// Persistent state for a `Route.newThread` draft chat window, held on `AppModel` by `draftID`
/// so folding/unfolding Duo or switching tabs in two-pane mode preserves the typed prompt,
/// attachments, folder/model/worktree choices, and in-flight/retry state.
@MainActor
@Observable
final class NewThreadDraftState {
    let draftID: UUID
    let session: ComposerSession
    var attacher = ComposerAttacher()
    var chosenHost: String?
    var chosenWarp: Warp?
    var chosenFolder: String?
    var chosenModel: ModelSettings?
    var newWorktree = false
    var branch = ""
    var starting = false
    var startingAt: Date?
    @ObservationIgnored var startingTask: Task<Void, Never>?
    var submittedText: String?
    var submittedAttachments: [Attachment] = []
    var stoppedWaiting = false
    var failure: String?
    var attempt: NewThreadAttempt?

    init(draftID: UUID, session: ComposerSession, warp: Warp?, host: String?) {
        self.draftID = draftID
        self.session = session
        self.chosenWarp = warp
        self.chosenHost = host
    }

    /// Switches target computer, restoring any failed or stopped `submittedText` back into an
    /// editable draft while clearing host-specific attachments and invalidating uploads.
    func switchHost(to id: String) {
        startingTask?.cancel()
        startingTask = nil
        if let pendingPrompt = submittedText {
            if session.draft.trimmedText.isEmpty {
                session.draft.replaceText(pendingPrompt)
            }
            submittedText = nil
            submittedAttachments = []
        }
        chosenHost = id
        chosenWarp = nil
        chosenFolder = nil
        chosenModel = nil
        session.clearAttachmentsPreservingText()
        attacher = ComposerAttacher()
        starting = false
        stoppedWaiting = false
        attempt = nil
        failure = nil
    }
}

/// An immediate, non-blocking New Thread chat window opened by the global `+` button
/// (global thread) or by a warp header's `+` button (scoped to that warp and computer).
/// Uses the exact same chrome, `ThreadTitle`, `ThreadChips`-style top inset pills, and
/// `DictationBar` composer as `ThreadView`, resolves the computer's real default model,
/// never blocks navigation while starting, and promotes seamlessly in place into `ThreadView`.
struct NewMessageView: View {
    let model: AppModel
    let draftID: UUID
    @Bindable private var state: NewThreadDraftState
    @Environment(\.dismiss) private var dismiss
    @Environment(\.inSplitDetail) private var inSplitDetail
    @Environment(\.isTabActive) private var isTabActive

    @State private var voice = Dictation()
    @State private var clipboard = ClipboardImages()
    /// Each computer's resolved default model + effort from `store.models(host:)`.
    @State private var defaultModels: [String: ModelSettings] = [:]
    @State private var picking: Picking?
    /// Each computer's default workspace, as it last said (`list_dir` with no path).
    @State private var defaultFolders: [String: String] = [:]
    @FocusState private var composerFocused: Bool

    private enum Picking: String, Identifiable {
        case computer, folder, model
        var id: String { rawValue }
    }

    init(model: AppModel, draftID: UUID = UUID(), warp: Warp? = nil, host: String? = nil) {
        self.model = model
        self.draftID = draftID
        self.state = model.newThreadDraft(id: draftID, warp: warp, host: host)
    }

    private var session: ComposerSession { state.session }
    private var chosenHost: String? {
        get { state.chosenHost }
        nonmutating set { state.chosenHost = newValue }
    }
    private var chosenWarp: Warp? {
        get { state.chosenWarp }
        nonmutating set { state.chosenWarp = newValue }
    }
    private var chosenFolder: String? {
        get { state.chosenFolder }
        nonmutating set { state.chosenFolder = newValue }
    }
    private var chosenModel: ModelSettings? {
        get { state.chosenModel }
        nonmutating set { state.chosenModel = newValue }
    }
    private var newWorktree: Bool {
        get { state.newWorktree }
        nonmutating set { state.newWorktree = newValue }
    }
    private var starting: Bool {
        get { state.starting }
        nonmutating set { state.starting = newValue }
    }
    private var startingAt: Date? {
        get { state.startingAt }
        nonmutating set { state.startingAt = newValue }
    }
    private var submittedText: String? {
        get { state.submittedText }
        nonmutating set { state.submittedText = newValue }
    }
    private var submittedAttachments: [Attachment] {
        get { state.submittedAttachments }
        nonmutating set { state.submittedAttachments = newValue }
    }
    private var stoppedWaiting: Bool {
        get { state.stoppedWaiting }
        nonmutating set { state.stoppedWaiting = newValue }
    }
    private var failure: String? {
        get { state.failure }
        nonmutating set { state.failure = newValue }
    }
    private var attempt: NewThreadAttempt? {
        get { state.attempt }
        nonmutating set { state.attempt = newValue }
    }

    private var draftBinding: Binding<ComposerDraft> {
        Binding(get: { session.draft }, set: { session.draft = $0 })
    }

    private var activePromptText: String {
        submittedText ?? session.draft.trimmedText
    }

    private var attachments: [Attachment] {
        submittedText != nil
            ? submittedAttachments
            : Array(session.draft.attachments.prefix(NewThreadRequest.attachmentLimit))
    }

    private var activeWarp: Warp? {
        NewThreadAttempt.resolvedWarp(chosenWarp, in: host?.warps ?? [], attempt: attempt, text: activePromptText)
    }

    @MainActor
    static func resolvedTargetHost(
        attempt: NewThreadAttempt?, text: String, warp: String?, chosen: String?, model: AppModel
    ) -> HostState? {
        if let resolved = NewThreadAttempt.resolvedHost(
            attempt: attempt, text: text, warp: warp, chosen: chosen, model: model)
        {
            if chosen == nil, attempt == nil, model.isShowingAllComputers, !resolved.startsThreads,
               let liveHost = model.store.hosts.first(where: \.startsThreads)
            {
                return liveHost
            }
            return resolved
        }
        // Only fall back to another paired computer when unscoped ("All computers" with no explicit `chosen`);
        // if the user selected a specific computer (`!model.isShowingAllComputers` or `chosen != nil`) that is
        // offline without cached state, return `nil` rather than redirecting their prompt to another computer!
        guard chosen == nil, attempt == nil, model.isShowingAllComputers else { return nil }
        return model.store.hosts.first(where: \.startsThreads) ?? model.store.hosts.first
    }

    private var host: HostState? {
        Self.resolvedTargetHost(
            attempt: attempt, text: activePromptText, warp: chosenWarp?.id, chosen: chosenHost, model: model)
    }

    private var warps: [Warp] {
        guard let host else { return [] }
        return WarpArrangement(
            hostId: host.id, placement: .active,
            sections: ThreadGrouping.byWarp(hosts: model.store.hosts, orderingHost: host.id, placement: .active)
        ).warps
    }

    private var impliedFolder: String? {
        host.flatMap { RecentFolders.warpFolder(activeWarp?.id, threads: $0.snapshot?.threads ?? []) ?? defaultFolders[$0.id] }
    }

    private var resolvedFolderLabel: String {
        if let chosenFolder { return FolderLabel.short(chosenFolder) }
        if let warpFolder = host.flatMap({ RecentFolders.warpFolder(activeWarp?.id, threads: $0.snapshot?.threads ?? []) }) {
            return FolderLabel.short(warpFolder)
        }
        if activeWarp != nil { return "Warp folder" }
        if let defaultPath = host.flatMap({ defaultFolders[$0.id] }) {
            return FolderLabel.short(defaultPath)
        }
        return "~"
    }

    static func implicitFallbackCwd(chosenFolder: String?, warp: Warp?, defaultFolder: String?) -> String? {
        // Never send an implicit `fallbackCwd` for a warp-scoped thread (`warp != nil`):
        // leaving `cwd` nil lets the computer's `warpProject` resolve the warp's workspace
        // from its full database even during cold-start `SavedSidebar` sync (`snapshot.threads` empty).
        guard chosenFolder == nil, warp == nil else { return nil }
        return defaultFolder ?? "~"
    }

    /// Resolves the host's real default model + effort (`store.models(host:)`, falling back immediately
    /// to the warp's or host's most recent non-empty thread model before the RPC completes).
    private func resolvedDefaultModel(for host: HostState?) -> ModelSettings? {
        guard let host else { return nil }
        if let loaded = defaultModels[host.id], !loaded.model.isEmpty {
            return loaded
        }
        let threads = host.snapshot?.threads ?? []
        if let warpID = activeWarp?.id,
           let warpThread = threads.first(where: { $0.warp == warpID && !$0.model.isEmpty })
        {
            return ModelSettings(model: warpThread.model, effort: warpThread.effort ?? "", contextWindow: warpThread.chosenWindow)
        }
        if let recent = threads.first(where: { !$0.model.isEmpty }) {
            return ModelSettings(model: recent.model, effort: recent.effort ?? "", contextWindow: recent.chosenWindow)
        }
        return nil
    }

    var body: some View {
        watched
            .photosPicker(
                isPresented: $state.attacher.pickingPhotos,
                selection: $state.attacher.selectedPhotos,
                maxSelectionCount: max(1, NewThreadRequest.attachmentLimit - attachments.count),
                matching: .any(of: [.images, .videos])
            )
            .onChange(of: state.attacher.selectedPhotos) { _, picked in
                guard !picked.isEmpty, let host else { return }
                state.attacher.uploadPhotos(Array(picked.prefix(room)), host: host.id, store: model.store, session: session)
            }
            .fileImporter(isPresented: $state.attacher.pickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
                guard let host else { return }
                let left = room
                state.attacher.uploadFiles(result.map { Array($0.prefix(left)) }, host: host.id, store: model.store, session: session)
            }
            .onChange(of: session.draft.attachments.count) { _, count in
                if count > NewThreadRequest.attachmentLimit {
                    session.draft.attachments = Array(session.draft.attachments.prefix(NewThreadRequest.attachmentLimit))
                }
            }
    }

    private var watched: some View {
        let host = host
        return page(host: host)
            .environment(voice)
            .watching(clipboard)
            .environment(\.attachmentSource, host.map { AttachmentSource(store: model.store, host: $0.id, cwd: chosenFolder) })
            .background(
                LeavingPage {
                    composerFocused = false
                    voice.interrupt()
                }
            )
            .onAppear { if isTabActive { composerFocused = true } }
            .onChange(of: isTabActive) { _, active in
                if !active {
                    composerFocused = false
                    voice.interrupt()
                }
            }
            .task { await loadDefaults() }
            .task(id: host?.id) {
                if let hostId = host?.id { await loadModelDefault(for: hostId) }
            }
            .onChange(of: picking != nil || state.attacher.pickingFiles || state.attacher.pickingPhotos) { voice.interrupt() }
            .sheet(item: $picking) { which in
                switch which {
                case .computer:
                    NewThreadComputerSheet(model: model, selected: host?.id, defaultFolders: defaultFolders) { pick($0) }
                case .folder:
                    if let host {
                        NewThreadFolderSheet(
                            model: model, host: host, chosen: chosenFolder,
                            implied: impliedFolder
                        ) { chosenFolder = $0 }
                    }
                case .model:
                    if let host {
                        NewThreadModelSheet(
                            store: model.store,
                            host: host.id,
                            chosen: chosenModel ?? resolvedDefaultModel(for: host)
                        ) { chosenModel = $0 }
                    }
                }
            }
    }

    private func page(host: HostState?) -> some View {
        let queues = host.map { !$0.startsThreads && model.store.queuesNewThreads(host: $0.id) } ?? false
        let canStart = host?.startsThreads == true || queues
        let explicitTargetId = chosenHost ?? (!model.isShowingAllComputers && !ThreadGrouping.isAllHosts(model.orderingHost) ? model.orderingHost : nil)
        let hostName = host.flatMap { ThreadHostAvailability.cleanHostDisplayName($0.name) }
            ?? explicitTargetId.flatMap { id in ThreadHostAvailability.cleanHostDisplayName(model.pairing(for: id)?.hostName) }
            ?? "Computer"
        let headerTitle = activeWarp.map { "New in \($0.name)" } ?? "New thread"

        return VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: Theme.Metrics.entryGap) {
                    if let sent = submittedText {
                        UserBubble(text: sent, note: starting ? nil : failure != nil ? nil : "Queued", attachments: submittedAttachments)
                            .padding(.top, Theme.Metrics.turnGap)
                            .transition(.opacity.combined(with: .offset(y: 10)))

                        if starting {
                            HStack(spacing: 10) {
                                WorkLine(
                                    summary: WorkSummary(
                                        items: [
                                            Item(
                                                id: "starting",
                                                threadId: "draft",
                                                kind: .reasoning,
                                                text: "",
                                                state: .running,
                                                at: (startingAt ?? Date()).ISO8601Format())
                                        ],
                                        activeTurn: true),
                                    live: true
                                )
                                Button {
                                    stopWaiting()
                                } label: {
                                    Text("Stop waiting")
                                        .font(.caption.weight(.semibold))
                                        .foregroundStyle(Theme.Palette.muted)
                                        .padding(.horizontal, 12)
                                        .frame(height: 36)
                                        .background(Theme.Palette.panel, in: Capsule())
                                        .overlay(Capsule().strokeBorder(Theme.Palette.border, lineWidth: 1))
                                }
                                .buttonStyle(.plain)
                                .accessibilityIdentifier("new-thread-cancel")
                            }
                            .transition(.opacity)
                        } else if let failure {
                            VStack(alignment: .trailing, spacing: 6) {
                                Text(failure)
                                    .font(.caption)
                                    .foregroundStyle(stoppedWaiting ? Theme.Palette.muted : Theme.Palette.error)
                                    .multilineTextAlignment(.trailing)
                                    .accessibilityIdentifier("new-thread-error")
                                HStack(spacing: 14) {
                                    Button("Retry") {
                                        start(sent, existingAttachments: submittedAttachments)
                                    }
                                    .font(.footnote.weight(.semibold))
                                    Button(stoppedWaiting ? "Start another" : "Edit") {
                                        restoreSubmittedToDraft(clearAttempt: stoppedWaiting)
                                    }
                                    .font(.footnote)
                                    .foregroundStyle(Theme.Palette.muted)
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .trailing)
                        }
                    } else {
                        if queues {
                            note("\(hostName) is offline. Your message will start the thread when it reconnects.", Theme.Palette.muted)
                                .accessibilityIdentifier("new-thread-offline-note")
                        } else if !canStart {
                            note("\(hostName) cannot start threads right now.", Theme.Palette.muted)
                        }
                    }

                    if !model.store.queuedThreads.isEmpty {
                        QueuedThreadsList(model: model)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, Theme.Metrics.reading)
                .padding(.top, 10)
                .padding(.bottom, 16)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .fadesTowardHeadAndFoot()
            .noSystemTopScrollEdge()
            .scrollDismissesKeyboard(.interactively)
            // Place top setup chips in `.safeAreaInset(edge: .top)` just like `ThreadChips` in `ThreadView`
            // so they sit cleanly below the navigation bar and are never obscured by the top bar or fade.
            .safeAreaInset(edge: .top, spacing: 0) {
                VStack(alignment: .leading, spacing: 6) {
                    setupChips(host: host, hostName: hostName)
                    if newWorktree {
                        HStack(spacing: 8) {
                            Image(systemName: "arrow.triangle.branch")
                                .font(.caption)
                                .foregroundStyle(Theme.Palette.muted)
                            TextField("Branch name (optional)", text: $state.branch)
                                .font(.footnote)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                                .disabled(starting)
                                .accessibilityIdentifier("new-thread-branch")
                        }
                        .padding(.horizontal, 12)
                        .frame(minHeight: 34)
                        .background(Theme.Palette.panel, in: Capsule())
                        .overlay(Capsule().strokeBorder(Theme.Palette.border, lineWidth: 1))
                    }
                }
                .padding(.horizontal, Theme.Metrics.reading)
                .padding(.vertical, 4)
                .disabled(starting)
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if submittedText == nil {
                    composer(host: host, canStart: canStart, queues: queues)
                        .padding(.horizontal, 12)
                        .padding(.top, 6)
                        .padding(.bottom, 6)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.Palette.canvas)
        .toolbarBackground(.hidden, for: .navigationBar)
        .navigationTitle(headerTitle)
        .navigationBarTitleDisplayMode(.inline)
        .navigationBarBackButtonHidden(inSplitDetail)
        .toolbar {
            ToolbarItem(placement: .principal) {
                Color.clear
                    .frame(minWidth: 0, idealWidth: 1200, maxWidth: .infinity, minHeight: 36, maxHeight: 36)
                    .overlay(alignment: .leading) {
                        ThreadTitle(
                            thread: RiverPilotThread(
                                id: "draft",
                                title: headerTitle,
                                status: starting ? .running : .idle),
                            project: activeWarp?.name ?? resolvedFolderLabel,
                            online: host?.online == true,
                            computer: hostName)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .clipped()
                    .transaction { $0.animation = nil }
            }
        }
    }

    private var room: Int { max(0, NewThreadRequest.attachmentLimit - session.draft.attachments.count) }

    /// Top context pills styled identically to `ThreadChips` (`height: 28`, `Theme.Palette.panel`, `1 pt` `Theme.Palette.border`).
    private func setupChips(host: HostState?, hostName: String) -> some View {
        FlowLayout(spacing: 8, lineSpacing: 6) {
            if model.store.hosts.count > 1 || host?.online != true {
                Button {
                    composerFocused = false
                    picking = .computer
                } label: {
                    headerChip {
                        Circle()
                            .fill(host?.online == true ? Theme.Palette.success : Theme.Palette.error)
                            .frame(width: 7, height: 7)
                        Text(hostName)
                            .font(.footnote.weight(.semibold))
                            .lineLimit(1)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Computer")
                .accessibilityValue(host?.online == true ? hostName : "\(hostName), offline")
                .accessibilityIdentifier("new-thread-computer")
            }

            if let shown = activeWarp {
                Menu {
                    Button("No warp") { chosenWarp = nil }
                        .accessibilityIdentifier("new-thread-warp-none")
                    ForEach(warps) { warp in
                        Button(warp.name) { chosenWarp = warp }
                            .accessibilityIdentifier("new-thread-warp-\(warp.id)")
                    }
                } label: {
                    headerChip {
                        Image(systemName: "square.stack.3d.up")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(Theme.Palette.warp(shown.color))
                        Text(shown.name)
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(Theme.Palette.warp(shown.color))
                            .lineLimit(1)
                    }
                }
                .accessibilityLabel("Warp")
                .accessibilityValue(shown.name)
                .accessibilityIdentifier("new-thread-chosenWarp")
            }

            Button {
                composerFocused = false
                picking = .folder
            } label: {
                headerChip {
                    Image(systemName: "folder")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.Palette.muted)
                    Text(resolvedFolderLabel)
                        .font(.footnote.weight(.semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            .buttonStyle(.plain)
            .disabled(host == nil)
            .accessibilityLabel("Folder")
            .accessibilityValue(chosenFolder ?? impliedFolder ?? "Default folder")
            .accessibilityIdentifier("new-thread-folder")

            Button {
                Haptics.control()
                withAnimation(.snappy(duration: 0.2)) { newWorktree.toggle() }
            } label: {
                headerChip(highlighted: newWorktree) {
                    Image(systemName: "arrow.triangle.branch")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(newWorktree ? Theme.Palette.accent : Theme.Palette.muted)
                    Text(newWorktree ? "New worktree" : "Worktree")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(newWorktree ? Theme.Palette.accent : Color.primary)
                        .lineLimit(1)
                }
            }
            .buttonStyle(.plain)
            .accessibilityLabel("New git worktree")
            .accessibilityValue(newWorktree ? "On" : "Off")
            .accessibilityIdentifier("new-thread-worktree")
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func headerChip(highlighted: Bool = false, @ViewBuilder _ content: () -> some View) -> some View {
        HStack(spacing: 5, content: content)
            .padding(.horizontal, 10)
            .frame(height: 28)
            .background(highlighted ? Theme.Palette.accent.opacity(0.12) : Theme.Palette.panel, in: Capsule())
            .overlay(Capsule().strokeBorder(highlighted ? Theme.Palette.accent.opacity(0.4) : Theme.Palette.border, lineWidth: 1))
            .frame(minHeight: 36)
            .contentShape(Rectangle())
    }

    /// Exact same `DictationBar` + `Theme.Palette.panel` + `Theme.Radius.composer` composer as `ThreadView`.
    @ViewBuilder
    private func composer(host: HostState?, canStart: Bool, queues: Bool) -> some View {
        let uploading = session.isUploading
        let currentAttachments = Array(session.draft.attachments.prefix(NewThreadRequest.attachmentLimit))
        let text = session.draft.trimmedText
        let hasContent = !text.isEmpty || !currentAttachments.isEmpty
        let sendable = hasContent && canStart && !starting && !uploading
        let gen = session.draft.generation
        let destination = Dictation.Destination(text: draftBinding.text(for: gen)) {
            [submittedText] in submittedText == nil
        }
        let canAttach = host?.snapshot?.capabilities?.attachments == true
        let showsModel = host != nil && (chosenModel != nil || resolvedDefaultModel(for: host) != nil || host?.snapshot?.capabilities?.modelSettings == true)
        let shape = Theme.shape(Theme.Radius.composer)

        VStack(alignment: .leading, spacing: 6) {
            ComposerAttachmentsStrip(
                attachments: currentAttachments,
                locked: uploading || starting,
                onRemove: { target in session.draft.attachments.removeAll { $0 == target } }
            )
            if let attachStatus = session.uploadError ?? (uploading ? "Attaching…" : nil) {
                Text(attachStatus)
                    .font(.footnote)
                    .foregroundStyle(session.uploadError != nil ? Theme.Palette.error : Theme.Palette.muted)
                    .padding(.horizontal, 6)
                    .accessibilityIdentifier("new-thread-attach-status")
            }
            DictationBar(destination: destination, generation: gen, requestID: nil) {
                TextField(
                    "Message thread…",
                    text: draftBinding.text(for: gen),
                    axis: .vertical
                )
                .lineLimit(1...5)
                .frame(maxWidth: .infinity, minHeight: 24, alignment: .leading)
                .focused($composerFocused)
                .accessibilityIdentifier("new-message-text")
                .id("new-message-\(gen)")
                .layoutValue(key: ComposerSlotKey.self, value: .input)

                if let host, canAttach {
                    attachButton(host: host, uploading: uploading)
                        .layoutValue(key: ComposerSlotKey.self, value: .attach)
                }

                if showsModel {
                    modelButton(host: host)
                        .layoutValue(key: ComposerSlotKey.self, value: .model)
                }
            } stop: {
                EmptyView()
            } submit: {
                Button {
                    start(text, existingAttachments: currentAttachments)
                } label: {
                    ComposerCircle(fill: hasContent ? Theme.Palette.accent : Theme.Palette.inset) {
                        Image(systemName: queues ? "clock" : "arrow.up")
                            .font(.system(size: 14, weight: .bold))
                            .foregroundStyle(hasContent ? Theme.Palette.canvas : Theme.Palette.subtle)
                    }
                }
                .buttonStyle(.plain)
                .disabled(!sendable)
                .accessibilityLabel(queues ? "Send When Online" : "Start Thread")
                .accessibilityIdentifier("new-message-send")
            }
            .id(draftID)
            .background(Theme.Palette.panel, in: shape)
            .overlay(shape.stroke(Theme.Palette.border, lineWidth: 1).allowsHitTesting(false))
        }
    }

    private func attachButton(host: HostState, uploading: Bool) -> some View {
        let full = room == 0
        let enabled = host.online && !uploading && !full
        return Menu {
            Button("Photo Library", systemImage: "photo.on.rectangle") {
                state.attacher.pickingPhotos = true
            }
            .accessibilityIdentifier("new-thread-attach-photos")
            Button("Choose Files…", systemImage: "doc") {
                state.attacher.pickingFiles = true
            }
            .accessibilityIdentifier("new-thread-attach-files")
            if clipboard.available {
                Button("Paste", systemImage: "doc.on.clipboard") {
                    state.attacher.uploadPasted(host: host.id, store: model.store, session: session)
                }
                .accessibilityIdentifier("new-thread-attach-paste")
            }
        } label: {
            ComposerCircle(fill: Theme.Palette.inset) {
                Image(systemName: "plus")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(enabled ? Color.primary : Theme.Palette.subtle)
            }
        }
        .disabled(!enabled)
        .accessibilityLabel(full ? "Attach, \(NewThreadRequest.attachmentLimit) files at most" : "Attach")
        .accessibilityIdentifier("new-thread-attach")
    }

    /// Exact same `modelButton` typography and placement as `ThreadView`, displaying the actual resolved model + effort.
    private func modelButton(host: HostState?) -> some View {
        let effective = chosenModel ?? resolvedDefaultModel(for: host)
        let label = effective.map {
            ModelSelectionPresentation.shortLabel(model: $0.model, effort: $0.effort, contextWindow: $0.contextWindow)
        } ?? "Model"
        let enabled = host?.online == true && host?.snapshot?.capabilities?.modelSettings == true

        return Button {
            composerFocused = false
            picking = .model
        } label: {
            HStack(spacing: 4) {
                Text(label)
                    .font(.caption.weight(.medium))
                    .lineLimit(1)
                    .truncationMode(.middle)
                if enabled {
                    Image(systemName: "chevron.down")
                        .font(.system(size: 8.5, weight: .semibold))
                }
            }
            .foregroundStyle(Theme.Palette.subtle)
            .padding(.horizontal, 4)
            .frame(minHeight: 36)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!enabled)
        .accessibilityLabel("Model")
        .accessibilityValue(label)
        .accessibilityIdentifier("new-thread-model")
    }

    private func note(_ text: String, _ color: Color) -> some View {
        Text(text)
            .font(.footnote)
            .foregroundStyle(color)
            .padding(.horizontal, 4)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func pick(_ id: String) {
        guard id != host?.id else { return }
        state.switchHost(to: id)
    }

    private func loadDefaults() async {
        for host in model.store.hosts {
            if let saved = model.defaults.string(forKey: FolderLabel.defaultKey(host: host.id)) {
                defaultFolders[host.id] = saved
            }
        }
        await withTaskGroup(of: (String, String?, ModelSettings?).self) { group in
            for host in model.store.hosts where host.online {
                let store = model.store
                let id = host.id
                let supportsModels = host.snapshot?.capabilities?.modelSettings == true
                group.addTask {
                    async let folderPath = try? store.listFolder(host: id).path
                    async let modelList = supportsModels ? (try? store.models(host: id)) : nil
                    let (path, list) = await (folderPath, modelList)
                    let defaultModel = list.flatMap { l -> ModelSettings? in
                        guard !l.defaultModel.isEmpty else { return nil }
                        return ModelSettings(
                            model: l.defaultModel,
                            effort: l.effort(for: l.defaultModel, desired: l.defaultEffort))
                    }
                    return (id, path, defaultModel)
                }
            }
            for await (id, path, defaultModel) in group {
                if let path {
                    defaultFolders[id] = path
                    model.defaults.set(path, forKey: FolderLabel.defaultKey(host: id))
                }
                if let defaultModel {
                    defaultModels[id] = defaultModel
                }
            }
        }
    }

    private func loadModelDefault(for hostId: String) async {
        guard defaultModels[hostId] == nil,
              let host = model.store.host(hostId),
              host.online,
              host.snapshot?.capabilities?.modelSettings == true,
              let list = try? await model.store.models(host: hostId),
              !list.defaultModel.isEmpty
        else { return }
        defaultModels[hostId] = ModelSettings(
            model: list.defaultModel,
            effort: list.effort(for: list.defaultModel, desired: list.defaultEffort))
    }

    private func start(_ text: String, existingAttachments: [Attachment]) {
        guard let host, !starting, !text.isEmpty || !existingAttachments.isEmpty else { return }
        let warp = activeWarp
        if chosenWarp != nil && warp == nil { chosenWarp = nil }
        let explicitFolder = chosenFolder
        let opts = NewThreadOptions(
            cwd: explicitFolder, createWorktree: newWorktree, branch: newWorktree ? state.branch : "",
            model: chosenModel, attachments: existingAttachments)
        let current = NewThreadAttempt.resolve(
            existing: attempt,
            hostId: host.id,
            text: text,
            warp: warp?.id,
            options: opts,
            fallbackCwd: Self.implicitFallbackCwd(
                chosenFolder: explicitFolder,
                warp: warp,
                defaultFolder: defaultFolders[host.id]))
        attempt = current
        composerFocused = false
        withAnimation(.spring(duration: 0.30, bounce: 0)) {
            submittedText = text
            submittedAttachments = existingAttachments
            session.draft.clear()
            starting = true
            stoppedWaiting = false
            startingAt = Date()
            failure = nil
        }
        let asked = current.asked
        let routeID = draftID
        let draftState = state
        let appModel = model
        state.startingTask = Task { @MainActor in
            do {
                let outcome = try await appModel.store.submitThread(asked)
                guard !Task.isCancelled else { return }
                if let explicitFolder { RecentFolders.record(explicitFolder, host: asked.host, in: appModel.defaults) }
                draftState.starting = false
                switch outcome {
                case .started(let key):
                    appModel.promoteDraftThread(routeID, to: key)
                case .queued:
                    dismiss()
                }
            } catch is CancellationError {
                draftState.starting = false
            } catch {
                guard !Task.isCancelled else { return }
                draftState.stoppedWaiting = false
                draftState.failure = NewThreadAttempt.failureText(error)
                draftState.starting = false
            }
        }
    }

    private func stopWaiting() {
        state.startingTask?.cancel()
        state.startingTask = nil
        // If the request was queued locally for an offline host, discard it cleanly and restore the draft.
        if let id = attempt?.id, model.store.queuedThreads.contains(where: { $0.id == id }) {
            model.store.discardQueuedThread(id)
            restoreSubmittedToDraft(clearAttempt: true)
            return
        }
        // Otherwise an online RPC was already transmitted: keep `attempt` intact until the idempotent
        // creation RPC confirms completion on Retry (never promoting on bare thread-row existence,
        // which could strand an unadvanced first message on a linked host).
        withAnimation(.snappy(duration: 0.22)) {
            starting = false
            stoppedWaiting = true
            failure = "Stopped waiting — the computer may still start this thread. Retry reuses the same request."
        }
    }

    private func restoreSubmittedToDraft(clearAttempt: Bool = false) {
        let previousText = submittedText ?? ""
        let previousAttachments = submittedAttachments
        if clearAttempt {
            attempt = nil
        }
        withAnimation(.snappy(duration: 0.22)) {
            if session.draft.isEmpty {
                session.draft.restore(previousText, attachments: previousAttachments)
            }
            submittedText = nil
            starting = false
            stoppedWaiting = false
            failure = nil
        }
        composerFocused = true
    }
}

extension HostState {
    /// This computer is here and starts the threads a phone asks for.
    var startsThreads: Bool { online && snapshot?.capabilities?.newThreads == true }
}

/// What the New Thread view sets beyond the message and its warp.
nonisolated struct NewThreadOptions: Equatable {
    var cwd: String?
    var createWorktree = false
    var branch = ""
    var model: ModelSettings?
    var attachments: [Attachment] = []
}

/// One attempt to start a thread: its IDs, target host, and exactly what it sends.
struct NewThreadAttempt: Equatable {
    let id = UUID().uuidString.lowercased()
    let request = UUID().uuidString.lowercased()
    let hostId: String
    let text: String
    let warp: String?
    var options = NewThreadOptions()
    var fallbackCwd: String?

    var asked: NewThreadRequest {
        NewThreadRequest(
            host: hostId, id: id, request: request, prompt: text, warp: warp,
            cwd: options.cwd, fallbackCwd: options.cwd == nil ? fallbackCwd : nil,
            createWorktree: options.createWorktree, branch: options.branch, model: options.model?.model,
            effort: options.model?.effort, contextWindow: options.model?.contextWindow, attachments: options.attachments)
    }

    static func failureText(_ error: any Error) -> String {
        switch error {
        case let known as NewThreadError: known.localizedDescription
        case StoreError.newThreadsUnsupported: StoreError.newThreadsUnsupported.localizedDescription
        case RelayError.hostError(_, _, let message): "The computer did not start the thread: \(message)"
        default: "The computer did not respond in time. Check the connection or retry."
        }
    }

    func matches(text: String, warp: String?) -> Bool {
        self.text == text && self.warp == warp
    }

    @MainActor
    static func resolvedHost(
        attempt: NewThreadAttempt?, text: String, warp: String?, chosen: String? = nil, model: AppModel
    ) -> HostState? {
        if let attempt, attempt.matches(text: text, warp: warp) {
            return model.store.host(attempt.hostId)
        }
        return chosen.flatMap(model.store.host) ?? model.selectedHost
    }

    static func resolvedWarp(
        _ chosen: Warp?, in hostWarps: [Warp], attempt: NewThreadAttempt? = nil, text: String = ""
    ) -> Warp? {
        if let attempt, attempt.matches(text: text, warp: chosen?.id) { return chosen }
        guard let chosen, hostWarps.contains(where: { $0.id == chosen.id }) else { return nil }
        return chosen
    }

    static func resolve(
        existing: NewThreadAttempt?, hostId: String, text: String, warp: String?,
        options: NewThreadOptions = NewThreadOptions(), fallbackCwd: String? = nil
    ) -> NewThreadAttempt {
        if let existing, existing.matches(text: text, warp: warp), existing.options == options {
            return existing
        }
        return NewThreadAttempt(hostId: hostId, text: text, warp: warp, options: options, fallbackCwd: fallbackCwd)
    }
}

/// How a folder on a computer reads on the phone.
nonisolated enum FolderLabel {
    static func defaultKey(host: String) -> String { "newThreadDefaultFolder.\(host)" }

    /// `path` with a home folder written as `~`.
    static func short(_ path: String) -> String {
        let parts = path.split(separator: "/", omittingEmptySubsequences: true)
        guard path.hasPrefix("/"), parts.count >= 2, ["Users", "home"].contains(String(parts[0])) else { return path }
        return (["~"] + parts.dropFirst(2).map(String.init)).joined(separator: "/")
    }
}
