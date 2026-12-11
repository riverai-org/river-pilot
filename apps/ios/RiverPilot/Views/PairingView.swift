import RiverPilotKit
import SwiftUI

/// Pairs this phone with a River Pilot: scan the code in River Pilot's Settings →
/// Phones with the Camera app, which opens this app with the link, or paste
/// the link here.
struct PairingView: View {
    let model: AppModel
    /// Shown inside Settings to add another computer; the first-run screen otherwise.
    var adding = false
    /// Optional name of the specific unpaired computer being added, for the setup heading.
    var targetHostName: String?
    @Environment(\.dismiss) private var dismiss
    @State private var link = ""

    var body: some View {
        ScrollViewReader { proxy in
            Form {
                if !adding {
                    Section {
                        Text("Connect to your River Pilot")
                            .font(.title2.bold())
                            .id("pairing-top")
                        if let notice = model.notice {
                            Label(notice, systemImage: "exclamationmark.triangle")
                                .foregroundStyle(.orange)
                                .accessibilityIdentifier("pairing-notice")
                        }
                    }
                }
                statusSection
                Section(targetHostName.map { "On \($0)" } ?? "On your computer") {
                    Label("In River Pilot, open Settings → Phones.", systemImage: "1.circle")
                    Label("Turn on Allow phones to connect. An older River Pilot also asks for an address this phone can reach: the same Wi-Fi, Tailscale or WireGuard.", systemImage: "2.circle")
                    Label("Choose Pair a phone.", systemImage: "3.circle")
                }
                Section {
                    Label("Scan the code with the Camera app, and open it in River Pilot.", systemImage: "camera")
                    TextField("Or paste the pairing link", text: $link, axis: .vertical)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.system(.footnote, design: .monospaced))
                        .accessibilityIdentifier("pairing-link")
                    HStack {
                        PasteButton(payloadType: String.self) { strings in
                            if let pasted = strings.first { link = pasted }
                        }
                        Spacer()
                        Button("Connect") { model.pair(link: link) }
                            .disabled(link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || pairing)
                            .accessibilityIdentifier("pairing-connect")
                    }
                } header: {
                    Text("On this phone")
                } footer: {
                    Text("The code works once, for a few minutes. Treat it like a password: anyone with it can pair their phone instead.")
                }
            }
            .onChange(of: model.pairingState) { _, state in
                if state != .idle {
                    proxy.scrollTo(adding ? "pairing-status" : "pairing-top", anchor: .top)
                }
            }
            .onChange(of: model.pairingCompletions) { _, _ in
                link = ""
                if adding { dismiss() }
            }
        }
        .navigationTitle(adding ? "Add a computer" : "")
    }

    private var pairing: Bool { model.pairingState.isPairing }

    /// The live pairing status, 6-digit Allow confirmation, or failure section.
    /// Kept above the setup instructions so every row sits above the fold, with
    /// accessibility identifiers on individual rows rather than on `Section`
    /// (a `Section`-level identifier clobbers child identifiers in UIKit's AX tree).
    @ViewBuilder
    var statusSection: some View {
        switch model.pairingState {
        case .idle:
            EmptyView()
        case .pairing(let name, let offline):
            Section {
                HStack {
                    ProgressView()
                    Text("Connecting to \(name)…")
                }
                .id("pairing-status")
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("pairing-progress")
                if let offline {
                    PairingOffline(reason: offline)
                }
                Button("Cancel", role: .cancel) { model.cancelPairing() }
            }
        case .awaitingApproval(let name, let digits):
            Section {
                Text("Confirm on \(name). It should show")
                    .id("pairing-status")
                    .accessibilityIdentifier("pairing-approval")
                Text(PairingDigits.shown(digits))
                    .font(.system(.largeTitle, design: .monospaced).weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .accessibilityLabel(PairingDigits.spoken(digits))
                    .accessibilityIdentifier("pairing-digits")
                Text("Choose Allow there only if the digits match.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Button("Cancel", role: .cancel) { model.cancelPairing() }
            }
        case .failed(let reason):
            Section {
                Label(reason, systemImage: "xmark.octagon")
                    .foregroundStyle(.red)
                    .id("pairing-status")
                    .accessibilityIdentifier("pairing-error")
            }
        }
    }
}

/// The six digits the computer and this phone both show while the
/// computer waits for Allow.
enum PairingDigits {
    /// "418 207": two groups of three, easier to compare at a glance.
    static func shown(_ digits: String) -> String {
        guard digits.count == 6 else { return digits }
        return "\(digits.prefix(3)) \(digits.suffix(3))"
    }

    /// One digit at a time, as VoiceOver reads a code.
    static func spoken(_ digits: String) -> String {
        digits.map(String.init).joined(separator: " ")
    }
}

/// Why a pairing attempt has not reached its River Pilot yet, while it keeps trying.
struct PairingOffline: View {
    let reason: String

    var body: some View {
        Text("Not reached yet: \(reason.trimmingCharacters(in: CharacterSet(charactersIn: "."))). Still trying; check that this phone is on a network that reaches the computer.")
            .font(.footnote)
            .foregroundStyle(.red)
            .accessibilityIdentifier("pairing-offline")
    }
}
