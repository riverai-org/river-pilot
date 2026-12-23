package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PaletteChoice
import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.CodeTokenKind
import ai.river.pilot.kit.CodeTokenizer
import ai.river.pilot.kit.Inline
import ai.river.pilot.kit.MarkdownBlock
import ai.river.pilot.kit.MarkdownParser
import ai.river.pilot.kit.StreamingMarkdownParser
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageEvent.LinkKind
import ai.river.pilot.kit.threadTitle
import androidx.core.net.toUri
import ai.river.pilot.kit.owner
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.ProvideTextStyle
import androidx.compose.material3.Text
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.LinkInteractionListener
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

internal object RiverPilotMetrics {
    val pageMargin = 20.dp
    val touchTarget = 48.dp
    val topBarHeight = 52.dp
}

// Default iOS Dynamic Type sizes and leading from River Pilot/Views/Theme.swift, using Android's
// system face and sp so the user's font size and Android's accessibility scaling still apply.
private fun type(size: Int, leading: Int, weight: FontWeight = FontWeight.Normal) =
    TextStyle(fontSize = size.sp, lineHeight = leading.sp, fontWeight = weight)

private val riverPilotTypography = Typography(
    fontFamily = FontFamily.SansSerif,
    headlineLarge = type(28, 34, FontWeight.SemiBold),
    headlineMedium = type(22, 28, FontWeight.SemiBold),
    headlineSmall = type(20, 25, FontWeight.SemiBold),
    titleLarge = type(20, 25, FontWeight.SemiBold),
    titleMedium = type(17, 22, FontWeight.SemiBold),
    titleSmall = type(15, 20, FontWeight.SemiBold),
    bodyLarge = type(16, 21),
    bodyMedium = type(15, 20),
    bodySmall = type(13, 18),
    labelLarge = type(15, 20, FontWeight.Medium),
    labelMedium = type(12, 16, FontWeight.SemiBold),
    labelSmall = type(11, 13, FontWeight.Medium),
)

@Composable
fun RiverPilotTheme(
    dark: Boolean = isSystemInDarkTheme(),
    palette: PaletteChoice = PaletteChoice.Default,
    pureBlack: Boolean = false,
    readingPercent: Int = 100,
    content: @Composable () -> Unit,
) {
    val context = LocalContext.current
    val custom = remember(palette, dark, pureBlack) { palette.colors(dark, pureBlack) }
    val scheme = remember(context, dark, LocalConfiguration.current, custom) {
        val base = when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
            dark -> darkColorScheme()
            else -> lightColorScheme()
        }
        val ink = if (palette == PaletteChoice.Default) custom.ink else if (dark) Color(0xFFEDECE6) else Color(0xFF252620)
        val page = if (palette == PaletteChoice.Default) custom.page else if (dark) Color(0xFF151613) else Color(0xFFFAF9F5)
        custom.material(base).copy(
            onSecondaryContainer = ink, onPrimaryContainer = ink, inversePrimary = page,
            onBackground = ink, onSurface = ink, inverseSurface = ink, inverseOnSurface = page,
            outline = if (palette == PaletteChoice.Default) custom.controlBorder else base.outline,
            tertiaryContainer = if (dark) Color(0xFF342A16) else Color(0xFFF6ECD6),
            onTertiaryContainer = if (dark) Color(0xFFF3DDA8) else Color(0xFF3A2600),
            errorContainer = if (dark) Color(0xFF331D18) else Color(0xFFF4E4DF),
            onErrorContainer = if (dark) Color(0xFFF7C9BD) else Color(0xFF4A1B12),
        )
    }
    val system = LocalDensity.current
    val reading = remember(system, readingPercent) {
        if (readingPercent == 100) system else Density(system.density, system.fontScale * readingPercent / 100f)
    }
    CompositionLocalProvider(LocalPilotColors provides custom, LocalDensity provides reading) {
        MaterialExpressiveTheme(colorScheme = scheme, typography = riverPilotTypography) {
            ProvideTextStyle(riverPilotTypography.bodyMedium, content)
        }
    }
}

