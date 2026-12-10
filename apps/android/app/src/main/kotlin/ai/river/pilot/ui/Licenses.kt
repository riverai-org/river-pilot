package ai.river.pilot.ui

import ai.river.pilot.kit.Notices
import android.content.res.AssetManager
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import java.io.FileNotFoundException
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * The licenses and notices of the third-party software this build ships: the asset
 * THIRD-PARTY-NOTICES.txt a release build carries (the Gradle task thirdPartyNotices). A debug
 * build from a checkout carries none, and says so.
 */
object ThirdPartyNotices {
    const val ASSET = "THIRD-PARTY-NOTICES.txt"

    sealed interface State {
        data class Text(
            val blocks: List<String>,
        ) : State

        data object Missing : State

        data class Failed(
            val message: String,
        ) : State
    }

    /** What the asset held, once read: it does not change while the app runs. */
    @Volatile
    var loaded: State? = null
        private set
    private val reading = Mutex()

    /** Reads the asset off the main thread, once; a second caller waits on the first read. */
    suspend fun load(assets: AssetManager): State =
        loaded ?: reading.withLock {
            loaded ?: withContext(Dispatchers.IO) { read(assets) }.also { loaded = it }
        }

    internal fun reset() {
        loaded = null
    }

    private fun read(assets: AssetManager): State =
        try {
            State.Text(Notices.blocks(assets.open(ASSET).bufferedReader().use { it.readText() }))
        } catch (_: FileNotFoundException) {
            State.Missing
        } catch (error: IOException) {
            State.Failed(error.message ?: error.toString())
        }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThirdPartyLicensesScreen(onBack: () -> Unit) {
    val assets = LocalContext.current.assets
    val state by produceState(ThirdPartyNotices.loaded) {
        if (value == null) value = ThirdPartyNotices.load(assets)
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Third-party licenses") },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back") } },
            )
        },
    ) { padding ->
        LazyColumn(
            Modifier.padding(padding).fillMaxSize().testTag("third-party-notices"),
            contentPadding = pagePadding,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            when (val current = state) {
                null -> item { Caption("Reading the licenses…") }
                ThirdPartyNotices.State.Missing ->
                    item { Caption("A build from a checkout carries no THIRD-PARTY-NOTICES.txt; release builds bundle it.") }
                is ThirdPartyNotices.State.Failed -> item { Caption("The licenses could not be read: ${current.message}") }
                is ThirdPartyNotices.State.Text ->
                    items(current.blocks) { block ->
                        SelectionContainer {
                            Text(block, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
                        }
                    }
            }
        }
    }
}
