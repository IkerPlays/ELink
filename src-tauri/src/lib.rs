use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State as AState},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tauri::{Manager, State};
use tokio::net::UdpSocket;
use uuid::Uuid;

/// Puerto UDP para el descubrimiento (beacons de broadcast en la LAN).
const DISCOVERY_PORT: u16 = 47820;
/// Puerto TCP de la API de archivos.
const API_PORT: u16 = 47821;
const TOKEN_HEADER: &str = "x-elink-token";
const PEER_TIMEOUT_SECS: u64 = 12;
const SYNC_INTERVAL_SECS: u64 = 30;
/// Tolerancia de mtime (FAT/exFAT guarda con resolución de 2 s).
const MTIME_TOLERANCE: u64 = 2;

// ---------------------------------------------------------------------------
// Modelos
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub device_name: String,
    pub token: String,
    /// Carpeta del dispositivo que se expone a los demás (ruta absoluta).
    pub share_root: String,
    pub pairs: Vec<SyncPair>,
}

/// Carpeta local ⇄ carpeta (relativa a share_root) de un peer.
#[derive(Clone, Serialize, Deserialize)]
pub struct SyncPair {
    pub local: String,
    pub peer_id: String,
    pub remote: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub seen: u64,
}

#[derive(Serialize, Deserialize)]
struct Beacon {
    elink: u8,
    id: String,
    name: String,
    port: u16,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ManifestEntry {
    pub path: String,
    pub size: u64,
    pub modified: u64,
}

#[derive(Serialize)]
pub struct SyncReport {
    pub uploaded: u32,
    pub downloaded: u32,
    pub unchanged: u32,
    pub errors: Vec<String>,
}

pub struct Shared {
    pub id: String,
    pub settings: RwLock<Settings>,
    pub config_path: PathBuf,
    pub peers: RwLock<HashMap<String, Peer>>,
    /// Evita que dos syncs (manual + automática) corran a la vez.
    pub sync_lock: tokio::sync::Mutex<()>,
}

// ---------------------------------------------------------------------------
// Utilidades
// ---------------------------------------------------------------------------

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn mtime_secs(m: &std::fs::Metadata) -> u64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Fija la fecha de modificación (para que la sync compare bien).
fn set_mtime(p: &Path, secs: u64) {
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(p) {
        let t = UNIX_EPOCH + Duration::from_secs(secs);
        let _ = f.set_times(std::fs::FileTimes::new().set_modified(t));
    }
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Une una carpeta raíz y una ruta relativa rechazando cualquier "..".
fn safe_join(root: &str, rel: &str) -> Result<PathBuf, String> {
    if root.is_empty() {
        return Err("No hay carpeta compartida configurada".into());
    }
    let mut out = PathBuf::from(root);
    for c in Path::new(rel).components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err("Ruta no válida".into()),
        }
    }
    Ok(out)
}

fn join_rel(base: &str, rel: &str) -> String {
    if base.trim_matches('/').is_empty() {
        rel.to_string()
    } else {
        format!("{}/{}", base.trim_matches('/'), rel)
    }
}

fn list_dir(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let m = e.metadata()?;
        v.push(Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            is_dir: m.is_dir(),
            size: m.len(),
            modified: mtime_secs(&m),
        });
    }
    v.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(v)
}

/// Recorre una carpeta y devuelve todos los archivos con ruta relativa ("/").
pub fn walk(base: &Path) -> Vec<ManifestEntry> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(base.join(&rel)) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            let child = rel.join(e.file_name());
            if meta.is_dir() {
                stack.push(child);
            } else if meta.is_file() {
                let path = child
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(ManifestEntry {
                    path,
                    size: meta.len(),
                    modified: mtime_secs(&meta),
                });
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Servidor HTTP (lo que los demás dispositivos consumen)
// ---------------------------------------------------------------------------

type ApiResult<T> = Result<T, (StatusCode, String)>;

fn check(h: &HeaderMap, s: &Shared) -> ApiResult<()> {
    let token = s.settings.read().unwrap().token.clone();
    let ok = !token.is_empty()
        && h.get(TOKEN_HEADER).and_then(|v| v.to_str().ok()) == Some(token.as_str());
    if ok {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "token inválido".into()))
    }
}

