package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import java.math.BigInteger
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.Signature
import java.security.cert.X509Certificate
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.util.Base64
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.river_pilot_mobile_ffi.PairingLink as CoreLink
import uniffi.river_pilot_mobile_ffi.PhoneException
import uniffi.river_pilot_mobile_ffi.parsePairingLink

/**
 * A phone connected straight to a River Pilot daemon
 * (`crates/relay-protocol/src/direct.rs`, which this mirrors, as the iOS
 * app's `RiverPilotKit/Direct` does).
 *
 * The daemon serves `wss://<address>:<port>/client` with its own self-signed
 * certificate. A pairing link, shown on the desktop as a QR code, gives the
 * phone that URL, the SHA-256 of the certificate's SubjectPublicKeyInfo (the
 * pin) and a one-time code. After the socket opens the daemon sends a
 * challenge; the phone answers with its device key and a signature over the
 * challenge's nonce and the pin; the daemon welcomes it, and the client
 * frames (`Frames.kt`) follow.
 */
object Direct {
    const val PROTOCOL = 1
    val SIGNED_CONTEXT = "river-pilot-direct-v1".toByteArray()
    const val NONCE_BYTES = 32
    const val PIN_BYTES = 32
    const val CODE_BYTES = 32

    /** The phone is not paired with this daemon, or was removed from it. */
    const val CLOSE_NOT_PAIRED = 4001

    /** The pairing code was unknown, expired or already spent. */
    const val CLOSE_CODE_REFUSED = 4002

    /** The hello was malformed, its signature did not verify, or it was late. */
    const val CLOSE_BAD_HELLO = 4003

    /** This River Pilot stopped taking phones, or moved to another address. */
    const val CLOSE_OFF = 4004

    /** The computer denied this phone at Allow, or the code was presented by two phones (`leaked`). */
    const val CLOSE_DENIED = 4005

    /** The River Pilot is restarting or updating; the phone dials again at once. */
    const val CLOSE_RESTARTING = 4006

    /** Reason tokens an Iroh close carries with its code. */
    const val REASON_RESET = "reset"
    const val REASON_EXPIRED = "expired"
    const val REASON_USED = "used"
    const val REASON_LEAKED = "leaked"

    /**
     * Not a close code: the River Pilot answered with a certificate other than the
     * pinned one, so this phone stops and asks to pair again.
     */
    const val CERTIFICATE_CHANGED = 1

    /**
     * Not a close code: this app and the River Pilot speak versions of the phone protocol that do not
     * meet, or the pairing names an address the native core cannot use. Retrying cannot help
     * until one is updated or the phone pairs again.
     */
    const val INCOMPATIBLE = 2

    /** The bytes a hello signs: the context, a zero byte, the nonce and the pin. */
    fun signedMessage(
        nonce: ByteArray,
        pin: ByteArray,
    ): ByteArray = SIGNED_CONTEXT + byteArrayOf(0) + nonce + pin

    /** SHA-256 of `certificate`'s SubjectPublicKeyInfo: the pin a pairing link carries. */
    fun pin(certificate: X509Certificate): ByteArray = MessageDigest.getInstance("SHA-256").digest(certificate.publicKey.encoded)
}

/** Base64url without padding, as the direct protocol writes binary values. */
fun ByteArray.base64Url(): String = Base64.getUrlEncoder().withoutPadding().encodeToString(this)

fun String.fromBase64Url(): ByteArray? =
    if (all { it in 'A'..'Z' || it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '_' }) {
        runCatching { Base64.getUrlDecoder().decode(this) }.getOrNull()
    } else {
        null
    }

/** Why a pairing link cannot be used, said so the user knows what to do. */
class PairingLinkProblem(
    message: String,
) : Exception(message)

/**
 * What a `river-pilot://pair?…` link carries: where its River Pilot answers, the one-time code, and the
 * River Pilot's id and name. A version 1 link names a pinned `wss://` address; a version 2 link, an
 * Iroh endpoint with hints for the first dial only.
 */
data class PairingLink(
    val address: RiverPilotAddress,
    /** The one-time code, as the link carries it (base64url). */
    val code: String,
    /** The daemon's host id. */
    val host: String,
    /** The daemon's display name. */
    val name: String,
) {
    /** A version 1 link: `url` is `wss://<address>:<port>/client`; `pin` the SHA-256 of its certificate's key. */
    constructor(url: String, pin: ByteArray, code: String, host: String, name: String) :
        this(RiverPilotAddress.Pinned(url, pin), code, host, name)

    /** Leaves the code out, so logging a link never spends it for someone else. */
    override fun toString(): String = "PairingLink(address=$address, host=$host, name=$name)"

    /**
     * This link's computer name for a confirmation prompt or status line: strips Unicode control
     * (`Cc`), format (`Cf`, bidi overrides and isolates included), and line/paragraph separator
     * (`Zl`/`Zp`) characters, falling back to `fallback` when nothing printable remains.
     */
    fun displayName(fallback: String = "this River Pilot"): String = displayPairingName(name).ifEmpty { fallback }

    companion object {
        /**
         * Reads a link of either version with river-pilot-mobile-ffi's reader, the one both apps use, so
         * a link reads the same on every phone.
         */
        fun parse(text: String): PairingLink {
            val read =
                try {
                    parsePairingLink(text)
                } catch (refused: PhoneException.InvalidInput) {
                    throw refusal(refused.reason)
                } catch (failure: PhoneException) {
                    throw PairingLinkProblem("The pairing link can’t be read. Make a new code in River Pilot’s Settings → Phones.")
                } catch (missing: LinkageError) {
                    throw PairingLinkProblem("This build of the River Pilot app can’t read pairing links. Install it again.")
                }
            return when (read) {
                is CoreLink.V1 -> PairingLink(read.url, read.pin, read.code, read.host, read.name)
                is CoreLink.V2 -> PairingLink(read.daemon.kit(), read.code, read.host, read.name)
            }
        }

        /** The reader's reason as a sentence, saying what to do. It never repeats the code. */
        private fun refusal(reason: String): PairingLinkProblem {
            val sentence = reason.replaceFirstChar { it.uppercaseChar() }.trimEnd('.') + "."
            return PairingLinkProblem(
                when {
                    reason == "not a River Pilot pairing link" ->
                        "That isn’t a River Pilot pairing link. Scan the code in River Pilot’s Settings → Phones."
                    "update the River Pilot app" in reason -> sentence
                    else -> "$sentence Make a new code in River Pilot’s Settings → Phones."
                },
            )
        }
    }
}

