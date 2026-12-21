package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.InboxNeed
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.NeedCard
import ai.river.pilot.kit.NeedFilter
import ai.river.pilot.kit.NeedPriority
import ai.river.pilot.kit.NeedsInbox
import ai.river.pilot.kit.ThreadKey
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.outlined.CheckCircle
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp

@Composable
internal fun InboxHeader(reviewing: Boolean, onBack: () -> Unit, onClose: () -> Unit) {
    Box(Modifier.fillMaxWidth().padding(horizontal = headerMargin, vertical = 6.dp)) {
        if (reviewing) {
            HeaderButton(
                "needs-all",
                HeaderSlot.Single,
                onBack,
                Modifier.align(Alignment.CenterStart),
            ) {
                Icon(
                    Icons.AutoMirrored.Filled.KeyboardArrowLeft,
                    stringResource(R.string.inbox_back),
                )
            }
        }
        Text(
            stringResource(R.string.inbox_title),
            Modifier.align(Alignment.Center).padding(horizontal = 52.dp).semantics { heading() },
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
            textAlign = TextAlign.Center,
            color = RiverPilotPalette.ink,
        )
        HeaderButton(
            "needs-close",
            HeaderSlot.Single,
            onClose,
            Modifier.align(Alignment.CenterEnd),
        ) {
            Icon(Icons.Filled.Close, stringResource(R.string.inbox_close), Modifier.size(21.dp))
        }
    }
}

@Composable
internal fun InboxClear(filter: NeedFilter) {
    val detail =
        when (filter) {
            NeedFilter.All -> R.string.inbox_empty_detail
            NeedFilter.Questions -> R.string.review_empty_questions
            NeedFilter.Approvals -> R.string.review_empty_approvals
            NeedFilter.PullRequests -> R.string.review_empty_prs
            NeedFilter.Actions -> R.string.review_empty_actions
        }
    Column(
        Modifier.fillMaxWidth()
            .padding(top = 80.dp)
            .padding(horizontal = 24.dp)
            .testTag(if (filter == NeedFilter.All) "inbox-empty" else "needs-filter-empty")
            .semantics(mergeDescendants = true) {},
        verticalArrangement = Arrangement.spacedBy(10.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(
            Icons.Outlined.CheckCircle,
            null,
            Modifier.size(40.dp),
            tint = RiverPilotPalette.success,
        )
        Text(
            stringResource(R.string.inbox_empty),
            style = MaterialTheme.typography.titleLarge,
            fontWeight = FontWeight.SemiBold,
        )
        Text(
            stringResource(detail),
            style = MaterialTheme.typography.bodyLarge,
            color = RiverPilotPalette.muted,
            textAlign = TextAlign.Center,
        )
    }
}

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
            .padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 4.dp),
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
                val color = if (active) RiverPilotPalette.card else RiverPilotPalette.primaryText
                val shape =
                    if (active) Modifier.background(RiverPilotPalette.colors.accent, CircleShape)
                    else Modifier.border(1.dp, RiverPilotPalette.colors.controlBorder, CircleShape)
                val label =
                    if (count == 0) name else stringResource(R.string.review_count, name, count)
                Text(
                    buildAnnotatedString {
                        append(label)
                        if (count > 0)
                            addStyle(
                                SpanStyle(color = color.copy(alpha = 0.72f)),
                                name.length,
                                length,
                            )
                    },
                    shape.padding(horizontal = 14.dp, vertical = 8.dp),
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Medium,
                    color = color,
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
                NeedFilter.PullRequests -> R.string.review_pull_request
                NeedFilter.Actions -> R.string.needs_kind_action
                else ->
                    if (row.item != null) R.string.needs_kind_question
                    else R.string.needs_kind_decision
            }
        Caption(stringResource(kind), Modifier.weight(1f))
        if (!current) {
            Text(
                stringResource(
                    if (offline) R.string.connection_offline else R.string.connection_connecting
                ),
                Modifier.testTag("needs-offline")
                    .background(
                        if (offline) RiverPilotPalette.error.copy(alpha = 0.11f)
                        else RiverPilotPalette.inset,
                        CircleShape,
                    )
                    .padding(horizontal = 7.dp, vertical = 2.dp),
                color = if (offline) RiverPilotPalette.error else RiverPilotPalette.muted,
                style = MaterialTheme.typography.labelMedium,
            )
        }
        messageAge(row.since, sidebar = true)?.let {
            Caption(
                it,
                Modifier.testTag("inbox-age-${row.item?.id ?: row.need?.id}"),
                RiverPilotPalette.subtle,
            )
        }
    }
}

