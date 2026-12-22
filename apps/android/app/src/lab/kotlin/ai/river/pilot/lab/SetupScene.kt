package ai.river.pilot.lab

import ai.river.pilot.AppModel.PairingState
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.ui.LaunchTheme
import ai.river.pilot.ui.LocalPairingCameraTestOverride
import ai.river.pilot.ui.OfferedLinkContent
import ai.river.pilot.ui.PairingCameraState
import ai.river.pilot.ui.PairingCameraTestOverride
import ai.river.pilot.ui.PairingContent
import ai.river.pilot.ui.PairingEntryState
import ai.river.pilot.ui.PairingPage
import ai.river.pilot.ui.PilotSheet
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.core.net.toUri

internal fun setupReady(id: String): String =
    when (id) {
        "welcome" -> "pairing-start"
        "pairing" -> "pairing-next"
        "scanner" -> "pairing-scanner"
        "camera-denied" -> "pairing-open-settings"
        "link" -> "pairing-use-camera"
        "pair-error" -> "pairing-error"
        "pair-offer" -> "offered-pair"
        "pair-confirm" -> "pairing-digits"
        "add-computer" -> "add-computer-back"
        "settings" -> "settings-computers"
        "settings-more" -> "third-party-licenses"
        "computers" -> "settings-computer-mini"
        "settings-many" -> "settings-computer-studio"
        "settings-offline" -> "settings-reconnect"
        "forget-computer" -> "forget-computer-confirm"
        "notifications",
        "notifications-needs" -> "notify-replies"
        "appearance" -> "appearance-System"
        "sakura" -> "palette-Sakura"
        "storage" -> "clear-cache"
        "clear-cache" -> "clear-cache-confirm"
        "advanced" -> "connection-details-list"
        "licenses" -> "third-party-notices"
        "draft-recovery" -> "recovered-thread-review"
        "recovered-text" -> "copy-recovered-thread-review"
        "update-available" -> "update-banner-install"
        "update-download" -> "update-banner-cancel"
        "update-permission" -> "update-banner-allow"
        "update-confirm" -> "update-banner-continue"
        "update-installing" -> "update-progress"
        "update-failed" -> "update-banner-retry"
        else -> error("Unknown setup or settings scene: $id")
    }

@Composable
internal fun SetupScene(id: String) {
    when (id) {
        "welcome",
        "pairing",
        "scanner",
        "camera-denied",
        "link",
        "pair-error",
        "pair-offer",
        "pair-confirm",
        "add-computer" -> PairingScene(id)
        "update-available",
        "update-download",
        "update-permission",
        "update-confirm",
        "update-installing",
        "update-failed" -> UpdateScene(id)
        else -> SettingsScene(id)
    }
}

private const val sampleLink = "river-pilot://pair?host=studio&code=simulation"

@Composable
private fun PairingScene(id: String) {
    val open = LocalOpenScene.current
    val adding = id == "add-computer"
    val name =
        if (LocalLongText.current) "Ada’s MacBook Pro — Entwicklung und Qualitätssicherung"
        else "Ada's Mac"
    val confirmation = PairingState.Pairing(name, "418207")
    val invalid = PairingState.Failed("Not a pairing link.")
    var state by remember {
        mutableStateOf<PairingState>(
            when (id) {
                "pair-confirm" -> confirmation
                "pair-error" -> invalid
                else -> PairingState.Idle
            }
        )
    }
    val entry = remember {
        PairingEntryState().apply {
            typing = id == "link"
            if (id == "pair-error") link = "example"
        }
    }
    var offered by remember { mutableStateOf(id == "pair-offer") }
    if (offered) {
        OfferedLinkContent(
            link =
                PairingLink(
                    RiverPilotAddress.Iroh("b".repeat(64), emptyList(), Lookup.None, emptyList()),
                    "simulation",
                    "studio",
                    name,
                ),
            onPair = {
                offered = false
                state = confirmation
            },
            onDismiss = { offered = false },
        )
    }
    var denied by remember { mutableStateOf(id == "camera-denied" || id == "pair-error") }
    val camera =
        remember(denied) {
            PairingCameraTestOverride(
                state = if (denied) PairingCameraState.Refused else PairingCameraState.Ready,
                scannerContent = { running, onCode ->
                    Box(
                        Modifier.fillMaxSize().clickable(
                            enabled = running,
                            onClickLabel = "Simulate scan",
                        ) {
                            onCode(sampleLink)
                        }
                    )
                },
            )
        }
    val body: @Composable () -> Unit = {
        CompositionLocalProvider(LocalPairingCameraTestOverride provides camera) {
            PairingContent(
                adding = adding,
                targetHostName = null,
                initialPage =
                    when (id) {
                        "welcome",
                        "pair-offer" -> PairingPage.Welcome
                        "pairing",
                        "add-computer" -> PairingPage.Computer
                        else -> PairingPage.Scan
                    },
                onClose = { open("settings") },
                reducedMotion = true,
                notice = null,
                completions = 0,
                state = state,
                isBusy = { state is PairingState.Pairing },
                onPair = { text ->
                    val uri = text.toUri()
                    state =
                        if (
                            uri.scheme == "river-pilot" &&
                                uri.host == "pair" &&
                                !uri.getQueryParameter("code").isNullOrBlank()
                        ) {
                            confirmation
                        } else invalid
                },
                onCancel = { state = PairingState.Idle },
                offline = {},
                openSettings = {
                    denied = false
                    state = PairingState.Idle
                },
                readClipboard = { sampleLink },
                entry = entry,
            )
        }
    }
    if (adding) {
        ThreadsScene("threads")
        PilotSheet(
            onDismiss = { open("settings") },
            dismissOnBack = false,
            edgeToEdge = true,
            containerColor = LaunchTheme.ground.first(),
        ) {
            BackHandler { open("settings") }
            body()
        }
    } else body()
}