/** Daemon to phone, before the phone is admitted. */
sealed interface DaemonFrame {
    data class Challenge(
        val protocolVersion: Int,
        val nonce: ByteArray,
    ) : DaemonFrame {
        override fun equals(other: Any?): Boolean =
            other is Challenge && protocolVersion == other.protocolVersion && nonce.contentEquals(other.nonce)

        override fun hashCode(): Int = 31 * protocolVersion + nonce.contentHashCode()
    }

    data class Welcome(
        val device: String,
        val host: HostInfo,
        /** What the River Pilot offers of Iroh; see [IrohOffer]. Older River Pilot instances send none. */
        val iroh: IrohOffer = IrohOffer.None,
    ) : DaemonFrame

    companion object {
        fun parse(text: String): DaemonFrame {
            val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
            return when (val type = frame["type"]?.jsonPrimitive?.content) {
                "challenge" -> {
                    val nonce =
                        frame["nonce"]?.jsonPrimitive?.content?.fromBase64Url()?.takeIf { it.size == Direct.NONCE_BYTES }
                            ?: throw IllegalArgumentException("a challenge nonce of another length")
                    Challenge(frame.getValue("protocol").jsonPrimitive.int, nonce)
                }
                "welcome" ->
                    Welcome(
                        frame.getValue("device").jsonPrimitive.content,
                        RiverPilotJson.decodeFromJsonElement<HostInfo>(frame.getValue("host")),
                        IrohOffer.from(frame["iroh"]),
                    )
                else -> throw IllegalArgumentException("unknown frame $type")
            }
        }
    }
}

/** What a phone pairing for the first time adds to its hello. */
data class PairingClaim(
    val code: String,
    val name: String,
    val platform: String = "android",
) {
    val json: JsonObject
        get() =
            buildJsonObject {
                put("code", code)
                put("name", name)
                put("platform", platform)
            }

    /** Leaves the code out, so logging a claim never spends it for someone else. */
    override fun toString(): String = "PairingClaim(name=$name, platform=$platform)"
}

/** Phone to daemon: the answer to a challenge. */
fun hello(
    publicKey: ByteArray,
    signature: ByteArray,
    pairing: PairingClaim?,
): String =
    buildJsonObject {
        put("type", "hello")
        put("publicKey", publicKey.base64Url())
        put("signature", signature.base64Url())
        if (pairing != null) put("pairing", pairing.json)
    }.toString()

/** This phone's identity to the River Pilot it pairs with: a P-256 key. */
interface DeviceKey {
    /** The uncompressed public point (65 bytes, X9.63). */
    val publicKey: ByteArray

    /** A DER-encoded ECDSA SHA-256 signature over `message`. */
    fun sign(message: ByteArray): ByteArray
}

/** The uncompressed X9.63 point of `key`: `04 ‖ x ‖ y`, 32 bytes each. */
fun x963(key: ECPublicKey): ByteArray {
    fun fixed(value: BigInteger): ByteArray {
        val bytes = value.toByteArray().dropWhile { it == 0.toByte() }.toByteArray()
        require(bytes.size <= 32) { "not a P-256 coordinate" }
        return ByteArray(32 - bytes.size) + bytes
    }
    return byteArrayOf(4) + fixed(key.w.affineX) + fixed(key.w.affineY)
}

/** Signs with `private`; Android's Keystore and plain Java keys alike. */
fun signDer(
    private: PrivateKey,
    message: ByteArray,
): ByteArray =
    Signature.getInstance("SHA256withECDSA").run {
        initSign(private)
        update(message)
        sign()
    }

/** A key in memory: for tests, and the shape the app's Keystore key follows. */
class SoftwareDeviceKey(
    private val pair: KeyPair = generate(),
) : DeviceKey {
    override val publicKey: ByteArray = x963(pair.public as ECPublicKey)

    override fun sign(message: ByteArray): ByteArray = signDer(pair.private, message)

    companion object {
        fun generate(): KeyPair =
            KeyPairGenerator.getInstance("EC").run {
                initialize(ECGenParameterSpec("secp256r1"))
                generateKeyPair()
            }
    }
}