/** Dismisses the soft keyboard and clears text focus when the user starts scrolling a list. */
@Composable
internal fun rememberDismissKeyboardOnScroll(): NestedScrollConnection {
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    return remember(focus, keyboard) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (source == NestedScrollSource.UserInput && available.y != 0f) {
                    focus.clearFocus()
                    keyboard?.hide()
                }
                return Offset.Zero
            }
        }
    }
}

internal enum class FieldStyle { Outlined, Search, Dialog }

/** The search, dialog and message fields share their editing and accessibility behavior. */
@Composable
internal fun RiverPilotTextField(
    value: String,
    onValueChange: (String) -> Unit,
    placeholder: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    maxLines: Int = 1,
    leadingIcon: (@Composable () -> Unit)? = null,
    trailingIcon: (@Composable () -> Unit)? = null,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    fieldStyle: FieldStyle = FieldStyle.Outlined,
    keyboardActions: KeyboardActions = KeyboardActions.Default,
) {
    val interaction = remember { MutableInteractionSource() }
    val search = fieldStyle == FieldStyle.Search
    val dialog = fieldStyle == FieldStyle.Dialog
    val colors = if (fieldStyle == FieldStyle.Outlined) OutlinedTextFieldDefaults.colors() else {
        val fill = if (dialog) RiverPilotPalette.colors.control else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.06f)
        OutlinedTextFieldDefaults.colors(
            focusedContainerColor = fill, unfocusedContainerColor = fill,
            unfocusedBorderColor = Color.Transparent,
            focusedBorderColor = if (dialog) RiverPilotPalette.colors.controlBorder else MaterialTheme.colorScheme.outline,
        )
    }
    val style = if (search) MaterialTheme.typography.titleMedium.copy(fontWeight = FontWeight.Normal) else MaterialTheme.typography.bodyMedium
    val singleLine = maxLines == 1
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier.heightIn(min = RiverPilotMetrics.touchTarget).semantics { contentDescription = placeholder },
        enabled = enabled,
        textStyle = style.copy(color = if (enabled) colors.unfocusedTextColor else colors.disabledTextColor),
        singleLine = singleLine,
        maxLines = maxLines,
        keyboardOptions = keyboardOptions,
        keyboardActions = keyboardActions,
        interactionSource = interaction,
        cursorBrush = SolidColor(colors.cursorColor),
        decorationBox = { innerTextField ->
            OutlinedTextFieldDefaults.DecorationBox(
                value = value,
                innerTextField = innerTextField,
                enabled = enabled,
                singleLine = singleLine,
                visualTransformation = VisualTransformation.None,
                interactionSource = interaction,
                placeholder = { Text(placeholder, Modifier.clearAndSetSemantics {}, style = style) },
                leadingIcon = leadingIcon,
                trailingIcon = trailingIcon,
                colors = colors,
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                container = {
                    OutlinedTextFieldDefaults.Container(
                        enabled, false, interaction, modifier = if (search) Modifier.padding(vertical = 2.dp) else Modifier,
                        colors = colors, shape = if (dialog) RoundedCornerShape(12.dp) else MaterialTheme.shapes.extraLarge,
                    )
                },
            )
        },
    )
}

/** The few colors that carry meaning; everything else comes from the theme. */
object StatusColors {
    val waiting: Color @Composable get() = if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) Color(0xFFEFC16B) else Color(0xFF865600)
    val running: Color @Composable get() = MaterialTheme.colorScheme.onSurface
    val unread: Color @Composable get() = if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) Color(0xFF98C1FF) else Color(0xFF2B5CA0)
    val online = Color(0xFF16A34A)

    @Composable
    fun of(attention: Attention): Color =
        when (attention) {
            Attention.Waiting -> waiting
            Attention.Running -> running
            Attention.Unread -> unread
            Attention.Idle -> MaterialTheme.colorScheme.outlineVariant
        }

    // Desktop --warp-N colors converted from OKLCH to sRGB, as in iOS Theme.swift.
    private val warps = listOf(
        Color(0xFF4675A4) to Color(0xFF8AB5E3),
        Color(0xFF42815A) to Color(0xFF88C19B),
        Color(0xFF966634) to Color(0xFFD5A77B),
        Color(0xFF7E649C) to Color(0xFFBDA5DA),
        Color(0xFF9F5B5C) to Color(0xFFE09D9C),
        Color(0xFF118186) to Color(0xFF6FC1C5),
        Color(0xFF995B79) to Color(0xFFD99CB8),
        Color(0xFF757633) to Color(0xFFB4B67A),
        Color(0xFF7233BB) to Color(0xFFB88DFF),
        Color(0xFF5449D0) to Color(0xFF979CFF),
        Color(0xFF9827A0) to Color(0xFFDF7BE5),
        Color(0xFFB8217C) to Color(0xFFF780BC),
        Color(0xFFBE1219) to Color(0xFFFF7266),
        Color(0xFFA90042) to Color(0xFFF55A7D),
    )

    @Composable
    fun warp(index: Int): Color {
        val (light, dark) = warps[kotlin.math.abs(index % warps.size)]
        return if (MaterialTheme.colorScheme.surface.luminance() < 0.5f) dark else light
    }

}

