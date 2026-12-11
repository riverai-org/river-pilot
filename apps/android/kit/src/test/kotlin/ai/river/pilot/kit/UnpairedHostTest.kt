package ai.river.pilot.kit

import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UnpairedHostTest {
    private val macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private val vmId = "b38929d5-fe84-478d-b119-971680a759c5"

    private fun macWithReplica(hostName: String? = null): HostState {
        val replica =
            SidebarThread(
                id = "t-vm",
                host = vmId,
                title = "Build Android release",
                placement = Placement.Active,
                position = 0,
                status = ThreadStatus.Running,
                unread = false,
                hostName = hostName,
            )
        return HostState(
            id = macId,
            name = "Studio Mac",
            online = true,
            lastSeen = 1_000L,
            snapshot =
                Snapshot(
                    threads = emptyList(),
                    items = emptyList(),
                    queued = emptyList(),
                    alerts = emptyMap(),
                    sidebarThreads = listOf(replica),
                ),
            syncGeneration = 1,
        )
    }

    @Test
    fun unpairedHostIsDetectedWhenOnlyOtherComputersArePaired() {
        val hosts = listOf(macWithReplica())
        assertTrue(isUnpairedHost(vmId, hosts, setOf(macId), ConnectionState.Open))
        assertTrue(
            isUnpairedHost(
                vmId,
                listOf(macWithReplica().copy(online = false)),
                setOf(macId),
                ConnectionState.Connecting,
            )
        )
        assertFalse(isUnpairedHost(macId, hosts, setOf(macId), ConnectionState.Open))
    }

    @Test
    fun pairedHostTemporarilyOfflineOrReconnectingIsNotUnpaired() {
        val hosts = listOf(macWithReplica())
        assertFalse(isUnpairedHost(vmId, hosts, setOf(macId, vmId), ConnectionState.Open))
        val cachedVm = HostState(id = vmId, name = "Build VM", online = false, lastSeen = 500L)
        assertFalse(
            isUnpairedHost(vmId, hosts + cachedVm, setOf(macId, vmId), ConnectionState.Open)
        )
    }

    @Test
    fun advertisedHostInStoreIsNotUnpaired() {
        val advertisedVm = HostState(id = vmId, name = "Build VM", online = true, lastSeen = 1_000L)
        assertFalse(
            isUnpairedHost(
                vmId,
                listOf(macWithReplica(), advertisedVm),
                setOf(macId),
                ConnectionState.Open,
            )
        )
    }

    @Test
    fun singleRelayTestModeOnlyMarksMissingHostUnpairedAfterSnapshotLoads() {
        val mac = macWithReplica()
        assertFalse(isUnpairedHost(vmId, emptyList(), emptySet(), ConnectionState.Connecting))
        assertFalse(
            isUnpairedHost(
                vmId,
                listOf(mac.copy(snapshot = null)),
                emptySet(),
                ConnectionState.Open,
            )
        )
        assertTrue(isUnpairedHost(vmId, listOf(mac), emptySet(), ConnectionState.Open))
    }

    @Test
    fun ownerHostNameResolvesSanitizedSidebarMetadataAndNeverExposesUuid() {
        val unnamed = listOf(macWithReplica(hostName = null))
        assertNull(unnamed.ownerHostName(vmId, threadId = "t-vm"))
        assertEquals(
            "Build VM",
            unnamed.ownerHostName(vmId, threadId = "t-vm", pairedName = "Build VM"),
        )

        val dirty = listOf(macWithReplica(hostName = "  Build\u202E VM\n\t "))
        assertEquals("Build VM", dirty.ownerHostName(vmId, threadId = "t-vm"))
        assertEquals("Build VM", dirty.ownerHostName(vmId, threadId = "other-thread"))

        val controlOnly = listOf(macWithReplica(hostName = "\u202E\u0007\n"))
        assertNull(controlOnly.ownerHostName(vmId, threadId = "t-vm"))
    }

    @Test
    fun sidebarThreadDecodesWithAndWithoutOptionalHostName() {
        val json = Json { ignoreUnknownKeys = true }
        val withoutName =
            """{"id":"t1","host":"$vmId","title":"T","placement":"active","position":0,"status":"idle","unread":false}"""
        val decodedWithout = json.decodeFromString<SidebarThread>(withoutName)
        assertNull(decodedWithout.hostName)

        val withName =
            """{"id":"t1","host":"$vmId","hostName":"Work VM","title":"T","placement":"active","position":0,"status":"idle","unread":false}"""
        val decodedWith = json.decodeFromString<SidebarThread>(withName)
        assertEquals("Work VM", decodedWith.hostName)
    }

    @Test
    fun byWarpUsesSanitizedSidebarHostNameWhenOwnerIsAbsent() {
        val sections =
            ThreadGrouping.byWarp(
                listOf(macWithReplica(hostName = "Work\u202E VM")),
                orderingHost = macId,
            )
        val row = sections.single().rows.single()
        assertEquals(vmId, row.hostId)
        assertEquals("Work VM", row.hostName)
    }
}
