package com.ikerplays.elink

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.Settings
import androidx.activity.result.ActivityResult
import androidx.core.content.FileProvider
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.net.HttpURLConnection
import java.net.URL

/** Android 17 (API 37) bloquea la red local por defecto: hace falta este permiso en tiempo de ejecución. */
private const val LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
private const val LOCAL_NETWORK_API = 37

@TauriPlugin(
    permissions = [Permission(strings = [LOCAL_NETWORK], alias = "localNetwork")]
)
class ElinkPlugin(private val activity: Activity) : Plugin(activity) {

    private fun localNetworkGranted(): Boolean =
        Build.VERSION.SDK_INT < LOCAL_NETWORK_API ||
            ContextCompat.checkSelfPermission(activity, LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED

    /** ¿Tiene ELink permiso para hablar con dispositivos de la red local? */
    @Command
    fun localNetworkStatus(invoke: Invoke) {
        val obj = JSObject()
        obj.put("granted", localNetworkGranted())
        invoke.resolve(obj)
    }

    /** Muestra el popup del sistema para permitir la red local. */
    @Command
    fun requestLocalNetwork(invoke: Invoke) {
        if (localNetworkGranted()) {
            val obj = JSObject()
            obj.put("granted", true)
            invoke.resolve(obj)
            return
        }
        requestPermissionForAlias("localNetwork", invoke, "localNetworkResult")
    }

    @PermissionCallback
    fun localNetworkResult(invoke: Invoke) {
        val obj = JSObject()
        obj.put("granted", localNetworkGranted())
        invoke.resolve(obj)
    }

    /** Abre el selector de carpetas del sistema (SAF). Devuelve la URI del árbol. */
    @Command
    fun pickFolder(invoke: Invoke) {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE)
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        startActivityForResult(invoke, intent, "pickFolderResult")
    }

    @ActivityCallback
    fun pickFolderResult(invoke: Invoke, result: ActivityResult) {
        val uri = result.data?.data
        if (result.resultCode != Activity.RESULT_OK || uri == null) {
            invoke.reject("Selección cancelada")
            return
        }
        val obj = JSObject()
        obj.put("uri", uri.toString())
        invoke.resolve(obj)
    }

    /** ¿Tiene ELink acceso a todos los archivos? (necesario para usar rutas reales). */
    @Command
    fun hasAllFilesAccess(invoke: Invoke) {
        val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.R || Environment.isExternalStorageManager()
        val obj = JSObject()
        obj.put("granted", granted)
        invoke.resolve(obj)
    }

    /** Abre la pantalla de Ajustes para conceder el acceso a todos los archivos. */
    @Command
    fun requestAllFilesAccess(invoke: Invoke) {
        val candidates = mutableListOf<Intent>()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            candidates.add(
                Intent(
                    Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                    Uri.parse("package:" + activity.packageName)
                )
            )
            candidates.add(Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
        }
        candidates.add(
            Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:" + activity.packageName)
            )
        )
        // Algunos fabricantes no tienen cada pantalla: probamos en orden hasta que una abra.
        for (intent in candidates) {
            try {
                activity.startActivity(intent)
                invoke.resolve()
                return
            } catch (e: Exception) {
                // siguiente candidato
            }
        }
        invoke.reject("No se pudo abrir los ajustes. Ve a Ajustes → Apps → ELink → Permisos.")
    }

    /** Descarga el APK (en segundo plano) y abre el popup de instalación del sistema. */
    @Command
    fun installApk(invoke: Invoke) {
        val url = invoke.getArgs().optString("url", "")
        if (url.isEmpty()) {
            invoke.reject("Falta la URL del APK")
            return
        }
        Thread {
            try {
                val dir = File(activity.cacheDir, "updates").apply { mkdirs() }
                val file = File(dir, "ELink-update.apk")
                download(url, file)
                activity.runOnUiThread {
                    if (!activity.packageManager.canRequestPackageInstalls()) {
                        val settings = Intent(
                            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                            Uri.parse("package:" + activity.packageName)
                        )
                        activity.startActivity(settings)
                        invoke.reject("Permite instalar apps desconocidas para ELink y vuelve a pulsar Actualizar")
                        return@runOnUiThread
                    }
                    val uri = FileProvider.getUriForFile(
                        activity,
                        activity.packageName + ".elinkfileprovider",
                        file
                    )
                    val install = Intent(Intent.ACTION_VIEW)
                    install.setDataAndType(uri, "application/vnd.android.package-archive")
                    install.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    activity.startActivity(install)
                    invoke.resolve()
                }
            } catch (e: Exception) {
                activity.runOnUiThread { invoke.reject("No se pudo descargar la actualización: " + e.message) }
            }
        }.start()
    }

    private fun download(url: String, out: File) {
        val conn = URL(url).openConnection() as HttpURLConnection
        try {
            conn.instanceFollowRedirects = true
            conn.connectTimeout = 15000
            conn.readTimeout = 60000
            conn.setRequestProperty("User-Agent", "ELink-Android")
            if (conn.responseCode !in 200..299) {
                throw IllegalStateException("HTTP " + conn.responseCode)
            }
            conn.inputStream.use { input ->
                out.outputStream().use { output -> input.copyTo(output) }
            }
        } finally {
            conn.disconnect()
        }
    }
}
