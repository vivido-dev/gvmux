package dev.vivido.gvmux

import android.os.Bundle
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.*
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.*
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning
import java.util.UUID
import kotlinx.coroutines.launch
import org.json.JSONObject

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        setContent {
            val vault = remember { Vault(this) }
            var hosts by remember {
                mutableStateOf(runCatching { vault.load() }.getOrDefault(emptyList()))
            }
            var adding by remember { mutableStateOf(false) }
            val prefs = remember { getSharedPreferences("ui", MODE_PRIVATE) }
            var theme by remember { mutableIntStateOf(prefs.getInt("theme", 0)) }
            val dark = theme == 2 || theme == 0 && isSystemInDarkTheme()
            val scheme =
                if (dark) darkColorScheme(primary = Color(0xff60dfcb))
                else lightColorScheme(primary = Color(0xff006b61))
            fun save(updated: List<Host>) {
                vault.save(updated)
                hosts = updated
                adding = false
            }
            val permission =
                rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
                    if (!it)
                        Toast.makeText(
                                this,
                                "Allow local network access to connect",
                                Toast.LENGTH_LONG,
                            )
                            .show()
                }
            LaunchedEffect(Unit) {
                if (android.os.Build.VERSION.SDK_INT >= 37)
                    permission.launch("android.permission.ACCESS_LOCAL_NETWORK")
            }
            MaterialTheme(colorScheme = scheme) {
                Surface(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
                    if (adding || hosts.isEmpty()) {
                        BackHandler(hosts.isNotEmpty()) { adding = false }
                        Pairing { h -> save(listOf(h) + hosts.filterNot { it.pin == h.pin }) }
                    } else {
                        key(hosts.first()) {
                            Workspace(hosts, ::save, { adding = true }, theme) { t ->
                                theme = t
                                prefs.edit().putInt("theme", t).apply()
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun Pairing(connect: (Host) -> Unit) {
    val scope = rememberCoroutineScope()
    var data by remember { mutableStateOf("") }
    var message by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    fun pair(raw: String) {
        if (busy) return
        busy = true
        scope.launch {
            try {
                val (h, code) = Host.invitation(raw)
                val id = UUID.randomUUID().toString().replace("-", "").take(16)
                message = "Confirm device $id on your computer."
                val result =
                    Connection(h).post(JSONObject().put("id", id).put("code", code), "pair")
                connect(Host(h.host, h.pin, result.getString("token")))
            } catch (_: Exception) {
                message = "Couldn’t pair. Check the network and request a new code."
            } finally {
                data = ""
                busy = false
            }
        }
    }
    val context = LocalContext.current
    val scanner = remember {
        GmsBarcodeScanning.getClient(
            context,
            GmsBarcodeScannerOptions.Builder()
                .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                .enableAutoZoom()
                .build(),
        )
    }
    Column(
        Modifier.verticalScroll(rememberScrollState()).padding(28.dp).widthIn(max = 460.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        Spacer(Modifier.height(36.dp))
        Icon(
            Icons.Default.Terminal,
            null,
            Modifier.size(58.dp),
            tint = MaterialTheme.colorScheme.primary,
        )
        Text("gvmux", style = MaterialTheme.typography.displayMedium)
        Text("Connect your computer", style = MaterialTheme.typography.headlineSmall)
        Text(
            "Start the mobile server on your computer, then run the pairing command in another terminal."
        )
        Text("gvmux-server pair", fontFamily = FontFamily.Monospace)
        Button(
            {
                message = ""
                scanner
                    .startScan()
                    .addOnSuccessListener { it.rawValue?.let(::pair) }
                    .addOnFailureListener {
                        message = "Couldn’t open the scanner. Paste the pairing data instead."
                    }
            },
            Modifier.fillMaxWidth(),
            enabled = !busy,
        ) {
            Icon(Icons.Default.QrCodeScanner, null)
            Text("  Scan QR code")
        }
        OutlinedTextField(
            data,
            { data = it },
            label = { Text("Paste pairing data") },
            enabled = !busy,
            visualTransformation = PasswordVisualTransformation(),
        )
        OutlinedButton({ pair(data) }, enabled = !busy && data.isNotEmpty()) { Text("Connect") }
        Text(message)
    }
}

@Composable
fun foreground(): Boolean {
    val state by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    return state.isAtLeast(Lifecycle.State.RESUMED)
}

@Composable
fun Workspace(
    hosts: List<Host>,
    save: (List<Host>) -> Unit,
    add: () -> Unit,
    theme: Int,
    setTheme: (Int) -> Unit,
) {
    val api = remember { Connection(hosts.first()) }
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val active = foreground()
    val tabs = listOf("Agents", "Sessions", "Activity", "Settings")
    val icons =
        listOf(
            Icons.Default.AutoAwesome,
            Icons.Default.Terminal,
            Icons.Default.History,
            Icons.Default.Settings,
        )
    var page by remember { mutableIntStateOf(0) }
    var all by remember { mutableStateOf<List<Target>?>(null) }
    var selected by remember { mutableStateOf<String?>(null) }
    var query by remember { mutableStateOf("") }
    var create by remember { mutableStateOf(false) }
    var name by remember { mutableStateOf("") }
    val activity = remember { mutableStateListOf<String>() }
    fun action(c: JSONObject) {
        scope.launch {
            try {
                api.post(c)
            } catch (_: Exception) {
                Toast.makeText(context, "Check the host before trying again", Toast.LENGTH_LONG)
                    .show()
            }
        }
    }
    LaunchedEffect(active) {
        if (!active) {
            all = null
            return@LaunchedEffect
        }
        api.listen(JSONObject().put("op", "sessions")) { frame ->
            val next = frame?.let(::targets)
            val previous = all
            if (previous != null && next != null) {
                next
                    .filter { it.agent != null }
                    .forEach { row ->
                        if (previous.find { it.identity == row.identity }?.status != row.status) {
                            activity.add(0, "${row.title} · ${row.status}\n${row.location}")
                            if (activity.size > 100) activity.removeAt(100)
                        }
                    }
            }
            if (next != null && next.none { it.identity == selected }) selected = null
            all = next
        }
    }
    val current = all?.find { it.identity == selected }
    BackHandler(selected != null) { selected = null }
    BoxWithConstraints {
        val wide = maxWidth >= 760.dp
        Row {
            if (wide || current == null) {
                Column(
                    if (wide && current != null) Modifier.width(360.dp) else Modifier.fillMaxWidth()
                ) {
                    Row(
                        Modifier.fillMaxWidth().padding(18.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(tabs[page], style = MaterialTheme.typography.headlineLarge)
                        if (page < 2)
                            IconButton({ create = true }, enabled = all != null) {
                                Icon(Icons.Default.Add, "New session")
                            }
                    }
                    LazyColumn(
                        Modifier.weight(1f).fillMaxWidth(),
                        contentPadding = PaddingValues(horizontal = 16.dp),
                    ) {
                        item {
                            Text(
                                if (all == null) "Reconnecting…" else hosts.first().host,
                                color = MaterialTheme.colorScheme.primary,
                            )
                        }
                        if (page < 2) {
                            item {
                                OutlinedTextField(
                                    query,
                                    { query = it },
                                    Modifier.fillMaxWidth().padding(vertical = 12.dp),
                                    singleLine = true,
                                    label = { Text("Search") },
                                )
                            }
                            val rows =
                                all.orEmpty().filter {
                                    (it.title + " " + it.location).contains(query, true)
                                }
                            val groups =
                                if (page == 0)
                                    rows
                                        .filter { it.agent != null }
                                        .groupBy { it.status }
                                        .toSortedMap(
                                            compareBy {
                                                listOf(
                                                        "blocked",
                                                        "done",
                                                        "working",
                                                        "idle",
                                                        "unknown",
                                                    )
                                                    .indexOf(it)
                                            }
                                        )
                                else rows.groupBy { it.session }
                            if (groups.isEmpty() && all != null)
                                item {
                                    Text(
                                        if (page == 0)
                                            "No matching agents. Start Claude Code or Codex in a pane."
                                        else "No matching sessions."
                                    )
                                }
                            groups.forEach { (section, entries) ->
                                item {
                                    Text(
                                        if (page == 0 && section == "blocked") "Needs attention"
                                        else section,
                                        Modifier.padding(vertical = 12.dp),
                                        style = MaterialTheme.typography.titleMedium,
                                    )
                                }
                                items(entries, key = { it.identity }) { row ->
                                    ListItem(
                                        headlineContent = { Text(row.title) },
                                        supportingContent = {
                                            Text(row.location)
                                            row.agent
                                                ?.label("message")
                                                ?.takeIf { it.isNotEmpty() }
                                                ?.let { Text(it, maxLines = 2) }
                                        },
                                        leadingContent = {
                                            Icon(
                                                Icons.Default.Circle,
                                                null,
                                                Modifier.size(10.dp),
                                                tint =
                                                    if (row.status == "blocked") Color(0xffe39136)
                                                    else MaterialTheme.colorScheme.primary,
                                            )
                                        },
                                        modifier = Modifier.clickable { selected = row.identity },
                                    )
                                }
                                if (page == 1)
                                    item {
                                        TextButton({ action(entries.first().command("tab")) }) {
                                            Text("+ New tab")
                                        }
                                    }
                            }
                        } else if (page == 2) {
                            if (activity.isEmpty()) item { Text("No recent changes") }
                            items(activity) { Text(it, Modifier.padding(vertical = 12.dp)) }
                        } else {
                            items(hosts) { h ->
                                ListItem(
                                    headlineContent = { Text(h.host) },
                                    supportingContent = { Text("Device " + h.token.take(16)) },
                                    trailingContent = {
                                        TextButton({ save(hosts - h) }) { Text("Forget") }
                                    },
                                    modifier = Modifier.clickable { save(listOf(h) + (hosts - h)) },
                                )
                            }
                            item {
                                Button(add) { Text("Pair computer") }
                                Text(
                                    "Revoke access with gvmux-server revoke followed by the device ID.",
                                    Modifier.padding(vertical = 14.dp),
                                )
                                Row {
                                    listOf("System", "Light", "Dark").forEachIndexed { i, s ->
                                        FilterChip(theme == i, { setTheme(i) }, { Text(s) })
                                    }
                                }
                            }
                        }
                    }
                    NavigationBar {
                        tabs.forEachIndexed { i, s ->
                            NavigationBarItem(
                                page == i,
                                {
                                    page = i
                                    query = ""
                                    selected = null
                                },
                                { Icon(icons[i], null) },
                                label = { Text(s) },
                            )
                        }
                    }
                }
            }
            if (current != null)
                key(current.identity, current.revision) { Detail(api, current) { selected = null } }
        }
    }
    if (create)
        AlertDialog(
            onDismissRequest = { create = false },
            title = { Text("New session") },
            text = { OutlinedTextField(name, { name = it }, singleLine = true) },
            confirmButton = {
                TextButton(
                    {
                        action(JSONObject().put("op", "create").put("session", name))
                        create = false
                        name = ""
                    },
                    enabled = name.isNotBlank(),
                ) {
                    Text("Create")
                }
            },
        )
}
