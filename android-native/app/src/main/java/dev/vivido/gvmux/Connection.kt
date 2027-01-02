package dev.vivido.gvmux

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.io.IOException
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager
import kotlinx.coroutines.*
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.collect
import okhttp3.*
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject

fun JSONArray.objects() = List(length()) { getJSONObject(it) }

fun JSONObject.label(key: String) = if (isNull(key)) "" else getString(key)

/** A paired computer. [name] is what the user calls it, and empty in older pairings. */
class Host(val host: String, val pin: String, val token: String, name: String = "") {
    val name = name.trim().take(64)

    fun named(name: String) = Host(host, pin, token, name)

    companion object {
        /** A label for every computer. Those with equal names also show their address. */
        fun labels(hosts: List<Host>): Map<String, String> {
            val count = hosts.groupingBy { it.name.ifEmpty { it.host } }.eachCount()
            return hosts.associate {
                it.pin to
                    when {
                        it.name.isEmpty() -> it.host
                        count[it.name] == 1 -> it.name
                        else -> "${it.name} (${it.host})"
                    }
            }
        }

        /** Adds a computer. Pairing one again renews its access in place and keeps its name. */
        fun adding(host: Host, hosts: List<Host>): List<Host> {
            if (hosts.none { it.pin == host.pin }) return hosts + host
            return hosts.map {
                if (it.pin == host.pin) host.named(it.name.ifEmpty { host.name }) else it
            }
        }

        fun invitation(value: String): Pair<Host, String> {
            val data = JSONObject(value)
            val host = data.getString("host")
            val pin = data.getString("pin")
            val code = data.getString("code")
            val parts = host.split(':')
            require(
                parts.size == 2 &&
                    parts[1].toInt() in 1..65535 &&
                    parts[1].toInt().toString() == parts[1]
            )
            val octets = parts[0].split('.')
            require(
                octets.size == 4 &&
                    octets.all { it.toInt() in 0..255 && it.toInt().toString() == it }
            )
            require(listOf(pin, code).all { it.matches(Regex("[0-9a-f]{64}")) })
            return Host(host, pin, "") to code
        }
    }
}

class Vault(context: Context) {
    private val prefs = context.getSharedPreferences("connections", Context.MODE_PRIVATE)
    private val alias = "gvmux.hosts"

    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        return store.getKey(alias, null) as? SecretKey
            ?: KeyGenerator.getInstance("AES", "AndroidKeyStore").run {
                init(
                    KeyGenParameterSpec.Builder(
                            alias,
                            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                        )
                        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                        .build()
                )
                generateKey()
            }
    }

    fun save(hosts: List<Host>) {
        val data = JSONArray()
        hosts.forEach {
            data.put(
                JSONObject()
                    .put("host", it.host)
                    .put("pin", it.pin)
                    .put("token", it.token)
                    .put("name", it.name)
            )
        }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key())
        val bytes = cipher.iv + cipher.doFinal(data.toString().toByteArray())
        prefs.edit().putString("vault", Base64.encodeToString(bytes, Base64.NO_WRAP)).apply()
    }

    fun load(): List<Host> {
        val bytes =
            Base64.decode(prefs.getString("vault", null) ?: return emptyList(), Base64.NO_WRAP)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, bytes, 0, 12))
        return JSONArray(String(cipher.doFinal(bytes, 12, bytes.size - 12))).objects().map {
            Host(
                it.getString("host"),
                it.getString("pin"),
                it.getString("token"),
                it.optString("name"),
            )
        }
    }
}

class Connection(val host: Host) {
    private val trust =
        object : X509TrustManager {
            override fun getAcceptedIssuers() = emptyArray<X509Certificate>()

            override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String): Unit =
                throw CertificateException()

