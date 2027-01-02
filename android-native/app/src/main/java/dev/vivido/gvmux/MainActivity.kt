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
            val computers = remember { Computers(hosts) }
            fun save(updated: List<Host>) {
                vault.save(updated)
                hosts = updated
                computers.follow(updated)
                adding = false
            }
            Follow(computers)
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
                        Pairing { h -> save(Host.adding(h, hosts)) }
                    } else {
                        Workspace(computers, hosts, ::save, { adding = true }, theme) { t ->
                            theme = t
                            prefs.edit().putInt("theme", t).apply()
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
                connect(Host(h.host, h.pin, result.getString("token"), result.optString("name")))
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

/** Keeps one subscription for every computer while the app is in front. */
@Composable
private fun Follow(computers: Computers) {
    val active = foreground()
    computers.all.forEach { computer ->
        key(computer) {
            LaunchedEffect(active) {
                if (active)
                    computer.api.listen(JSONObject().put("op", "sessions")) {
                        computers.receive(it, computer)
                    }
                else computers.receive(null, computer)
            }
        }
    }
}

@Composable
private fun ComputerRow(computer: Computer) {
    Row(
        Modifier.fillMaxWidth().padding(vertical = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            computer.name,
            Modifier.weight(1f, fill = false),
            color = MaterialTheme.colorScheme.primary,
            style = MaterialTheme.typography.titleMedium,
        )
        if (computer.targets == null) Text("Reconnecting…")
    }
}

@Composable
private fun NameDialog(
    title: String,
    initial: String,
    confirm: String,
    allowEmpty: Boolean,
    close: () -> Unit,
    done: (String) -> Unit,
) {
    var name by remember { mutableStateOf(initial) }
    AlertDialog(
        onDismissRequest = close,
        title = { Text(title) },
        text = { OutlinedTextField(name, { name = it }, singleLine = true) },
        confirmButton = {
            TextButton(
                {
                    done(name)
                    close()
                },
                enabled = allowEmpty || name.isNotBlank(),
            ) {
                Text(confirm)
            }
        },
        dismissButton = { TextButton(close) { Text("Cancel") } },
    )
}

private val statuses = listOf("blocked", "done", "working", "idle", "unknown")

@Composable
fun Workspace(
    computers: Computers,
    hosts: List<Host>,
    save: (List<Host>) -> Unit,
    add: () -> Unit,
    theme: Int,
    setTheme: (Int) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val tabs = listOf("Agents", "Sessions", "Activity", "Settings")
    val icons =
        listOf(
            Icons.Default.AutoAwesome,
            Icons.Default.Terminal,
            Icons.Default.History,
            Icons.Default.Settings,
        )
    var page by remember { mutableIntStateOf(0) }
    var query by remember { mutableStateOf("") }
    var choosing by remember { mutableStateOf(false) }
    var creating by remember { mutableStateOf<Computer?>(null) }
    var renaming by remember { mutableStateOf<Host?>(null) }
    fun action(computer: Computer, c: JSONObject) {
        scope.launch {
            try {
                computer.api.post(c)
            } catch (_: Exception) {
                Toast.makeText(
                        context,
                        "Check ${computer.name} before trying again",
                        Toast.LENGTH_LONG,
                    )
                    .show()
            }
        }
    }
    fun matching(rows: List<Target>) = rows.filter {
        (it.title + " " + computers.place(it.location, it.computer)).contains(query, true)
    }
    fun LazyListScope.section(title: String, rows: List<Target>) {
        item {
            Text(
                title,
                Modifier.padding(vertical = 12.dp),
                style = MaterialTheme.typography.titleMedium,
            )
        }
        items(rows, key = { it.identity }) { row ->
            ListItem(
                headlineContent = { Text(row.title) },
                supportingContent = {
                    Column {
                        Text(computers.place(row.location, row.computer))
                        row.agent
                            ?.label("message")
                            ?.takeIf { it.isNotEmpty() }
                            ?.let { Text(it, maxLines = 2) }
                    }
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
                modifier = Modifier.clickable { computers.selected = row.identity },
            )
        }
    }
    val current = computers.current
    BackHandler(computers.selected != null) { computers.selected = null }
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
                            Box {
                                IconButton(
                                    {
                                        if (computers.all.size > 1) choosing = true
                                        else creating = computers.all.firstOrNull()
                                    },
                                    enabled = computers.all.any { it.targets != null },
                                ) {
                                    Icon(Icons.Default.Add, "New session")
                                }
                                DropdownMenu(choosing, { choosing = false }) {
                                    computers.all.forEach { computer ->
                                        DropdownMenuItem(
                                            { Text("New session on ${computer.name}") },
                                            {
                                                choosing = false
                                                creating = computer
                                            },
                                            enabled = computer.targets != null,
                                        )
                                    }
                                }
                            }
                    }
                    LazyColumn(
                        Modifier.weight(1f).fillMaxWidth(),
                        contentPadding = PaddingValues(horizontal = 16.dp),
                    ) {
                        if (page < 2)
                            item {
                                OutlinedTextField(
                                    query,
                                    { query = it },
                                    Modifier.fillMaxWidth().padding(vertical = 12.dp),
                                    singleLine = true,
                                    label = { Text("Search") },
                                )
                            }
                        if (page == 0) {
                            items(computers.all) { ComputerRow(it) }
                            val groups =
                                matching(computers.all.flatMap { it.targets.orEmpty() })
                                    .filter { it.agent != null }
                                    .groupBy { it.status }
                                    .toSortedMap(compareBy { statuses.indexOf(it) })
                            if (groups.isEmpty() && computers.all.any { it.targets != null })
                                item {
                                    Text(
                                        "No matching agents. Start Claude Code or Codex in a pane."
                                    )
                                }
                            groups.forEach { (status, rows) ->
                                section(if (status == "blocked") "Needs attention" else status, rows)
                            }
                        } else if (page == 1) {
                            computers.all.forEach { computer ->
                                item { ComputerRow(computer) }
                                val groups =
                                    matching(computer.targets.orEmpty()).groupBy { it.session }
                                if (groups.isEmpty() && computer.targets != null)
                                    item { Text("No matching sessions.") }
                                groups.forEach { (session, rows) ->
                                    section(session, rows)
                                    item {
                                        TextButton({
                                            action(computer, rows.first().command("tab"))
                                        }) {
                                            Text("+ New tab")
                                        }
                                    }
                                }
                            }
                        } else if (page == 2) {
                            if (computers.activity.isEmpty()) item { Text("No recent changes") }
                            items(computers.activity) {
                                Text(
                                    it.title + "\n" + computers.place(it.location, it.computer),
                                    Modifier.padding(vertical = 12.dp),
                                )
                            }
                        } else {
                            items(computers.all) { computer ->
                                val host = computer.host
                                ListItem(
                                    headlineContent = { Text(computer.name) },
                                    supportingContent = {
                                        Column {
                                            Text(host.host)
                                            Text("Device " + host.token.take(16))
                                            if (computer.targets == null) Text("Reconnecting…")
                                        }
                                    },
                                    trailingContent = {
                                        Row {
                                            TextButton({
                                                renaming = hosts.find { it.pin == computer.id }
                                            }) {
                                                Text("Rename")
                                            }
                                            TextButton({
                                                save(hosts.filterNot { it.pin == computer.id })
                                            }) {
                                                Text("Forget")
                                            }
                                        }
                                    },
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
                                    computers.selected = null
                                },
                                { Icon(icons[i], null) },
                                label = { Text(s) },
                            )
                        }
                    }
                }
            }
            current?.let { (computer, target) ->
                key(target.identity, target.revision) {
                    Detail(computer.api, target, computers.place(target.location, computer.id)) {
                        computers.selected = null
                    }
                }
            }
        }
    }
    creating?.let { computer ->
        NameDialog(
            if (computers.all.size > 1) "New session on ${computer.name}" else "New session",
            "",
            "Create",
            false,
            { creating = null },
        ) {
            action(computer, JSONObject().put("op", "create").put("session", it))
        }
    }
    renaming?.let { host ->
        NameDialog("Name for ${host.host}", host.name, "Save", true, { renaming = null }) { name ->
            save(hosts.map { if (it.pin == host.pin) it.named(name) else it })
        }
    }
}