/** A centered message for an empty or unavailable page. */
@Composable
fun Unavailable(
    title: String,
    modifier: Modifier = Modifier,
    description: String = "",
    action: @Composable () -> Unit = {},
) {
    Column(
        modifier = modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text(title, style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center)
        if (description.isNotEmpty()) {
            Text(
                description,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        }
        action()
    }
}

/**
 * What links in one thread's Markdown resolve against: the GitHub URL of its workspace, for a
 * bare `#N`, what a `thread:<id>` link opens, and where its pictures are read from.
 */
data class MarkdownLinks(
    val repository: String? = null,
    val openThread: ((String) -> Unit)? = null,
    val pictures: PictureSource? = null,
    val openWeb: LinkInteractionListener? = null,
)

val LocalMarkdownLinks = staticCompositionLocalOf { MarkdownLinks() }

internal val LocalMarkdownBlockObserver = staticCompositionLocalOf<((MarkdownBlock) -> Unit)?> { null }

/** Classify a tapped link only. Host actions still require the canonical PR URL. */
private fun messageLinkKind(url: String): LinkKind {
    val uri = url.toUri()
    val parts = uri.pathSegments
    return if (uri.host == "github.com" && parts.getOrNull(2) == "pull" && parts.getOrNull(3)?.toIntOrNull() != null) LinkKind.Pr else LinkKind.Web
}

/** Resolves links for every Markdown surface. Only transcript and work links count as message taps. */
@Composable
fun ThreadLinks(
    model: AppModel,
    key: ThreadKey,
    reportMessageLinks: Boolean = false,
    content: @Composable () -> Unit,
) {
    // A relative path in a reply starts in the thread's folder, as it does on the desktop. The
    // folder is the one the computer sent: a thread it sent only a title for has none here.
    val initial =
        remember(model, key) {
            val host = model.store.host(key.host)
            host?.repoUrls?.get(key.thread) to host?.takeIf { it.hasRow(key.thread) }?.thread(key.thread)?.cwd
        }
    val linkContext by remember(model, key) { model.store.observeLinkContext(key) }.collectAsStateWithLifecycle(initial)
    val (repository, cwd) = linkContext
    // A mention may name a thread on another host; find its owner when it is tapped.
    val usage = if (reportMessageLinks) model.usage else null
    val handler = LocalUriHandler.current
    val links =
        remember(model, key, repository, cwd, usage, handler) {
            MarkdownLinks(
                repository,
                openThread = { id ->
                    val hosts = model.store.hosts.value
                    val target = ThreadKey(hosts.owner(id, key.host), id)
                    val changed = target != key && model.route != target
                    model.open(target)
                    if (usage != null && changed && hosts.threadTitle(id) != null) usage.track(UsageEvent.LinkOpened(LinkKind.Thread))
                },
                pictures = PictureSource(model.store, key.host, cwd),
                openWeb = usage?.let { sink ->
                    LinkInteractionListener { annotation ->
                        val url = (annotation as LinkAnnotation.Url).url
                        try {
                            handler.openUri(url)
                        } catch (unsupported: IllegalArgumentException) {
                            return@LinkInteractionListener
                        }
                        sink.track(UsageEvent.LinkOpened(messageLinkKind(url)))
                    }
                },
            )
        }
    CompositionLocalProvider(LocalMarkdownLinks provides links, content = content)
}

@Composable
fun MarkdownView(
    text: String,
    modifier: Modifier = Modifier,
    bodyStyle: TextStyle = MaterialTheme.typography.bodyMedium,
) = MarkdownBody(markdownBlocks(text), modifier, bodyStyle)

@Composable
private fun markdownBlocks(text: String): List<MarkdownBlock> {
    val repository = LocalMarkdownLinks.current.repository
    val parser = remember(repository) { StreamingMarkdownParser(repository) }
    return remember(parser, text) { parser.parse(text) }
}

@Composable
internal fun MarkdownBody(blocks: List<MarkdownBlock>, modifier: Modifier = Modifier, bodyStyle: TextStyle) {
    ProvideTextStyle(bodyStyle) {
        Column(modifier, verticalArrangement = Arrangement.spacedBy(10.dp)) {
            WithFindMarks(blocks) { for (block in blocks) MarkdownBlockView(block) }
        }
    }
}

/** Share one parse between the selectable text and its file previews, outside the text bubble. */
@Composable
internal fun MessageBody(
    text: String,
    attachments: List<Attachment>,
    received: Boolean,
    body: @Composable (List<MarkdownBlock>) -> Unit,
) {
    val blocks = markdownBlocks(text)
    if (attachments.isEmpty()) {
        body(blocks)
        return
    }
    val source = LocalMarkdownLinks.current.pictures
    val (prose, files, labels) = remember(blocks, attachments, source) {
        val byPath = attachments.associateBy { attachmentKey(it.path, source?.cwd) }
        val labels = mutableMapOf<String, String>()
        // Desktop adds stand-alone file links. Keep their labels on the tiles, but leave
        // links in sentences and paragraphs containing inline pictures exactly where they are.
        val prose = blocks.filterNot { block ->
            if (block !is MarkdownBlock.Paragraph) return@filterNot false
            val links = block.inline.mapNotNull { part ->
                when {
                    part is Inline.Plain && part.text.isBlank() -> null
                    part is Inline.Linked && MarkdownParser.pictures(part.children).isEmpty() -> {
                        val file = byPath[attachmentKey(part.destination, source?.cwd)] ?: return@filterNot false
                        file.path to MarkdownParser.plain(part.children).ifBlank { file.name }
                    }
                    else -> return@filterNot false
                }
            }
            labels.putAll(links)
            links.isNotEmpty()
        }
        val drawn = mutableSetOf<String>()
        if (source != null) prose.collectShownPictures(source, drawn)
        val remaining = byPath.entries.mapNotNull { (path, file) -> file.takeUnless { it.isImage && path in drawn } }
        Triple(prose, remaining, labels)
    }
    if (prose.isNotEmpty()) body(prose)
    AttachmentsRow(files, received = received, labels = labels)
}

// Compare paths on the thread's computer, never on the phone. Keep the original path for reads.
private fun attachmentKey(path: String, cwd: String?): String {
    val name = path.replace('\\', '/')
    val relative = !name.startsWith('/') && !name.startsWith("~/") && name != "~" && name.getOrNull(1) != ':'
    val full = if (relative && !cwd.isNullOrEmpty()) "${cwd.replace('\\', '/').trimEnd('/')}/$name" else name
    if ('.' !in full || '\u0000' in full || full.startsWith("//") || "://" in full) return full
    val root = when {
        full.startsWith("~/") -> "~"
        full.getOrNull(1) == ':' && full.getOrNull(2) == '/' -> full.take(2)
        else -> ""
    }
    return root + java.nio.file.Paths.get(full.removePrefix(root)).normalize().toString()
}

private fun List<MarkdownBlock>.collectShownPictures(source: PictureSource, drawn: MutableSet<String>) {
    for (block in this) when (block) {
        is MarkdownBlock.Paragraph -> for (image in MarkdownParser.pictures(block.inline)) {
            if (!image.isRemote && source.reads(image.destination)) drawn += attachmentKey(image.destination, source.cwd)
        }
        is MarkdownBlock.Quote -> block.blocks.collectShownPictures(source, drawn)
        is MarkdownBlock.Listing -> block.items.forEach { it.collectShownPictures(source, drawn) }
        else -> Unit
    }
}

@Composable
private fun MarkdownBlockView(block: MarkdownBlock) {
    LocalMarkdownBlockObserver.current?.let { observer -> SideEffect { observer(block) } }
    when (block) {
        is MarkdownBlock.Paragraph -> {
            val source = LocalMarkdownLinks.current.pictures
            val drawn = remember(block, source) { if (source == null) emptyList() else MarkdownParser.pictures(block.inline).filterNot { it.isRemote } }
            if (drawn.isEmpty()) {
                InlineText(block.inline)
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    InlineText(block.inline, picturesDrawn = true)
                    for (picture in drawn) {
                        val from = checkNotNull(source)
                        if (from.reads(picture.destination)) {
                            HostPicture(from, picture.destination, picture.description)
                        } else {
                            // Its description stands for it, as where pictures are not drawn.
                            Text(picture.label, Modifier.testTag("picture-unread"), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                }
            }
        }
        is MarkdownBlock.Heading ->
            InlineText(
                block.inline,
                when {
                    block.level <= 1 -> MaterialTheme.typography.titleLarge
                    block.level == 2 -> MaterialTheme.typography.titleMedium
                    else -> MaterialTheme.typography.titleSmall
                }.copy(fontWeight = FontWeight.Bold),
            )
        is MarkdownBlock.Code -> CodeBlock(block)
        is MarkdownBlock.Quote ->
            Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Box(Modifier.width(3.dp).fillMaxHeight().background(MaterialTheme.colorScheme.outlineVariant))
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) { for (inner in block.blocks) MarkdownBlockView(inner) }
            }
        is MarkdownBlock.Listing ->
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                block.items.forEachIndexed { index, item ->
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (block.ordered) {
                            Text(
                                "${index + 1}.",
                                Modifier.widthIn(min = 16.dp),
                                color = RiverPilotPalette.muted,
                                textAlign = TextAlign.End,
                            )
                        } else {
                            Box(
                                Modifier.padding(top = 8.dp).widthIn(min = 12.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Spacer(Modifier.size(5.dp).background(RiverPilotPalette.muted, CircleShape))
                            }
                        }
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) { for (inner in item) MarkdownBlockView(inner) }
                    }
                }
            }
        is MarkdownBlock.Table -> MarkdownTable(block)
        MarkdownBlock.Rule -> HorizontalDivider(Modifier.fillMaxWidth())
    }
}

