package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.InboxNeed
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.NeedFilter
import ai.river.pilot.kit.NeedPriority
import ai.river.pilot.kit.NeedsInbox
import ai.river.pilot.kit.ThreadKey
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@Composable
internal fun InboxList(
    onRefresh: () -> Unit,
    inbox: NeedsInbox,
    selected: NeedFilter,
    chipScroll: ScrollState,
    onFilter: (NeedFilter) -> Unit,
    content: @Composable () -> Unit,
) {
    Column(Modifier.fillMaxSize()) {
        InboxFilters(inbox, selected, chipScroll, onFilter)
        Refreshable(onRefresh = onRefresh, content = content)
    }
}

@Composable
private fun InboxFilters(
    inbox: NeedsInbox,
    selected: NeedFilter,
    chipScroll: ScrollState,
    choose: (NeedFilter) -> Unit,
) {
    Row(
        Modifier.fillMaxWidth()
            .horizontalScroll(chipScroll)
            .selectableGroup()
            .padding(horizontal = RiverPilotMetrics.pageMargin),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (filter in NeedFilter.entries) {
            val name =
                stringResource(
                    when (filter) {
                        NeedFilter.All -> R.string.review_all
                        NeedFilter.Questions -> R.string.review_questions
                        NeedFilter.Approvals -> R.string.review_approvals
                        NeedFilter.PullRequests -> R.string.review_prs
                        NeedFilter.Actions -> R.string.review_actions
                    }
                )
            val count = inbox.count(filter)
            val active = filter == selected
            Row(
                Modifier.testTag(
                        "needs-filter-${filter.name.replaceFirstChar { it.lowercaseChar() }}"
                    )
                    .selectable(active, role = Role.Tab) { choose(filter) }
                    .heightIn(min = RiverPilotMetrics.touchTarget),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    if (count == 0) name else stringResource(R.string.review_count, name, count),
                    Modifier.background(
                            if (active) RiverPilotPalette.ink else Color.Transparent,
                            CircleShape,
                        )
                        .border(1.dp, RiverPilotPalette.quiet, CircleShape)
                        .padding(horizontal = 14.dp, vertical = 8.dp),
                    style = MaterialTheme.typography.labelLarge,
                    color = if (active) RiverPilotPalette.card else RiverPilotPalette.primaryText,
                )
            }
        }
    }
}

@Composable
private fun RequestMeta(row: InboxNeed, current: Boolean, offline: Boolean) {
    val priority = row.priority
    val label = stringResource(R.string.review_priority, priority.name)
    val urgent = priority == NeedPriority.P0
    val soon = priority == NeedPriority.P1
    val tint =
        when {
            urgent -> RiverPilotPalette.error
            soon -> RiverPilotPalette.needsYouInk
            else -> RiverPilotPalette.muted
        }
    val background =
        when {
            urgent -> tint.copy(alpha = 0.13f)
            soon -> RiverPilotPalette.needsYou
            else -> RiverPilotPalette.inset
        }
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            priority.name,
            Modifier.background(background, CircleShape)
                .padding(horizontal = 8.dp, vertical = 2.dp)
                .clearAndSetSemantics { contentDescription = label },
            style = MaterialTheme.typography.labelMedium,
            color = tint,
        )
        val kind =
            when (row.filter) {
                NeedFilter.Approvals -> R.string.needs_kind_approval
                NeedFilter.PullRequests -> R.string.needs_kind_pr
                NeedFilter.Actions -> R.string.needs_kind_action
                else ->
                    if (row.item != null) R.string.needs_kind_question
                    else R.string.needs_kind_decision
            }
        Caption(stringResource(kind), Modifier.weight(1f))
        if (!current) {
            Caption(
                stringResource(
                    if (offline) R.string.connection_offline else R.string.connection_connecting
                ),
                Modifier.testTag("needs-offline"),
                color = if (offline) RiverPilotPalette.error else RiverPilotPalette.muted,
            )
        }
        messageAge(row.since, sidebar = true)?.let {
            Caption(it, Modifier.testTag("inbox-age-${row.item?.id ?: row.need?.id}"))
        }
    }
}

@Composable
private fun RequestSource(
    host: HostState?,
    row: InboxNeed,
    onOpen: (ThreadKey) -> Unit,
    onPeek: () -> Unit,
) {
    val key = row.threadKey
    val computer = host?.name ?: key.host
    val thread = host?.thread(key.thread)
    val title =
        thread?.title
            ?: row.need?.threadTitle?.takeIf { it.isNotBlank() }
            ?: stringResource(R.string.conversation_title)
    val warp = host?.warps?.firstOrNull { it.id == thread?.warp }?.name
    val origin = listOfNotNull(computer, warp).joinToString(" · ")
    val jump = stringResource(R.string.review_jump, title, computer)
    val peek = stringResource(R.string.review_peek_thread, title, computer)
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Column(
            Modifier.weight(1f)
                .heightIn(min = RiverPilotMetrics.touchTarget)
                .testTag("needs-jump-${row.id}")
                .clickable(role = Role.Button) { onOpen(key) }
                .semantics { contentDescription = jump }
                .padding(vertical = 6.dp),
            verticalArrangement = Arrangement.Center,
        ) {
            Text(
                origin,
                Modifier.clearAndSetSemantics {},
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.labelMedium,
                color = RiverPilotPalette.muted,
            )
            Text(
                title,
                Modifier.clearAndSetSemantics {},
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.labelLarge,
                color = RiverPilotPalette.ink,
                textDecoration = TextDecoration.Underline,
            )
        }
        TextButton(
            onClick = onPeek,
            modifier = Modifier.testTag("needs-peek").semantics { contentDescription = peek },
        ) {
            Text(stringResource(R.string.review_peek), Modifier.clearAndSetSemantics {})
        }
    }
}

