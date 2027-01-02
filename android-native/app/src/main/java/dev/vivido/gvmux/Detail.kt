package dev.vivido.gvmux

import android.widget.TextView
import android.widget.Toast
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.*
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import io.noties.markwon.Markwon
import kotlinx.coroutines.launch
import org.json.JSONObject

private val basic =
    listOf(
        0x101215,
        0xef5350,
        0x66bb6a,
        0xffca28,
        0x42a5f5,
        0xab47bc,
        0x26c6da,
        0xffffff,
        0x909090,
        0xff8080,
        0x99ff99,
        0xffff99,
        0x99bbff,
        0xff99ff,
        0x99ffff,
        0xffffff,
    )

private fun JSONObject.ink(fallback: Color): Color {
    if (has("red")) return Color(getInt("red"), getInt("green"), getInt("blue"))
    val n = optInt("index", -1)
    if (n !in 0..255) return fallback
    if (n < 16) return Color(basic[n] or 0xff000000.toInt())
    if (n >= 232) {
        val gray = 8 + 10 * (n - 232)
        return Color(gray, gray, gray)
    }
    fun level(i: Int) = if (i == 0) 0 else 55 + i * 40
    return Color(level((n - 16) / 36), level((n - 16) / 6 % 6), level((n - 16) % 6))
}

fun render(frame: JSONObject, lines: MutableMap<Int, AnnotatedString>, history: Boolean = false) {
    if (frame.getBoolean("full") && !history) lines.clear()
    val styles = frame.getJSONArray("styles")
    frame.getJSONArray("rows").objects().forEach { row ->
        val spans = row.getJSONArray("spans")
        lines[row.getInt("index")] = buildAnnotatedString {
            for (i in 0 until spans.length()) {
                val span = spans.getJSONArray(i)
                val style = styles.getJSONObject(span.getInt(0))
                val fg = style.getJSONObject("foreground").ink(Color.White)
                val bg = style.getJSONObject("background").ink(Color.Black)
                val inverse =
                    style.getJSONArray("attributes").toString().contains("inverse") xor
                        span.getBoolean(1)
                withStyle(
                    SpanStyle(color = if (inverse) bg else fg, background = if (inverse) fg else bg)
                ) {
                    append(span.getString(2))
                }
            }
        }
    }
}