@Composable
private fun MarkdownTable(block: MarkdownBlock.Table) {
    val body = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum")
    val heading = body.copy(fontWeight = FontWeight.SemiBold)
    Row(
        Modifier.clip(MaterialTheme.shapes.small)
            .background(MaterialTheme.colorScheme.surfaceContainerLow)
            .horizontalScroll(rememberScrollState()),
    ) {
        block.header.forEachIndexed { column, header ->
            val numeric = remember(block, column) {
                block.rows.all { row ->
                    val value = MarkdownParser.plain(row.getOrNull(column).orEmpty())
                    value.isBlank() || (value.any(Char::isDigit) && value.none(Char::isLetter))
                }
            }
            val alignment = if (numeric) Alignment.CenterEnd else Alignment.CenterStart
            val cell = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp)
            Column(Modifier.widthIn(min = 96.dp).width(IntrinsicSize.Max)) {
                Box(Modifier.background(MaterialTheme.colorScheme.surfaceContainer).then(cell), contentAlignment = alignment) {
                    InlineText(header, heading)
                }
                for (row in block.rows) {
                    HorizontalDivider(thickness = 0.5.dp)
                    Box(cell, contentAlignment = alignment) {
                        InlineText(row.getOrNull(column).orEmpty(), body)
                    }
                }
            }
        }
    }
}