/** Why a daemon would not admit this phone, from the close it sent. */
class DirectRefusal(
    val code: Int,
    val reason: String,
    /**
     * The protocol's reason token for this close, which an Iroh close carries (`revoked`,
     * `reset`, `expired`, `used`, `unknown`, `denied`, `leaked`); null on `wss://`, whose
     * reason is already a sentence.
     */
    val token: String? = null,
) : Exception(
        reason.ifEmpty {
            when (code) {
                Direct.CLOSE_NOT_PAIRED ->
                    if (token == Direct.REASON_RESET) {
                        "This River Pilot’s connection key was reset. Pair this phone again."
                    } else {
                        "This phone isn’t paired with this River Pilot. Pair it again."
                    }
                Direct.CLOSE_CODE_REFUSED ->
                    when (token) {
                        Direct.REASON_EXPIRED -> "This code expired. Make a new one in River Pilot’s Settings → Phones."
                        Direct.REASON_USED -> "This code was already used. Make a new one in River Pilot’s Settings → Phones."
                        else -> "The pairing code expired or was already used. Make a new one in River Pilot’s Settings → Phones."
                    }
                Direct.CLOSE_OFF -> "Phones were turned off on this River Pilot."
                Direct.CLOSE_DENIED ->
                    if (token == Direct.REASON_LEAKED) {
                        "Someone else used this code. Make a new one in River Pilot’s Settings → Phones."
                    } else {
                        "Refused on the computer."
                    }
                Direct.CLOSE_RESTARTING -> "River Pilot is restarting."
                Direct.CERTIFICATE_CHANGED ->
                    "This isn’t the River Pilot this phone paired with: its certificate changed. If phone access was reset on the computer, pair again."
                else -> "River Pilot closed the connection ($code)."
            }
        },
    ) {
    /** Retrying cannot help: the phone was removed, phones were turned off, or the certificate is not the pinned one. */
    val stopsRetrying: Boolean
        get() = code == Direct.CLOSE_NOT_PAIRED || code == Direct.CLOSE_OFF || code == Direct.CERTIFICATE_CHANGED || code == Direct.INCOMPATIBLE

    /** The River Pilot is restarting or updating: the phone dials again at once, with no backoff. */
    val redialsAtOnce: Boolean get() = code == Direct.CLOSE_RESTARTING

    /** What a pairing attempt with `computer` says when this ends it. */
    fun pairingMessage(computer: String): String =
        if (code == Direct.CLOSE_DENIED && token != Direct.REASON_LEAKED && reason.isEmpty()) "Refused on $computer." else message.orEmpty()
}

/** The handshake on a socket that just opened. */
object DirectHandshake {
    suspend fun run(
        connection: WebSocketConnection,
        key: DeviceKey,
        pin: ByteArray,
        claim: PairingClaim?,
    ): DaemonFrame.Welcome {
        try {
            val challenge = DaemonFrame.parse(connection.receive())
            if (challenge !is DaemonFrame.Challenge) throw DirectRefusal(Direct.CLOSE_BAD_HELLO, "River Pilot sent no challenge.")
            if (challenge.protocolVersion != Direct.PROTOCOL) {
                throw DirectRefusal(
                    Direct.CLOSE_BAD_HELLO,
                    "This River Pilot speaks phone protocol ${challenge.protocolVersion}, and this app ${Direct.PROTOCOL}. Update the older one.",
                )
            }
            connection.send(hello(key.publicKey, key.sign(Direct.signedMessage(challenge.nonce, pin)), claim))
            return DaemonFrame.parse(connection.receive()) as? DaemonFrame.Welcome
                ?: throw DirectRefusal(Direct.CLOSE_BAD_HELLO, "River Pilot answered the hello with another challenge.")
        } catch (closed: RelayError.SocketClosed) {
            throw DirectRefusal(closed.code, closed.reason)
        }
    }
}

/**
 * Opens a socket to a paired River Pilot and admits this phone on it, so that
 * `RelayClient` gets a socket that carries the client frames. `claim` is
 * asked on each connect: a pairing code the phone still has to spend.
 */
class DirectOpener(
    private val transport: WebSocketOpener,
    private val key: DeviceKey,
    private val pin: ByteArray,
    private val claim: () -> PairingClaim? = { null },
    private val welcomed: (DaemonFrame.Welcome) -> Unit = {},
    private val refused: (DirectRefusal) -> Unit = {},
) : WebSocketOpener {
    override suspend fun open(request: RelayRequest): WebSocketConnection {
        val connection = openPinned(transport, request, refused)
        try {
            val welcome = DirectHandshake.run(connection, key, pin, claim())
            welcomed(welcome)
            return DirectConnection(connection, refused)
        } catch (error: Exception) {
            connection.close()
            if (error is DirectRefusal) refused(error)
            throw error
        }
    }
}

/** Opens `request`; a certificate other than the pinned one is a refusal that stops retrying. */
internal suspend fun openPinned(
    transport: WebSocketOpener,
    request: RelayRequest,
    refused: (DirectRefusal) -> Unit,
): WebSocketConnection =
    try {
        transport.open(request)
    } catch (rejected: RelayError.CertificateRejected) {
        val refusal = DirectRefusal(Direct.CERTIFICATE_CHANGED, "")
        refused(refusal)
        throw refusal
    }

/**
 * An admitted connection: a close the River Pilot sends later (the phone removed,
 * phones turned off) reads as the refusal it is, as it would at the hello.
 * A WebSocket reports the close as [RelayError.SocketClosed]; an Iroh
 * session as the [DirectRefusal] itself.
 */
private class DirectConnection(
    private val connection: WebSocketConnection,
    private val refused: (DirectRefusal) -> Unit,
    /** Where a fresh connection that won a race goes, for the next open to hand out. */
    private val replaced: (Admission) -> Unit = { it.connection.close() },
    /** On a `wss://` connection whose River Pilot offers Iroh: the move, which returns once it is ready. */
    private val move: (suspend () -> Unit)? = null,
    /**
     * Whether the River Pilot this connection reaches is still the one the link connects to. Once the
     * user pairs another, cancels a pairing or forgets this one, it is not: a fresh connect then
     * replaces the connection rather than racing to keep it.
     */
    private val current: () -> Boolean = { true },
    /** At the swap moment: whether the connection the move made ready is still alive. */
    private val moveAlive: (waited: Boolean) -> Boolean = { true },
) : WebSocketConnection by connection {
    override suspend fun replacement() = move?.invoke() ?: awaitCancellation()

    override fun replacementAlive(waited: Boolean) = moveAlive(waited)

    override val resumable: Boolean get() = connection is Racing && current()

    override suspend fun resume(): Resumed {
        val winner =
            try {
                (connection as Racing).race()
            } catch (refusal: DirectRefusal) {
                throw refusal(refusal)
            }
        if (winner == null) return Resumed.Kept
        replaced(winner)
        return Resumed.Replaced
    }

    /** A ping and a receive can both see the one close; it is reported once. */
    private val reported = AtomicBoolean(false)

    override suspend fun receive(): String =
        try {
            connection.receive()
        } catch (closed: RelayError.SocketClosed) {
            throw refusal(DirectRefusal(closed.code, closed.reason))
        } catch (refusal: DirectRefusal) {
            throw refusal(refusal)
        }

    override suspend fun ping() =
        try {
            connection.ping()
        } catch (closed: RelayError.SocketClosed) {
            throw refusal(DirectRefusal(closed.code, closed.reason))
        } catch (refusal: DirectRefusal) {
            throw refusal(refusal)
        }

    private fun refusal(refusal: DirectRefusal): DirectRefusal {
        if (refusal.stopsRetrying && reported.compareAndSet(false, true)) refused(refusal)
        return refusal
    }
}