@Composable
private fun RequestSource(
    host: HostState?,
    row: InboxNeed,
    onOpen: (ThreadKey) -> Unit,
    onPeek: (() -> Unit)? = null,
) {
    val key = row.threadKey
    val computer = host?.name ?: key.host
    val thread = host?.thread(key.thread)
    val title =
        thread?.title
            ?: row.need?.threadTitle?.takeIf { it.isNotBlank() }
            ?: stringResource(R.string.conversation_title)
    val warp = host?.warps?.firstOrNull { it.id == thread?.warp }
    val warpColor = warp?.let { StatusColors.warp(it.color) } ?: RiverPilotPalette.muted
    val muted = RiverPilotPalette.muted
    val jump = stringResource(R.string.review_jump, title, computer)
    val peek = stringResource(R.string.review_peek_thread, title, computer)
    Row(
        Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            Modifier.weight(1f)
                .heightIn(min = RiverPilotMetrics.touchTarget)
                .testTag("needs-jump-${row.id}")
                .clickable(role = Role.Button) { onOpen(key) }
                .semantics { contentDescription = jump },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            ComputerMark(computer, live = host?.online == true, syncing = host?.syncing == true)
            Text(
                buildAnnotatedString {
                    if (warp != null) {
                        withStyle(SpanStyle(color = warpColor)) { append(warp.name) }
                        append(" · ")
                    }
                    withStyle(SpanStyle(textDecoration = TextDecoration.Underline)) {
                        append(title)
                    }
                },
                Modifier.weight(1f, fill = false).clearAndSetSemantics {},
                maxLines = if (LocalDensity.current.fontScale > 1.3f) 2 else 1,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.Medium,
                color = muted,
            )
            Icon(
                ThreadGlyph.Up.image,
                null,
                Modifier.size(14.dp).rotate(45f),
                tint = RiverPilotPalette.subtle,
            )
        }
        if (onPeek != null)
            TextButton(
                onClick = onPeek,
                contentPadding = PaddingValues(horizontal = 4.dp),
                modifier = Modifier.testTag("needs-peek").semantics { contentDescription = peek },
            ) {
                Text(
                    stringResource(R.string.review_peek),
                    Modifier.clearAndSetSemantics {},
                    color = muted,
                    fontWeight = FontWeight.SemiBold,
                )
            }
    }
}

@Composable
internal fun DismissedHeading(count: Int, expanded: Boolean, toggle: () -> Unit) {
    val state = stringResource(if (expanded) R.string.work_expanded else R.string.work_collapsed)
    Row(
        Modifier.fillMaxWidth()
            .testTag("needs-dismissed")
            .clickable(role = Role.Button, onClick = foldClick(expanded, toggle))
            .semantics {
                heading()
                stateDescription = state
            }
            .heightIn(min = RiverPilotMetrics.touchTarget),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Icon(
            if (expanded) Icons.Filled.KeyboardArrowDown
            else Icons.AutoMirrored.Filled.KeyboardArrowRight,
            null,
            Modifier.size(20.dp),
            tint = RiverPilotPalette.muted,
        )
        Text(
            pluralStringResource(R.plurals.needs_dismissed, count, count),
            style = MaterialTheme.typography.labelLarge,
            color = RiverPilotPalette.muted,
        )
        HorizontalDivider(Modifier.weight(1f), color = RiverPilotPalette.border)
    }
}

@Composable
private fun InboxCard(urgent: Boolean = false, content: @Composable () -> Unit) {
    val shape = RoundedCornerShape(18.dp)
    val border =
        if (urgent) RiverPilotPalette.error.copy(alpha = 0.35f) else RiverPilotPalette.border
    Column(
        Modifier.fillMaxWidth()
            .clip(shape)
            .background(RiverPilotPalette.card)
            .border(1.dp, border, shape)
    ) {
        content()
    }
}

