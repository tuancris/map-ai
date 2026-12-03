package ai.mapai.mobile.data

import android.content.Context
import android.net.Uri

/** Where the computer listens and the secret that proves we may connect. */
data class Pairing(val host: String, val port: Int, val token: String, val name: String) {

    val url: String get() = "ws://$host:$port/v1"

    companion object {
        /** Parses `mapai://pair?host=…&port=…&token=…&name=…` from the desktop QR. */
        fun parse(link: String): Pairing? {
            val uri = runCatching { Uri.parse(link.trim()) }.getOrNull() ?: return null
            if (uri.scheme != "mapai" || uri.host != "pair") return null
            val host = uri.getQueryParameter("host")?.takeIf { it.isNotBlank() } ?: return null
            val port = uri.getQueryParameter("port")?.toIntOrNull()?.takeIf { it in 1..65535 } ?: return null
            val token = uri.getQueryParameter("token")?.takeIf { it.length >= 16 } ?: return null
            val name = uri.getQueryParameter("name").orEmpty().ifBlank { host }
            return Pairing(host, port, token, name)
        }
    }
}

/** Remembers the paired computer in app-private storage. */
class PairingStore(context: Context) {
    private val prefs = context.getSharedPreferences("pairing", Context.MODE_PRIVATE)

    fun load(): Pairing? {
        val host = prefs.getString("host", null) ?: return null
        val token = prefs.getString("token", null) ?: return null
        return Pairing(host, prefs.getInt("port", 0), token, prefs.getString("name", null) ?: host)
    }

    fun save(pairing: Pairing) {
        prefs.edit()
            .putString("host", pairing.host)
            .putInt("port", pairing.port)
            .putString("token", pairing.token)
            .putString("name", pairing.name)
            .apply()
    }

    fun clear() = prefs.edit().clear().apply()
}
