# ELink

Comparte y sincroniza archivos entre tu PC (Windows / Linux) y tu Android cuando ambos están encendidos en la misma red.

## Qué hace

- **Descubrimiento automático** en la LAN (beacons UDP por broadcast, puerto 47820).
- **Explorar y transferir**: ver las carpetas del otro dispositivo, copiar o mover archivos en ambos sentidos, borrar y renombrar en remoto.
- **Carpetas sincronizadas**: cada par vincula una carpeta local con una carpeta del otro dispositivo. Se sincroniza cada 30 s mientras ambos estén online. Gana el archivo más reciente y se sobrescribe.
- **Autoupdater** en escritorio (tauri-plugin-updater, lee `latest.json` de la última release).
- **Releases y dev builds** con GitHub Actions.

## Stack

Tauri 2 (Rust + HTML/CSS/JS). Un único código para Windows, Linux y Android. El servidor de archivos es axum; el cliente, reqwest.

## Estructura

```
src/                 interfaz (HTML/CSS/JS sin bundler)
src-tauri/src/lib.rs servidor HTTP, descubrimiento, sync, comandos y updater
src-tauri/            configuración de Tauri, capabilities, Cargo
.github/workflows/    devbuild.yml (cada push a main) y release.yml (tags v*)
```

## Desarrollo

Requisitos: Node 20, Rust estable, dependencias de sistema de Tauri (en Linux: `libwebkit2gtk-4.1-dev`, `librsvg2-dev`, `patchelf`, `libappindicator3-dev`).

```bash
npm install
npm run tauri dev
```

Para Android: `npx tauri android init && bash scripts/patch-android.sh` y luego `npx tauri android dev` (necesitas Android Studio, SDK y NDK).

## Emparejar dos dispositivos

1. Instala ELink en el PC y en el Android.
2. En ambos, pon **la misma clave de emparejamiento** (en *Este dispositivo*). La clave se genera sola la primera vez; copia la del PC al Android.
3. Define la **carpeta compartida** de cada dispositivo (ruta absoluta).
4. Deben estar en la misma red Wi-Fi. Los dispositivos aparecen en *Dispositivos cercanos*.

## Limitaciones conocidas

- Solo funciona en la misma LAN (sin VPN ni relay).
- En Android, las carpetas se usan por ruta real (`/storage/emulated/0/...`), así que necesitan el permiso **Acceso a todos los archivos** (ELink lo pide). Las tarjetas SD funcionan, pero solo las carpetas del almacenamiento principal y la SD pueden elegirse con el selector.
- La sincronización automática solo corre mientras la app está abierta o en segundo plano en el escritorio. En Android el sistema puede pausarla al cerrar la app.
- La sincronización no propaga borrados; solo copia y sobrescribe por fecha de modificación.
- El APK de release se firma con el keystore de los secrets. Si cambias de keystore, las versiones nuevas no podrán instalarse encima.

## Android: plugin nativo

`plugins/tauri-plugin-elink` contiene el código Kotlin para el selector de carpetas, el permiso de todos los archivos y la instalación de APK (descarga la release y abre el instalador del sistema). El APK de Android se actualiza desde Ajustes → Buscar.

## Secrets de GitHub (ya generados)

Las claves están generadas **fuera del repo** en la carpeta de trabajo de Claude, con los valores listos para pegar en
*Settings → Secrets and variables → Actions*. Nunca se suben al repositorio.

| Secret | Para qué |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | firmar las actualizaciones del autoupdater (desktop) |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | contraseña de esa clave |
| `ANDROID_KEYSTORE_BASE64` | keystore de firma del APK (en base64) |
| `ANDROID_KEYSTORE_PASSWORD` | contraseña del keystore |
| `ANDROID_KEY_ALIAS` | alias de la clave (`elink`) |
| `ANDROID_KEY_PASSWORD` | contraseña de la clave (opcional: el workflow usa la del keystore) |

La clave **pública** del updater ya está en `src-tauri/tauri.conf.json`.
**Guarda el keystore y sus contraseñas en un sitio seguro:** si los pierdes, no podrás publicar actualizaciones a quien ya tenga la app firmada con ellos.

Iconos: `app-icon.png` (1024×1024) y `src-tauri/icons/` ya están generados. Para cambiarlo: `npx tauri icon app-icon.png`.

## Publicar una versión

1. Sube la versión en `package.json`, `src-tauri/Cargo.toml` y `src-tauri/tauri.conf.json`.
2. Crea y empuja el tag: `git tag v0.1.1 && git push origin v0.1.1`.
3. El workflow `Release` crea la release, sube instaladores, `latest.json` y el APK. Los clientes lo detectan desde el botón *Buscar actualizaciones*.

Las dev builds de cada push a `main` aparecen como artefactos en la pestaña *Actions*.
