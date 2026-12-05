package ai.river.pilot.kit

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement

/**
 * The one JSON configuration for the wire, as `JSONCoding` is on iOS: keys as
 * declared, unknown keys ignored, absent optionals left out.
 */
val RiverPilotJson: Json =
    Json {
        ignoreUnknownKeys = true
        explicitNulls = false
        encodeDefaults = true
    }

inline fun <reified T> JsonElement.decode(): T = RiverPilotJson.decodeFromJsonElement(this)

inline fun <reified T> T.toJson(): JsonElement = RiverPilotJson.encodeToJsonElement(this)
