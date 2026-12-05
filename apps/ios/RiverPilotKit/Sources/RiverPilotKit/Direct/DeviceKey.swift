import CryptoKit
import Foundation
import Security

/// This phone's identity to the River Pilot it pairs with: a P-256 key whose
/// public half the daemon stores at pairing and checks on every connect.
public protocol DeviceKey: Sendable {
    /// The uncompressed public point (65 bytes, X9.63).
    var publicKey: Data { get }
    /// A DER-encoded ECDSA SHA-256 signature over `message`.
    func sign(_ message: Data) throws -> Data
}

/// A key held in the Secure Enclave: its private half never leaves the chip.
public struct SecureEnclaveDeviceKey: DeviceKey {
    let signer: SecureEnclave.P256.Signing.PrivateKey

    public var publicKey: Data { signer.publicKey.x963Representation }

    public func sign(_ message: Data) throws -> Data {
        try signer.signature(for: message).derRepresentation
    }
}

/// A key in memory, for a device without a Secure Enclave (the simulator)
/// and for tests.
public struct SoftwareDeviceKey: DeviceKey {
    let signer: P256.Signing.PrivateKey

    /// A new random key unless `signer` is given.
    public init(_ signer: P256.Signing.PrivateKey? = nil) {
        self.signer = signer ?? P256.Signing.PrivateKey()
    }

    public var publicKey: Data { signer.publicKey.x963Representation }

    public func sign(_ message: Data) throws -> Data {
        try signer.signature(for: message).derRepresentation
    }
}

/// Where the device key lives: the Keychain in the app, memory in tests.
public protocol DeviceKeyStore: Sendable {
    /// The key, made and saved the first time.
    func loadOrCreate() throws -> any DeviceKey
    /// Forgets the key; the next `loadOrCreate` makes a new one.
    func reset() throws
}

/// A generic-password Keychain item, readable after the first unlock, on
/// this device only: never in a backup, never on another phone.
struct KeychainItem: Sendable {
    let service: String
    let account: String
    /// In the data-protection keychain, as iOS keeps every item; on macOS,
    /// where tests run, not in the file-based login keychain.
    var dataProtection = false

    private var query: [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        if dataProtection { query[kSecUseDataProtectionKeychain as String] = true }
        return query
    }

    func read() throws -> Data? {
        var query = query
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw KeychainFailure(status: status) }
        return result as? Data
    }

    func write(_ data: Data) throws {
        let update: [String: Any] = [kSecValueData as String: data]
        let status = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if status == errSecSuccess { return }
        guard status == errSecItemNotFound else { throw KeychainFailure(status: status) }
        var add = query
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let added = SecItemAdd(add as CFDictionary, nil)
        guard added == errSecSuccess else { throw KeychainFailure(status: added) }
    }

    func delete() throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeychainFailure(status: status) }
    }
}

public struct KeychainFailure: Error, LocalizedError, Equatable {
    public let status: OSStatus

    public var errorDescription: String? {
        let message = SecCopyErrorMessageString(status, nil) as String? ?? "status \(status)"
        return "Keychain: \(message)"
    }
}

/// The device key in the Keychain. A Secure Enclave key is kept as its
/// sealed blob, which only this phone's Secure Enclave can use; without one,
/// the raw key is kept, readable only on this device.
public struct KeychainDeviceKeyStore: DeviceKeyStore {
    private let enclave: KeychainItem
    private let software: KeychainItem

    public init(service: String = "ai.river.pilot") {
        enclave = KeychainItem(service: service, account: "direct-device-key-enclave")
        software = KeychainItem(service: service, account: "direct-device-key")
    }

    public func loadOrCreate() throws -> any DeviceKey {
        if let sealed = try enclave.read() {
            return SecureEnclaveDeviceKey(signer: try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: sealed))
        }
        if let raw = try software.read() {
            return SoftwareDeviceKey(try P256.Signing.PrivateKey(rawRepresentation: raw))
        }
        if SecureEnclave.isAvailable {
            let made = try SecureEnclave.P256.Signing.PrivateKey()
            try enclave.write(made.dataRepresentation)
            return SecureEnclaveDeviceKey(signer: made)
        }
        let made = P256.Signing.PrivateKey()
        try software.write(made.rawRepresentation)
        return SoftwareDeviceKey(made)
    }

    public func reset() throws {
        try enclave.delete()
        try software.delete()
    }
}

public final class InMemoryDeviceKeyStore: DeviceKeyStore, @unchecked Sendable {
    private let lock = NSLock()
    private var key: SoftwareDeviceKey?

    public init(key: SoftwareDeviceKey? = nil) {
        self.key = key
    }

