package ai.river.pilot.kit

import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** What the transcript says under a message about its age, and when that next changes. */
class MessageAgeTest {
    private val utc = ZoneId.of("UTC")
    private val now = Instant.parse("2027-01-15T12:00:00Z").toEpochMilli()

    private fun ago(millis: Long) = Instant.ofEpochMilli(now - millis).toString()

    private fun label(
        at: String?,
        zone: ZoneId = utc,
        hour24: Boolean = true,
    ) = MessageAge.label(at, now, zone, hour24, Locale.US)

    @Test
    fun sidebarUsesMinutesThenLocalClockWeekdayAndMonthDay() {
        val clock = DateTimeFormatter.ofPattern("HH:mm", Locale.UK)
        val date = DateTimeFormatter.ofPattern("d MMM", Locale.UK)
        fun short(age: Long) = MessageAge.sidebarLabel(ago(age), now, utc, clock, date)
        fun changes(age: Long) = MessageAge.changesIn(ago(age), now, utc, sidebar = true)
        val hour = 3_600_000L
        assertEquals("now", short(59_999))
        assertEquals(1, changes(59_999))
        assertEquals("1m", short(60_000))
        assertEquals("59m", short(hour - 1))
        assertEquals("11:00", short(hour))
        assertEquals(12 * hour, changes(hour))
        assertEquals("Thu", short(24 * hour))
        assertEquals("Sat", short(6 * 24 * hour - 1))
        assertEquals(1, changes(6 * 24 * hour - 1))
        assertEquals("9 Jan", short(6 * 24 * hour))
        assertNull(changes(6 * 24 * hour))
    }

    @Test
    fun aMessageUnderAnHourOldShowsItsAge() {
        assertEquals("now", label(ago(0)))
        assertEquals("now", label(ago(4_999)))
        assertEquals("5s ago", label(ago(5_000)))
        assertEquals("59s ago", label(ago(59_999)))
        assertEquals("1m ago", label(ago(60_000)))
        assertEquals("59m ago", label(ago(3_599_999)))
    }

    @Test
    fun aHostClockThatRunsAheadReadsAsNow() {
        assertEquals("now", label(ago(-30_000)))
        assertEquals(1_000L, MessageAge.changesIn(ago(-30_000), now, utc))
    }

    @Test
    fun anOlderMessageShowsTheHourItWasSentWithTheDayOnceThatIsNotToday() {
        assertEquals("11:00", label(ago(3_600_000)))
        assertEquals("11:00 AM", label(ago(3_600_000), hour24 = false))
        assertEquals("Yesterday, 23:30", label("2027-01-14T23:30:00Z"))
        assertEquals("Jan 5, 9:05", label("2027-01-05T09:05:00Z"))
        assertEquals("Dec 31, 2026, 9:05 PM", label("2026-12-31T21:05:00Z", hour24 = false))
    }

    @Test
    fun theDayIsTheReadersNotTheHosts() {
        // 01:30 UTC is still the evening before in Los Angeles, where it is now 04:00.
        val losAngeles = ZoneId.of("America/Los_Angeles")
        assertEquals("1:30", label("2027-01-15T01:30:00Z"))
        assertEquals("Yesterday, 17:30", label("2027-01-15T01:30:00Z", losAngeles))
        assertEquals("Yesterday, 17:30", label("2027-01-14T17:30:00-08:00", losAngeles))
    }

    @Test
    fun aMessageWithoutATimeShowsNone() {
        for (at in listOf(null, "", "not a date")) {
            assertNull(label(at))
            assertNull(MessageAge.changesIn(at, now, utc))
        }
    }

    @Test
    fun theLabelIsReadAgainOnlyWhenItChanges() {
        assertEquals(1_000L, MessageAge.changesIn(ago(0), now, utc))
        assertEquals(700L, MessageAge.changesIn(ago(58_300), now, utc))
        assertEquals(60_000L, MessageAge.changesIn(ago(60_000), now, utc))
        assertEquals(15_000L, MessageAge.changesIn(ago(10 * 60_000 + 45_000), now, utc))
        // Past the hour only midnight changes it, and midnight is the reader's.
        assertEquals(12 * 3_600_000L, MessageAge.changesIn(ago(3_600_000), now, utc))
        assertEquals(20 * 3_600_000L, MessageAge.changesIn(ago(3_600_000), now, ZoneId.of("America/Los_Angeles")))
    }

    @Test
    fun steppingByTheWaitWalksEveryLabelOnce() {
        val sent = ago(0)
        var clock = now
        val seen = mutableListOf<String>()
        while (clock - now < 2 * 3_600_000L) {
            seen += MessageAge.label(sent, clock, utc, true, Locale.US)!!
            clock += MessageAge.changesIn(sent, clock, utc)!!
        }
        // "now" holds for five seconds; after it no wait ends on the label it began with.
        assertEquals(List(5) { "now" }, seen.take(5))
        assertEquals(seen.distinct(), seen.drop(4))
        assertEquals(listOf("58s ago", "59s ago", "1m ago"), seen.subList(58, 61))
        assertEquals(listOf("59m ago", "12:00"), seen.takeLast(2))
    }
}
