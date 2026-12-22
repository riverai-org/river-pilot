package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppRoute
import ai.river.pilot.AppTab
import ai.river.pilot.R
import ai.river.pilot.kit.BriefDetail
import ai.river.pilot.kit.BriefFilter
import ai.river.pilot.kit.BriefMarks
import ai.river.pilot.kit.BriefSummary
import ai.river.pilot.kit.BuildAttempt
import ai.river.pilot.kit.BuildBlock
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DocCard
import ai.river.pilot.kit.DocPreview
import ai.river.pilot.kit.DocRef
import ai.river.pilot.kit.DocSegment
import ai.river.pilot.kit.HostDocsState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ListedDoc
import ai.river.pilot.kit.PlanBuild
import ai.river.pilot.kit.PlanDetail
import ai.river.pilot.kit.PlanSummary
import ai.river.pilot.kit.PlanTask
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.listedDocs
import ai.river.pilot.kit.ownerHostName
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.indication
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.ripple
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.dropShadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.shadow.Shadow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/**
 * Plans & Briefs: a root page that lists each document as a page card, lazily reading its preview
 * as the card enters view and showing an illustrated empty state only once the computer has
 * answered.
 */
@Composable
fun DocsScreen(
    model: AppModel,
    bottomClearance: Dp,
    hostId: String? = null,
    ownerFilter: String? = null,
    preloadedPlans: List<PlanSummary>? = null,
    preloadedBriefs: List<BriefSummary>? = null,
    preloadedPreviews: Map<String, DocPreview> = emptyMap(),
    segmentState: MutableState<DocSegment> = rememberSaveable { mutableStateOf(DocSegment.Plans) },
) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val docsByHost by model.docs.hosts.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()
    val marks by model.docs.marks.collectAsStateWithLifecycle()
    val known = remember(hosts, model.pairings) { model.knownComputerEntries(hosts) }
    val sources = known.filter { hostId == null || it.id == hostId }
    val ready =
        sources.filter {
            preloadedPlans == null &&
                it.hasCurrentSnapshot &&
                it.snapshot?.capabilities?.documents == true &&
                effectiveHostConnection(it.id, connection, hostConnections, pairingStatuses) ==
                    ConnectionState.Open
        }
    for (source in ready) key(source.id) {
        LaunchedEffect(source.syncGeneration) { model.docs.refresh(model.store, source.id) }
    }
    fun refreshIfReady() {
        if (preloadedPlans != null) return
        for (source in sources) {
            if (source in ready) scope.launch { model.docs.refresh(model.store, source.id) }
            else if (!source.hasCurrentSnapshot) model.store.resync(source.id)
        }
    }

    DocsContent(
        bottomClearance = bottomClearance,
        hostId = hostId,
        ownerFilter = ownerFilter,
        known = known,
        ready = ready,
        docsByHost = docsByHost,
        marks = marks,
        segmentState = segmentState,
        preloadedPlans = preloadedPlans,
        preloadedBriefs = preloadedBriefs,
        preloadedPreviews = preloadedPreviews,
        pairedName = { model.pairingFor(it)?.hostName },
        onRefresh = ::refreshIfReady,
        onRetry = { scope.launch { model.docs.refresh(model.store, it) } },
        loadPreview = { source, segment, card ->
            model.docs.loadPreview(model.store, source, segment, card)
        },
        toggleRead = model.docs::toggleRead,
        toggleArchive = model.docs::toggleArchive,
        openBrief = model::openBrief,
        openPlan = model::openPlan,
    )
}

