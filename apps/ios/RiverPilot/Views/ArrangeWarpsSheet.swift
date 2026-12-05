import RiverPilotKit
import SwiftUI

/// One Mac's warps in one placement, in the order the thread list shows
/// them: what the arrange sheet starts from.
struct WarpArrangement: Identifiable {
    let hostId: String
    let placement: Placement
    let warps: [Warp]
    let blocks: WarpBlocks

    var id: String { "\(hostId)/\(placement.rawValue)" }

    init(hostId: String, placement: Placement, sections: [WarpSection]) {
        self.hostId = hostId
        self.placement = placement
        let shown = sections.filter { $0.hostId == hostId && $0.placement == placement }
        warps = shown.compactMap { section in
            section.warpId.map { Warp(id: $0, name: section.title, color: section.color ?? 0) }
        }
        blocks = WarpBlocks(sections: shown)
    }
}

/// A long press on a warp's header opens this: the Mac's warps, to
/// drag into a new order or rename. Each change goes to the Mac as the
/// desktop's own action (`move_warp`, `update_warp`); the thread list
/// follows the Mac's update.
struct ArrangeWarpsSheet: View {
    let model: AppModel
    let arrangement: WarpArrangement
    @Environment(\.dismiss) private var dismiss
    @State private var order: [Warp] = []
    @State private var blocks: WarpBlocks?
    /// Names as typed, kept until the Mac confirms them, so a failed rename
    /// can be sent again.
    @State private var names: [String: String] = [:]
    /// Names the Mac confirmed while the sheet is open.
    @State private var saved: [String: String] = [:]
    @State private var saving: Set<String> = []
    /// Moves on their way to the Mac, and whether the last one to land failed.
    @State private var moving = 0
    @State private var moveFailed = false
    @State private var closing = false
    @State private var failed = false
    /// Renames and moves the Mac has refused, so Done can tell whether one
    /// refused while it waited.
    @State private var refusals = 0
    @FocusState private var editing: String?

    var body: some View {
        NavigationStack {
            List {
                Section {
                    ForEach(order) { warp in
                        HStack(spacing: 12) {
                            Circle().fill(Theme.Palette.warp(warp.color)).frame(width: 10, height: 10)
                            TextField("Warp name", text: name(warp))
                                .focused($editing, equals: warp.id)
                                .submitLabel(.done)
                                .onSubmit { rename(warp) }
                                .accessibilityIdentifier("warp-name-\(warp.id)")
                        }
                        .listRowBackground(Theme.Palette.card)
                        .moveDisabled(moving > 0)
                    }
                    .onMove(perform: move)
                } footer: {
                    Text(failed ? "That change was not saved. Check the connection and try again." : "Drag to reorder. Tap a name to rename it.")
                        .foregroundStyle(failed ? Theme.Palette.error : Theme.Palette.muted)
                }
            }
            .environment(\.editMode, .constant(.active))
            .scrollContentBackground(.hidden)
            .background(Theme.Palette.page)
            .navigationTitle(arrangement.placement == .backlog ? "Backlog warps" : "Warps")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    // Done saves every changed name, waits for every rename and move on its
                    // way, and closes only once the Mac has them all, including a name typed
                    // meanwhile; a refusal keeps the sheet open.
                    Button {
                        closing = true
                        let refused = refusals
                        Task {
                            repeat {
                                for warp in order { await save(warp) }
                                // Return and leaving a field save on their own; those finish too.
                                while moving > 0 || !saving.isEmpty { try? await Task.sleep(for: .milliseconds(50)) }
                            } while refusals == refused && order.contains { unsaved($0) != nil }
                            closing = false
                            if refusals == refused && !moveFailed { dismiss() }
                        }
                    } label: {
                        if closing { ProgressView() } else { Text("Done") }
                    }
                    .fontWeight(.semibold)
                    .disabled(closing)
                    .accessibilityIdentifier("arrange-done")
                }
            }
        }
        .interactiveDismissDisabled(closing || !saving.isEmpty || moving > 0)
        .onAppear {
            if blocks == nil {
                order = arrangement.warps
                blocks = arrangement.blocks
            }
        }
        .onChange(of: editing) { previous, _ in
            // Leaving a name's field saves it, as Return does.
            if let previous, let warp = order.first(where: { $0.id == previous }) { rename(warp) }
        }
        .accessibilityIdentifier("arrange-warps")
    }

    private func name(_ warp: Warp) -> Binding<String> {
        Binding(get: { names[warp.id] ?? confirmed(warp) }, set: { names[warp.id] = $0 })
    }

    /// The name the Mac has for `warp`, as far as the sheet knows.
    private func confirmed(_ warp: Warp) -> String { saved[warp.id] ?? warp.name }

    /// The name typed for `warp` when it is not blank and the Mac does not
    /// have it yet.
    private func unsaved(_ warp: Warp) -> String? {
        guard let typed = names[warp.id]?.trimmingCharacters(in: .whitespacesAndNewlines), !typed.isEmpty, typed != confirmed(warp)
        else { return nil }
        return typed
    }

    /// Moves a warp and tells the Mac where it now sits, as a thread of
    /// the warp below it (`WarpBlocks`). Moves go one at a time, and one
    /// the Mac refuses is undone, so the list never shows an order the Mac
    /// does not have.
    private func move(from source: IndexSet, to destination: Int) {
        guard let moved = source.first.map({ order[$0].id }) else { return }
        let (previousOrder, previousBlocks) = (order, blocks)
        order.move(fromOffsets: source, toOffset: destination)
        guard let index = order.firstIndex(where: { $0.id == moved }), var next = blocks else { return }
        let before = next.move(moved, toWarpIndex: index)
        blocks = next
        moving += 1
        failed = false
        Task {
            let ok = await model.store.act(host: arrangement.hostId, .moveWarp(warp: moved, placement: arrangement.placement, before: before))
            moving -= 1
            moveFailed = !ok
            if !ok {
                failed = true
                refusals += 1
                (order, blocks) = (previousOrder, previousBlocks)
            }
        }
    }

    private func rename(_ warp: Warp) {
        Task { await save(warp) }
    }

    /// Sends the typed name when it is not blank and differs from the
    /// confirmed one; true once the Mac has it, or when there is nothing to
    /// send. The typed name stays until the Mac confirms it.
    @discardableResult
    private func save(_ warp: Warp) async -> Bool {
        while saving.contains(warp.id) { try? await Task.sleep(for: .milliseconds(50)) }
        guard let typed = unsaved(warp) else { return true }
        saving.insert(warp.id)
        failed = false
        let ok = await model.store.act(host: arrangement.hostId, .renameWarp(warp: warp.id, name: typed))
        saving.remove(warp.id)
        if ok {
            saved[warp.id] = typed
            if names[warp.id]?.trimmingCharacters(in: .whitespacesAndNewlines) == typed { names[warp.id] = nil }
        } else {
            failed = true
            refusals += 1
        }
        return ok
    }

}