    public func loadOrCreate() throws -> any DeviceKey {
        lock.withLock {
            if let key { return key }
            let made = SoftwareDeviceKey()
            key = made
            return made
        }
    }

    public func reset() throws {
        lock.withLock { key = nil }
    }
}

/// The River Pilot this phone paired with: where it is on each path. None of it
/// is secret, but it is kept beside the key, on this device only, so a
/// backup restored on another phone carries no pairing without its key.
///
/// The Keychain item keeps the shape it had before Iroh, with `iroh` added:
/// a pairing saved by an older build reads as a `wss://` pairing, and an
/// older build reads a newer one's `wss://` details and ignores the rest.
public struct DirectPairing: Codable, Sendable, Equatable {
    /// The `wss://` path: its address and the SHA-256 of the daemon
    /// certificate's SubjectPublicKeyInfo. A phone first paired over Iroh
    /// has them once an Iroh welcome names them.
    public var url: URL?
    public var pin: Data?
    public var hostId: String
    public var hostName: String
    /// The id the daemon gave this phone, from its welcome.
    public var device: String
    /// The Iroh path: the daemon's endpoint id, which the handshake
    /// authenticates, with the relays, lookup and addresses of its latest
    /// welcome. A pairing made over `wss://` learns it from a welcome there.
    public var iroh: IrohDaemonAddress?
    /// Whether Iroh comes first: set once Iroh welcomed this phone and the
    /// session moved there, and cleared when a dial had to fall back to
    /// `wss://`. Absent, as in a pairing saved before Iroh, the older path
    /// comes first.
    public var irohPrimary: Bool?
    /// Where a build of this computer from before Iroh would serve
    /// `wss://` after a rollback, as the latest Iroh welcome that named it
    /// said: dialled only when Iroh reaches nothing, never while it works,
    /// and it never becomes the path that comes first. Separate from the
    /// `wss://` path above, which is served now.
    public var fallback: WssDetails?

    /// Whether the phone dials Iroh first.
    public var movedToIroh: Bool { irohPrimary == true && iroh != nil }

    /// A pairing made over `wss://`.
    public init(url: URL, pin: Data, hostId: String, hostName: String, device: String) {
        self.url = url
        self.pin = pin
        self.hostId = hostId
        self.hostName = hostName
        self.device = device
    }

    /// A pairing made over Iroh, with the `wss://` details its welcome named.
    public init(iroh: IrohDaemonAddress, wss: WssDetails?, hostId: String, hostName: String, device: String) {
        self.iroh = iroh
        irohPrimary = true
        url = wss?.url
        pin = wss?.pin
        self.hostId = hostId
        self.hostName = hostName
        self.device = device
    }

    /// The `wss://` path, when the phone knows both its address and its pin.
    public var wss: WssDetails? {
        guard let url, let pin else { return nil }
        return WssDetails(url: url, pin: pin)
    }

    /// The pinned path dialled when Iroh reaches nothing: the one served
    /// now, else the rollback fallback.
    public var olderPath: WssDetails? { wss ?? fallback }

    private enum CodingKeys: String, CodingKey {
        case url, pin, hostId, hostName, device, iroh, irohPrimary, fallback
    }

    /// Reads a saved pairing. A saved fallback that does not read as a
    /// pinned `wss://` address is dropped, never the pairing with it.
    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        url = try container.decodeIfPresent(URL.self, forKey: .url)
        pin = try container.decodeIfPresent(Data.self, forKey: .pin)
        hostId = try container.decode(String.self, forKey: .hostId)
        hostName = try container.decode(String.self, forKey: .hostName)
        device = try container.decode(String.self, forKey: .device)
        iroh = try container.decodeIfPresent(IrohDaemonAddress.self, forKey: .iroh)
        irohPrimary = try container.decodeIfPresent(Bool.self, forKey: .irohPrimary)
        let saved = (try? container.decodeIfPresent(WssDetails.self, forKey: .fallback)) ?? nil
        fallback = saved.flatMap { $0.isPinnedWss ? $0 : nil }
    }
}

public protocol DirectPairingStore: Sendable {
    func load() throws -> DirectPairing?
    func save(_ pairing: DirectPairing) throws
    func clear() throws
}

public struct KeychainDirectPairingStore: DirectPairingStore {
    private let item: KeychainItem

    public init(service: String = "ai.river.pilot") {
        item = KeychainItem(service: service, account: "direct-pairing")
    }

    public func load() throws -> DirectPairing? {
        guard let data = try item.read() else { return nil }
        return try JSONDecoder().decode(DirectPairing.self, from: data)
    }

    public func save(_ pairing: DirectPairing) throws {
        try item.write(try JSONEncoder().encode(pairing))
    }

    public func clear() throws {
        try item.delete()
    }
}

