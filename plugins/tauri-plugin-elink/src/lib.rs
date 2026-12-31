//! Puente Rust ↔ Kotlin para las funciones nativas de Android de ELink.
//! En escritorio todas las funciones devuelven error ("solo Android").

use serde::Deserialize;
use tauri::{plugin::{Builder, TauriPlugin}, AppHandle, Runtime};

#[cfg(target_os = "android")]
use tauri::{plugin::PluginHandle, Manager};

#[cfg(target_os = "android")]
pub struct Elink<R: Runtime>(PluginHandle<R>);

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Deserialize)]
struct UriResp {
    uri: String,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Deserialize)]
struct GrantedResp {
    granted: bool,
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("elink")
        .setup(|_app, _api| {
            #[cfg(target_os = "android")]
            {
                let handle = _api.register_android_plugin("com.ikerplays.elink", "ElinkPlugin")?;
                _app.manage(Elink(handle));
            }
            Ok(())
        })
        .build()
}

/// Abre el selector de carpetas de Android. Devuelve la URI del árbol elegido.
#[cfg(target_os = "android")]
pub fn pick_folder<R: Runtime>(app: &AppHandle<R>) -> Result<String, String> {
    let h = &app.state::<Elink<R>>().0;
    let r: UriResp = h
        .run_mobile_plugin("pickFolder", serde_json::json!({}))
        .map_err(|e| e.to_string())?;
    Ok(r.uri)
}

#[cfg(target_os = "android")]
pub fn has_all_files_access<R: Runtime>(app: &AppHandle<R>) -> Result<bool, String> {
    let h = &app.state::<Elink<R>>().0;
    let r: GrantedResp = h
        .run_mobile_plugin("hasAllFilesAccess", serde_json::json!({}))
        .map_err(|e| e.to_string())?;
    Ok(r.granted)
}

#[cfg(target_os = "android")]
pub fn request_all_files_access<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let h = &app.state::<Elink<R>>().0;
    h.run_mobile_plugin::<serde_json::Value>("requestAllFilesAccess", serde_json::json!({}))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Descarga el APK en la caché y abre el popup de instalación del sistema.
#[cfg(target_os = "android")]
pub fn install_apk<R: Runtime>(app: &AppHandle<R>, url: &str) -> Result<(), String> {
    let h = &app.state::<Elink<R>>().0;
    h.run_mobile_plugin::<serde_json::Value>("installApk", serde_json::json!({ "url": url }))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
pub fn local_network_status<R: Runtime>(app: &AppHandle<R>) -> Result<bool, String> {
    let h = &app.state::<Elink<R>>().0;
    let r: GrantedResp = h
        .run_mobile_plugin("localNetworkStatus", serde_json::json!({}))
        .map_err(|e| e.to_string())?;
    Ok(r.granted)
}

/// Pide el permiso de red local (popup del sistema). Devuelve si quedó concedido.
#[cfg(target_os = "android")]
pub fn request_local_network<R: Runtime>(app: &AppHandle<R>) -> Result<bool, String> {
    let h = &app.state::<Elink<R>>().0;
    let r: GrantedResp = h
        .run_mobile_plugin("requestLocalNetwork", serde_json::json!({}))
        .map_err(|e| e.to_string())?;
    Ok(r.granted)
}

#[cfg(not(target_os = "android"))]
pub fn local_network_status<R: Runtime>(_app: &AppHandle<R>) -> Result<bool, String> {
    Ok(true)
}

#[cfg(not(target_os = "android"))]
pub fn request_local_network<R: Runtime>(_app: &AppHandle<R>) -> Result<bool, String> {
    Ok(true)
}

#[cfg(not(target_os = "android"))]
pub fn pick_folder<R: Runtime>(_app: &AppHandle<R>) -> Result<String, String> {
    Err("Solo disponible en Android".into())
}

#[cfg(not(target_os = "android"))]
pub fn has_all_files_access<R: Runtime>(_app: &AppHandle<R>) -> Result<bool, String> {
    Ok(true)
}

#[cfg(not(target_os = "android"))]
pub fn request_all_files_access<R: Runtime>(_app: &AppHandle<R>) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "android"))]
pub fn install_apk<R: Runtime>(_app: &AppHandle<R>, _url: &str) -> Result<(), String> {
    Err("Solo disponible en Android".into())
}
