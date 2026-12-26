package org.peanuts.atmosphere.ui

import android.content.Context
import android.system.Os
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream

/**
 * Small durable cache of the last verified SAF library scan.
 *
 * SAF tree grants remain the authority: callers should load this cache only
 * after restoring at least one selected tree permission, and always rescan
 * when a tree is available. A cached row is presentation metadata, never
 * launch authorization.
 */
object GameLibraryStore {
    private const val FILE_NAME = "games-index-v1.json"
    private const val MAX_INDEX_BYTES = 1024 * 1024
    private const val MAX_ENTRIES = 2048

    private fun indexFile(context: Context): File =
        File(File(context.applicationContext.filesDir, "library"), FILE_NAME)

    fun save(context: Context, games: List<GameLibraryItem>) {
        require(games.size <= MAX_ENTRIES) { "game library exceeds entry limit" }
        val array = JSONArray()
        games.forEach { game ->
            array.put(JSONObject().apply {
                put("uri", game.uri)
                put("name", game.displayName)
                put("format", game.format)
                put("size", game.sizeBytes.coerceAtLeast(0L))
                put("titleId", game.titleId)
                put("version", game.versionTag)
                put("updateCount", game.updateCount.coerceAtLeast(0))
                put("latestUpdate", game.latestUpdateLabel)
                put("dlcCount", game.dlcCount.coerceAtLeast(0))
                put("verification", game.verificationStatus)
            })
        }
        val bytes = JSONObject()
            .put("schema", 1)
            .put("entries", array)
            .toString()
            .toByteArray(Charsets.UTF_8)
        require(bytes.size <= MAX_INDEX_BYTES) { "game library index exceeds size limit" }

        val target = indexFile(context)
        val parent = target.parentFile ?: return
        if (!parent.exists() && !parent.mkdirs() && !parent.isDirectory) return
        val temp = File(parent, ".${FILE_NAME}.${android.os.Process.myPid()}.tmp")
        runCatching {
            FileOutputStream(temp, false).use { stream ->
                stream.write(bytes)
                stream.fd.sync()
            }
            // Same-directory rename is atomic on Android's app-private filesystem.
            Os.rename(temp.absolutePath, target.absolutePath)
            runCatching { FileOutputStream(parent, true).use { it.fd.sync() } }
        }.onFailure {
            runCatching { temp.delete() }
            throw it
        }
    }

    fun load(context: Context): List<GameLibraryItem> {
        val file = indexFile(context)
        if (!file.isFile || file.length() !in 1..MAX_INDEX_BYTES.toLong()) return emptyList()
        return runCatching {
            val root = JSONObject(file.readText(Charsets.UTF_8))
            require(root.optInt("schema", -1) == 1)
            val entries = root.optJSONArray("entries") ?: return@runCatching emptyList()
            buildList {
                val count = minOf(entries.length(), MAX_ENTRIES)
                for (index in 0 until count) {
                    val row = entries.optJSONObject(index) ?: continue
                    val uri = row.optString("uri")
                    val name = row.optString("name")
                    val format = row.optString("format").uppercase()
                    if (uri.isBlank() || name.isBlank() || format !in setOf("NSP", "XCI", "PFS0")) continue
                    val verification = row.optString("verification", "UNVERIFIED")
                    add(GameLibraryItem(
                        uri = uri,
                        displayName = name,
                        format = if (format == "PFS0") "NSP" else format,
                        sizeBytes = row.optLong("size", 0L).coerceAtLeast(0L),
                        fromFolder = true,
                        titleId = row.optString("titleId"),
                        versionTag = row.optString("version"),
                        updateCount = row.optInt("updateCount", 0).coerceAtLeast(0),
                        latestUpdateLabel = row.optString("latestUpdate"),
                        dlcCount = row.optInt("dlcCount", 0).coerceAtLeast(0),
                        // Cached rows must be revalidated against CNMT before launch.
                        verificationStatus = if (verification == "VERIFIED") "CACHED" else "UNVERIFIED",
                    ))
                }
            }
        }.getOrDefault(emptyList())
    }

    fun clear(context: Context) {
        runCatching { indexFile(context).delete() }
    }
}
