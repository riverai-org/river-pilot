package ai.river.pilot.lab

import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.tooling.preview.PreviewParameter

internal class Search1States : SceneParameters(Group.Search, 0)

@Preview(group = "Search", name = "1–6", widthDp = 402, heightDp = 874)
@Composable
private fun Search1Preview(@PreviewParameter(Search1States::class) id: String) {
    PreviewScene(id)
}