@Composable
internal fun DocsContent(
    bottomClearance: Dp,
    hostId: String?,
    known: List<HostState>,
    ready: List<HostState>,
    docsByHost: Map<String, HostDocsState>,
    marks: BriefMarks,
    segmentState: MutableState<DocSegment>,
    onRefresh: () -> Unit,
    onRetry: (String) -> Unit,
    toggleRead: (ListedDoc) -> Unit,
    toggleArchive: (ListedDoc) -> Unit,
    openBrief: (String, String, List<DocRef>) -> Unit,
    openPlan: (String, String, String) -> Unit,
    pairedName: (String) -> String? = { null },
    loadPreview: suspend (String, DocSegment, DocCard) -> Unit = { _, _, _ -> },
    preloadedPlans: List<PlanSummary>? = null,
    preloadedBriefs: List<BriefSummary>? = null,
    preloadedPreviews: Map<String, DocPreview> = emptyMap(),
    ownerFilter: String? = null,
    initialFilter: BriefFilter = BriefFilter.All,
    initialMenu: String? = null,
) {
    var segment by segmentState
    var filter by rememberSaveable { mutableStateOf(initialFilter) }
    // Chat limits the sources; the tab filters by owner after combining replicas.
    val selected = hostId ?: ownerFilter
    val sources = known.filter { hostId == null || it.id == hostId }
    val ids = sources.map { it.id }
    val loaded = preloadedPlans != null || ids.any { docsByHost[it]?.loaded == true }
    val supported = loaded || sources.any { it.snapshot?.capabilities?.documents == true }
    val waiting = sources.any { it.snapshot == null } || (hostId != null && sources.isEmpty())
    val failed = ready.filter { docsByHost[it.id]?.error != null }
    // Preview arrivals do not invalidate the merged and sorted list.
    val rows =
        ids.map {
            if (segment == DocSegment.Plans) docsByHost[it]?.plans else docsByHost[it]?.briefs
        }
    val live =
        ready
            .filter {
                docsByHost[it.id]?.let { state ->
                    state.listedGeneration == it.syncGeneration && state.error == null
                } == true
            }
            .mapTo(mutableSetOf()) { it.id }
    val listed =
        remember(segment, ids, rows, preloadedPlans, preloadedBriefs, selected, live) {
            if (preloadedPlans != null) {
                val id = selected.orEmpty()
                mapOf(id to HostDocsState(preloadedPlans, preloadedBriefs.orEmpty()))
                    .listedDocs(listOf(id), segment)
            } else
                docsByHost.listedDocs(ids, segment, live).filter {
                    selected == null || it.owner == selected
                }
        }
    val cards =
        remember(listed, segment, filter, marks) {
            if (segment == DocSegment.Plans) listed else listed.filter { marks.shows(filter, it) }
        }
    val fallback = stringResource(R.string.docs_other_computer)
    fun name(id: String): String = known.ownerHostName(id, pairedName = pairedName(id)) ?: fallback

    Refreshable(onRefresh) {
        LazyColumn(
            modifier = Modifier.fillMaxSize().testTag("docs-grid"),
            contentPadding =
                PaddingValues(
                    start = RiverPilotMetrics.pageMargin,
                    top = 8.dp,
                    end = RiverPilotMetrics.pageMargin,
                    bottom = bottomClearance,
                ),
            verticalArrangement =
                if (cards.isEmpty() && failed.isEmpty()) EmptyPageArrangement
                else Arrangement.spacedBy(12.dp),
        ) {
            item(key = "header") {
                Column(Modifier.fillMaxWidth()) {
                    if (supported) {
                        DocsSegmentSwitch(segment = segment, onChange = { segment = it })
                        if (segment == DocSegment.Briefs && listed.isNotEmpty()) {
                            Row(
                                Modifier.horizontalScroll(rememberScrollState()).selectableGroup(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                for (option in BriefFilter.entries) {
                                    val label =
                                        when (option) {
                                            BriefFilter.All -> R.string.docs_filter_all
                                            BriefFilter.Unread -> R.string.docs_filter_unread
                                            BriefFilter.Archived -> R.string.docs_filter_archived
                                        }
                                    val count =
                                        remember(listed, marks, option) {
                                            listed.count { marks.shows(option, it) }
                                        }
                                    FilterChip(
                                        filter == option,
                                        { filter = option },
                                        { Text(stringResource(label, count)) },
                                        modifier = Modifier.testTag("brief-filter-$option"),
                                    )
                                }
                            }
                        }
                        for (source in failed) {
                            TextButton(
                                onClick = { onRetry(source.id) },
                                modifier = Modifier.testTag("docs-error"),
                            ) {
                                Text(stringResource(R.string.docs_retry_computer, name(source.id)))
                            }
                        }
                    }
                }
            }
            when {
                (!supported && waiting) || (supported && !loaded && ready.isEmpty()) -> {
                    item(key = "waiting") {
                        Unavailable(
                            title = stringResource(R.string.docs_loading),
                            modifier =
                                Modifier.fillMaxWidth()
                                    .padding(top = 48.dp)
                                    .testTag("docs-waiting"),
                            description = stringResource(R.string.docs_waiting),
                        )
                    }
                }
                !supported && sources.isNotEmpty() -> {
                    item(key = "unsupported") {
                        Unavailable(
                            title = stringResource(R.string.docs_update_title),
                            modifier =
                                Modifier.fillMaxWidth()
                                    .padding(top = 48.dp)
                                    .testTag("docs-unsupported"),
                            description = stringResource(R.string.docs_update_body),
                        )
                    }
                }
                !supported -> {
                    item(key = "no-computer") {
                        Unavailable(
                            title = stringResource(R.string.docs_no_computer_title),
                            modifier =
                                Modifier.fillMaxWidth()
                                    .padding(top = 48.dp)
                                    .testTag("docs-no-computer"),
                            description = stringResource(R.string.docs_no_computer_body),
                        )
                    }
                }
                cards.isEmpty() &&
                    preloadedPlans == null &&
                    ready.any { it.id !in live && it !in failed } -> {
                    item(key = "loading") {
                        LoadingPage(
                            stringResource(R.string.docs_loading),
                            Modifier.testTag("docs-loading"),
                        )
                    }
                }
                cards.isEmpty() && failed.isEmpty() -> {
                    item(key = "empty-${segment.name}") {
                        if (listed.isEmpty()) DocsEmpty(segment)
                        else {
                            val message =
                                when (filter) {
                                    BriefFilter.All -> R.string.docs_all_archived
                                    BriefFilter.Unread -> R.string.docs_all_read
                                    BriefFilter.Archived -> R.string.docs_no_archived
                                }
                            EmptyPage(
                                if (filter == BriefFilter.Unread) EmptyArt.Clear
                                else EmptyArt.Archive,
                                stringResource(message),
                                Modifier.testTag("brief-empty-$filter"),
                                detail =
                                    if (filter == BriefFilter.All)
                                        stringResource(R.string.docs_all_archived_detail)
                                    else "",
                                compact = true,
                            )
                        }
                    }
                }
                else -> {
                    items(cards, key = { "${segment.name}-${it.key}" }) { doc ->
                        val source = doc.ref.host
                        val card = doc.card
                        val preview =
                            preloadedPreviews[card.id]
                                ?: docsByHost[source]?.preview(segment, card.version)
                        ready
                            .firstOrNull { it.id == source }
                            ?.let {
                                LaunchedEffect(source, segment, card.version, it.syncGeneration) {
                                    loadPreview(source, segment, card)
                                }
                            }
                        val brief = segment == DocSegment.Briefs
                        val prefix = if (brief) "brief" else "plan"
                        val archived = brief && marks.archived(doc)
                        val unread = brief && marks.unread(doc)
                        DocCardView(
                            card = card,
                            preview = preview,
                            computer =
                                if (selected == null && (known.size > 1 || doc.owner != source))
                                    name(doc.owner)
                                else null,
                            unread = unread && !archived,
                            actions =
                                if (brief)
                                    ({
                                        BriefActions(
                                            doc,
                                            unread,
                                            archived,
                                            toggleRead,
                                            toggleArchive,
                                            doc.key == initialMenu,
                                        )
                                    })
                                else null,
                            onClick = {
                                if (source.isNotEmpty()) {
                                    if (brief) {
                                        openBrief(source, card.id, cards.map { it.ref })
                                    } else openPlan(source, card.id, doc.owner)
                                }
                            },
                            modifier = Modifier.testTag("$prefix-${card.id}"),
                        )
                    }
                }
            }
        }
    }
}

/** Badge the last known lists without subscribing the dock to each preview. */
@Composable
internal fun unreadBriefCount(model: AppModel, hosts: List<HostState>, owner: String?): Int {
    // Fill the badge before the first visit. Docs and Search refresh their own lists.
    if (model.selectedTab != AppTab.Docs && model.selectedTab != AppTab.Search) {
        for (host in hosts) key(host.id) {
            if (host.hasCurrentSnapshot && host.snapshot?.capabilities?.documents == true) {
                LaunchedEffect(host.syncGeneration) {
                    if (model.docs.state(host.id).listedGeneration != host.syncGeneration) {
                        model.docs.refresh(model.store, host.id)
                    }
                }
            }
        }
    }
    val docs = model.docs.hosts.collectAsStateWithLifecycle()
    val marks by model.docs.marks.collectAsStateWithLifecycle()
    val ids = hosts.map { it.id }
    val lists by
        remember(docs, ids) {
            derivedStateOf {
                ids.associateWith { HostDocsState(briefs = docs.value[it]?.briefs.orEmpty()) }
            }
        }
    val live =
        hosts
            .filter { host ->
                host.hasCurrentSnapshot &&
                    docs.value[host.id]?.let {
                        it.error == null && it.listedGeneration == host.syncGeneration
                    } == true
            }
            .mapTo(mutableSetOf()) { it.id }
    val briefs = remember(lists, live) { lists.listedDocs(ids, DocSegment.Briefs, live) }
    return remember(briefs, marks, owner) {
        briefs.count { (owner == null || it.owner == owner) && marks.shows(BriefFilter.Unread, it) }
    }
}

@Composable
private fun BriefActions(
    doc: ListedDoc,
    unread: Boolean,
    archived: Boolean,
    toggleRead: (ListedDoc) -> Unit,
    toggleArchive: (ListedDoc) -> Unit,
    initiallyOpen: Boolean,
) {
    var open by remember(doc.key) { mutableStateOf(initiallyOpen) }
    Box {
        PilotMenu(open, { open = false }, source = MenuButton.Icon, button = {
            IconButton(
                onClick = { open = true },
                modifier = Modifier.testTag("brief-actions-${doc.key}"),
            ) {
                Icon(Icons.Filled.MoreVert, stringResource(R.string.docs_brief_actions, doc.card.title))
            }
        }) {
            PilotMenuItem(
                if (unread) ThreadGlyph.Read else ThreadGlyph.Unread,
                stringResource(
                    if (unread) R.string.conversation_mark_read
                    else R.string.conversation_mark_unread
                ),
                onClick = {
                    open = false
                    toggleRead(doc)
                },
                modifier = Modifier.testTag("brief-toggle-read"),
            )
            PilotMenuItem(
                if (archived) ThreadGlyph.Active else ThreadGlyph.Retire,
                stringResource(if (archived) R.string.docs_unarchive else R.string.docs_archive),
                onClick = {
                    open = false
                    toggleArchive(doc)
                },
                modifier = Modifier.testTag("brief-toggle-archive"),
            )
        }
    }
}

/** Plans / Briefs segmented switch. */
@Composable
private fun DocsSegmentSwitch(segment: DocSegment, onChange: (DocSegment) -> Unit) {
    Box(Modifier.fillMaxWidth()) {
        Spacer(
            Modifier.matchParentSize()
                .padding(vertical = 4.dp)
                .background(RiverPilotPalette.primaryText.copy(alpha = 0.07f), CircleShape)
        )
        Row(
            Modifier.fillMaxWidth()
                .height(IntrinsicSize.Min)
                .padding(horizontal = 3.dp)
                .selectableGroup(),
            horizontalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            val slot = Modifier.weight(1f).fillMaxHeight()
            DocsSegmentOption(
                label = stringResource(R.string.docs_plans),
                selected = segment == DocSegment.Plans,
                modifier = slot.testTag("docs-plans"),
                onClick = { onChange(DocSegment.Plans) },
            )
            DocsSegmentOption(
                label = stringResource(R.string.docs_briefs),
                selected = segment == DocSegment.Briefs,
                modifier = slot.testTag("docs-briefs"),
                onClick = { onChange(DocSegment.Briefs) },
            )
        }
    }
}

@Composable
private fun DocsSegmentOption(
    label: String,
    selected: Boolean,
    modifier: Modifier,
    onClick: () -> Unit,
) {
    val interactions = remember { MutableInteractionSource() }
    val selectedAlpha by
        animateFloatAsState(
            if (selected) 1f else 0f,
            animationSpec = MaterialTheme.motionScheme.fastEffectsSpec(),
            label = "Selected docs segment",
        )
    val ink = RiverPilotPalette.primaryText
    Box(
        modifier
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .selectable(
                selected = selected,
                interactionSource = interactions,
                indication = null,
                role = Role.RadioButton,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        val capsule = Modifier.matchParentSize().padding(vertical = 7.dp)
        Spacer(
            capsule
                .graphicsLayer { alpha = selectedAlpha }
                .dropShadow(
                    CircleShape,
                    Shadow(3.dp, Color.Black.copy(alpha = 0.1f), offset = DpOffset(0.dp, 1.dp)),
                )
                .background(RiverPilotPalette.card, CircleShape)
        )
        Spacer(capsule.clip(CircleShape).indication(interactions, ripple()))
        Text(
            label,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 7.dp),
            style = MaterialTheme.typography.bodyMedium,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            color = if (selected) ink else RiverPilotPalette.muted,
            textAlign = TextAlign.Center,
        )
    }
}

/** What Docs shows before there are any: a page drawn as one would look, and what lives here. */
@Composable
private fun DocsEmpty(segment: DocSegment) {
    val title =
        stringResource(
            if (segment == DocSegment.Plans) R.string.docs_empty_plans_title
            else R.string.docs_empty_briefs_title
        )
    val detail =
        stringResource(
            if (segment == DocSegment.Plans) R.string.docs_empty_plans_body
            else R.string.docs_empty_briefs_body
        )
    EmptyPage(
        if (segment == DocSegment.Plans) EmptyArt.Plans else EmptyArt.Briefs,
        title,
        Modifier.testTag("docs-empty"),
        detail,
    )
}

/** One tappable card per document. The brief menu remains a separate action. */
@Composable
private fun DocCardView(
    card: DocCard,
    preview: DocPreview?,
    computer: String?,
    unread: Boolean,
    actions: (@Composable () -> Unit)?,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val changed = messageAge(card.at, sidebar = true)
    val progress = card.progress?.takeIf { it.total > 0 }
    val statusWords =
        when {
            card.completed -> stringResource(R.string.docs_done)
            progress != null ->
                stringResource(R.string.docs_progress, progress.done, progress.total)
            else -> null
        }
    val source = card.thread?.takeUnless { it.isBlank() || it == card.title }
    val shape = RoundedCornerShape(16.dp)
    val visibleSteps = preview?.steps.orEmpty()
    val excerpt =
        card.summary?.takeIf { it.isNotBlank() }
            ?: preview?.lines?.firstOrNull { it.text.isNotBlank() }?.text
    val spokenPreview =
        if (visibleSteps.isEmpty()) excerpt?.take(240)
        else visibleSteps.joinToString(", ") { it.content.take(120) }
    val accessibilityLabel =
        listOfNotNull(card.title, spokenPreview, source, computer, statusWords, changed)
            .joinToString(", ")
    val unreadLabel = stringResource(R.string.sidebar_unread)

    Column(
        modifier
            .fillMaxWidth()
            .dropShadow(
                shape,
                Shadow(5.dp, Color.Black.copy(alpha = 0.07f), offset = DpOffset(0.dp, 1.dp)),
            )
            .clip(shape)
            .background(RiverPilotPalette.card)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics(mergeDescendants = true) {
                contentDescription = accessibilityLabel
                if (unread) stateDescription = unreadLabel
            }
            .padding(bottom = 14.dp)
    ) {
        Row(
            Modifier.fillMaxWidth()
                .padding(
                    start = 16.dp,
                    end = if (actions == null) 16.dp else 0.dp,
                    top = if (actions == null) 14.dp else 3.dp,
                ),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (unread)
                Spacer(Modifier.size(8.dp).background(RiverPilotPalette.unread, CircleShape))
            Text(
                card.title,
                Modifier.weight(1f),
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
                color = RiverPilotPalette.ink,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            actions?.invoke()
        }
        DocCardPage(
            visibleSteps,
            excerpt,
            loading = preview == null,
            modifier =
                Modifier.padding(horizontal = 16.dp)
                    .padding(top = if (actions == null) 10.dp else 0.dp, bottom = 12.dp)
                    .fillMaxWidth()
                    .testTag(
                        if (preview == null) "preview-loading-${card.id}" else "preview-${card.id}"
                    )
                    .clearAndSetSemantics {},
        )
        if (statusWords != null) {
            val fraction =
                if (card.completed || progress == null) 1f
                else (progress.done.toFloat() / progress.total).coerceIn(0f, 1f)
            Box(
                Modifier.padding(horizontal = 16.dp)
                    .padding(bottom = 10.dp)
                    .fillMaxWidth()
                    .height(3.dp)
                    .background(RiverPilotPalette.border, CircleShape)
            ) {
                Spacer(
                    Modifier.fillMaxWidth(fraction)
                        .fillMaxHeight()
                        .background(RiverPilotPalette.success, CircleShape)
                )
            }
        }
        val caption =
            listOfNotNull(computer ?: source, changed)
                .joinToString(stringResource(R.string.conversation_detail_separator))
        if (caption.isNotEmpty() || statusWords != null) {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    caption,
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall,
                    color = RiverPilotPalette.muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (statusWords != null)
                    Text(
                        statusWords,
                        style = MaterialTheme.typography.labelMedium,
                        color = RiverPilotPalette.muted,
                    )
            }
        }
    }
}

@Composable
private fun DocCardPage(
    steps: List<PlanTask>,
    excerpt: String?,
    loading: Boolean,
    modifier: Modifier = Modifier,
) {
    val style = MaterialTheme.typography.bodyMedium
    Column(modifier, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        when {
            loading && excerpt == null ->
                for (fraction in listOf(0.9f, 0.65f)) {
                    Spacer(
                        Modifier.fillMaxWidth(fraction)
                            .height(5.dp)
                            .background(
                                RiverPilotPalette.primaryText.copy(alpha = 0.08f),
                                CircleShape,
                            )
                    )
                }
            steps.isNotEmpty() -> {
                for (step in steps) {
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(7.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        StepMarker(step.status, style.lineHeight, 14.dp)
                        Text(
                            step.content,
                            style = style,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            color =
                                if (step.status == "completed") RiverPilotPalette.muted
                                else RiverPilotPalette.ink,
                        )
                    }
                }
            }
            excerpt != null ->
                Text(
                    excerpt,
                    style = style,
                    color = RiverPilotPalette.muted,
                    maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                )
        }
    }
}

/** Center on the first line even when the text wraps or scales up. */
@Composable
private fun StepMarker(status: String?, lineHeight: TextUnit, size: Dp) {
    Box(
        Modifier.height(with(LocalDensity.current) { lineHeight.toDp() }),
        contentAlignment = Alignment.Center,
    ) {
        DocStepIcon(status, size)
    }
}

/** How a plan's step is marked, on its card, in the empty sketch, and in the plan detail. */
@Composable
internal fun DocStepIcon(status: String?, size: Dp) {
    val color =
        when (status) {
            "completed" -> RiverPilotPalette.success
            "in_progress" -> RiverPilotPalette.ink
            else -> RiverPilotPalette.muted
        }
    val checkInk = RiverPilotPalette.card
    Canvas(Modifier.size(size)) {
        val r = this.size.minDimension / 2f
        val stroke = (r * 0.28f).coerceAtLeast(1.2f)
        when (status) {
            "completed" -> {
                drawCircle(color = color, radius = r)
                val check =
                    Path().apply {
                        moveTo(this@Canvas.size.width * 0.28f, this@Canvas.size.height * 0.52f)
                        lineTo(this@Canvas.size.width * 0.44f, this@Canvas.size.height * 0.68f)
                        lineTo(this@Canvas.size.width * 0.73f, this@Canvas.size.height * 0.34f)
                    }
                drawPath(
                    check,
                    color = checkInk,
                    style = Stroke(width = stroke, cap = StrokeCap.Round, join = StrokeJoin.Round),
                )
            }
            "in_progress" -> {
                drawCircle(color = color, radius = r - stroke / 2f, style = Stroke(width = stroke))
                drawCircle(color = color, radius = r * 0.4f)
            }
            "cancelled" -> {
                drawCircle(color = color, radius = r - stroke / 2f, style = Stroke(width = stroke))
                val inset = this.size.minDimension * 0.31f
                drawLine(
                    color,
                    Offset(inset, inset),
                    Offset(this.size.width - inset, this.size.height - inset),
                    strokeWidth = stroke,
                    cap = StrokeCap.Round,
                )
                drawLine(
                    color,
                    Offset(this.size.width - inset, inset),
                    Offset(inset, this.size.height - inset),
                    strokeWidth = stroke,
                    cap = StrokeCap.Round,
                )
            }
            else -> {
                drawCircle(color = color, radius = r - stroke / 2f, style = Stroke(width = stroke))
            }
        }
    }
}

/** Full-screen Plan reader pushed onto the Docs tab stack. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PlanDetailScreen(
    model: AppModel,
    hostId: String,
    planId: String,
    onBack: () -> Unit,
    preloaded: PlanDetail? = null,
) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val host = remember(hosts, hostId) { hosts.firstOrNull { it.id == hostId } }
    val hostReady =
        host != null &&
            host.hasCurrentSnapshot &&
            effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses) ==
                ConnectionState.Open
    val unsupported = host?.snapshot != null && host.snapshot?.capabilities?.documents != true

    var detail by remember(hostId, planId, preloaded) { mutableStateOf(preloaded) }
    var loading by remember(hostId, planId, preloaded) { mutableStateOf(preloaded == null) }
    var error by remember(hostId, planId) { mutableStateOf<String?>(null) }
    var retryToken by remember(hostId, planId) { mutableIntStateOf(0) }

    val docs by model.docs.hosts.collectAsStateWithLifecycle()
    val attempt = docs[hostId]?.builds?.get(planId)
    val starting = attempt?.status == BuildAttempt.Status.Starting
    var verified by
        remember(
            hostId,
            planId,
            preloaded,
            hostReady,
            unsupported,
            host?.syncGeneration,
            attempt,
            retryToken,
        ) {
            mutableStateOf(false)
        }
    var refreshing by remember(hostId, planId) { mutableStateOf(false) }
    LaunchedEffect(
        hostId,
        planId,
        attempt,
        preloaded,
        hostReady,
        unsupported,
        host?.syncGeneration,
        retryToken,
    ) {
        if (preloaded != null) {
            detail = preloaded
            loading = false
            error = null
            return@LaunchedEffect
        }
        if (unsupported) {
            loading = false
            error = "Plans & Briefs require a newer River Pilot on your computer."
            return@LaunchedEffect
        }
        if (!hostReady) {
            if (detail == null) {
                loading = true
                error = null
            }
            return@LaunchedEffect
        }
        if (starting) return@LaunchedEffect
        if (detail == null) loading = true
        error = null
        refreshing = true
        try {
            val matches = model.docs.state(hostId).plans.filter { it.id == planId }
            val listed =
                matches.firstOrNull { (it.host ?: hostId) == hostId } ?: matches.singleOrNull()
            val owner = (model.currentRoute as? AppRoute.Plan)?.owner ?: listed?.host ?: hostId
            check(matches.isEmpty() || (listed != null && (listed.host ?: hostId) == owner))
            val result = model.store.plan(hostId, planId)
            check(result.id == planId && (result.host ?: hostId) == owner)
            detail = result
            verified = true
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (detail == null) {
                error = "Could not load plan."
            }
        } finally {
            refreshing = false
        }
        loading = false
    }

    PlanDetailContent(
        detail = detail,
        hostId = hostId,
        hosts = hosts,
        plans = docs[hostId]?.plans.orEmpty(),
        pairedName = { model.pairingFor(it)?.hostName },
        loading = loading,
        error = error,
        retry = { retryToken++ },
        onBack = onBack,
        openThread = model::open,
        links = { key, content -> ThreadLinks(model, key, content = content) },
        bottomBar = {
            val plan = detail
            if (plan != null && preloaded == null && !unsupported) {
                val target =
                    if (verified && hostReady)
                        model.docs.buildTarget(model.store, hostId, host.syncGeneration, plan)
                    else null
                PlanBuildBar(
                    plan,
                    target,
                    attempt,
                    host?.name,
                    hostReady,
                    host?.snapshot?.capabilities?.buildPlan == true,
                    refreshing,
                    plan.isBuilding(host),
                    host
                        ?.takeIf { verified && plan.threadId in it.snapshot?.owned.orEmpty() }
                        ?.let(plan::buildBlock),
                    onReload = { retryToken++ },
                    ownerTitle = { model.store.host(it.host)?.thread(it.thread)?.title },
                    onBuild = { model.buildPlan(plan, it) },
                )
            }
        },
    )
}

@Composable
private fun <T : Any> DocumentReader(
    detail: T?,
    loading: Boolean,
    error: String?,
    retry: () -> Unit,
    onBack: () -> Unit,
    heading: String,
    modifier: Modifier = Modifier,
    actions: @Composable () -> Unit = {},
    pageHeader: (@Composable () -> Unit)? = null,
    saveBody: @Composable (@Composable () -> Unit) -> Unit = { it() },
    bottomBar: @Composable () -> Unit = {},
    content: @Composable (T) -> Unit,
) {
    val editing = WindowInsets.ime.getBottom(LocalDensity.current) > 0
    DetailScaffold(
        onBack = onBack,
        title = { ReaderHeading(heading, paged = pageHeader != null, compact = editing) },
        actions = actions,
        backTag = "doc-back",
    ) {
        if (!editing) pageHeader?.invoke()
        saveBody {
            Column(
                Modifier.weight(1f)
                    .fillMaxWidth()
                    .then(modifier)
                    .testTag("document-body")
                    .verticalScroll(rememberScrollState())
            ) {
                // With the keyboard up, let the source row scroll away so the answer stays
                // reachable.
                if (editing) pageHeader?.invoke()
                Box(
                    Modifier.fillMaxWidth()
                        .padding(horizontal = RiverPilotMetrics.pageMargin)
                        .padding(bottom = 16.dp)
                ) {
                    when {
                        loading ->
                            CircularProgressIndicator(
                                Modifier.align(Alignment.TopCenter).padding(top = 24.dp)
                            )
                        error != null ->
                            Column(
                                Modifier.fillMaxWidth().testTag("doc-detail-error"),
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Text(
                                    error,
                                    color = RiverPilotPalette.error,
                                    style = MaterialTheme.typography.bodyMedium,
                                )
                                TextButton(onClick = retry) {
                                    Text(stringResource(R.string.inbox_retry))
                                }
                            }
                        detail != null -> content(detail)
                    }
                }
            }
        }
        bottomBar()
    }
}

@Composable
internal fun PlanDetailContent(
    detail: PlanDetail?,
    hostId: String,
    hosts: List<HostState>,
    plans: List<PlanSummary>,
    onBack: () -> Unit,
    openThread: (ThreadKey) -> Unit,
    pairedName: (String) -> String? = { null },
    loading: Boolean = false,
    error: String? = null,
    retry: () -> Unit = {},
    links: @Composable (ThreadKey, @Composable () -> Unit) -> Unit = { _, content -> content() },
    bottomBar: @Composable () -> Unit,
) {
    val host = hosts.firstOrNull { it.id == hostId }
    DocumentReader(
        detail,
        loading,
        error,
        retry,
        onBack,
        heading =
            detail?.title?.takeIf { it.isNotBlank() } ?: stringResource(R.string.docs_plan_title),
        actions = {
            if (detail != null && error == null && !loading) {
                val state = if (detail.isBuilding(host)) "building" else detail.state
                if (!state.isNullOrBlank()) {
                    val completed = state == "completed"
                    Text(
                        state.replaceFirstChar { it.uppercase() },
                        modifier =
                            Modifier.background(RiverPilotPalette.headerControl, CircleShape)
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                        style = MaterialTheme.typography.labelMedium,
                        color = if (completed) RiverPilotPalette.success else RiverPilotPalette.ink,
                    )
                }
            }
        },
        bottomBar = bottomBar,
    ) { plan ->
        val content: @Composable () -> Unit = {
            Column(
                Modifier.fillMaxWidth().testTag("plan-detail"),
                verticalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                PlanSource(plan, hostId, hosts, plans, pairedName, openThread)
                plan.summary
                    ?.takeIf { it.isNotBlank() }
                    ?.let { summary -> SelectionContainer { MarkdownView(summary) } }
                plan.todos
                    ?.takeIf { it.isNotEmpty() }
                    ?.let { todos ->
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text(
                                stringResource(R.string.docs_tasks_heading),
                                style = MaterialTheme.typography.titleMedium,
                                modifier = Modifier.semantics { heading() },
                            )
                            for (task in todos) {
                                val cancelled = task.status == "cancelled"
                                Row(
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                    verticalAlignment = Alignment.Top,
                                ) {
                                    StepMarker(
                                        task.status,
                                        MaterialTheme.typography.bodyMedium.lineHeight,
                                        15.dp,
                                    )
                                    Text(
                                        task.content,
                                        style =
                                            MaterialTheme.typography.bodyMedium.copy(
                                                textDecoration =
                                                    if (cancelled) TextDecoration.LineThrough
                                                    else TextDecoration.None
                                            ),
                                        color =
                                            if (cancelled) RiverPilotPalette.muted
                                            else RiverPilotPalette.ink,
                                    )
                                }
                            }
                        }
                    }
                plan.text
                    ?.takeIf { it.isNotBlank() }
                    ?.let { body ->
                        HorizontalDivider(color = RiverPilotPalette.border)
                        SelectionContainer { MarkdownView(body) }
                    }
            }
        }
        val threadId = plan.threadId
        if (threadId != null) links(ThreadKey(hostId, threadId), content) else content()
    }
}

@Composable
private fun PlanSource(
    plan: PlanDetail,
    hostId: String,
    hosts: List<HostState>,
    plans: List<PlanSummary>,
    pairedName: (String) -> String?,
    openThread: (ThreadKey) -> Unit,
) {
    val ownerId = plan.host ?: hostId
    val owner = hosts.firstOrNull { it.id == ownerId }
    val threadId = plan.threadId
    val listed =
        plans.firstOrNull {
            it.id == plan.id &&
                (it.host ?: hostId) == ownerId &&
                it.revision == plan.revision?.toDouble()
        }
    val age = messageAge(plan.at ?: listed?.at)
    Column {
        if (threadId != null && threadId in owner?.snapshot?.owned.orEmpty()) {
            val title =
                owner?.thread(threadId)?.title?.takeIf { it.isNotBlank() }
                    ?: plan.threadTitle?.takeIf { it.isNotBlank() }
                    ?: stringResource(R.string.search_untitled)
            TextButton(
                onClick = { openThread(ThreadKey(ownerId, threadId)) },
                modifier = Modifier.testTag("plan-owner"),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(vertical = 8.dp),
            ) {
                Text(stringResource(R.string.plan_owner, title))
            }
        }
        Caption(
            listOfNotNull(
                    plan.revision?.let { stringResource(R.string.plan_revision, it) },
                    hosts.ownerHostName(ownerId, threadId, pairedName(ownerId))
                        ?: stringResource(R.string.docs_other_computer),
                    age?.let { stringResource(R.string.brief_updated, it) },
                )
                .joinToString(" · "),
            Modifier.testTag("plan-source"),
        )
    }
}

@Composable
internal fun PlanBuildBar(
    plan: PlanDetail,
    target: PlanBuild?,
    attempt: BuildAttempt?,
    computer: String?,
    ready: Boolean,
    capable: Boolean,
    refreshing: Boolean,
    building: Boolean,
    block: BuildBlock?,
    onReload: () -> Unit,
    ownerTitle: (ThreadKey) -> String?,
    onBuild: (PlanBuild) -> Unit,
    initiallyConfirming: Boolean = false,
) {
    val starting = attempt?.status == BuildAttempt.Status.Starting
    val accepted =
        attempt?.status == BuildAttempt.Status.Accepted && attempt.target.revision == plan.revision
    val active = plan.state == "active" && !building
    if (!active && !starting && !accepted) return
    var confirming by
        remember(target, plan, attempt) { mutableStateOf(initiallyConfirming && attempt == null) }
    Column(
        Modifier.fillMaxWidth().navigationBarsPadding().padding(pagePadding),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        if (active || starting) {
            Button(
                onClick = { confirming = true },
                enabled = target != null && !starting,
                modifier = Modifier.fillMaxWidth().testTag("plan-build"),
            ) {
                Text(if (starting) "Starting…" else "Build plan")
            }
        }
        val notice =
            when {
                starting -> null
                accepted -> "Build requested for revision ${plan.revision}."
                !ready -> "Reconnect to the computer to build this plan."
                !capable -> "Update River Pilot on the computer to build plans."
                refreshing -> "Checking the latest revision…"
                block == BuildBlock.Waiting -> stringResource(R.string.docs_build_waiting)
                block == BuildBlock.Busy -> stringResource(R.string.docs_build_busy)
                block == BuildBlock.Queued -> stringResource(R.string.docs_build_queued)
                block == BuildBlock.Inactive -> stringResource(R.string.docs_build_inactive)
                attempt?.status == BuildAttempt.Status.Unconfirmed &&
                    attempt.target.revision != plan.revision ->
                    "The plan changed. Review this revision before building."
                attempt?.status == BuildAttempt.Status.Unconfirmed ->
                    "Build not confirmed. Check the thread before trying again."
                target == null -> "Cannot verify the current plan and owner."
                else -> null
            }
        notice?.let { Caption(it, Modifier.testTag("plan-build-caption")) }
        if (
            target == null &&
                (block == null || block == BuildBlock.Unverified) &&
                !starting &&
                ready &&
                capable &&
                !refreshing &&
                !building
        ) {
            TextButton(onClick = onReload) { Text("Reload plan") }
        }
    }
    if (confirming && target != null) {
        CompactDialog(
            onDismissRequest = { confirming = false },
            title = "Build plan?",
            text = {
                val owner = ownerTitle(target.owner) ?: target.owner.thread
                Text(
                    "Start building “${plan.title ?: plan.id}” (revision ${target.revision}) in “$owner” on $computer?"
                )
            },
        ) {
            DialogAction("Cancel", { confirming = false }, Modifier.testTag("plan-build-cancel"))
            DialogAction(
                "Start build",
                onClick = {
                    if (confirming) {
                        confirming = false
                        onBuild(target)
                    }
                },
                modifier = Modifier.testTag("plan-build-confirm"),
                primary = true,
            )
        }
    }
}

/** Full-screen Brief reader pushed onto the Docs tab stack. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun BriefDetailScreen(
    model: AppModel,
    hostId: String,
    briefId: String,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
    preloaded: BriefDetail? = null,
    saveBody: @Composable (@Composable () -> Unit) -> Unit = { it() },
) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val host = remember(hosts, hostId) { hosts.firstOrNull { it.id == hostId } }
    val hostReady =
        host != null &&
            host.hasCurrentSnapshot &&
            effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses) ==
                ConnectionState.Open
    val unsupported = host?.snapshot != null && host.snapshot?.capabilities?.documents != true

    val loadFailed = stringResource(R.string.docs_brief_load_failed)
    val route =
        (model.currentRoute as? AppRoute.Brief)?.takeIf { it.host == hostId && it.id == briefId }
    var detail by
        remember(route, hostId, briefId, preloaded) { mutableStateOf(preloaded ?: route?.lastRead) }
    var loading by remember(route, hostId, briefId, preloaded) { mutableStateOf(detail == null) }
    var error by remember(hostId, briefId) { mutableStateOf<String?>(null) }
    var retryToken by remember(hostId, briefId) { mutableIntStateOf(0) }

    LaunchedEffect(
        hostId,
        briefId,
        preloaded,
        hostReady,
        unsupported,
        host?.syncGeneration,
        retryToken,
    ) {
        if (preloaded != null) {
            detail = preloaded
            loading = false
            error = null
            return@LaunchedEffect
        }
        if (unsupported) {
            loading = false
            error = "Plans & Briefs require a newer River Pilot on your computer."
            return@LaunchedEffect
        }
        if (!hostReady) {
            if (detail == null) {
                loading = true
                error = null
            }
            return@LaunchedEffect
        }
        if (detail == null) loading = true
        error = null
        try {
            detail = model.docs.readBrief(model.store, hostId, briefId, route?.ref?.owner)
            route?.lastRead = detail
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            if (detail == null) error = loadFailed
        }
        loading = false
    }

    BriefDetailContent(
        detail = detail,
        ref = route?.ref ?: DocRef(hostId, briefId),
        hosts = hosts,
        briefs = model.docs.state(hostId).briefs,
        pageIndex = route?.pages?.indexOf(route.ref) ?: -1,
        pageCount = route?.pages?.size ?: 0,
        onPage = { if (route != null) model.pageBrief(route, it) },
        modifier = modifier,
        saveBody = saveBody,
        onBack = onBack,
        openThread = model::open,
        pairedName = { model.pairingFor(it)?.hostName },
        loading = loading,
        error = error,
        retry = { retryToken++ },
        links = { key, content -> ThreadLinks(model, key, content = content) },
        questions = { brief, computer ->
            // The document supplies no controls. Only the owning computer's live
            // snapshot can offer a question, using the thread's draft.
            val owner = brief.threadId
            val snapshot = computer?.snapshot
            if (
                computer?.hasCurrentSnapshot == true &&
                    effectiveHostConnection(
                        computer.id,
                        connection,
                        hostConnections,
                        pairingStatuses,
                    ) == ConnectionState.Open &&
                    brief.id == briefId &&
                    owner != null &&
                    snapshot != null &&
                    owner in snapshot.owned
            ) {
                for (item in snapshot.items) {
                    if (
                        item.threadId == owner &&
                            item.kind == ItemKind.Question &&
                            item.isPendingRequest &&
                            !item.request?.questions.isNullOrEmpty()
                    ) {
                        key(computer.id, owner, item.id) {
                            QuestionCard(item, computer.id, model.store, model.drafts)
                        }
                    }
                }
            }
        },
    )
}

@Composable
internal fun BriefDetailContent(
    detail: BriefDetail?,
    ref: DocRef,
    hosts: List<HostState>,
    briefs: List<BriefSummary>,
    pageIndex: Int,
    pageCount: Int,
    onPage: (Int) -> Unit,
    onBack: () -> Unit,
    openThread: (ThreadKey) -> Unit,
    modifier: Modifier = Modifier,
    pairedName: (String) -> String? = { null },
    loading: Boolean = false,
    error: String? = null,
    retry: () -> Unit = {},
    links: @Composable (ThreadKey, @Composable () -> Unit) -> Unit = { _, content -> content() },
    saveBody: @Composable (@Composable () -> Unit) -> Unit = { it() },
    body: @Composable (BriefDetail) -> Unit = { BriefBody(it.html, it.text) },
    questions: @Composable (BriefDetail, HostState?) -> Unit,
) {
    val paging = pageIndex >= 0 && pageCount > 1
    val ownerId = detail?.host ?: ref.owner
    val listed = briefs.firstOrNull { it.id == ref.id && (it.host ?: ref.host) == ownerId }
    val computer = hosts.firstOrNull { it.id == ownerId }
    val threadId = detail?.threadId ?: listed?.threadId
    val thread = threadId?.let { computer?.thread(it) }
    val title = thread?.title ?: detail?.threadTitle ?: listed?.threadTitle
    val age = messageAge(detail?.at ?: listed?.at)
    val source =
        listOfNotNull(
                hosts.ownerHostName(ownerId, threadId, pairedName(ownerId))
                    ?: stringResource(R.string.docs_other_computer),
                age?.let { stringResource(R.string.brief_updated, it) },
            )
            .joinToString(" · ")
    val owner: @Composable () -> Unit = {
        val maxLines = if (paging) 2 else Int.MAX_VALUE
        if (!title.isNullOrBlank() && threadId != null && thread != null) {
            TextButton(
                onClick = { openThread(ThreadKey(ownerId, threadId)) },
                modifier = Modifier.testTag("brief-owner"),
                shape = RoundedCornerShape(8.dp),
                contentPadding = PaddingValues(vertical = 8.dp),
            ) {
                Text(title, maxLines = maxLines, overflow = TextOverflow.Ellipsis)
            }
        } else {
            Text(
                title?.takeIf { it.isNotBlank() } ?: source,
                modifier =
                    if (title.isNullOrBlank()) Modifier.testTag("brief-source") else Modifier,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = maxLines,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
    val pageHeader: @Composable () -> Unit = {
        ReaderSource(pageIndex, pageCount) {
            if (detail != null && !loading && error == null) owner()
        }
    }
    DocumentReader(
        detail,
        loading,
        error,
        retry,
        onBack,
        heading =
            detail?.title?.takeIf { it.isNotBlank() }
                ?: listed?.title?.takeIf { it.isNotBlank() }
                ?: stringResource(R.string.docs_brief_title),
        modifier = modifier,
        actions = { if (paging) ReaderNavigation(ReaderKind.Brief, pageIndex, pageCount, onPage) },
        pageHeader = if (paging) pageHeader else null,
        saveBody = saveBody,
    ) { brief ->
        val content: @Composable () -> Unit = {
            Column(
                Modifier.fillMaxWidth().testTag("brief-detail"),
                verticalArrangement = Arrangement.spacedBy(16.dp),
            ) {
                if (!paging || !title.isNullOrBlank()) {
                    Column {
                        if (!paging) owner()
                        if (!title.isNullOrBlank())
                            Caption(source, Modifier.testTag("brief-source"))
                    }
                }
                brief.summary
                    ?.takeIf { it.isNotBlank() }
                    ?.let { summary ->
                        Text(
                            summary,
                            style = MaterialTheme.typography.bodyMedium,
                            color = RiverPilotPalette.muted,
                        )
                    }
                key(ref.host, ref.id) { body(brief) }
                questions(brief, computer)
            }
        }
        if (threadId != null) links(ThreadKey(ownerId, threadId), content) else content()
    }
}
