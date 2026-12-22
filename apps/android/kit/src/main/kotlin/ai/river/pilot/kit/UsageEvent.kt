package ai.river.pilot.kit

/** Only fixed choices, small counts and flags. Never add a string payload. */
sealed interface UsageEvent {
    data object AppOpened : UsageEvent

    data object AppForegrounded : UsageEvent

    data object QuestionAnswered : UsageEvent

    data object DictationStarted : UsageEvent

    data class ViewOpened(val screen: Screen) : UsageEvent

    data class MessageSent(val attachments: Int, val afterTurn: Boolean) : UsageEvent

    data class ThreadStarted(val queued: Boolean) : UsageEvent

    data class ApprovalAnswered(val allow: Boolean) : UsageEvent

    data class ComputerPaired(val automatic: Boolean) : UsageEvent

    data class ThreadMenuAction(val action: ThreadAction) : UsageEvent

    data class LinkOpened(val kind: LinkKind) : UsageEvent

    data class ThemeChanged(val setting: ThemeSetting) : UsageEvent

    enum class Screen(val view: String, val pane: String = "main") {
        Threads("threads"),
        Thread("thread"),
        Docs("docs"),
        Plan("plan"),
        Brief("brief"),
        Search("search"),
        Needs("needs"),
        PullRequests("prs"),
        PullRequest("pr"),
        NewThread("new_thread"),
        Pairing("pairing"),
        Settings("home", "settings"),
        Appearance("appearance", "settings"),
        Notifications("notifications", "settings"),
        Storage("storage", "settings"),
        Licenses("licenses", "settings"),
    }

    enum class ThreadAction(val wire: String) {
        Retire("retire"),
        Stop("stop"),
        Kill("kill"),
        Rename("rename"),
        MoveBacklog("move_backlog"),
        MoveActive("move_active"),
    }

    enum class LinkKind(val wire: String) {
        Thread("thread"),
        Plan("plan"),
        Brief("brief"),
        Pr("pr"),
        Web("web"),
        File("file"),
    }

    enum class ThemeSetting(val wire: String) {
        Mode("mode"),
        Palette("palette"),
        PureBlack("pure_black"),
    }
}

internal fun Placement.usageEvent() =
    UsageEvent.ThreadMenuAction(
        when (this) {
            Placement.Active -> UsageEvent.ThreadAction.MoveActive
            Placement.Backlog -> UsageEvent.ThreadAction.MoveBacklog
            Placement.Retired -> UsageEvent.ThreadAction.Retire
        }
    )

internal fun Action.usageEvent(): UsageEvent? =
    when (this) {
        is Action.Approve -> UsageEvent.ApprovalAnswered(allow)
        is Action.Stop -> UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.Stop)
        is Action.KillThread,
        is Action.KillThreadAndTools -> UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.Kill)
        is Action.SetTitle -> UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.Rename)
        is Action.SetPlacement -> placement.usageEvent()
        else -> null
    }