fn root_of(s: &Shared) -> String {
    s.settings.read().unwrap().share_root.clone()
}

fn bad(e: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, e)
}

fn io(e: std::io::Error) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[derive(Deserialize)]
struct PathQ {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct PutQ {
    path: String,
    #[serde(default)]
    modified: u64,
}

#[derive(Deserialize)]
struct MoveBody {
    from: String,
    to: String,
}

async fn api_list(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    Query(q): Query<PathQ>,
) -> ApiResult<Json<Vec<Entry>>> {
    check(&h, &s)?;
    let dir = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    Ok(Json(list_dir(&dir).map_err(io)?))
}

async fn api_manifest(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    Query(q): Query<PathQ>,
) -> ApiResult<Json<Vec<ManifestEntry>>> {
    check(&h, &s)?;
    let dir = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    let list = tokio::task::spawn_blocking(move || walk(&dir))
        .await
        .map_err(|e| io(std::io::Error::other(e)))?;
    Ok(Json(list))
}

async fn api_get_file(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    Query(q): Query<PathQ>,
) -> ApiResult<Vec<u8>> {
    check(&h, &s)?;
    let p = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    tokio::fs::read(&p).await.map_err(io)
}

async fn api_put_file(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    Query(q): Query<PutQ>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    check(&h, &s)?;
    let p = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    if let Some(parent) = p.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io)?;
    }
    tokio::fs::write(&p, &body).await.map_err(io)?;
    if q.modified > 0 {
        set_mtime(&p, q.modified);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn api_move(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    Json(b): Json<MoveBody>,
) -> ApiResult<StatusCode> {
    check(&h, &s)?;
    let root = root_of(&s);
    let from = safe_join(&root, &b.from).map_err(bad)?;
    let to = safe_join(&root, &b.to).map_err(bad)?;
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io)?;
    }
    tokio::fs::rename(&from, &to).await.map_err(io)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_delete(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    Query(q): Query<PathQ>,
) -> ApiResult<StatusCode> {
    check(&h, &s)?;
    let p = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    let meta = tokio::fs::metadata(&p).await.map_err(io)?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(&p).await.map_err(io)?;
    } else {
        tokio::fs::remove_file(&p).await.map_err(io)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

fn router(state: Arc<Shared>) -> Router {
    Router::new()
        .route("/api/list", get(api_list))
        .route("/api/manifest", get(api_manifest))
        .route(
            "/api/file",
            get(api_get_file).put(api_put_file).delete(api_delete),
        )
        .route("/api/move", post(api_move))
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

async fn run_server(s: Arc<Shared>) {
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", API_PORT)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ELink: no se pudo abrir el puerto {API_PORT}: {e}");
            return;
        }
    };
    let _ = axum::serve(listener, router(s)).await;
}

// ---------------------------------------------------------------------------
// Descubrimiento en la LAN (beacons UDP por broadcast)
// ---------------------------------------------------------------------------

async fn run_discovery(s: Arc<Shared>) {
    let sock = match UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT)).await {
        Ok(x) => x,
        Err(e) => {
            eprintln!("ELink: no se pudo abrir el puerto de descubrimiento: {e}");
            return;
        }
    };
    if sock.set_broadcast(true).is_err() {
        return;
    }
    let sock = Arc::new(sock);

    let sender = sock.clone();
    let s2 = s.clone();
    tokio::spawn(async move {
        loop {
            let name = s2.settings.read().unwrap().device_name.clone();
            let beacon = serde_json::to_vec(&Beacon {
                elink: 1,
                id: s2.id.clone(),
                name,
                port: API_PORT,
            })
            .unwrap_or_default();
            let _ = sender
                .send_to(&beacon, ("255.255.255.255", DISCOVERY_PORT))
                .await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });

    let mut buf = vec![0u8; 1024];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf).await else {
            continue;
        };
        let Ok(b) = serde_json::from_slice::<Beacon>(&buf[..n]) else {
            continue;
        };
        if b.elink != 1 || b.id == s.id {
            continue;
        }
        let peer = Peer {
            id: b.id.clone(),
            name: b.name,
            ip: from.ip().to_string(),
            port: b.port,
            seen: now(),
        };
        s.peers.write().unwrap().insert(b.id, peer);
    }
}