@Composable
fun Detail(api: Connection, target: Target, place: String, back: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val markdown = remember { Markwon.create(context) }
    var screen by remember { mutableStateOf(target.agent == null) }
    var chat by remember { mutableStateOf<JSONObject?>(null) }
    var draft by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var online by remember { mutableStateOf(false) }
    var limit by remember { mutableIntStateOf(50) }
    var history by remember { mutableIntStateOf(0) }
    var size by remember { mutableFloatStateOf(13f) }
    var ctrl by remember { mutableStateOf(false) }
    var alt by remember { mutableStateOf(false) }
    var confirm by remember { mutableStateOf(false) }
    val lines = remember { mutableStateMapOf<Int, AnnotatedString>() }
    LaunchedEffect(screen, limit) {
        online = false
        lines.clear()
        chat = null
        val request =
            if (screen) target.command("grid") else target.command("chat").put("limit", limit)
        api.listen(request) { frame ->
            online = frame != null
            if (frame == null) {
                lines.clear()
                chat = null
            } else if (screen) {
                render(frame, lines)
                history = frame.getInt("history").coerceIn(0, 100)
            } else {
                if (chat?.label("identity") != frame.label("identity")) draft = ""
                chat = frame
            }
        }
    }
    fun send(cmd: JSONObject) {
        if (!online || busy) return
        busy = true
        scope.launch {
            try {
                val result = api.post(cmd)
                if (cmd.getString("op") == "grid") render(result, lines, true)
                if (cmd.has("text") || cmd.label("key") == draft) draft = ""
            } catch (_: Exception) {
                Toast.makeText(
                        context,
                        "Outcome unknown. Check the host before sending again.",
                        Toast.LENGTH_LONG,
                    )
                    .show()
            } finally {
                busy = false
            }
        }
    }
    fun key(name: String) {
        send(
            target
                .command("key")
                .put("key", name)
                .put(
                    "modifiers",
                    org.json.JSONArray(
                        listOfNotNull(if (ctrl) "Ctrl" else null, if (alt) "Alt" else null)
                    ),
                )
        )
        ctrl = false
        alt = false
    }
    Column(Modifier.fillMaxSize().padding(10.dp)) {
        Row {
            IconButton(back) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
            Column(Modifier.weight(1f).padding(10.dp)) {
                Text(target.title, maxLines = 1, style = MaterialTheme.typography.titleMedium)
                Text(place, maxLines = 1, style = MaterialTheme.typography.bodySmall)
            }
            TextButton({ confirm = true }, enabled = online && !busy) { Text("Focus on host") }
        }
        if (target.agent != null)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilterChip(
                    !screen,
                    {
                        screen = false
                        draft = ""
                    },
                    { Text("Chat") },
                    enabled = !busy,
                )
                FilterChip(
                    screen,
                    {
                        screen = true
                        draft = ""
                    },
                    { Text("Terminal") },
                    enabled = !busy,
                )
            }
        if (!online) Text("Connecting…")
        if (screen) {
            Box(
                Modifier.weight(1f).fillMaxWidth().background(Color.Black).pointerInput(Unit) {
                    detectTransformGestures { _, _, zoom, _ ->
                        size = (size * zoom).coerceIn(7f, 28f)
                    }
                }
            ) {
                SelectionContainer {
                    Column(
                        Modifier.verticalScroll(rememberScrollState())
                            .horizontalScroll(rememberScrollState())
                            .padding(5.dp)
                    ) {
                        lines.keys.sorted().forEach { i ->
                            Text(
                                lines.getValue(i),
                                fontFamily = FontFamily.Monospace,
                                fontSize = size.sp,
                                lineHeight = (size * 1.16f).sp,
                                softWrap = false,
                            )
                        }
                    }
                }
            }
            Row(Modifier.horizontalScroll(rememberScrollState())) {
                TextButton(
                    { send(target.command("grid").put("history", history)) },
                    enabled = history > 0 && online && !busy,
                ) {
                    Text("History")
                }
                FilterChip(ctrl, { ctrl = !ctrl }, { Text("Ctrl") })
                FilterChip(alt, { alt = !alt }, { Text("Alt") })
                listOf("Escape", "Tab", "Up", "Down", "Left", "Right", "Backspace", "Enter")
                    .forEach { key ->
                        TextButton({ key(key) }, enabled = online && !busy) { Text(key) }
                    }
            }
            Row {
                OutlinedTextField(
                    draft,
                    { draft = it },
                    Modifier.weight(1f),
                    enabled = online && !busy,
                    label = { Text("Type or paste") },
                )
                TextButton(
                    {
                        if (ctrl || alt) key(draft)
                        else send(target.command("typing").put("text", draft))
                    },
                    enabled = online && !busy && draft.isNotEmpty(),
                ) {
                    Text("Type")
                }
                TextButton(
                    { send(target.command("paste").put("text", draft)) },
                    enabled = online && !busy && draft.isNotEmpty(),
                ) {
                    Text("Paste")
                }
            }
        } else {
            val data = chat
            val rows = data?.optJSONArray("items")?.objects()
            val fg = MaterialTheme.colorScheme.onSurface.toArgb()
            if (rows == null) {
                if (online)
                    Text(
                        "No conversation available. Install the agent’s vvmux plugin or open the terminal."
                    )
            } else {
                LazyColumn(
                    Modifier.weight(1f),
                    reverseLayout = true,
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    items(rows.asReversed(), key = { it.getString("id") }) { message ->
                        val text = message.getString("text")
                        when (message.getString("role")) {
                            "tool" -> {
                                var expanded by remember { mutableStateOf(false) }
                                TextButton({ expanded = !expanded }) {
                                    Text(if (expanded) "▾ $text" else "▸ $text")
                                }
                                if (expanded)
                                    SelectionContainer {
                                        Text(
                                            message.getString("detail"),
                                            fontFamily = FontFamily.Monospace,
                                            fontSize = 12.sp,
                                        )
                                    }
                            }
                            "user" ->
                                Row(
                                    Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.End,
                                ) {
                                    Surface(
                                        shape = MaterialTheme.shapes.medium,
                                        color = MaterialTheme.colorScheme.primaryContainer,
                                    ) {
                                        SelectionContainer { Text(text, Modifier.padding(12.dp)) }
                                    }
                                }
                            else ->
                                AndroidView(
                                    factory = { TextView(it).apply { setTextIsSelectable(true) } },
                                    update = {
                                        it.setTextColor(fg)
                                        markdown.setMarkdown(it, text)
                                    },
                                )
                        }
                    }
                    if (data.optBoolean("earlier"))
                        item {
                            TextButton({ limit = minOf(500, limit * 2) }) { Text("Load earlier") }
                        }
                }
                if (data.label("status") in listOf("idle", "done") && data.has("identity")) {
                    Row {
                        OutlinedTextField(
                            draft,
                            { draft = it },
                            Modifier.weight(1f),
                            label = { Text("Message agent") },
                            maxLines = 6,
                            enabled = !busy,
                        )
                        Button(
                            {
                                send(
                                    target
                                        .command("prompt")
                                        .put("text", draft)
                                        .put("identity", data.getString("identity"))
                                        .put("status", data.getString("status"))
                                )
                            },
                            enabled = !busy && draft.isNotBlank(),
                        ) {
                            Text("Send")
                        }
                    }
                } else
                    TextButton({
                        screen = true
                        draft = ""
                    }) {
                        Text(
                            if (data.label("status") == "blocked") "Answer in terminal"
                            else "Open terminal"
                        )
                    }
            }
        }
    }
    if (confirm)
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("Move everyone to this pane?") },
            confirmButton = {
                TextButton({
                    confirm = false
                    send(target.command("focus"))
                }) {
                    Text("Focus pane")
                }
            },
        )
}
