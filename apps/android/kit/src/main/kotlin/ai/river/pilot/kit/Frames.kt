package ai.river.pilot.kit

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put

// Mirrors `crates/relay-protocol/src/frames.rs`. Fields the phone never
// reads are not declared; unknown JSON keys are ignored on decode.

@Serializable
data class HostInfo(
    val id: String,
    val name: String,
    @SerialName("protocol") val protocolVersion: Int,
    val version: String,
)

/** River Pilot to phone, after the handshake (`Direct.kt`). */
sealed interface RelayToClient {
    data class Hosts(val hosts: List<HostInfo>) : RelayToClient

    data class Result(val host: String, val id: Long, val result: JsonElement) : RelayToClient

    data class Error(val host: String, val id: Long, val error: String) : RelayToClient

    data class Event(val host: String, val event: String, val payload: JsonElement) : RelayToClient

    companion object {
        /** Throws on a frame that is not one of the four types, as the iOS decoder does. */
        fun parse(text: String): RelayToClient = from(RiverPilotJson.parseToJsonElement(text))

        fun from(element: JsonElement): RelayToClient {
            val frame = element.jsonObject
            fun field(name: String): JsonElement = frame[name] ?: throw IllegalArgumentException("frame has no $name")

            fun string(name: String): String = field(name).jsonPrimitive.also { require(it.isString) { "$name is not a string" } }.content
            return when (val type = string("type")) {
                "hosts" -> Hosts(field("hosts").decode())
                "result" -> Result(string("host"), field("id").jsonPrimitive.long, field("result"))
                "error" -> Error(string("host"), field("id").jsonPrimitive.long, string("error"))
                "event" -> Event(string("host"), string("event"), field("payload"))
                else -> throw IllegalArgumentException("unknown frame type $type")
            }
        }
    }
}

/** Phone to River Pilot. */
data class ClientCall(
    val host: String,
    val id: Long,
    val call: String,
    val args: JsonElement,
) {
    val json: JsonObject
        get() =
            buildJsonObject {
                put("type", "call")
                put("host", host)
                put("id", id)
                put("call", call)
                put("args", args)
            }
}