@Composable
internal fun InboxRow(
    host: HostState?,
    connected: Boolean,
    onOpen: (ThreadKey) -> Unit,
    row: InboxNeed,
    current: Boolean,
    onReview: () -> Unit,
    onPeek: () -> Unit,
) {
    val item = row.item
    val need = row.need
    val approval = item?.kind == ItemKind.Approval
    val title =
        if (approval) stringResource(R.string.review_approval)
        else
            item?.request?.questions?.firstOrNull()?.question?.takeIf { it.isNotBlank() }
                ?: item?.text?.takeIf { it.isNotBlank() }
                ?: need?.title?.takeIf { it.isNotBlank() }
                ?: stringResource(R.string.inbox_title)
    val preview =
        if (approval) item?.shownText
        else need?.context?.takeIf { it.isNotBlank() } ?: need?.body ?: need?.blockedOn
    val shape = RoundedCornerShape(18.dp)
    val border =
        if (row.priority == NeedPriority.P0) RiverPilotPalette.error.copy(alpha = 0.35f)
        else RiverPilotPalette.border
    Column(
        Modifier.fillMaxWidth()
            .clip(shape)
            .background(RiverPilotPalette.card)
            .border(1.dp, border, shape)
    ) {
        Column(
            Modifier.fillMaxWidth()
                .testTag(if (item != null) "inbox-${item.id}" else "need-${need?.id}")
                .clickable(
                    role = Role.Button,
                    onClickLabel = stringResource(R.string.review_open),
                    onClick = onReview,
                )
                .padding(start = 14.dp, end = 14.dp, top = 14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            RequestMeta(row, current, !connected || host?.online != true)
            Text(
                title.take(512),
                style = MaterialTheme.typography.titleSmall,
                maxLines = 3,
                overflow = TextOverflow.Ellipsis,
            )
            if (!preview.isNullOrBlank())
                Text(
                    preview.take(280),
                    style = MaterialTheme.typography.bodySmall,
                    fontFamily = if (approval) FontFamily.Monospace else null,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                    color = RiverPilotPalette.muted,
                )
        }
        Column(Modifier.padding(horizontal = 14.dp)) { RequestSource(host, row, onOpen, onPeek) }
    }
}

@Composable
internal fun RequestBody(model: AppModel, row: InboxNeed, current: Boolean) {
    val item = row.item
    if (item == null) {
        NeedCardView(model, checkNotNull(row.card), current, showHost = false)
        return
    }
    val key = row.threadKey
    val details = row.need
    ThreadLinks(model, key) {
        if (details != null) NeedDetails(details)
        if (item.kind == ItemKind.Question)
            QuestionCard(
                item,
                key.host,
                model.store,
                model.drafts,
                onSnooze = { preset -> model.snoozes.snooze(key.host, key.thread, item.id, preset) },
            )
        else ApprovalCard(item, key.host, model.store)
    }
    if (details != null && !details.isRequest && !details.legacy) {
        HostActionButton(
            stringResource(R.string.needs_dismiss),
            stringResource(R.string.needs_dismissing),
            "dismiss-need-${details.id}",
            current,
        ) {
            model.store.act(key.host, details.dismissal(true))
        }
    }
}

@Composable
internal fun RequestReview(
    host: HostState?,
    connected: Boolean,
    onOpen: (ThreadKey) -> Unit,
    row: InboxNeed,
    index: Int,
    count: Int,
    current: Boolean,
    onList: () -> Unit,
    onStep: (Int) -> Unit,
    onPeek: () -> Unit,
    body: @Composable () -> Unit,
) {
    Column(Modifier.fillMaxSize().testTag("needs-focus")) {
        Column(
            Modifier.weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(pagePadding),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            RequestMeta(row, current, !connected || host?.online != true)
            RequestSource(host, row, onOpen, onPeek)
            body()
        }
        HorizontalDivider(color = RiverPilotPalette.border)
        FlowRow(
            Modifier.fillMaxWidth().padding(horizontal = 8.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            TextButton(onClick = onList, modifier = Modifier.testTag("needs-all")) {
                Text(stringResource(R.string.review_all_requests))
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                IconButton(
                    onClick = { onStep(-1) },
                    enabled = index > 0,
                    modifier = Modifier.testTag("needs-previous"),
                ) {
                    Icon(
                        Icons.AutoMirrored.Filled.KeyboardArrowLeft,
                        stringResource(R.string.review_previous),
                    )
                }
                Text(
                    stringResource(R.string.review_position, index + 1, count),
                    Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.labelLarge,
                )
                IconButton(
                    onClick = { onStep(1) },
                    enabled = index + 1 < count,
                    modifier = Modifier.testTag("needs-next"),
                ) {
                    Icon(
                        Icons.AutoMirrored.Filled.KeyboardArrowRight,
                        stringResource(R.string.review_next),
                    )
                }
            }
        }
    }
}
