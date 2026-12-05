package ai.river.pilot.kit

import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * How a phone looks up where an Iroh endpoint is now: n0's public lookup, none, or the River Pilot's own
 * server. It mirrors river-pilot-mobile-ffi's `Lookup`.
 */
sealed interface Lookup {
    data object Public : Lookup

    data object None : Lookup

    data class Custom(val url: String) : Lookup

    /** As a pairing saves it: `public`, `none`, or the server's URL. */
    val saved: String
        get() =
            when (this) {
                Public -> "public"
                None -> "none"
                is Custom -> url
            }

    companion object {
        fun fromSaved(text: String): Lookup =
            when (text) {
                "public" -> Public
                "none" -> None
                else -> Custom(text)
            }
    }
}

/** Where a paired River Pilot answers. */
sealed interface RiverPilotAddress {
    /** Today's `wss://<address>:<port>/client`, trusted by the SHA-256 of its certificate's key. */
    class Pinned(val url: String, val pin: ByteArray) : RiverPilotAddress {
        override fun equals(other: Any?): Boolean =
            other is Pinned && url == other.url && pin.contentEquals(other.pin)

        override fun hashCode(): Int = 31 * url.hashCode() + pin.contentHashCode()

        override fun toString(): String = "Pinned(url=$url)"
    }

    /**
     * A River Pilot's Iroh endpoint, as river-pilot-mobile-ffi's `DaemonAddress` names it: its endpoint id, the
     * relays and lookup it uses, and the addresses (`ip:port`) to try directly. None of it is
     * secret; the endpoint id is verified in the handshake.
     */
    data class Iroh(
        val endpointId: String,
        val relays: List<String>,
        val lookup: Lookup,
        val addrs: List<String>,
    ) : RiverPilotAddress {
        val json: JsonObject
            get() = buildJsonObject {
                put("endpointId", endpointId)
                put("relays", buildJsonArray { relays.forEach { add(JsonPrimitive(it)) } })
                put("lookup", lookup.saved)
                put("addrs", buildJsonArray { addrs.forEach { add(JsonPrimitive(it)) } })
            }

        companion object {
            fun from(json: JsonElement): Iroh? =
                runCatching {
                        val fields = json.jsonObject
                        Iroh(
                            endpointId = fields.getValue("endpointId").jsonPrimitive.content,
                            relays =
                                fields["relays"]
                                    ?.jsonArray
                                    ?.map { it.jsonPrimitive.content }
                                    .orEmpty(),
                            lookup =
                                Lookup.fromSaved(fields.getValue("lookup").jsonPrimitive.content),
                            addrs =
                                fields["addrs"]
                                    ?.jsonArray
                                    ?.map { it.jsonPrimitive.content }
                                    .orEmpty(),
                        )
                    }
                    .getOrNull()
        }
    }
}

/**
 * What a `wss://` welcome says of Iroh. A River Pilot that serves phones over Iroh offers its endpoint
 * there, inside the pinned TLS and after the device key's hello, so no one on the path can put
 * another in its place.
 */
sealed interface IrohOffer {
    /** No `iroh`: a River Pilot from before Iroh, or rolled back to one. */
    data object None : IrohOffer

    /** An `iroh` this app cannot read, or the native core would not dial: it changes nothing. */
    data object Unreadable : IrohOffer

    data class Offered(val address: RiverPilotAddress.Iroh) : IrohOffer

