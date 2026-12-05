data class RiverPilotThread(
    val id: String,
    val title: String,
    val cwd: String,
    val model: String,
    val placement: Placement,
    val position: Int,
    val lastUsedAt: String? = null,
    val status: ThreadStatus,
    val unread: Boolean,
    val warp: String? = null,
    val parent: String? = null,
    val compacting: Boolean? = null,
    val runningTools: List<String>? = null,
    val waitingOnTools: Boolean? = null,
    val retry: RetryState? = null,
    val delegate: Boolean? = null,
    val setup: ThreadSetup? = null,
) {
    val isRunning: Boolean get() = status.isBusy
}