// ---------------------------------------------------------------------------
// Cliente: hablar con un peer
// ---------------------------------------------------------------------------

struct Remote {
    base: String,
    token: String,
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .unwrap_or_default()
}

fn remote_for(s: &Shared, peer_id: &str) -> Result<Remote, String> {
    let peer = s
        .peers
        .read()
        .unwrap()
        .get(peer_id)
        .cloned()
        .ok_or_else(|| "El dispositivo no está disponible".to_string())?;
    if now().saturating_sub(peer.seen) > PEER_TIMEOUT_SECS {
        return Err("El dispositivo está desconectado".into());
    }
    let token = s.settings.read().unwrap().token.clone();
    Ok(Remote {
        base: format!("http://{}:{}", peer.ip, peer.port),
        token,
    })
}

async fn ok(resp: reqwest::Response) -> Result<reqwest::Response, String> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    Err(format!("{status}: {body}"))
}

async fn remote_list_dir(r: &Remote, path: &str) -> Result<Vec<Entry>, String> {
    let resp = client()
        .get(format!("{}/api/list", r.base))
        .header(TOKEN_HEADER, &r.token)
        .query(&[("path", path)])
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?.json().await.map_err(err)
}

async fn remote_manifest(r: &Remote, path: &str) -> Result<Vec<ManifestEntry>, String> {
    let resp = client()
        .get(format!("{}/api/manifest", r.base))
        .header(TOKEN_HEADER, &r.token)
        .query(&[("path", path)])
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?.json().await.map_err(err)
}

async fn pull(r: &Remote, remote_rel: &str, local: &Path, modified: u64) -> Result<(), String> {
    let resp = client()
        .get(format!("{}/api/file", r.base))
        .header(TOKEN_HEADER, &r.token)
        .query(&[("path", remote_rel)])
        .send()
        .await
        .map_err(err)?;
    let bytes = ok(resp).await?.bytes().await.map_err(err)?;
    if let Some(parent) = local.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(err)?;
    }
    tokio::fs::write(local, &bytes).await.map_err(err)?;
    if modified > 0 {
        set_mtime(local, modified);
    }
    Ok(())
}

async fn push(r: &Remote, local: &Path, remote_rel: &str) -> Result<(), String> {
    let data = tokio::fs::read(local).await.map_err(err)?;
    let meta = tokio::fs::metadata(local).await.map_err(err)?;
    let modified = mtime_secs(&meta).to_string();
    let resp = client()
        .put(format!("{}/api/file", r.base))
        .header(TOKEN_HEADER, &r.token)
        .query(&[("path", remote_rel), ("modified", modified.as_str())])
        .body(data)
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?;
    Ok(())
}