    companion object {
        /**
         * The welcome's `iroh` field: `{endpoint, relays, lookup, addrs}`, with the relays as URLs,
         * and the lookup as `public`, `none` or its server's URL. Only an address the native core
         * would dial is taken ([dialable]): one it would refuse could otherwise suspend a moved
         * pairing.
         */
        fun from(field: JsonElement?): IrohOffer {
            if (field == null || field is JsonNull) return None
            return runCatching {
                    val fields = field.jsonObject
                    val endpoint = fields.getValue("endpoint").jsonPrimitive.content
                    require(endpoint.isNotEmpty())
                    Offered(
                        RiverPilotAddress.Iroh(
                            endpointId = endpoint,
                            relays =
                                fields["relays"]
                                    ?.jsonArray
                                    ?.map { it.jsonPrimitive.content }
                                    .orEmpty(),
                            lookup =
                                Lookup.fromSaved(fields.getValue("lookup").jsonPrimitive.content),
                            addrs =
                                fields["addrs"]
                                    ?.jsonArray
                                    ?.map { it.jsonPrimitive.content }
                                    .orEmpty(),
                        )
                    )
                }
                .getOrElse { Unreadable }
                .let { offer ->
                    if (offer is Offered && !offer.address.dialable()) Unreadable else offer
                }
        }
    }
}

/**
 * A connection a River Pilot admitted this phone on, and the pairing its welcome describes; on the
 * `wss://` path, also what the welcome offers of Iroh (null on Iroh itself).
 */
class Admission(
    val connection: WebSocketConnection,
    val pairing: DirectPairing,
    val offer: IrohOffer? = null,
)

/**
 * One way to reach a River Pilot and be admitted there: today's pinned `wss://`, or Iroh. `DirectLink`
 * picks the route for the address it connects to; whatever the route, the connection it returns
 * carries the same client frames to `RelayClient`.
 */
interface DirectRoute {
    /**
     * Whether an attempt on this route has the client's connect deadline
     * (`RelayTiming.connectTimeout`). The `wss://` path keeps it. An Iroh dial, pairing included,
     * has none: only QUIC's idle timeout and a cancel end it.
     */
    val hasConnectDeadline: Boolean

    /**
     * Opens a connection to the River Pilot and says hello with this phone's key, spending `claim` when
     * there is one. `confirm` hears the digits this phone shows while the computer asks the user to
     * Allow it, each time a connection asks. Returns once the River Pilot welcomes the phone; throws
     * [DirectRefusal] when it refuses, and anything else when it cannot be reached. A cancel ends
     * the attempt and releases its connection.
     */
    suspend fun admit(
        request: RelayRequest,
        claim: PairingClaim?,
        confirm: (digits: String) -> Unit,
    ): Admission
}

/**
 * Today's path: a WebSocket to `address`, trusting only its pinned certificate, then the challenge
 * and the signed hello (`DirectHandshake`).
 */
class PinnedRoute(
    private val address: RiverPilotAddress.Pinned,
    private val transport: WebSocketOpener,
    private val key: () -> DeviceKey,
) : DirectRoute {
    override val hasConnectDeadline: Boolean
        get() = true

    override suspend fun admit(
        request: RelayRequest,
        claim: PairingClaim?,
        confirm: (digits: String) -> Unit,
    ): Admission {
        val connection = openPinned(transport, request.copy(url = address.url)) {}
        try {
            val welcome = DirectHandshake.run(connection, key(), address.pin, claim)
            return Admission(
                connection,
                DirectPairing(address, null, welcome.host.id, welcome.host.name, welcome.device),
                welcome.iroh,
            )
        } catch (error: Exception) {
            connection.close()
            throw error
        }
    }
}

/**
 * Strips Unicode control (`Cc`), format (`Cf`, including bidi overrides like RLO/LRO and isolates),
 * and line/paragraph separator (`Zl`/`Zp`) code points from `raw` and trims whitespace, so an
 * untrusted computer name from a pairing link cannot spoof or split a confirmation prompt.
 */
fun displayPairingName(raw: String): String {
    val clean = StringBuilder(raw.length)
    var index = 0
    while (index < raw.length) {
        val codePoint = raw.codePointAt(index)
        index += Character.charCount(codePoint)
        when (Character.getType(codePoint).toByte()) {
            Character.CONTROL,
            Character.FORMAT,
            Character.LINE_SEPARATOR,
            Character.PARAGRAPH_SEPARATOR -> Unit
            else -> clean.appendCodePoint(codePoint)
        }
    }
    return clean.toString().trim()
}