internal val LocalCopyMessage = staticCompositionLocalOf<(Context, String, String) -> Unit> {
    { context, label, text ->
        context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText(label, text))
    }
}

internal data class CodeDisplay(val wrapped: Boolean = false, val expanded: Boolean = false)
internal val LocalCodeDisplay = staticCompositionLocalOf { CodeDisplay() }

@Composable
private fun CodeBlock(block: MarkdownBlock.Code) {
    val display = LocalCodeDisplay.current
    var wrapped by remember { mutableStateOf(display.wrapped) }
    var expanded by remember { mutableStateOf(display.expanded) }
    val shape = RoundedCornerShape(10.dp)
    Column(
        Modifier.fillMaxWidth()
            .clip(shape)
            .background(ConversationColors.panel)
            .border(0.5.dp, RiverPilotPalette.border, shape)
    ) {
        CodeHeader(block, wrapped, onWrap = { wrapped = !wrapped }, expanded = false) { expanded = true }
        HorizontalDivider(thickness = 0.5.dp, color = RiverPilotPalette.border)
        CodeText(block, wrapped)
    }
    if (expanded) {
        Dialog(onDismissRequest = { expanded = false }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
            Column(Modifier.fillMaxSize().background(ConversationColors.panel).testTag("expanded-code")) {
                CodeHeader(block, wrapped, onWrap = { wrapped = !wrapped }, expanded = true) { expanded = false }
                HorizontalDivider(thickness = 0.5.dp, color = RiverPilotPalette.border)
                SelectionContainer(Modifier.weight(1f).verticalScroll(rememberScrollState())) {
                    CodeText(block, wrapped)
                }
            }
        }
    }
}