/**
 * A connection that can check itself after time away (an Iroh session): it races a ping on
 * itself against a fresh dial to the same River Pilot.
 */
interface Racing {
    /** Null when this connection still answers; else the fresh connection that won, already admitted. */
    suspend fun race(): Admission?
}

/** A connection that hears the River Pilot change where it answers (its relays, lookup or addresses). */
interface MovingRiverPilot {
    /** `moved` hears the Iroh endpoint as the River Pilot now describes it, from now on. */
    fun follow(moved: (RiverPilotAddress.Iroh) -> Unit)
}

/**
 * A pairing code refused, after which the link went back to the River Pilot paired
 * before. Not final: the next connect goes to that River Pilot.
 */
class PairingRefused(
    val refusal: DirectRefusal,
) : java.io.IOException(refusal.message, refusal)

/**
 * The River Pilot this phone paired with: its pinned `wss://` address, its Iroh
 * endpoint, or both, and the ids its welcome gave. None of it is secret.
 */
data class DirectPairing(
    /** Today's pinned `wss://` path, when this River Pilot serves it. */
    val pinned: RiverPilotAddress.Pinned?,
    /** The River Pilot's Iroh endpoint, once this phone has one for it. */
    val iroh: RiverPilotAddress.Iroh?,
    val hostId: String,
    val hostName: String,
    /** The id the daemon gave this phone, from its welcome. */
    val device: String,
    /**
     * Whether this phone connects over Iroh first: once Iroh welcomed it there. False while its
     * River Pilot has not yet, or was rolled back to before Iroh; the endpoint is kept either way, and is
     * the only one this pairing ever dials.
     */
    val irohFirst: Boolean = iroh != null,
    /**
     * The pinned `wss://` path a build of this River Pilot from before Iroh would serve after a rollback,
     * which this build does not: dialled only when Iroh cannot reach the River Pilot and there is no
     * pinned path served now. Each Iroh welcome that names one replaces it; one that names none
     * keeps it.
     */
    val fallback: RiverPilotAddress.Pinned? = null,
) {
    /** A pairing over the pinned `wss://` path alone, as every pairing was before Iroh. */
    constructor(url: String, pin: ByteArray, hostId: String, hostName: String, device: String) :
        this(RiverPilotAddress.Pinned(url, pin), null, hostId, hostName, device)

    init {
        require(pinned != null || iroh != null) { "a pairing names somewhere to connect" }
    }

    /** Where this phone connects first: the River Pilot's Iroh endpoint once it moved there, else its pinned address. */
    val address: RiverPilotAddress get() = if (irohFirst) iroh ?: checkNotNull(pinned) else pinned ?: checkNotNull(iroh)

    /**
     * This pairing as a `wss://` welcome's `offer` leaves it. A River Pilot with no Iroh (rolled back to
     * before it) makes it `wss://`-first again, keeping the endpoint it moved to. The first offer
     * names the endpoint this pairing moves to, once Iroh welcomes it there; later offers of that
     * endpoint bring its latest relays, lookup and addresses. An offer of any other endpoint
     * changes nothing: an offer never re-points a pairing.
     */
    fun offered(offer: IrohOffer?): DirectPairing =
        when (offer) {
            IrohOffer.None -> if (pinned != null) copy(irohFirst = false) else this
            is IrohOffer.Offered ->
                when {
                    iroh == null -> copy(iroh = offer.address, irohFirst = false)
                    offer.address.endpointId == iroh.endpointId -> copy(iroh = offer.address)
                    else -> this
                }
            IrohOffer.Unreadable, null -> this
        }

    /** Whether `welcomed` names the same River Pilot and paired device as this pairing. */
    fun sameIdentityAs(welcomed: DirectPairing): Boolean = welcomed.hostId == hostId && welcomed.device == device

    /**
     * This pairing as a later welcome from the same River Pilot and device describes it: its name, and
     * each address the welcome gives; an address it leaves out is kept. An Iroh welcome, which
     * comes only from the endpoint this pairing dials, makes it Iroh-first.
     */
    fun adopting(welcomed: DirectPairing): DirectPairing {
        if (!sameIdentityAs(welcomed)) return this
        val reached = welcomed.iroh?.takeIf { iroh == null || it.endpointId == iroh.endpointId }
        return copy(
            pinned = welcomed.pinned ?: pinned,
            iroh = reached ?: iroh,
            hostName = welcomed.hostName,
            irohFirst = irohFirst || reached != null,
            fallback = welcomed.fallback ?: fallback,
        )
    }

    /**
     * Whether `welcomed` is this pairing reached on its fallback: a `wss://` welcome on the path a
     * rollback serves, for a pairing with no `wss://` path served now. The fallback is never more
     * than a last resort: only a path the River Pilot serves now can come first.
     */
    fun reachedOnFallback(welcomed: DirectPairing): Boolean =
        pinned == null && fallback != null && welcomed.iroh == null && welcomed.pinned == fallback

    /**
     * As the app saves it. A pairing with a pinned address writes the same `url` and `pin` an
     * older app reads; the Iroh endpoint is a field of its own beside them.
     */
    val json: JsonObject
        get() =
            buildJsonObject {
                pinned?.let {
                    put("url", it.url)
                    put("pin", it.pin.base64Url())
                }
                iroh?.let {
                    put("iroh", it.json)
                    put("irohFirst", irohFirst)
                }
                fallback?.let {
                    put(
                        "fallback",
                        buildJsonObject {
                            put("url", it.url)
                            put("pin", it.pin.base64Url())
                        },
                    )
                }
                put("hostId", hostId)
                put("hostName", hostName)
                put("device", device)
            }

    companion object {
        fun from(json: JsonObject): DirectPairing? =
            runCatching {
                val url = json["url"]?.jsonPrimitive?.content
                val pinned =
                    url?.let {
                        val pin = json.getValue("pin").jsonPrimitive.content.fromBase64Url()?.takeIf { it.size == Direct.PIN_BYTES }
                        RiverPilotAddress.Pinned(it, checkNotNull(pin) { "a saved pin of another length" })
                    }
                val iroh = json["iroh"]?.let { checkNotNull(RiverPilotAddress.Iroh.from(it)) { "an unreadable Iroh endpoint" } }
                // A fallback that does not read, in any part, is dropped, not the pairing: it is only
                // ever a last resort.
                val fallback =
                    runCatching {
                        (json["fallback"] as? JsonObject)?.let { saved ->
                            val fallbackUrl = saved["url"]?.jsonPrimitive?.content?.takeIf { it.startsWith("wss://") }
                            val fallbackPin = saved["pin"]?.jsonPrimitive?.content?.fromBase64Url()?.takeIf { it.size == Direct.PIN_BYTES }
                            if (fallbackUrl != null && fallbackPin != null) RiverPilotAddress.Pinned(fallbackUrl, fallbackPin) else null
                        }
                    }.getOrNull()
                DirectPairing(
                    pinned = pinned,
                    iroh = iroh,
                    hostId = json.getValue("hostId").jsonPrimitive.content,
                    hostName = json.getValue("hostName").jsonPrimitive.content,
                    device = json.getValue("device").jsonPrimitive.content,
                    irohFirst = json["irohFirst"]?.jsonPrimitive?.booleanOrNull ?: (iroh != null),
                    fallback = fallback,
                )
            }.getOrNull()
    }
}

