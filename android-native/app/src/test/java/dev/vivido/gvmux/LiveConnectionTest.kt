package dev.vivido.gvmux

import androidx.compose.ui.text.AnnotatedString
import java.io.File
import kotlinx.coroutines.*
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Run through scripts/mobile-smoke.sh android, which prepares a disposable host. */
class LiveConnectionTest {
    /** Follows [command] until [seen] says yes. A lost connection fails the test. */
    private suspend fun Connection.until(command: JSONObject, seen: (JSONObject) -> Boolean) =
        coroutineScope {
            val done = CompletableDeferred<Unit>()
            val feed = launch {
                listen(command) {
                    if (it == null) done.completeExceptionally(AssertionError("Connection lost"))
                    else if (seen(it)) done.complete(Unit)
                }
            }
            try {
                done.await()
            } finally {
                feed.cancelAndJoin()
            }
        }

    @Test
    fun followsTheDirectoryAndOnePane() {
        val input = System.getenv("GVMUX_SMOKE_INPUT")
        assumeTrue(input != null)
        val info = JSONObject(File(input!!).readText())
        val api =
            Connection(Host(info.getString("host"), info.getString("pin"), info.getString("token")))
        val command = JSONObject().put("op", "sessions")
        val panes = info.getInt("panes")
        runBlocking {
            withTimeout(12000) {
                assertEquals(panes, targets(api.post(command), "pin").size)
                api.until(command) { targets(it, "pin").size == panes }
                val lines = mutableMapOf<Int, AnnotatedString>()
                api.until(info.getJSONObject("target").put("op", "grid")) {
                    render(it, lines)
                    lines.values.any { line -> info.getString("marker") in line }
                }
            }
        }
    }
}
