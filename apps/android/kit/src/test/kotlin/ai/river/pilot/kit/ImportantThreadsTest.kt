package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class ImportantThreadsTest {
    private val fixture = Fixtures.snapshot()

    private fun host(id: String, snapshot: Snapshot) =
        HostState(id, id, true, 0, snapshot, snapshot.warps.orEmpty())

    @Test
    fun encodeAndDecodeRoundTripAndIgnoreMalformedInput() {
        assertTrue(ImportantThreads.decode(null).isEmpty())
        assertTrue(ImportantThreads.decode("").isEmpty())
        assertTrue(ImportantThreads.decode("not json").isEmpty())
        assertTrue(ImportantThreads.decode("{}").isEmpty())

        val keys = setOf(ThreadKey("vm", "b"), ThreadKey("mac", "a"), ThreadKey("mac", "c"))
        val encoded = ImportantThreads.encode(keys)
        assertEquals(keys, ImportantThreads.decode(encoded))
        // Deterministic ordering across runs.
        assertEquals(encoded, ImportantThreads.encode(keys.reversed().toSet()))
    }

    @Test
    fun toggleAndForgetHostUpdateOnlyTargetedEntries() {
        val macA = ThreadKey("mac", "a")
        val macB = ThreadKey("mac", "b")
        val vmA = ThreadKey("vm", "a")

        var marked = ImportantThreads.toggle(emptySet(), macA)
        marked = ImportantThreads.toggle(marked, macB)
        marked = ImportantThreads.toggle(marked, vmA)
        assertEquals(setOf(macA, macB, vmA), marked)

        marked = ImportantThreads.toggle(marked, macA)
        assertEquals(setOf(macB, vmA), marked)

        assertEquals(setOf(vmA), ImportantThreads.forgetHost(marked, "mac"))
        assertEquals(marked, ImportantThreads.forgetHost(marked, "other"))
    }

    @Test
    fun rowsFollowSidebarOrderAcrossWarpsAndSubthreadsAndOnlyShowInActive() {
        val warps = listOf(Warp("w1", "Alpha", 1), Warp("w2", "Beta", 2))
        val threads =
            listOf(
                thread("root1", position = 0, warp = "w1"),
                thread("child1", position = 1, warp = "w1", parent = "root1"),
                thread("other", position = 2, warp = "w1"),
                thread("beta1", position = 3, warp = "w2"),
                thread("backlog1", position = 4, warp = "w2", placement = Placement.Backlog),
                thread("retired1", position = 5, warp = "w2", placement = Placement.Retired),
            )
        val snapshot =
            fixture.copy(
                threads = threads,
                warps = warps,
                sidebarThreads = null,
                items = emptyList(),
                alerts = emptyMap(),
            )
        val mac = host("mac", snapshot)
        val activeSections = ThreadTriage.sections(listOf(mac), "mac", Placement.Active)
        val important =
            setOf(
                ThreadKey("mac", "beta1"),
                ThreadKey("mac", "child1"),
                ThreadKey("mac", "backlog1"),
                ThreadKey("mac", "retired1"),
                ThreadKey("other-host", "missing"),
            )

        val shown = ImportantThreads.rows(activeSections, important, Placement.Active)
        assertEquals(listOf("child1", "beta1"), shown.map { it.thread.id })
        assertEquals(listOf("Alpha", "Beta"), shown.map { it.warpName })

        val backlogSections = ThreadTriage.sections(listOf(mac), "mac", Placement.Backlog)
        assertTrue(ImportantThreads.rows(backlogSections, important, Placement.Backlog).isEmpty())
        assertTrue(ImportantThreads.rows(activeSections, important, Placement.Retired).isEmpty())
        assertTrue(ImportantThreads.rows(activeSections, emptySet(), Placement.Active).isEmpty())
    }

    @Test
    fun finishedBacklogChildNestedUnderActiveParentIsExcludedFromImportant() {
        val warps = listOf(Warp("w1", "Alpha", 1))
        val activeParent = thread("parent", position = 0, warp = "w1")
        val finishedBacklogChild =
            thread(
                    "child",
                    position = 1,
                    warp = "w1",
                    parent = "parent",
                    placement = Placement.Backlog,
                )
                .copy(delegation = "finished")
        val snapshot =
            fixture.copy(
                threads = listOf(activeParent, finishedBacklogChild),
                warps = warps,
                sidebarThreads = null,
                items = emptyList(),
                alerts = emptyMap(),
            )
        val mac = host("mac", snapshot)
        val activeSections = ThreadTriage.sections(listOf(mac), "mac", Placement.Active)
        // Confirm ThreadGrouping nests the finished Backlog child in the Active section.
        assertEquals(
            listOf("parent", "child"),
            activeSections.flatMap { it.rows }.map { it.thread.id },
        )

        val childKey = ThreadKey("mac", "child")
        val important = setOf(childKey)
        assertTrue(ImportantThreads.rows(activeSections, important, Placement.Active).isEmpty())
        assertTrue(childKey in important)
    }
}
