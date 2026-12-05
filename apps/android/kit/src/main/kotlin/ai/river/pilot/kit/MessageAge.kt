package ai.river.pilot.kit

import java.time.Instant
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale

/** How old a message is, as the transcript says under it. */
object MessageAge {
    private const val SECOND = 1_000L
    private const val MINUTE = 60 * SECOND
    private const val HOUR = 60 * MINUTE

    /** Platforms supply translated copy while sharing the same age and refresh boundaries. */
    class Labels(
        val now: String = "now",
        val secondsAgo: (Int) -> String = { "${it}s ago" },
        val minutesAgo: (Int) -> String = { "${it}m ago" },
        val shortMinutes: (Int) -> String = { "${it}m" },
        val yesterday: (String) -> String = { "Yesterday, $it" },
        val dateAndTime: (String, String) -> String = { date, time -> "$date, $time" },
    )

    private val defaultLabels = Labels()

    private fun sent(at: String?): Long? = at?.let { runCatching { OffsetDateTime.parse(it).toInstant().toEpochMilli() }.getOrNull() }

    /** A host whose clock runs ahead sends a time in the future: that is no age at all. */
    private fun age(
        sent: Long,
        nowMillis: Long,
    ) = (nowMillis - sent).coerceAtLeast(0)

    /**
     * The age under an hour, then the hour the message was sent, with the day once that is not
     * today. Null when the message carries no time.
     */
    fun label(
        at: String?,
        nowMillis: Long,
        zone: ZoneId,
        hour24: Boolean,
        locale: Locale = Locale.getDefault(),
        labels: Labels = defaultLabels,
    ): String? {
        val sent = sent(at) ?: return null
        val age = age(sent, nowMillis)
        if (age < 5 * SECOND) return labels.now
        if (age < MINUTE) return labels.secondsAgo((age / SECOND).toInt())
        if (age < HOUR) return labels.minutesAgo((age / MINUTE).toInt())
        val local = Instant.ofEpochMilli(sent).atZone(zone)
        val today = Instant.ofEpochMilli(nowMillis).atZone(zone).toLocalDate()
        val time = DateTimeFormatter.ofPattern(if (hour24) "H:mm" else "h:mm a", locale).format(local)
        val day = local.toLocalDate()
        return when {
            day == today -> time
            day == today.minusDays(1) -> labels.yesterday(time)
            else -> labels.dateAndTime(DateTimeFormatter.ofPattern(if (day.year == today.year) "MMM d" else "MMM d, yyyy", locale).format(local), time)
        }
    }

    /** A compact sidebar timestamp. Android supplies locale-ordered time and month/day patterns. */
    fun sidebarLabel(
        at: String?, nowMillis: Long, zone: ZoneId, clock: DateTimeFormatter, monthDay: DateTimeFormatter,
        labels: Labels = defaultLabels,
    ): String? {
        val sent = sent(at) ?: return null
        val age = age(sent, nowMillis)
        if (age < MINUTE) return labels.now
        if (age < HOUR) return labels.shortMinutes((age / MINUTE).toInt())
        val date = Instant.ofEpochMilli(sent).atZone(zone)
        val today = Instant.ofEpochMilli(nowMillis).atZone(zone).toLocalDate()
        return when {
            date.toLocalDate() == today -> date.format(clock)
            age < 6 * 24 * HOUR -> date.dayOfWeek.getDisplayName(java.time.format.TextStyle.SHORT, monthDay.locale)
            else -> date.format(monthDay)
        }
    }

    /** How long `label` keeps its value: a second, a minute, or until midnight. */
    fun changesIn(
        at: String?,
        nowMillis: Long,
        zone: ZoneId,
        sidebar: Boolean = false,
    ): Long? {
        val sent = sent(at) ?: return null
        val age = age(sent, nowMillis)
        if (sidebar) {
            if (age < HOUR) return (sent - nowMillis).coerceAtLeast(0) + MINUTE - age % MINUTE
            val today = Instant.ofEpochMilli(nowMillis).atZone(zone).toLocalDate()
            if (Instant.ofEpochMilli(sent).atZone(zone).toLocalDate() != today) {
                return (6 * 24 * HOUR - age).takeIf { it > 0 }
            }
        }
        if (age < MINUTE) return SECOND - age % SECOND
        if (age < HOUR) return MINUTE - age % MINUTE
        val now = Instant.ofEpochMilli(nowMillis).atZone(zone)
        return now.toLocalDate().plusDays(1).atStartOfDay(zone).toInstant().toEpochMilli() - nowMillis
    }
}
