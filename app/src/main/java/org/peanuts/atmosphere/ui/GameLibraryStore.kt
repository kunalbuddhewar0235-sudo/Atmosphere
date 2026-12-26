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
    private const val MAX_ICON_BYTES = 8 * 1024 * 1024
    private const val ICON_DIRECTORY = "icons"

    private fun iconDirectory(context: Context): File =
        File(File(context.applicationContext.filesDir, "library"), ICON_DIRECTORY)

    fun iconFile(context: Context, fileName: String): File? {
        if (!fileName.matches(Regex("[0-9a-f]{16}-[0-9a-f]{8}\\.(png|jpg)"))) return null
        val file = File(iconDirectory(context), fileName)
        return file.takeIf { it.isFile && it.length() in 1..MAX_ICON_BYTES.toLong() }
    }

    /**
     * Store bounded, recognized PNG/JPEG icon bytes in an app-private,
     * identity/version keyed file. The returned filename is safe to persist.
     */
    fun saveIcon(context: Context, titleId: Long, titleVersion: Int, bytes: ByteArray): String {
        require(titleId > 0 && titleVersion >= 0) { "invalid icon identity" }
        require(bytes.size in 8..MAX_ICON_BYTES) { "icon size out of range" }
        val extension = when {
            bytes.size >= 8 && bytes[0] == 0x89.toByte() &&
                bytes[1] == 0x50.toByte() && bytes[2] == 0x4e.toByte() &&
                bytes[3] == 0x47.toByte() && bytes[4] == 0x0d.toByte() &&
                bytes[5] == 0x0a.toByte() && bytes[6] == 0x1a.toByte() &&
                bytes[7] == 0x0a.toByte() -> "png"
            bytes.size >= 3 && bytes[0] == 0xff.toByte() &&
                bytes[1] == 0xd8.toByte() && bytes[2] == 0xff.toByte() -> "jpg"
            else -> throw IllegalArgumentException("unsupported icon format")
        }
        val parent = iconDirectory(context)
        if (!parent.exists() && !parent.mkdirs() && !parent.isDirectory) {
            throw IllegalStateException("could not create icon cache")
        }
        val fileName = String.format(java.util.Locale.US, "%016x-%08x.%s", titleId, titleVersion, extension)
        val target = File(parent, fileName)
        val temp = File(parent, "." + fileName + "." + android.os.Process.myPid() + ".tmp")
        try {
            FileOutputStream(temp, false).use { stream ->
                stream.write(bytes)
                stream.fd.sync()
            }
            Os.rename(temp.absolutePath, target.absolutePath)
            runCatching { FileOutputStream(parent, true).use { it.fd.sync() } }
        } catch (error: Throwable) {
            runCatching { temp.delete() }
            throw error
        }
        return fileName
    }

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
                put("publisher", game.publisher)
                put("displayVersion", game.displayVersion)
                put("iconFile", game.iconFileName)
                put("latestUpdateUri", game.latestUpdateUri)
                put("updateOptions", JSONArray().apply {
                    game.updateOptions.take(64).forEach { option ->
                        put(JSONObject().apply {
                            put("uri", option.uri)
                            put("version", option.version.coerceAtLeast(0L))
                            put("label", option.label.take(32))
                        })
                    }
                })
                put("dlcPackages", JSONArray(game.dlcPackageUris.take(256)))
            })
        }
        val bytes = JSONObject()
            .put("schema", 5)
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
            require(root.optInt("schema", -1) in 1..5)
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
                        publisher = row.optString("publisher"),
                        displayVersion = row.optString("displayVersion"),
                        iconFileName = row.optString("iconFile").takeIf { iconFile(context, it) != null }.orEmpty(),
                        latestUpdateUri = row.optString("latestUpdateUri"),
                        updateOptions = row.optJSONArray("updateOptions")?.let { array ->
                            (0 until minOf(array.length(), 64)).mapNotNull { i ->
                                val option = array.optJSONObject(i) ?: return@mapNotNull null
                                val optionUri = option.optString("uri")
                                val optionVersion = option.optLong("version", -1L)
                                val optionLabel = option.optString("label")
                                if (optionUri.isBlank() || optionUri.length > 4096
                                    || optionVersion < 0L || optionLabel.isBlank()
                                    || optionLabel.length > 32) null
                                else GameUpdateOption(optionUri, optionVersion, optionLabel)
                            }.distinctBy { it.version }.sortedBy { it.version }
                        }.orEmpty(),
                        dlcPackageUris = row.optJSONArray("dlcPackages")?.let { array ->
                            (0 until minOf(array.length(), 256)).mapNotNull { i ->
                                array.optString(i).takeIf { it.isNotBlank() && it.length <= 4096 }
                            }.distinct()
                        }.orEmpty(),
                    ))
                }
            }
        }.getOrDefault(emptyList())
    }

    fun clear(context: Context) {
        runCatching { indexFile(context).delete() }
        runCatching { iconDirectory(context).listFiles()?.forEach { it.delete() } }
    }
}