@Composable
private fun highlightedCode(code: String, language: String?): AnnotatedString {
    val keyword = RiverPilotPalette.unread
    val string = RiverPilotPalette.success
    val number = RiverPilotPalette.warning
    val comment = RiverPilotPalette.muted
    val type = lerp(keyword, string, 0.55f)
    val property = lerp(number, RiverPilotPalette.error, 0.45f)
    val inserted = RiverPilotPalette.success
    val deleted = RiverPilotPalette.error
    return remember(code, language, keyword, string, number, comment, type, property, inserted, deleted) {
        val runs = CodeTokenizer.runs(code, language)
        if (runs.size == 1 && runs[0].kind == CodeTokenKind.Plain) {
            AnnotatedString(code)
        } else {
            buildAnnotatedString {
                for (run in runs) {
                    val color = when (run.kind) {
                        CodeTokenKind.Plain -> Color.Unspecified
                        CodeTokenKind.Keyword -> keyword
                        CodeTokenKind.String -> string
                        CodeTokenKind.Number -> number
                        CodeTokenKind.Comment -> comment
                        CodeTokenKind.Type -> type
                        CodeTokenKind.Property -> property
                        CodeTokenKind.Inserted -> inserted
                        CodeTokenKind.Deleted -> deleted
                    }
                    if (color == Color.Unspecified) append(run.text)
                    else withStyle(SpanStyle(color = color)) { append(run.text) }
                }
            }
        }
    }
}

@Composable
private fun CodeText(block: MarkdownBlock.Code, wrapped: Boolean) {
    val horizontal = rememberScrollState()
    val highlighted = highlightedCode(block.text, block.language)
    Box(if (wrapped) Modifier.fillMaxWidth().testTag("wrapped-code") else Modifier.fillMaxWidth().horizontalScroll(horizontal)) {
        MarkableText(
            block,
            highlighted,
            MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace, lineHeight = 19.sp),
            Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
        )
    }
}