@Composable
internal fun DismissedRequest(
    card: NeedCard,
    detail: String,
    showHost: Boolean,
    reachable: Boolean,
    onOpen: () -> Unit,
    onRestore: suspend () -> Boolean,
) {
    val need = card.need
    InboxCard {
        Column(Modifier.padding(horizontal = 14.dp).padding(top = 14.dp, bottom = 4.dp)) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Caption(detail, Modifier.weight(1f), RiverPilotPalette.muted)
                messageAge(need.since, sidebar = true)?.let {
                    Caption(it, color = RiverPilotPalette.subtle)
                }
            }
            Text(
                need.title,
                Modifier.padding(top = 8.dp),
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
                color = RiverPilotPalette.ink,
            )
            BoxWithConstraints(Modifier.fillMaxWidth()) {
                val stacked = maxWidth < 255.dp * LocalDensity.current.fontScale
                val thread =
                    need.threadTitle.ifBlank { stringResource(R.string.conversation_title) }
                val jump: @Composable (Modifier) -> Unit = { modifier ->
                    Column(
                        modifier
                            .heightIn(min = RiverPilotMetrics.touchTarget)
                            .testTag("needs-jump-${card.id}")
                            .clickable(
                                role = Role.Button,
                                onClickLabel = stringResource(R.string.needs_open_thread),
                                onClick = onOpen,
                            ),
                        verticalArrangement = Arrangement.Center,
                    ) {
                        if (showHost) Caption(card.hostName, color = RiverPilotPalette.muted)
                        Text(
                            thread,
                            style = MaterialTheme.typography.labelLarge,
                            color = RiverPilotPalette.muted,
                            textDecoration = TextDecoration.Underline,
                        )
                    }
                }
                val restore: @Composable () -> Unit = {
                    HostActionButton(
                        stringResource(R.string.needs_restore),
                        stringResource(R.string.needs_restoring),
                        "restore-need-${need.id}",
                        reachable,
                        style = HostActionStyle.Outlined,
                        action = onRestore,
                    )
                }
                if (stacked)
                    Column {
                        jump(Modifier.fillMaxWidth())
                        restore()
                    }
                else
                    Row(
                        Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        jump(Modifier.weight(1f))
                        restore()
                    }
            }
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
    InboxCard(urgent = row.priority == NeedPriority.P0) {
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
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
                color = RiverPilotPalette.ink,
                maxLines = 3,
                overflow = TextOverflow.Ellipsis,
            )
            if (!preview.isNullOrBlank())
                Text(
                    preview.take(280),
                    style =
                        if (approval) MaterialTheme.typography.bodySmall
                        else MaterialTheme.typography.bodyMedium,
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
    if (details != null && !details.legacy) {
        HostActionButton(
            stringResource(
                if (details.isRequest) R.string.needs_dismiss_from_inbox else R.string.needs_dismiss
            ),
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
    onStep: (Int) -> Unit,
    onPeek: () -> Unit,
    body: @Composable () -> Unit,
) {
    Column(Modifier.fillMaxSize().testTag("needs-focus")) {
        Column(
            Modifier.weight(1f)
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            RequestMeta(row, current, !connected || host?.online != true)
            RequestSource(host, row, onOpen)
            if (row.item?.kind == ItemKind.Question && host != null) {
                Caption(stringResource(R.string.approval_on_computer, host.name))
            }
            if (row.item == null) {
                val shape = RoundedCornerShape(18.dp)
                Column(
                    Modifier.fillMaxWidth()
                        .background(RiverPilotPalette.card, shape)
                        .border(1.dp, RiverPilotPalette.border, shape)
                        .padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    host?.let { Caption(stringResource(R.string.approval_on_computer, it.name)) }
                    body()
                }
            } else body()
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                val button = Modifier.weight(1f).heightIn(min = RiverPilotMetrics.touchTarget)
                val padding = PaddingValues(horizontal = 8.dp, vertical = 8.dp)
                OutlinedButton(
                    onClick = onPeek,
                    modifier = button.testTag("needs-peek"),
                    contentPadding = padding,
                    border = BorderStroke(1.dp, RiverPilotPalette.colors.controlBorder),
                ) {
                    Text(stringResource(R.string.review_peek_tail), textAlign = TextAlign.Center)
                }
                OutlinedButton(
                    onClick = { onOpen(row.threadKey) },
                    modifier = button.testTag("needs-open-thread"),
                    contentPadding = padding,
                    border = BorderStroke(1.dp, RiverPilotPalette.colors.controlBorder),
                ) {
                    Text(stringResource(R.string.needs_open_thread), textAlign = TextAlign.Center)
                }
            }
        }
        HorizontalDivider(color = RiverPilotPalette.border)
        Row(
            Modifier.fillMaxWidth().padding(vertical = 4.dp),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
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
                Modifier.widthIn(min = 56.dp).testTag("needs-position").semantics {
                    liveRegion = LiveRegionMode.Polite
                },
                textAlign = TextAlign.Center,
                color = RiverPilotPalette.muted,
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
