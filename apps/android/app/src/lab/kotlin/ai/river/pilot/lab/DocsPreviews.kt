package ai.river.pilot.lab

import androidx.compose.runtime.Composable
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.tooling.preview.PreviewParameter

internal class Docs1States : SceneParameters(Group.Docs, 0)

@Preview(group = "Docs & briefs", name = "1–7", widthDp = 402, heightDp = 874)
@Composable
private fun Docs1Preview(@PreviewParameter(Docs1States::class) id: String) {
    PreviewScene(id)
}

internal class Docs2States : SceneParameters(Group.Docs, 7)

@Preview(group = "Docs & briefs", name = "8–14", widthDp = 402, heightDp = 874)
@Composable
private fun Docs2Preview(@PreviewParameter(Docs2States::class) id: String) {
    PreviewScene(id)
}

internal class Docs3States : SceneParameters(Group.Docs, 14)

@Preview(group = "Docs & briefs", name = "15–20", widthDp = 402, heightDp = 874)
@Composable
private fun Docs3Preview(@PreviewParameter(Docs3States::class) id: String) {
    PreviewScene(id)
}