async fn remote_delete(r: &Remote, remote_rel: &str) -> Result<(), String> {
    let resp = client()
        .delete(format!("{}/api/file", r.base))
        .header(TOKEN_HEADER, &r.token)
        .query(&[("path", remote_rel)])
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Sincronización de carpetas (el más reciente gana, sobrescribe)
// ---------------------------------------------------------------------------

async fn sync_pair_inner(s: &Shared, pair: &SyncPair) -> Result<SyncReport, String> {
    let r = remote_for(s, &pair.peer_id)?;
    let remote_files = remote_manifest(&r, &pair.remote).await?;

    let local_dir = PathBuf::from(&pair.local);
    tokio::fs::create_dir_all(&local_dir).await.map_err(err)?;
    let ld = local_dir.clone();
    let local_files = tokio::task::spawn_blocking(move || walk(&ld))
        .await
        .map_err(err)?;

    let mut remote_map: HashMap<String, ManifestEntry> = remote_files
        .into_iter()
        .map(|e| (e.path.clone(), e))
        .collect();

    let mut report = SyncReport {
        uploaded: 0,
        downloaded: 0,
        unchanged: 0,
        errors: Vec::new(),
    };

    for l in local_files {
        let remote_path = join_rel(&pair.remote, &l.path);
        let local_path = local_dir.join(&l.path);
        match remote_map.remove(&l.path) {
            None => match push(&r, &local_path, &remote_path).await {
                Ok(()) => report.uploaded += 1,
                Err(e) => report.errors.push(format!("{}: {e}", l.path)),
            },
            Some(rm) => {
                if l.modified > rm.modified + MTIME_TOLERANCE {
                    match push(&r, &local_path, &remote_path).await {
                        Ok(()) => report.uploaded += 1,
                        Err(e) => report.errors.push(format!("{}: {e}", l.path)),
                    }
                } else if rm.modified > l.modified + MTIME_TOLERANCE {
                    match pull(&r, &remote_path, &local_path, rm.modified).await {
                        Ok(()) => report.downloaded += 1,
                        Err(e) => report.errors.push(format!("{}: {e}", l.path)),
                    }
                } else {
                    report.unchanged += 1;
                }
            }
        }
    }

    // Lo que solo existe en el peer.
    for (path, rm) in remote_map {
        match pull(
            &r,
            &join_rel(&pair.remote, &path),
            &local_dir.join(&path),
            rm.modified,
        )
        .await
        {
            Ok(()) => report.downloaded += 1,
            Err(e) => report.errors.push(format!("{path}: {e}")),
        }
    }

    Ok(report)
}

async fn auto_sync(s: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(SYNC_INTERVAL_SECS)).await;
        let _guard = s.sync_lock.lock().await;
        let pairs = s.settings.read().unwrap().pairs.clone();
        for p in pairs {
            let _ = sync_pair_inner(&s, &p).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Comandos de la interfaz
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_settings(state: State<'_, Arc<Shared>>) -> Settings {
    state.settings.read().unwrap().clone()
}

#[tauri::command]
fn save_settings(state: State<'_, Arc<Shared>>, settings: Settings) -> Result<(), String> {
    if let Some(parent) = state.config_path.parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    let json = serde_json::to_string_pretty(&settings).map_err(err)?;
    std::fs::write(&state.config_path, json).map_err(err)?;
    if !settings.share_root.is_empty() {
        let _ = std::fs::create_dir_all(&settings.share_root);
    }
    *state.settings.write().unwrap() = settings;
    Ok(())
}

#[tauri::command]
fn list_peers(state: State<'_, Arc<Shared>>) -> Vec<Peer> {
    let n = now();
    state
        .peers
        .read()
        .unwrap()
        .values()
        .filter(|p| n.saturating_sub(p.seen) <= PEER_TIMEOUT_SECS)
        .cloned()
        .collect()
}

#[tauri::command]
async fn remote_list(
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    path: String,
) -> Result<Vec<Entry>, String> {
    let r = remote_for(&state, &peer_id)?;
    remote_list_dir(&r, &path).await
}

/// Copia (o mueve si delete_source) un archivo del dispositivo local a un peer.
#[tauri::command]
async fn upload_file(
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    local_path: String,
    remote_path: String,
    delete_source: bool,
) -> Result<(), String> {
    let r = remote_for(&state, &peer_id)?;
    let local = PathBuf::from(&local_path);
    push(&r, &local, &remote_path).await?;
    if delete_source {
        tokio::fs::remove_file(&local).await.map_err(err)?;
    }
    Ok(())
}

/// Copia (o mueve si delete_source) un archivo del peer al dispositivo local.
#[tauri::command]
async fn download_file(
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    remote_path: String,
    local_path: String,
    delete_source: bool,
) -> Result<(), String> {
    let r = remote_for(&state, &peer_id)?;
    pull(&r, &remote_path, Path::new(&local_path), 0).await?;
    if delete_source {
        remote_delete(&r, &remote_path).await?;
    }
    Ok(())
}

/// Mueve o renombra dentro del dispositivo remoto.
#[tauri::command]
async fn remote_move(
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    from: String,
    to: String,
) -> Result<(), String> {
    let r = remote_for(&state, &peer_id)?;
    let resp = client()
        .post(format!("{}/api/move", r.base))
        .header(TOKEN_HEADER, &r.token)
        .json(&serde_json::json!({ "from": from, "to": to }))
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?;
    Ok(())
}

#[tauri::command]
async fn remote_delete_path(
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    path: String,
) -> Result<(), String> {
    let r = remote_for(&state, &peer_id)?;
    remote_delete(&r, &path).await
}

#[tauri::command]
fn local_list(path: String) -> Result<Vec<Entry>, String> {
    list_dir(Path::new(&path)).map_err(err)
}

#[tauri::command]
async fn local_delete(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    let meta = tokio::fs::metadata(&p).await.map_err(err)?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(&p).await.map_err(err)
    } else {
        tokio::fs::remove_file(&p).await.map_err(err)
    }
}

#[tauri::command]
async fn sync_now(state: State<'_, Arc<Shared>>, index: usize) -> Result<SyncReport, String> {
    let pair = state
        .settings
        .read()
        .unwrap()
        .pairs
        .get(index)
        .cloned()
        .ok_or("Par no encontrado")?;
    let _guard = state.sync_lock.lock().await;
    sync_pair_inner(&state, &pair).await
}

/// Ruta de la carpeta elegida en el selector. En escritorio usa el diálogo nativo.
#[cfg(desktop)]
#[tauri::command]
async fn choose_folder(app: tauri::AppHandle) -> Result<String, String> {
    use tauri_plugin_dialog::DialogExt;
    let a = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || a.dialog().file().blocking_pick_folder())
        .await
        .map_err(err)?;
    match picked {
        Some(p) => p
            .into_path()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(err),
        None => Err("Selección cancelada".into()),
    }
}