@Composable
private fun CodeHeader(
    block: MarkdownBlock.Code,
    wrapped: Boolean,
    onWrap: () -> Unit,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    val context = LocalContext.current
    val copy = LocalCopyMessage.current
    var copied by remember(block.text) { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1_500)
            copied = false
        }
    }
    val wrapLabel = stringResource(if (wrapped) R.string.code_unwrap else R.string.code_wrap)
    val expandLabel = stringResource(R.string.code_expand)
    val copyLabel = stringResource(if (copied) R.string.message_code_copied else R.string.message_code_copy)
    DisableSelection {
        Row(
            Modifier.fillMaxWidth().heightIn(min = 36.dp).padding(start = 14.dp, end = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                block.language?.takeIf { it.isNotBlank() } ?: "code",
                Modifier.weight(1f),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.labelMedium.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Normal),
                color = RiverPilotPalette.muted,
            )
            IconButton(
                onClick = onWrap,
                modifier = Modifier.size(width = 38.dp, height = 36.dp).testTag("code-wrap"),
            ) {
                Icon(
                    painterResource(R.drawable.ic_code_wrap),
                    wrapLabel,
                    Modifier.size(16.dp),
                    tint = if (wrapped) RiverPilotPalette.primaryText else RiverPilotPalette.muted,
                )
            }
            if (!expanded) {
                IconButton(
                    onClick = onToggle,
                    modifier = Modifier.size(width = 38.dp, height = 36.dp).testTag("code-expand"),
                ) {
                    Icon(
                        painterResource(R.drawable.ic_code_expand),
                        expandLabel,
                        Modifier.size(15.dp),
                        tint = RiverPilotPalette.muted,
                    )
                }
            }
            IconButton(
                onClick = {
                    runCatching {
                        copy(context, block.language ?: "code", block.text)
                        copied = true
                    }
                },
                modifier = Modifier.size(width = 38.dp, height = 36.dp).testTag("code-copy"),
            ) {
                if (copied) {
                    Icon(Icons.Filled.Check, copyLabel, Modifier.size(16.dp), tint = RiverPilotPalette.muted)
                } else {
                    Icon(ThreadGlyph.Copy.image, copyLabel, Modifier.size(15.dp), tint = RiverPilotPalette.muted)
                }
            }
            if (expanded) {
                IconButton(onClick = onToggle, modifier = Modifier.size(width = 38.dp, height = 36.dp)) {
                    Icon(Icons.Filled.Close, stringResource(R.string.code_close), Modifier.size(16.dp), tint = RiverPilotPalette.muted)
                }
            }
        }
    }
}

/**
 * `inline` as text. A picture on the web is a link to it. One on the host is its description,
 * unless `picturesDrawn`: the caller draws it under the text, and a paragraph that holds nothing
 * else shows no text at all.
 */
@Composable
private fun InlineText(
    inline: List<Inline>,
    style: TextStyle = LocalTextStyle.current,
    picturesDrawn: Boolean = false,
) {
    val link = TextLinkStyles(SpanStyle(color = MaterialTheme.colorScheme.primary, textDecoration = TextDecoration.Underline))
    val code = SpanStyle(fontFamily = FontFamily.Monospace, fontSize = 0.9.em)
    val links = LocalMarkdownLinks.current
    val text =
        remember(inline, link, code, links.openThread, links.openWeb, picturesDrawn) {
            buildAnnotatedString { append(inline, InlineStyles(link, code, links.openThread, picturesDrawn, links.openWeb)) }
        }
    if (picturesDrawn && text.isBlank()) return
    val pills = remember(text) { text.getStringAnnotations(PILL, 0, text.length) }
    if (pills.isEmpty()) {
        MarkableText(inline, text, style)
        return
    }
    // Paint behind the existing selectable text. No placeholders, extra clipboard characters,
    // or second text measurement, even when a long path wraps across several lines.
    val codeFill = ConversationColors.code
    val threadFill = ConversationColors.control
    val border = ConversationColors.controlBorder
    var layout by remember(text) { mutableStateOf<TextLayoutResult?>(null) }
    MarkableText(
        inline, text,
        style = style,
        onTextLayout = { layout = it },
        modifier = Modifier.drawWithCache {
            val boxes = layout?.pillBounds(pills, 1.5.dp.toPx(), 1.dp.toPx()).orEmpty()
            val stroke = Stroke(0.75.dp.toPx())
            val codeRadius = CornerRadius(4.dp.toPx())
            val threadRadius = CornerRadius(6.dp.toPx())
            onDrawBehind {
                for ((rect, thread) in boxes) {
                    val radius = if (thread) threadRadius else codeRadius
                    drawRoundRect(if (thread) threadFill else codeFill, rect.topLeft, rect.size, radius)
                    drawRoundRect(border, rect.topLeft, rect.size, radius, alpha = if (thread) 1f else 0.65f, style = stroke)
                }
            }
        },
    )
}

private const val PILL = "pill"
private val threadStyle = TextLinkStyles(
    SpanStyle(fontSize = 0.88.em, fontWeight = FontWeight.Medium, textDecoration = TextDecoration.None),
)