            override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
                val leaf = chain.firstOrNull() ?: throw CertificateException()
                val hash =
                    MessageDigest.getInstance("SHA-256").digest(leaf.encoded).joinToString("") {
                        "%02x".format(it)
                    }
                if (hash != host.pin) throw CertificateException()
            }
        }
    private val client =
        OkHttpClient.Builder()
            .sslSocketFactory(
                SSLContext.getInstance("TLS")
                    .apply { init(null, arrayOf(trust), null) }
                    .socketFactory,
                trust,
            )
            .hostnameVerifier { name, _ -> name == host.host.substringBefore(':') }
            .followRedirects(false)
            .followSslRedirects(false)
            .retryOnConnectionFailure(false)
            .readTimeout(125, TimeUnit.SECONDS)
            .pingInterval(15, TimeUnit.SECONDS)
            .build()

    private fun request(path: String) =
        Request.Builder().url("https://${host.host}/v1/$path").apply {
            if (host.token.isNotEmpty()) header("Authorization", "Bearer ${host.token}")
        }

    suspend fun post(body: JSONObject, path: String = "actions") =
        withContext(Dispatchers.IO) {
            val req =
                request(path)
                    .post(body.toString().toRequestBody("application/json".toMediaType()))
                    .build()
            val call = client.newCall(req)
            call.timeout().timeout(if (path == "pair") 125L else 28L, TimeUnit.SECONDS)
            call.execute().use {
                if (!it.isSuccessful) throw IOException()
                JSONObject(it.body!!.string())
            }
        }

    suspend fun listen(command: JSONObject, update: (JSONObject?) -> Unit) {
        val path = if (command.getString("op") == "grid") "terminal" else "events"
        while (currentCoroutineContext().isActive) {
            callbackFlow {
                    val socket =
                        client.newWebSocket(
                            request(path).build(),
                            object : WebSocketListener() {
                                override fun onOpen(webSocket: WebSocket, response: Response) {
                                    webSocket.send(command.toString())
                                }

                                override fun onMessage(webSocket: WebSocket, text: String) {
                                    val frame = runCatching { JSONObject(text) }.getOrNull()
                                    if (frame == null || trySend(frame).isFailure) close()
                                }

                                override fun onFailure(
                                    webSocket: WebSocket,
                                    t: Throwable,
                                    response: Response?,
                                ) {
                                    close()
                                }

                                override fun onClosing(
                                    webSocket: WebSocket,
                                    code: Int,
                                    reason: String,
                                ) {
                                    close()
                                }
                            },
                        )
                    awaitClose { socket.cancel() }
                }
                .collect { update(it) }
            update(null)
            delay(2000)
        }
    }
}

class Target(
    val computer: String,
    val session: String,
    val instance: String,
    val revision: Long,
    val tab: Long,
    val tabName: String,
    val pane: JSONObject,
) {
    val id = pane.getLong("id")
    val agent = pane.optJSONObject("agent")
    val status = agent?.label("status").orEmpty()
    val title =
        listOf(
                agent?.label("alias"),
                agent?.label("label"),
                pane.label("name"),
                pane.label("title"),
                pane.label("program"),
            )
            .firstOrNull { !it.isNullOrBlank() } ?: "Shell"
    val location = "$session  /  $tabName  /  Pane $id"
    /** Includes the computer, because instances and numbers may be equal on two of them. */
    val identity = "$computer/$instance/$tab/$id"

    fun command(op: String) =
        JSONObject()
            .put("op", op)
            .put("session", session)
            .put("instance", instance)
            .put("revision", revision)
            .put("tab", tab)
            .put("pane", id)
}

fun targets(frame: JSONObject, computer: String) =
    frame.getJSONArray("sessions").objects().flatMap { session ->
        val layout = session.getJSONObject("layout")
        layout.getJSONArray("tabs").objects().flatMap { tab ->
            tab.getJSONArray("panes").objects().map { pane ->
                Target(
                    computer,
                    session.getString("name"),
                    layout.getString("instance"),
                    layout.getLong("revision"),
                    tab.getLong("id"),
                    tab.label("name").ifEmpty { "Tab " + tab.getLong("id") },
                    pane,
                )
            }
        }
    }