/// En Android usa el selector del sistema y convierte la URI en ruta real.
#[cfg(mobile)]
#[tauri::command]
async fn choose_folder(app: tauri::AppHandle) -> Result<String, String> {
    let a = app.clone();
    let uri = tauri::async_runtime::spawn_blocking(move || tauri_plugin_elink::pick_folder(&a))
        .await
        .map_err(err)??;
    tree_uri_to_path(&uri)
}

/// Convierte content://…/tree/primary%3ADocuments%2FELink en /storage/emulated/0/Documents/ELink.
/// Solo funciona para almacenamiento principal o tarjetas SD con acceso a todos los archivos.
#[cfg_attr(desktop, allow(dead_code))]
fn tree_uri_to_path(uri: &str) -> Result<String, String> {
    let encoded = uri
        .split("/tree/")
        .nth(1)
        .ok_or("La carpeta elegida no es válida")?;
    let decoded = encoded
        .replace("%3A", ":")
        .replace("%3a", ":")
        .replace("%2F", "/")
        .replace("%2f", "/")
        .replace("%20", " ");
    let (volume, rel) = decoded
        .split_once(':')
        .ok_or("Elige una carpeta del almacenamiento del teléfono o de la SD")?;
    if volume.starts_with("raw") || volume.contains('.') {
        return Err("Esa carpeta no se puede usar; elige una del almacenamiento del teléfono".into());
    }
    let base = if volume == "primary" {
        "/storage/emulated/0".to_string()
    } else {
        format!("/storage/{volume}")
    };
    Ok(if rel.is_empty() {
        base
    } else {
        format!("{}/{}", base, rel.trim_matches('/'))
    })
}

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
fn default_local_dir(state: State<'_, Arc<Shared>>) -> String {
    root_of(&state)
}

#[tauri::command]
fn storage_access_status(app: tauri::AppHandle) -> Result<bool, String> {
    tauri_plugin_elink::has_all_files_access(&app)
}

#[tauri::command]
fn request_storage_access(app: tauri::AppHandle) -> Result<(), String> {
    tauri_plugin_elink::request_all_files_access(&app)
}

#[cfg(desktop)]
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<Option<String>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let update = app
        .updater()
        .map_err(err)?
        .check()
        .await
        .map_err(err)?;
    Ok(update.map(|u| u.version))
}

#[cfg(desktop)]
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<String, String> {
    use tauri_plugin_updater::UpdaterExt;
    let Some(update) = app
        .updater()
        .map_err(err)?
        .check()
        .await
        .map_err(err)?
    else {
        return Ok("Ya tienes la última versión".into());
    };
    let version = update.version.clone();
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(err)?;
    Ok(version)
}

