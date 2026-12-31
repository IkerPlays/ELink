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

Para Android: `npx tauri android init` y luego `npx tauri android dev` (necesitas Android Studio, SDK y NDK).

## Emparejar dos dispositivos

1. Instala ELink en el PC y en el Android.
2. En ambos, pon **la misma clave de emparejamiento** (en *Este dispositivo*). La clave se genera sola la primera vez; copia la del PC al Android.
3. Define la **carpeta compartida** de cada dispositivo (ruta absoluta).
4. Deben estar en la misma red Wi-Fi. Los dispositivos aparecen en *Dispositivos cercanos*.

## Limitaciones conocidas

- Solo funciona en la misma LAN. Sin VPN ni relay.
- En Android la carpeta compartida por defecto está dentro de la app. Para acceder a `Download/` u otras carpetas públicas hará falta permiso de almacenamiento completo (`MANAGE_EXTERNAL_STORAGE`) o SAF, que todavía no está implementado.
- La sincronización no propaga borrados; solo copia y sobrescribe por fecha de modificación.
- El APK de release sale **sin firmar**. Para instalarlo hay que firmarlo (keystore y `apksigner`).
- Windows puede pedir permiso de firewall la primera vez.

## Configuración de releases y autoupdater (una sola vez)

1. Genera el par de claves del updater:
   ```bash
   npx tauri signer generate -w ~/.tauri/elink.key
   ```
2. Pega la **clave pública** en `src-tauri/tauri.conf.json` → `plugins.updater.pubkey` (sustituye `REEMPLAZAR_CON_LA_CLAVE_PUBLICA_DE_tauri_signer_generate`).
3. En GitHub → Settings → Secrets and variables → Actions, añade:
   - `TAURI_SIGNING_PRIVATE_KEY` (contenido de `elink.key`)
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` (la contraseña que pusiste al generarla)
4. Añade un icono: pon un `app-icon.png` (1024×1024) en la raíz y los workflows generan todos los tamaños con `tauri icon`.

## Publicar una versión

1. Sube la versión en `package.json`, `src-tauri/Cargo.toml` y `src-tauri/tauri.conf.json`.
2. Crea y empuja el tag: `git tag v0.1.1 && git push origin v0.1.1`.
3. El workflow `Release` crea la release, sube instaladores, `latest.json` y el APK. Los clientes lo detectan desde el botón *Buscar actualizaciones*.

Las dev builds de cada push a `main` aparecen como artefactos en la pestaña *Actions*.