private fun TextLayoutResult.pillBounds(
    spans: List<AnnotatedString.Range<String>>,
    padding: Float,
    inset: Float,
): List<Pair<Rect, Boolean>> = buildList {
    for (span in spans) {
        if (span.end <= span.start) continue
        for (line in getLineForOffset(span.start)..getLineForOffset(span.end - 1)) {
            val start = maxOf(span.start, getLineStart(line))
            val end = minOf(span.end, getLineEnd(line, visibleEnd = true))
            if (end <= start) continue
            // A selection path ending at a soft wrap includes the next line's leading edge.
            // Bound the last glyph separately so its pill doesn't cover unrelated prose.
            val last = getBoundingBox(end - 1)
            val rest = if (end - start > 1) getPathForRange(start, end - 1).getBounds() else last
            val thread = span.item == "thread"
            val pad = if (thread) padding * 2 else padding
            val rect = Rect(
                minOf(last.left, rest.left) - pad,
                getLineTop(line) + inset,
                maxOf(last.right, rest.right) + pad,
                getLineBottom(line) - inset,
            )
            add(rect to thread)
        }
    }
}

private val previewLineMarkers = Regex("""^(?:(?:[-*+>]|#{1,6}|\d+\.)\s+)+""")

@Composable
internal fun HistoryPreview(text: String) {
    val colors = MaterialTheme.colorScheme
    val code = SpanStyle(fontFamily = FontFamily.Monospace)
    val preview = remember(text) {
        val summary = text.lineSequence().map { it.trim().replaceFirst(previewLineMarkers, "") }.filter { it.isNotEmpty() }.joinToString(" ").take(512)
        val block = MarkdownParser.blocks(summary).firstOrNull()
        val inline = when (block) {
            is MarkdownBlock.Paragraph -> block.inline
            is MarkdownBlock.Heading -> block.inline
            else -> listOf(Inline.Plain(summary))
        }
        buildAnnotatedString { append(inline, InlineStyles(null, code, null)) }
    }
    Text(preview, style = MaterialTheme.typography.bodyMedium, color = colors.onSurfaceVariant, maxLines = 3,
        overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis)
}

private class InlineStyles(
    val link: TextLinkStyles?,
    val code: SpanStyle,
    val openThread: ((String) -> Unit)?,
    /** The caller draws the host's pictures under the text; a preview shows their descriptions. */
    val picturesDrawn: Boolean = false,
    val openWeb: LinkInteractionListener? = null,
)

private fun AnnotatedString.Builder.append(
    inline: List<Inline>,
    styles: InlineStyles,
) {
    for (part in inline) {
        when (part) {
            is Inline.Plain -> append(part.text)
            is Inline.CodeSpan -> {
                val start = length
                withStyle(styles.code) { append(part.text) }
                if (styles.link != null) addStringAnnotation(PILL, "code", start, length)
            }
            is Inline.Emphasized -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { append(part.children, styles) }
            is Inline.Strong -> withStyle(SpanStyle(fontWeight = FontWeight.Bold)) { append(part.children, styles) }
            is Inline.Struck -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { append(part.children, styles) }
            is Inline.Linked -> {
                val thread = MarkdownParser.threadReference(part.destination)
                val annotation =
                    when {
                        styles.link == null -> null
                        part.destination.startsWith("https://") || part.destination.startsWith("http://") ->
                            LinkAnnotation.Url(part.destination, styles.link, styles.openWeb)
                        thread != null && styles.openThread != null ->
                            LinkAnnotation.Clickable(part.destination, threadStyle) { styles.openThread.invoke(thread) }
                        // A file path or another scheme in a transcript stays text.
                        else -> null
                    }
                when (annotation) {
                    is LinkAnnotation.Clickable -> {
                        val start = length
                        withLink(annotation) { append(part.children, styles) }
                        addStringAnnotation(PILL, "thread", start, length)
                    }
                    null -> append(part.children, styles)
                    else -> withLink(annotation) { append(part.children, styles) }
                }
            }
            is Inline.Picture ->
                when {
                    part.isRemote -> withLink(LinkAnnotation.Url(part.destination, styles.link, styles.openWeb)) { append(part.label) }
                    !styles.picturesDrawn -> append(part.label)
                }
        }
    }
}