/**
 * Where `RelayClient` connects: the River Pilot this phone paired with, or the one
 * a pairing link names while its code is spent. It opens each connection to
 * that River Pilot on the route its address takes (`routes`): today's pinned
 * `wss://`, or Iroh. Either way the River Pilot admits this phone by its key.
 * Pairing keeps the River Pilot paired before until the new one welcomes the
 * phone, and goes back to it when the code is refused.
 */
class DirectLink(
    saved: DirectPairing?,
    private val routes: (RiverPilotAddress) -> DirectRoute,
    /**
     * Whether a pairing moves to Iroh when its River Pilot offers it over `wss://`. A one-off
     * connection, as a pending removal makes, does not.
     */
    private val moves: Boolean = true,
    /**
     * Told that the phone has no use, for now, for the Iroh endpoint of the River Pilot `endpointId`:
     * Iroh did not get through there (a dial beside `wss://`, or a moved pairing's that fell back),
     * or the River Pilot was rolled back to before Iroh. The app stops it; the next dial starts it again.
     */
    private val irohIdle: (endpointId: String) -> Unit = {},
    private val events: (Event) -> Unit,
) : WebSocketOpener {
    /** A link whose River Pilot instances are all reached over the pinned `wss://` path. */
    constructor(
        saved: DirectPairing?,
        key: () -> DeviceKey,
        transport: (pin: ByteArray) -> WebSocketOpener,
        events: (Event) -> Unit,
    ) : this(saved, pinnedRoutes(key, transport), true, events = events)

    sealed interface Event {
        /** A pairing link's River Pilot welcomed this phone: save `pairing`. */
        data class Paired(
            val pairing: DirectPairing,
        ) : Event

        /** A pairing link's code was refused; nothing was paired. */
        data class PairingFailed(
            val reason: String,
            /** Whether a River Pilot paired before is used again. */
            val restored: Boolean,
        ) : Event

        /**
         * The computer asks its user to Allow this phone, beside `digits`, which this phone
         * shows: the six digits of this connection's check. Null once that connection is gone;
         * the next one that asks shows new digits.
         */
        data class Confirm(
            val digits: String?,
        ) : Event {
            override fun toString(): String = "Confirm(${if (digits == null) "gone" else "shown"})"
        }

        /** The paired River Pilot now answers as `pairing` says (a new name, relays or addresses): save it. */
        data class Updated(
            val pairing: DirectPairing,
        ) : Event

        /**
         * The paired River Pilot removed this phone: forget `pairing`. `keyReset` says it was the
         * River Pilot's connection key that was reset, which ends every phone's pairing.
         */
        data class Removed(
            val pairing: DirectPairing,
            val keyReset: Boolean = false,
        ) : Event

        /**
         * The paired River Pilot turned phones off, or answered with another
         * certificate: connecting again waits for the user, not the network.
         */
        data class Suspended(
            val reason: String,
        ) : Event
    }

    private class Target(
        /** Where it answers; a welcome or the River Pilot itself may move it. */
        @Volatile var address: RiverPilotAddress,
        /** What the user calls this River Pilot: its name in the pairing, or in the link. */
        val name: String,
        /** The pairing this target is, once welcomed; later welcomes keep it current. */
        @Volatile var pairing: DirectPairing?,
        /** The code still to spend, and the River Pilot to go back to if it is refused. */
        val claim: java.util.concurrent.atomic.AtomicReference<PairingClaim?>,
        val previous: Target?,
        /**
         * An attempt to spend the code got no answer: it may still have
         * spent it, its welcome lost on the way.
         */
        val unanswered: java.util.concurrent.atomic.AtomicBoolean = java.util.concurrent.atomic.AtomicBoolean(false),
    )

    /** Every change of `target` holds it, and `events` is called under it. */
    private val lock = Any()

    /**
     * A connection to `target` the next open hands out instead of dialling: one that won a race,
     * or the Iroh connection this phone moved to. `welcomed` is what its welcome said, saved as the
     * pairing when it is handed out.
     */
    private class Handoff(val target: Target, val connection: WebSocketConnection, val welcomed: DirectPairing)

    private var handoff: Handoff? = null

    /** Counts the phone's network changes, so a dial can tell whether one came while it ran. */
    private val networkChanges = MutableStateFlow(0L)

    /**
     * The count of network changes when Iroh last could not reach the River Pilot (a fallback, or a dial
     * beside `wss://`), or null since it last got through, since the last network change, or since
     * launch. While it is set, no connection's welcome dials Iroh beside `wss://`: the first after
     * the next network change does.
     */
    @Volatile private var irohFailedAt: Long? = null

    /** The target the open in flight is for. */
    @Volatile private var opening: Target? = null

    /**
     * A pairing over Iroh holds its open: while it waits for the computer's Allow, a cancel would
     * end the attempt there and close the code, so coming back to the app keeps it. Once the
     * user cancels it, or pairs elsewhere, the target changes and it is cancelled.
     */
    override val holdsOpening: Boolean
        get() =
            synchronized(lock) {
                val pairing = opening
                pairing != null && pairing === target && pairing.claim.get() != null && pairing.address is RiverPilotAddress.Iroh
            }

    /**
     * The phone's network changed. Iroh that could not get through may now: the mark that it
     * failed goes, and the next connection's welcome, the fresh `wss://` socket a switch opens,
     * dials it, once, beside it. Nothing dials here, so one change never makes two dials.
     */
    fun networkChanged() {
        networkChanges.update { it + 1 }
        irohFailedAt = null
    }

    /**
     * Iroh could not get through on a dial begun at network change `changes`. A change since then
     * means the dial ran on the network before it: it marks nothing, so the first connection on
     * the new one still dials.
     */
    private fun failedSince(changes: Long) {
        if (networkChanges.value == changes) irohFailedAt = changes
    }

    @Volatile private var target: Target? = saved?.let { settled(it) }

    /**
     * Counts the changes of the River Pilot this link connects to. `events` runs
     * right after the change it reports, under the same lock, so the epoch it
     * reads there is that event's: one applied later, after another change,
     * is stale.
     */
    @Volatile var epoch: Long = 0
        private set

    /** The link at one moment, read whole under its lock. */
    data class Snapshot(
        /** The River Pilot paired: the one used now, or the one to go back to while a code is spent. */
        val settled: DirectPairing?,
        /** Whether a pairing code is being spent. */
        val attempting: Boolean,
        val epoch: Long,
    )

    fun snapshot(): Snapshot =
        synchronized(lock) {
            val current = target
            val attempting = current?.claim?.get() != null
            Snapshot(if (attempting) current?.previous?.pairing else current?.pairing, attempting, epoch)
        }

    /** Holds `lock`. */
    private fun change(next: Target?) {
        target = next
        epoch += 1
        handoff?.connection?.close()
        handoff = null
    }

    /** Whether a pairing code is being spent now. */
    val pairing: Boolean get() = target?.claim?.get() != null

    /** Spends `link`'s code on the next connect, as `deviceName`. */
    fun pair(
        link: PairingLink,
        deviceName: String,
    ) {
        synchronized(lock) {
            val settled = target?.let { if (it.claim.get() != null) it.previous else it }
            change(
                Target(
                    link.address,
                    link.displayName(""),
                    null,
                    java.util.concurrent.atomic.AtomicReference(PairingClaim(link.code, deviceName)),
                    settled,
                ),
            )
        }
    }

    /** Stops spending a code; the River Pilot paired before, if any, is used again. */
    fun cancelPairing() {
        synchronized(lock) {
            val current = target ?: return
            if (current.claim.get() != null) change(current.previous)
        }
    }

    /** Forgets every River Pilot: the next connect is refused as not paired. */
    fun forget() {
        synchronized(lock) { change(null) }
    }

    /** It keeps the connect deadline itself, on the routes that have one. */
    override val boundsItsOwnOpens: Boolean get() = true

    override suspend fun open(request: RelayRequest): WebSocketConnection {
        synchronized(lock) {
            val ready = handoff
            handoff = null
            if (ready != null) {
                val saved = ready.target.pairing
                val matches = saved == null || saved.sameIdentityAs(ready.welcomed)
                if (ready.target === target && matches && !ready.connection.ended) {
                    // Handed out: a race's winner, or the Iroh connection this phone moved to,
                    // which it now saves as its pairing.
                    saved?.let { update(ready.target, it.adopting(ready.welcomed)) }
                    return ready.connection
                }
                ready.connection.close()
            }
        }
        val chosen = target ?: throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "This phone isn’t paired with a River Pilot yet.")
        opening = chosen
        val saved = chosen.pairing
        // The pinned `wss://` path served now, else the one a rollback to before Iroh would serve.
        val back = saved?.pinned ?: saved?.fallback
        if (chosen.claim.get() != null || saved?.iroh == null || !saved.irohFirst || back == null) return open(chosen, chosen.address, request)
        // On Iroh, with a `wss://` path kept: Iroh first, and that path only when Iroh cannot
        // reach the River Pilot. Any refusal stands.
        val changes = networkChanges.value
        return try {
            open(chosen, saved.iroh, request).also { irohFailedAt = null }
        } catch (unreachable: RelayError.NoPath) {
            failedSince(changes)
            irohIdle(saved.iroh.endpointId)
            open(chosen, back, request)
        }
    }

    private suspend fun open(
        chosen: Target,
        address: RiverPilotAddress,
        request: RelayRequest,
    ): WebSocketConnection {
        val route = routes(address)
        return if (route.hasConnectDeadline) {
            withTimeout(request.timeoutMillis) { open(chosen, route, request) }
        } else {
            open(chosen, route, request)
        }
    }

    private suspend fun open(
        chosen: Target,
        route: DirectRoute,
        request: RelayRequest,
    ): WebSocketConnection {
        val claim = chosen.claim.get()
        try {
            return attempt(chosen, route, claim, claim, request)
        } catch (refusal: DirectRefusal) {
            // An earlier attempt that got no answer may still have spent the
            // code, its welcome lost on the way: the River Pilot then knows this
            // phone's key, and admits it by the key alone. A code refused
            // with no such attempt before is a refusal.
            if (claim == null || refusal.code != Direct.CLOSE_CODE_REFUSED || !chosen.unanswered.get()) {
                throw refused(chosen, claim, refusal)
            }
            try {
                return attempt(chosen, route, claim, null, request)
            } catch (byKey: DirectRefusal) {
                throw refused(chosen, claim, if (byKey.code == Direct.CLOSE_NOT_PAIRED) refusal else byKey)
            }
        }
    }

    /**
     * One connection to `chosen` on `route`, admitted with this phone's key
     * and a hello that carries `sent`. `claim` is the code `chosen` still has
     * to spend, which a welcome spends.
     */
    private suspend fun attempt(
        chosen: Target,
        route: DirectRoute,
        claim: PairingClaim?,
        sent: PairingClaim?,
        request: RelayRequest,
    ): WebSocketConnection {
        var confirming = false
        var admission: Admission? = null
        try {
            admission =
                route.admit(request, sent) { digits ->
                    confirming = confirm(chosen, claim, digits) || confirming
                }
            val admitted =
                admit(chosen, claim, admission.pairing, admission.offer) ?: throw java.io.IOException("Another pairing took this one’s place.")
            // A River Pilot rolled back to before Iroh: the endpoint this pairing has for it waits.
            if (admission.offer == IrohOffer.None) admitted.pairing?.iroh?.let { irohIdle(it.endpointId) }
            return admitted(admitted, admission.connection, mover(admitted, admission.offer, request))
        } catch (error: Exception) {
            admission?.connection?.close()
            if (claim != null && error !is DirectRefusal) {
                chosen.unanswered.set(true)
                // The connection that showed digits is gone: the next one that asks shows its own.
                if (confirming) confirm(chosen, claim, null)
            }
            throw error
        }
    }

    /**
     * Tells the app the digits of the attempt to spend `claim` at `chosen`, or that they are
     * gone, while that attempt is still the one under way. Returns whether it told.
     */
    private fun confirm(
        chosen: Target,
        claim: PairingClaim?,
        digits: String?,
    ): Boolean =
        synchronized(lock) {
            if (claim == null || target !== chosen || chosen.claim.get() !== claim) return false
            events(Event.Confirm(digits))
            true
        }

    /**
     * The target `pairing` admits this connection to: `chosen`, or the
     * pairing its code made. Null when `chosen` was replaced or cancelled
     * meanwhile; that connection is closed.
     */
    private fun admit(
        chosen: Target,
        claim: PairingClaim?,
        pairing: DirectPairing,
        offer: IrohOffer?,
    ): Target? =
        synchronized(lock) {
            if (target !== chosen) return null
            if (claim == null) {
                val saved = chosen.pairing
                if (saved != null && !saved.sameIdentityAs(pairing)) {
                    throw RelayError.NoPath("another River Pilot answered where ${saved.hostName} was expected")
                }
            }
            // No Iroh there (rolled back): an earlier failure of Iroh was the River Pilot's, not the
            // network's, so its next offer is tried at once.
            if (offer == IrohOffer.None) irohFailedAt = null
            if (claim == null) {
                chosen.pairing?.let { saved ->
                    val reached = saved.adopting(pairing).offered(offer)
                    // Reached on the fallback a rollback serves: it never becomes the pairing's
                    // path, which a build updated again does not serve. The pairing stays
                    // Iroh-first, and is back on Iroh by itself once the River Pilot is updated again.
                    update(chosen, if (saved.reachedOnFallback(pairing)) reached.copy(pinned = saved.pinned, irohFirst = saved.irohFirst) else reached)
                }
                return chosen
            }
            chosen.claim.set(null)
            val paired = pairing.offered(offer)
            val next = settled(paired)
            change(next)
            events(Event.Paired(paired))
            next
        }

    /** `connection`, admitted to `target`: what it hears of the River Pilot reaches the link. */
    private fun admitted(
        target: Target,
        connection: WebSocketConnection,
        move: (suspend () -> Unit)? = null,
    ): WebSocketConnection {
        (connection as? MovingRiverPilot)?.follow { moved ->
            synchronized(lock) {
                val saved = target.pairing ?: return@synchronized
                if (this.target === target && saved.iroh?.endpointId == moved.endpointId) update(target, saved.copy(iroh = moved))
            }
        }
        return DirectConnection(
            connection,
            { refusal -> removed(target, refusal) },
            { winner -> handOff(target, winner) },
            move,
            { synchronized(lock) { this.target === target } },
            { waited -> moveAlive(target, waited) },
        )
    }

    /**
     * The move to Iroh of a `wss://` connection to `target` whose River Pilot offers it: a dial to the
     * offered endpoint beside the connection, which keeps working meanwhile. Once Iroh welcomes the
     * phone, the move is ready, and the client swaps to it as soon as no call is in flight. The
     * dial goes at once, unless Iroh already failed since the last network change (a fallback, or
     * an earlier dial); one that does not get through leaves the phone on `wss://`, and the first
     * connection after the next network change tries again: one dial per welcome, with no timer.
     * Null when there is nothing to move to.
     */
    private fun mover(
        target: Target,
        offer: IrohOffer?,
        request: RelayRequest,
    ): (suspend () -> Unit)? {
        if (!moves || offer !is IrohOffer.Offered) return null
        // Only the endpoint the pairing names: an offer of another is never dialled.
        val endpoint = offer.address.endpointId
        if (target.pairing?.iroh?.endpointId != endpoint) return null
        return {
            // Failed since the last network change: this connection dials no more.
            if (irohFailedAt != null) awaitCancellation()
            // The pairing's latest relays, lookup and addresses for that endpoint.
            val address = synchronized(lock) { target.pairing?.iroh?.takeIf { it.endpointId == endpoint } } ?: awaitCancellation()
            // One dial per connection: one that does not get through leaves the next to the first
            // connection after a network change, so one change never makes two dials.
            if (!moveBeside(target, address, request)) awaitCancellation()
        }
    }

    /**
     * One dial to `address` beside the `wss://` connection to `target`; true once the move is
     * ready. False when it did not get through, or Iroh welcomed another River Pilot or device there:
     * either way the first connection after the next network change tries again. A `target` no
     * longer used ends the move.
     */
    private suspend fun moveBeside(
        target: Target,
        address: RiverPilotAddress.Iroh,
        request: RelayRequest,
    ): Boolean {
        val changes = networkChanges.value
        val admission =
            try {
                routes(address).admit(request, null) {}
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // Unreachable, or refused: the `wss://` path stays, and speaks for the River Pilot.
                failedSince(changes)
                irohIdle(address.endpointId)
                return false
            }
        val moved =
            synchronized(lock) {
                val saved = target.pairing
                when {
                    this.target !== target || saved == null -> null
                    // Only the River Pilot and the device this phone is paired as.
                    admission.pairing.hostId != saved.hostId || admission.pairing.device != saved.device -> {
                        admission.connection.close()
                        failedSince(changes)
                        false
                    }
                    else -> {
                        irohFailedAt = null
                        handoff?.connection?.close()
                        handoff = Handoff(target, admitted(target, admission.connection), admission.pairing)
                        true
                    }
                }
            }
        if (moved == false) irohIdle(address.endpointId)
        if (moved != null) return moved
        // Paired elsewhere, cancelled or forgotten meanwhile: this connection is on its way out.
        admission.connection.close()
        awaitCancellation()
    }

    /**
     * At the swap moment: whether the Iroh connection the move made ready for `target` is still
     * alive. One the River Pilot closed while calls were in flight (unread meanwhile, so QUIC's window
     * filled) is dropped, with no failure counted and nothing saved, and the move dials again at
     * once: the phone is idle now. One that had already ended when it was ready with the phone
     * idle counts as Iroh failing, as any other failure does: the next dial waits for the next
     * network change. No dial follows another with no call or network change between them.
     */
    private fun moveAlive(
        target: Target,
        waited: Boolean,
    ): Boolean {
        val failed =
            synchronized(lock) {
                val ready = handoff
                if (ready == null || ready.target !== target || !ready.connection.ended) return true
                handoff = null
                ready.connection.close()
                if (!waited) irohFailedAt = networkChanges.value
                !waited
            }
        // Iroh failed there until the next network change: its endpoint waits meanwhile.
        if (failed) target.pairing?.iroh?.let { irohIdle(it.endpointId) }
        return false
    }

    /** A connection that won a race for `target`, for the next open, if `target` is still the one used. */
    private fun handOff(
        target: Target,
        winner: Admission,
    ) {
        synchronized(lock) {
            if (this.target !== target) {
                winner.connection.close()
                return
            }
            val saved = target.pairing
            if (saved != null && !saved.sameIdentityAs(winner.pairing)) {
                winner.connection.close()
                throw RelayError.NoPath("another River Pilot answered where ${saved.hostName} was expected")
            }
            handoff?.connection?.close()
            handoff = Handoff(target, admitted(target, winner.connection), winner.pairing)
        }
    }

    /** Holds `lock`. Saves `pairing` as what `target` now is, when it changed. */
    private fun update(
        target: Target,
        pairing: DirectPairing,
    ) {
        if (pairing == target.pairing) return
        target.pairing = pairing
        target.address = pairing.address
        events(Event.Updated(pairing))
    }

    /**
     * A refusal of `chosen`'s handshake, of its code or of its pairing, and
     * what `open` throws for it. A refused code that sends the link back to
     * the River Pilot paired before throws [PairingRefused], which `RelayClient`
     * retries like any failure: its next connect goes to that River Pilot, however
     * final the refusal was for the new one.
     */
    private fun refused(
        chosen: Target,
        claim: PairingClaim?,
        refusal: DirectRefusal,
    ): Exception {
        if (claim == null) {
            removed(chosen, refusal)
            return refusal
        }
        synchronized(lock) {
            if (target !== chosen) return refusal
            change(chosen.previous)
            events(Event.PairingFailed(refusal.pairingMessage(chosen.name), chosen.previous != null))
            return if (chosen.previous != null) PairingRefused(refusal) else refusal
        }
    }

    /** What `refusal` from the River Pilot `chosen` means, if it is still the one paired. */
    private fun removed(
        chosen: Target?,
        refusal: DirectRefusal,
    ) {
        val pairing = chosen?.pairing ?: return
        if (!refusal.stopsRetrying) return
        synchronized(lock) {
            if (target !== chosen) return
            if (refusal.code == Direct.CLOSE_NOT_PAIRED) {
                change(null)
                events(Event.Removed(pairing, keyReset = refusal.token == Direct.REASON_RESET))
            } else {
                events(Event.Suspended(refusal.message.orEmpty()))
            }
        }
    }

    private companion object {
        fun settled(pairing: DirectPairing) =
            Target(pairing.address, pairing.hostName, pairing, java.util.concurrent.atomic.AtomicReference(null), null)

        /** Routes for a link that knows only the pinned `wss://` path. */
        fun pinnedRoutes(
            key: () -> DeviceKey,
            transport: (pin: ByteArray) -> WebSocketOpener,
        ): (RiverPilotAddress) -> DirectRoute =
            { address ->
                when (address) {
                    is RiverPilotAddress.Pinned -> PinnedRoute(address, transport(address.pin), key)
                    is RiverPilotAddress.Iroh -> throw DirectRefusal(Direct.CLOSE_BAD_HELLO, "This build of River Pilot can’t connect over Iroh.")
                }
            }
    }
}
