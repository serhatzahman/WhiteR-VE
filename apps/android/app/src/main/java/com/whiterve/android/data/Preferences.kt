package com.whiterve.android.data

import android.content.Context
import androidx.core.content.edit
import com.whiterve.android.bridge.Profile
import com.whiterve.android.bridge.Role
import com.whiterve.android.bridge.User
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.updateAndGet
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

enum class ThemeMode { DARK, LIGHT, SYSTEM }

enum class Accent { PLATINUM, SILVER, ICE_BLUE, EMERALD, VIOLET, AMBER, CRIMSON }

/** How the phone hears about problems while the app is closed. */
enum class NoticeMode { OFF, SOMETIMES, ALWAYS }

/** What is known about a cluster without being connected. Tokens are in the [TokenVault]. */
data class SavedCluster(
    val name: String,
    val addresses: List<String>,
    val certificate: String?,
    val username: String,
    val role: Role,
    val projects: List<String>,
) {
    fun profile(tunnel: String?) = Profile(name, addresses, certificate, tunnel)

    fun with(user: User) = copy(username = user.username, role = user.role, projects = user.projects)
}

/** How someone has logged in to the desktop of a guest. */
data class SavedDesktop(
    /** Whose desktop it is. */
    val workload: String,
    val host: String,
    val port: Int,
    val username: String,
    val domain: String?,
    val certificate: String?,
)

data class Preferences(
    val theme: ThemeMode = ThemeMode.DARK,
    val accent: Accent = Accent.PLATINUM,
    val hasTurkishGuests: Boolean = false,
    /** Logins can only be read by whoever shows a fingerprint or face. */
    val isLocked: Boolean = false,
    val clusters: List<SavedCluster> = emptyList(),
    val current: String? = null,
    val desktops: List<SavedDesktop> = emptyList(),
    val notices: Map<String, NoticeMode> = emptyMap(),
) {
    val cluster get() = clusters.find { it.name == current }

    fun with(cluster: SavedCluster) = copy(
        clusters = clusters.filter { it.name != cluster.name } + cluster,
        current = cluster.name,
    )

    fun with(desktop: SavedDesktop) = copy(desktops = desktops.filter { it.workload != desktop.workload } + desktop)

    fun notices(cluster: String) = notices[cluster] ?: NoticeMode.OFF

    /** Each address has only one certificate, whoever uses it. */
    fun certificate(host: String, port: Int) = desktops.find { it.host == host && it.port == port }?.certificate

    fun without(cluster: String) = copy(
        clusters = clusters.filter { it.name != cluster },
        current = current.takeIf { it != cluster },
        notices = notices - cluster,
    )

    fun toJson(): String = JSONObject()
        .put("theme", theme.name)
        .put("accent", accent.name)
        .put("turkish_guests", hasTurkishGuests)
        .put("locked", isLocked)
        .put("current", current)
        .put("clusters", JSONArray(clusters.map { cluster ->
            JSONObject()
                .put("name", cluster.name)
                .put("addresses", JSONArray(cluster.addresses))
                .put("certificate", cluster.certificate)
                .put("username", cluster.username)
                .put("role", cluster.role.name)
                .put("projects", JSONArray(cluster.projects))
        }))
        .put("desktops", JSONArray(desktops.map { desktop ->
            JSONObject()
                .put("workload", desktop.workload)
                .put("host", desktop.host)
                .put("port", desktop.port)
                .put("username", desktop.username)
                .put("domain", desktop.domain)
                .put("certificate", desktop.certificate)
        }))
        .put("notices", JSONObject(notices.mapValues { it.value.name }))
        .toString()

    companion object {
        /** Whatever cannot be read is as if it was never set. */
        fun fromJson(text: String): Preferences = try {
            val json = JSONObject(text)
            Preferences(
                theme = choice(json.optString("theme"), ThemeMode.DARK),
                accent = choice(json.optString("accent"), Accent.PLATINUM),
                hasTurkishGuests = json.optBoolean("turkish_guests"),
                isLocked = json.optBoolean("locked"),
                current = json.text("current"),
                clusters = json.objects("clusters").map { cluster ->
                    SavedCluster(
                        name = cluster.getString("name"),
                        addresses = cluster.texts("addresses"),
                        certificate = cluster.text("certificate"),
                        username = cluster.optString("username"),
                        role = choice(cluster.optString("role"), Role.READ_ONLY),
                        projects = cluster.texts("projects"),
                    )
                },
                desktops = json.objects("desktops").map { desktop ->
                    SavedDesktop(
                        workload = desktop.getString("workload"),
                        host = desktop.getString("host"),
                        port = desktop.getInt("port"),
                        username = desktop.optString("username"),
                        domain = desktop.text("domain"),
                        certificate = desktop.text("certificate"),
                    )
                },
                notices = json.optJSONObject("notices")?.run {
                    keys().asSequence().associateWith { choice(optString(it), NoticeMode.OFF) }
                }.orEmpty(),
            )
        } catch (_: JSONException) {
            Preferences()
        }

        private inline fun <reified T : Enum<T>> choice(name: String, default: T) =
            enumValues<T>().find { it.name == name } ?: default

        private fun JSONObject.text(name: String) = if (isNull(name)) null else optString(name)

        private fun JSONObject.objects(name: String): List<JSONObject> {
            val all = optJSONArray(name) ?: return emptyList()
            return List(all.length(), all::getJSONObject)
        }

        private fun JSONObject.texts(name: String): List<String> {
            val all = optJSONArray(name) ?: return emptyList()
            return List(all.length(), all::getString)
        }
    }
}

class PreferenceStore(context: Context) {
    private val file = context.getSharedPreferences("preferences", Context.MODE_PRIVATE)
    private val current = MutableStateFlow(Preferences.fromJson(file.getString(KEY, null) ?: "{}"))

    val state: StateFlow<Preferences> = current.asStateFlow()

    fun change(change: (Preferences) -> Preferences) {
        val new = current.updateAndGet(change)
        file.edit { putString(KEY, new.toJson()) }
    }

    private companion object {
        const val KEY = "preferences"
    }
}