public final class InMemoryDirectPairingStore: DirectPairingStore, @unchecked Sendable {
    private let lock = NSLock()
    private var pairing: DirectPairing?

    public init(_ pairing: DirectPairing? = nil) {
        self.pairing = pairing
    }

    public func load() throws -> DirectPairing? { lock.withLock { pairing } }
    public func save(_ pairing: DirectPairing) throws { lock.withLock { self.pairing = pairing } }
    public func clear() throws { lock.withLock { pairing = nil } }
}

/// This phone's Iroh transport key (Ed25519): only lets the daemon tell its
/// paired phones from strangers before the hello. On its own it opens
/// nothing; the device key authorizes every connection.
public protocol TransportKeyStore: Sendable {
    func load() throws -> Data?
    func save(_ secret: Data) throws
    func clear() throws
}

/// The transport key in the data-protection Keychain, readable after the
/// first unlock, on this device only. It lives as long as the pairing.
public struct KeychainTransportKeyStore: TransportKeyStore {
    private let item: KeychainItem

    public init(service: String = "ai.river.pilot") {
        item = KeychainItem(service: service, account: "iroh-transport-key", dataProtection: true)
    }

    public func load() throws -> Data? { try item.read() }
    public func save(_ secret: Data) throws { try item.write(secret) }
    public func clear() throws { try item.delete() }
}

public final class InMemoryTransportKeyStore: TransportKeyStore, @unchecked Sendable {
    private let lock = NSLock()
    private var secret: Data?

    public init(_ secret: Data? = nil) {
        self.secret = secret
    }

    public func load() throws -> Data? { lock.withLock { secret } }
    public func save(_ secret: Data) throws { lock.withLock { self.secret = secret } }
    public func clear() throws { lock.withLock { secret = nil } }
}

/// A River Pilot this phone forgot while it could not tell it: the pairing, and
/// its transport key, kept until the River Pilot hears `unpair` or answers that
/// it no longer knows this phone. The phone shows the River Pilot as gone at
/// once; the device key is never part of it.
public struct PendingRemoval: Codable, Sendable, Equatable, CustomStringConvertible, CustomDebugStringConvertible,
    CustomReflectable
{
    public var pairing: DirectPairing
    /// The Iroh pairing's transport key, so the daemon still tells this
    /// phone from a stranger before the hello.
    public var transportSecret: Data?

    public init(pairing: DirectPairing, transportSecret: Data?) {
        self.pairing = pairing
        self.transportSecret = transportSecret
    }

    /// Leaves the transport key out, so printing, logging or dumping a mark
    /// never reveals its secret.
    public var description: String { "PendingRemoval(\(pairing.hostName), \(pairing.hostId))" }
    public var debugDescription: String { description }
    public var customMirror: Mirror {
        Mirror(self, children: ["pairing": pairing], displayStyle: .struct)
    }

    /// Whether this mark names the same River Pilot as `other`: its host id, its
    /// endpoint id or its certificate pin. A new pairing with that River Pilot
    /// drops the mark, since its `unpair` would remove the new pairing,
    /// which shares this phone's device key.
    public func names(hostId: String, endpointId: String?, pin: Data?) -> Bool {
        if pairing.hostId == hostId { return true }
        if let endpointId, pairing.iroh?.endpointId == endpointId { return true }
        if let pin, pairing.pin == pin { return true }
        return false
    }
}

public protocol PendingRemovalStore: Sendable {
    func load() throws -> [PendingRemoval]
    func save(_ removals: [PendingRemoval]) throws
}

/// The marks in the data-protection Keychain, readable after the first
/// unlock, on this device only, as the pairing and its keys are.
public struct KeychainPendingRemovalStore: PendingRemovalStore {
    private let item: KeychainItem

    public init(service: String = "ai.river.pilot") {
        item = KeychainItem(service: service, account: "pending-removals", dataProtection: true)
    }

    public func load() throws -> [PendingRemoval] {
        guard let data = try item.read() else { return [] }
        return try JSONDecoder().decode([PendingRemoval].self, from: data)
    }

    public func save(_ removals: [PendingRemoval]) throws {
        if removals.isEmpty {
            try item.delete()
        } else {
            try item.write(try JSONEncoder().encode(removals))
        }
    }
}

public final class InMemoryPendingRemovalStore: PendingRemovalStore, @unchecked Sendable {
    private let lock = NSLock()
    private var removals: [PendingRemoval]

    public init(_ removals: [PendingRemoval] = []) {
        self.removals = removals
    }

    public func load() throws -> [PendingRemoval] { lock.withLock { removals } }
    public func save(_ removals: [PendingRemoval]) throws { lock.withLock { self.removals = removals } }
}