/// Android: consulta la última release de GitHub y compara versiones.
#[cfg(mobile)]
async fn latest_android_release() -> Result<Option<(String, String)>, String> {
    let resp = client()
        .get("https://api.github.com/repos/IkerPlays/ELink/releases/latest")
        .header(reqwest::header::USER_AGENT, "ELink-Android")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(err)?;
    let rel: serde_json::Value = ok(resp).await?.json().await.map_err(err)?;
    let tag = rel["tag_name"].as_str().ok_or("La release no tiene tag")?;
    let version = tag.trim_start_matches('v').to_string();
    if !is_newer(&version, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let url = rel["assets"]
        .as_array()
        .and_then(|assets| {
            assets.iter().find(|a| {
                a["name"].as_str().map_or(false, |n| n.ends_with("-android.apk"))
            })
        })
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or("La release no tiene APK de Android")?;
    Ok(Some((version, url.to_string())))
}

#[cfg(mobile)]
fn is_newer(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parse(a) > parse(b)
}

#[cfg(mobile)]
#[tauri::command]
async fn check_update(_app: tauri::AppHandle) -> Result<Option<String>, String> {
    Ok(latest_android_release().await?.map(|(v, _)| v))
}

#[cfg(mobile)]
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<String, String> {
    let Some((version, url)) = latest_android_release().await? else {
        return Ok("Ya tienes la última versión".into());
    };
    let a = app.clone();
    tauri::async_runtime::spawn_blocking(move || tauri_plugin_elink::install_apk(&a, &url))
        .await
        .map_err(err)??;
    Ok(version)
}

// ---------------------------------------------------------------------------
// Arranque
// ---------------------------------------------------------------------------

fn default_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "ELink".into())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default();

    builder = builder.plugin(tauri_plugin_elink::init());

    #[cfg(desktop)]
    {
        builder = builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_dialog::init());
    }

    builder
        .setup(|app| {
            let dir = app.path().app_config_dir()?;
            std::fs::create_dir_all(&dir)?;
            let config_path = dir.join("settings.json");

            let mut settings: Settings = std::fs::read_to_string(&config_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            if settings.token.is_empty() {
                settings.token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            }
            if settings.device_name.is_empty() {
                settings.device_name = default_name();
            }
            if settings.share_root.is_empty() {
                settings.share_root = dir.join("shared").to_string_lossy().into_owned();
            }
            let _ = std::fs::create_dir_all(&settings.share_root);
            std::fs::write(&config_path, serde_json::to_string_pretty(&settings)?)?;

            let shared = Arc::new(Shared {
                id: Uuid::new_v4().simple().to_string(),
                settings: RwLock::new(settings),
                config_path,
                peers: RwLock::new(HashMap::new()),
                sync_lock: tokio::sync::Mutex::new(()),
            });

            app.manage(shared.clone());
            tauri::async_runtime::spawn(run_discovery(shared.clone()));
            tauri::async_runtime::spawn(run_server(shared.clone()));
            tauri::async_runtime::spawn(auto_sync(shared));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            list_peers,
            remote_list,
            upload_file,
            download_file,
            remote_move,
            remote_delete_path,
            local_list,
            local_delete,
            sync_now,
            choose_folder,
            app_version,
            default_local_dir,
            storage_access_status,
            request_storage_access,
            check_update,
            install_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running ELink");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_rejects_parent_dirs() {
        assert!(safe_join("/srv/share", "../etc/passwd").is_err());
        assert!(safe_join("/srv/share", "a/../../b").is_err());
        assert!(safe_join("", "a").is_err());
    }

    #[test]
    fn safe_join_keeps_inside_root() {
        let p = safe_join("/srv/share", "Fotos/2026/x.jpg").unwrap();
        assert_eq!(p, PathBuf::from("/srv/share/Fotos/2026/x.jpg"));
        assert_eq!(safe_join("/srv/share", "").unwrap(), PathBuf::from("/srv/share"));
    }

    #[test]
    fn join_rel_handles_empty_base() {
        assert_eq!(join_rel("", "a.txt"), "a.txt");
        assert_eq!(join_rel("/Fotos/", "a.txt"), "Fotos/a.txt");
    }

    #[test]
    fn walk_lists_nested_files_with_slashes() {
        let dir = std::env::temp_dir().join(format!("elink-test-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/c.txt"), b"hola").unwrap();
        std::fs::write(dir.join("top.txt"), b"x").unwrap();
        let mut paths: Vec<String> = walk(&dir).into_iter().map(|e| e.path).collect();
        paths.sort();
        assert_eq!(paths, vec!["a/b/c.txt".to_string(), "top.txt".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
