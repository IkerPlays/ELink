use std::{
    collections::{BTreeSet, HashMap},
    net::Ipv4Addr,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State as AState},
    http::{HeaderMap, Method, StatusCode, Uri},
    routing::{get, post},
    Json, Router,
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tauri::{Emitter, Manager, State};
use tokio::net::UdpSocket;
use uuid::Uuid;

/// Puerto UDP para el descubrimiento (beacons de broadcast en la LAN).
const DISCOVERY_PORT: u16 = 47820;
/// Puerto TCP de la API de archivos.
const API_PORT: u16 = 47821;
const SIG_HEADER: &str = "x-elink-sig";
const TS_HEADER: &str = "x-elink-ts";
/// Ventana de validez de una firma (anti-repetición).
const AUTH_WINDOW_SECS: u64 = 60;
const PEER_TIMEOUT_SECS: u64 = 12;
const SYNC_INTERVAL_SECS: u64 = 30;
/// Tolerancia de mtime (FAT/exFAT guarda con resolución de 2 s).
const MTIME_TOLERANCE: u64 = 2;
/// Mínimo de caracteres de la clave de emparejamiento.
const MIN_TOKEN_LEN: usize = 16;
/// Protección: si un sync quiere borrar más de esto de golpe, no borra.
const DELETE_GUARD_MIN: usize = 5;
const TMP_SUFFIX: &str = ".elink-tmp";

type HmacSha256 = Hmac<Sha256>;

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
    /// Dispositivos añadidos a mano por IP ("192.168.1.20" o "192.168.1.20:47821").
    #[serde(default)]
    pub manual_peers: Vec<String>,
}

/// Carpeta local ⇄ carpeta (relativa a la compartida) de un peer.
#[derive(Clone, Serialize, Deserialize)]
pub struct SyncPair {
    pub local: String,
    pub peer_id: String,
    pub remote: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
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

#[derive(Serialize, Default)]
pub struct SyncReport {
    pub uploaded: u32,
    pub downloaded: u32,
    pub unchanged: u32,
    pub deleted: u32,
    pub conflicts: u32,
    pub guarded: bool,
    pub errors: Vec<String>,
}

/// Estado tras el último sync de cada par: ruta → mtime acordado en ambos lados.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub pairs: HashMap<String, HashMap<String, u64>>,
}

pub struct Shared {
    pub id: String,
    pub settings: RwLock<Settings>,
    pub config_path: PathBuf,
    pub state_path: PathBuf,
    pub sync_state: RwLock<SyncState>,
    pub peers: RwLock<HashMap<String, Peer>>,
    /// Evita que dos syncs (manual + automática) corran a la vez.
    pub sync_lock: tokio::sync::Mutex<()>,
    pub app: tauri::AppHandle,
    /// Estado de los sockets, para el diagnóstico.
    pub api_ok: AtomicBool,
    pub disc_ok: AtomicBool,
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

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Comparación en tiempo constante (no filtra la firma por tiempos de respuesta).
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Firma de una petición: HMAC-SHA256(clave, método \n ruta?query \n timestamp).
fn sign(token: &str, method: &str, path_q: &str, ts: u64) -> String {
    let mut mac = HmacSha256::new_from_slice(token.as_bytes()).expect("HMAC acepta cualquier clave");
    mac.update(format!("{method}\n{path_q}\n{ts}").as_bytes());
    to_hex(&mac.finalize().into_bytes())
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

/// Nombre de copia de conflicto: "foto.jpg" → "foto (conflicto 1735648800).jpg".
pub fn conflict_rel(rel: &str, stamp: u64) -> String {
    let (dir, name) = match rel.rfind('/') {
        Some(i) => (&rel[..=i], &rel[i + 1..]),
        None => ("", rel),
    };
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    format!("{dir}{stem} (conflicto {stamp}){ext}")
}

fn tmp_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(TMP_SUFFIX);
    PathBuf::from(s)
}

fn list_dir(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(TMP_SUFFIX) {
            continue;
        }
        let m = e.metadata()?;
        v.push(Entry {
            name,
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
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(TMP_SUFFIX) {
                continue;
            }
            let child = rel.join(&name);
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
// Lógica de sincronización (pura, testeable)
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Action {
    Nothing,
    Push,
    Pull,
    DeleteLocal,
    DeleteRemote,
    Conflict { local_wins: bool },
}

fn changed(now_m: u64, prev_m: u64) -> bool {
    now_m.abs_diff(prev_m) > MTIME_TOLERANCE
}

/// Decide qué hacer con un archivo según su mtime local, remoto y el último sync.
pub fn decide(l: Option<u64>, r: Option<u64>, prev: Option<u64>) -> Action {
    match (l, r) {
        (None, None) => Action::Nothing,
        (Some(lm), None) => match prev {
            None => Action::Push,
            Some(p) if changed(lm, p) => Action::Push,
            Some(_) => Action::DeleteLocal, // lo borró el otro lado
        },
        (None, Some(rm)) => match prev {
            None => Action::Pull,
            Some(p) if changed(rm, p) => Action::Pull,
            Some(_) => Action::DeleteRemote, // lo borramos aquí
        },
        (Some(lm), Some(rm)) => {
            if lm.abs_diff(rm) <= MTIME_TOLERANCE {
                return Action::Nothing;
            }
            let local_newer = lm > rm;
            match prev {
                None => {
                    if local_newer {
                        Action::Push
                    } else {
                        Action::Pull
                    }
                }
                Some(p) => match (changed(lm, p), changed(rm, p)) {
                    (true, true) => Action::Conflict {
                        local_wins: local_newer,
                    },
                    (true, false) => Action::Push,
                    (false, true) => Action::Pull,
                    (false, false) => {
                        if local_newer {
                            Action::Push
                        } else {
                            Action::Pull
                        }
                    }
                },
            }
        }
    }
}

fn pair_key(p: &SyncPair) -> String {
    format!("{}|{}|{}", p.peer_id, p.local, p.remote)
}

// ---------------------------------------------------------------------------
// Servidor HTTP (lo que los demás dispositivos consumen)
// ---------------------------------------------------------------------------

type ApiResult<T> = Result<T, (StatusCode, String)>;

fn unauthorized(msg: &str) -> (StatusCode, String) {
    (StatusCode::UNAUTHORIZED, msg.into())
}

/// Verifica la firma HMAC y la ventana de tiempo de la petición.
fn check(h: &HeaderMap, method: &Method, uri: &Uri, s: &Shared) -> ApiResult<()> {
    let token = s.settings.read().unwrap().token.clone();
    if token.len() < MIN_TOKEN_LEN {
        return Err(unauthorized("clave de emparejamiento no configurada"));
    }
    let ts: u64 = h
        .get(TS_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| unauthorized("falta la firma"))?;
    if now().abs_diff(ts) > AUTH_WINDOW_SECS {
        return Err(unauthorized("firma caducada: revisa la hora de los dispositivos"));
    }
    let sig = h
        .get(SIG_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| unauthorized("falta la firma"))?;
    let pq = uri.path_and_query().map(|p| p.as_str()).unwrap_or(uri.path());
    let expected = sign(&token, method.as_str(), pq, ts);
    if ct_eq(&expected, sig) {
        Ok(())
    } else {
        Err(unauthorized("clave de emparejamiento incorrecta"))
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
    method: Method,
    uri: Uri,
    Query(q): Query<PathQ>,
) -> ApiResult<Json<Vec<Entry>>> {
    check(&h, &method, &uri, &s)?;
    let dir = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    Ok(Json(list_dir(&dir).map_err(io)?))
}

async fn api_manifest(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    method: Method,
    uri: Uri,
    Query(q): Query<PathQ>,
) -> ApiResult<Json<Vec<ManifestEntry>>> {
    check(&h, &method, &uri, &s)?;
    let dir = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    let list = tokio::task::spawn_blocking(move || walk(&dir))
        .await
        .map_err(|e| io(std::io::Error::other(e)))?;
    Ok(Json(list))
}

async fn api_get_file(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    method: Method,
    uri: Uri,
    Query(q): Query<PathQ>,
) -> ApiResult<Vec<u8>> {
    check(&h, &method, &uri, &s)?;
    let p = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    tokio::fs::read(&p).await.map_err(io)
}

async fn api_put_file(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    method: Method,
    uri: Uri,
    Query(q): Query<PutQ>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    check(&h, &method, &uri, &s)?;
    let p = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    if let Some(parent) = p.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(io)?;
    }
    // Escritura atómica: primero a un temporal, luego renombrado.
    let tmp = tmp_path(&p);
    tokio::fs::write(&tmp, &body).await.map_err(io)?;
    if q.modified > 0 {
        set_mtime(&tmp, q.modified);
    }
    tokio::fs::rename(&tmp, &p).await.map_err(io)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn api_move(
    AState(s): AState<Arc<Shared>>,
    h: HeaderMap,
    method: Method,
    uri: Uri,
    Json(b): Json<MoveBody>,
) -> ApiResult<StatusCode> {
    check(&h, &method, &uri, &s)?;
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
    method: Method,
    uri: Uri,
    Query(q): Query<PathQ>,
) -> ApiResult<StatusCode> {
    check(&h, &method, &uri, &s)?;
    let p = safe_join(&root_of(&s), &q.path).map_err(bad)?;
    let meta = tokio::fs::metadata(&p).await.map_err(io)?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(&p).await.map_err(io)?;
    } else {
        tokio::fs::remove_file(&p).await.map_err(io)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize, Debug)]
struct InfoResp {
    id: String,
    name: String,
}

/// Identidad pública (sin datos sensibles) para conectar por IP.
async fn api_info(AState(s): AState<Arc<Shared>>) -> Json<InfoResp> {
    Json(InfoResp {
        id: s.id.clone(),
        name: s.settings.read().unwrap().device_name.clone(),
    })
}

fn router(state: Arc<Shared>) -> Router {
    Router::new()
        .route("/api/info", get(api_info))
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
    s.api_ok.store(true, Ordering::SeqCst);
    let _ = axum::serve(listener, router(s)).await;
}

// ---------------------------------------------------------------------------
// Descubrimiento en la LAN (beacons UDP por broadcast)
// ---------------------------------------------------------------------------

/// Direcciones de broadcast de cada interfaz IPv4 (en Windows con VPN o
/// adaptadores virtuales, 255.255.255.255 sale por la interfaz equivocada).
fn broadcast_targets() -> Vec<Ipv4Addr> {
    let mut v = vec![Ipv4Addr::BROADCAST];
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if let if_addrs::IfAddr::V4(a) = i.addr {
                if a.ip.is_loopback() {
                    continue;
                }
                if let Some(b) = a.broadcast {
                    if !v.contains(&b) {
                        v.push(b);
                    }
                }
            }
        }
    }
    v
}

/// IPs IPv4 de este equipo (para el diagnóstico).
fn local_ipv4() -> Vec<String> {
    let mut v: Vec<String> = if_addrs::get_if_addrs()
        .map(|ifs| {
            ifs.into_iter()
                .filter_map(|i| match i.addr {
                    if_addrs::IfAddr::V4(a) if !a.ip.is_loopback() => Some(a.ip.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v.dedup();
    v
}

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
    s.disc_ok.store(true, Ordering::SeqCst);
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
            for target in broadcast_targets() {
                let _ = sender.send_to(&beacon, (target, DISCOVERY_PORT)).await;
            }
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

/// Valida "IP" o "IP:puerto" (IPv4). Sin puerto usa el puerto por defecto.
fn parse_manual(s: &str) -> Result<(String, u16), String> {
    // Acepta también lo que se pega desde el navegador: "http://IP:puerto/api/info".
    let mut t = s.trim();
    for scheme in ["http://", "https://"] {
        if let Some(rest) = t.strip_prefix(scheme) {
            t = rest;
        }
    }
    let t = t.split('/').next().unwrap_or("").trim();
    let (ip, port) = match t.split_once(':') {
        Some((ip, p)) => (
            ip.trim(),
            p.trim()
                .parse::<u16>()
                .map_err(|_| "El puerto no es válido".to_string())?,
        ),
        None => (t, API_PORT),
    };
    ip.parse::<Ipv4Addr>()
        .map_err(|_| "Escribe una IP válida, por ejemplo 192.168.1.20".to_string())?;
    Ok((ip.to_string(), port))
}

/// Pide /api/info a una IP. Devuelve el motivo exacto si falla.
async fn probe_once(ip: &str, port: u16) -> Result<InfoResp, String> {
    let c = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(err)?;
    let url = format!("http://{ip}:{port}/api/info");
    let resp = c
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("no se pudo abrir {url} ({})", err_chain(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("respuesta HTTP {}", resp.status()));
    }
    resp.json::<InfoResp>()
        .await
        .map_err(|e| format!("respuesta no válida ({e})"))
}

/// Texto completo de un error de red (incluye la causa interna).
fn err_chain(e: &dyn std::error::Error) -> String {
    let mut parts = vec![e.to_string()];
    let mut src = e.source();
    while let Some(s) = src {
        parts.push(s.to_string());
        src = s.source();
    }
    parts.join(" → ")
}

/// Reintenta 3 veces: la primera conexión por Wi‑Fi a veces tarda en despertar.
async fn probe_retry(ip: &str, port: u16) -> Result<InfoResp, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        match probe_once(ip, port).await {
            Ok(info) => return Ok(info),
            Err(e) => last = e,
        }
        tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
    }
    Err(last)
}

async fn probe(ip: &str, port: u16) -> Option<InfoResp> {
    probe_once(ip, port).await.ok()
}

/// Sondea cada IP manual cada 5 s y la mantiene en la lista mientras responda.
async fn run_manual_probe(s: Arc<Shared>) {
    loop {
        let list = s.settings.read().unwrap().manual_peers.clone();
        for addr in list {
            let Ok((ip, port)) = parse_manual(&addr) else {
                continue;
            };
            if let Some(info) = probe(&ip, port).await {
                if info.id == s.id {
                    continue;
                }
                let peer = Peer {
                    id: info.id.clone(),
                    name: info.name,
                    ip,
                    port,
                    seen: now(),
                };
                s.peers.write().unwrap().insert(info.id, peer);
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn persist(s: &Shared) -> Result<(), String> {
    let st = s.settings.read().unwrap().clone();
    let json = serde_json::to_string_pretty(&st).map_err(err)?;
    std::fs::write(&s.config_path, json).map_err(err)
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

/// URL con parámetros codificados. La firma se calcula sobre esta misma cadena.
fn signed_url(base: &str, path: &str, params: &[(&str, &str)]) -> Result<reqwest::Url, String> {
    let mut u = reqwest::Url::parse(&format!("{base}{path}")).map_err(err)?;
    if !params.is_empty() {
        u.query_pairs_mut().extend_pairs(params.iter().copied());
    }
    Ok(u)
}

fn path_q(u: &reqwest::Url) -> String {
    match u.query() {
        Some(q) => format!("{}?{}", u.path(), q),
        None => u.path().to_string(),
    }
}

fn auth(rb: reqwest::RequestBuilder, method: &str, u: &reqwest::Url, token: &str) -> reqwest::RequestBuilder {
    let ts = now();
    rb.header(TS_HEADER, ts.to_string())
        .header(SIG_HEADER, sign(token, method, &path_q(u), ts))
}

async fn remote_list_dir(r: &Remote, path: &str) -> Result<Vec<Entry>, String> {
    let u = signed_url(&r.base, "/api/list", &[("path", path)])?;
    let resp = auth(client().get(u.clone()), "GET", &u, &r.token)
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?.json().await.map_err(err)
}

async fn remote_manifest(r: &Remote, path: &str) -> Result<Vec<ManifestEntry>, String> {
    let u = signed_url(&r.base, "/api/manifest", &[("path", path)])?;
    let resp = auth(client().get(u.clone()), "GET", &u, &r.token)
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?.json().await.map_err(err)
}

async fn pull(r: &Remote, remote_rel: &str, local: &Path, modified: u64) -> Result<(), String> {
    let u = signed_url(&r.base, "/api/file", &[("path", remote_rel)])?;
    let resp = auth(client().get(u.clone()), "GET", &u, &r.token)
        .send()
        .await
        .map_err(err)?;
    let bytes = ok(resp).await?.bytes().await.map_err(err)?;
    if let Some(parent) = local.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(err)?;
    }
    let tmp = tmp_path(local);
    tokio::fs::write(&tmp, &bytes).await.map_err(err)?;
    if modified > 0 {
        set_mtime(&tmp, modified);
    }
    tokio::fs::rename(&tmp, local).await.map_err(err)?;
    Ok(())
}

async fn push(r: &Remote, local: &Path, remote_rel: &str) -> Result<(), String> {
    let data = tokio::fs::read(local).await.map_err(err)?;
    let meta = tokio::fs::metadata(local).await.map_err(err)?;
    let modified = mtime_secs(&meta).to_string();
    let u = signed_url(
        &r.base,
        "/api/file",
        &[("path", remote_rel), ("modified", modified.as_str())],
    )?;
    let resp = auth(client().put(u.clone()), "PUT", &u, &r.token)
        .body(data)
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?;
    Ok(())
}

async fn remote_delete(r: &Remote, remote_rel: &str) -> Result<(), String> {
    let u = signed_url(&r.base, "/api/file", &[("path", remote_rel)])?;
    let resp = auth(client().delete(u.clone()), "DELETE", &u, &r.token)
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?;
    Ok(())
}

async fn remote_move(r: &Remote, from: &str, to: &str) -> Result<(), String> {
    let u = signed_url(&r.base, "/api/move", &[])?;
    let resp = auth(client().post(u.clone()), "POST", &u, &r.token)
        .json(&serde_json::json!({ "from": from, "to": to }))
        .send()
        .await
        .map_err(err)?;
    ok(resp).await?;
    Ok(())
}

/// Reintenta una subida hasta 3 veces (las redes Wi‑Fi fallan a veces).
async fn push_retry(r: &Remote, local: &Path, remote_rel: &str) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        match push(r, local, remote_rel).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = e;
                tokio::time::sleep(Duration::from_millis(700 * (attempt + 1))).await;
            }
        }
    }
    Err(last)
}

async fn pull_retry(r: &Remote, remote_rel: &str, local: &Path, modified: u64) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        match pull(r, remote_rel, local, modified).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = e;
                tokio::time::sleep(Duration::from_millis(700 * (attempt + 1))).await;
            }
        }
    }
    Err(last)
}

// ---------------------------------------------------------------------------
// Sincronización de carpetas
// ---------------------------------------------------------------------------

fn save_sync_state(s: &Shared) -> Result<(), String> {
    let st = s.sync_state.read().unwrap().clone();
    let json = serde_json::to_string(&st).map_err(err)?;
    std::fs::write(&s.state_path, json).map_err(err)
}

fn load_sync_state(path: &Path) -> SyncState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

async fn sync_pair_inner(s: &Shared, idx: usize, pair: &SyncPair) -> Result<SyncReport, String> {
    let r = remote_for(s, &pair.peer_id)?;
    let remote_files = remote_manifest(&r, &pair.remote).await?;

    let local_dir = PathBuf::from(&pair.local);
    tokio::fs::create_dir_all(&local_dir).await.map_err(err)?;
    let ld = local_dir.clone();
    let local_files = tokio::task::spawn_blocking(move || walk(&ld))
        .await
        .map_err(err)?;

    let key = pair_key(pair);
    let prev: HashMap<String, u64> = s
        .sync_state
        .read()
        .unwrap()
        .pairs
        .get(&key)
        .cloned()
        .unwrap_or_default();
    let lmap: HashMap<String, u64> = local_files.iter().map(|e| (e.path.clone(), e.modified)).collect();
    let rmap: HashMap<String, u64> = remote_files.iter().map(|e| (e.path.clone(), e.modified)).collect();

    // Unión de todas las rutas conocidas (incluidas las que solo estaban en el estado previo).
    let mut all: BTreeSet<String> = BTreeSet::new();
    all.extend(lmap.keys().cloned());
    all.extend(rmap.keys().cloned());
    all.extend(prev.keys().cloned());

    let plan: Vec<(String, Action)> = all
        .into_iter()
        .map(|p| {
            let a = decide(lmap.get(&p).copied(), rmap.get(&p).copied(), prev.get(&p).copied());
            (p, a)
        })
        .collect();

    // Red de seguridad: si de golpe se quieren borrar muchos archivos, no se borra nada.
    let deletes = plan
        .iter()
        .filter(|(_, a)| matches!(a, Action::DeleteLocal | Action::DeleteRemote))
        .count();
    let guarded = deletes >= DELETE_GUARD_MIN && deletes * 2 > prev.len();

    let total = plan.len();
    let mut report = SyncReport {
        guarded,
        ..Default::default()
    };
    if guarded {
        report.errors.push(format!(
            "{deletes} borrados a la vez: no se han aplicado. Revísalos a mano y vuelve a sincronizar."
        ));
    }
    let mut new_state: HashMap<String, u64> = HashMap::new();
    let stamp = now();

    for (i, (path, action)) in plan.into_iter().enumerate() {
        let rpath = join_rel(&pair.remote, &path);
        let lpath = local_dir.join(&path);
        let l = lmap.get(&path).copied();
        let rm = rmap.get(&path).copied();
        let prev_m = prev.get(&path).copied();

        let outcome: Result<Option<u64>, String> = match action {
            Action::Nothing => {
                report.unchanged += 1;
                Ok(l)
            }
            Action::Push => match push_retry(&r, &lpath, &rpath).await {
                Ok(()) => {
                    report.uploaded += 1;
                    Ok(l)
                }
                Err(e) => Err(e),
            },
            Action::Pull => {
                let m = rm.unwrap_or(0);
                match pull_retry(&r, &rpath, &lpath, m).await {
                    Ok(()) => {
                        report.downloaded += 1;
                        Ok(Some(m))
                    }
                    Err(e) => Err(e),
                }
            }
            Action::DeleteLocal => {
                if guarded {
                    Ok(prev_m)
                } else {
                    match tokio::fs::remove_file(&lpath).await {
                        Ok(()) => {
                            report.deleted += 1;
                            Ok(None)
                        }
                        Err(e) => Err(err(e)),
                    }
                }
            }
            Action::DeleteRemote => {
                if guarded {
                    Ok(prev_m)
                } else {
                    match remote_delete(&r, &rpath).await {
                        Ok(()) => {
                            report.deleted += 1;
                            Ok(None)
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            Action::Conflict { local_wins } => {
                // Nunca se pierde nada: el perdedor queda como copia de conflicto.
                let loser = conflict_rel(&path, stamp);
                report.conflicts += 1;
                if local_wins {
                    // El remoto pasa a ser la copia de conflicto; el local sobreescribe.
                    let res = match remote_move(&r, &rpath, &join_rel(&pair.remote, &loser)).await {
                        Ok(()) => push_retry(&r, &lpath, &rpath).await,
                        Err(e) => Err(e),
                    };
                    res.map(|_| l)
                } else {
                    // El local pasa a ser la copia de conflicto; el remoto sobreescribe.
                    let m = rm.unwrap_or(0);
                    let res = match tokio::fs::rename(&lpath, local_dir.join(&loser)).await {
                        Ok(()) => pull_retry(&r, &rpath, &lpath, m).await,
                        Err(e) => Err(err(e)),
                    };
                    res.map(|_| Some(m))
                }
            }
        };

        let keep = match outcome {
            Ok(v) => v,
            Err(e) => {
                report.errors.push(format!("{path}: {e}"));
                prev_m
            }
        };
        if let Some(m) = keep {
            new_state.insert(path.clone(), m);
        }

        let _ = s.app.emit(
            "sync-progress",
            serde_json::json!({ "pair": idx, "done": i + 1, "total": total, "file": path }),
        );
    }

    s.sync_state.write().unwrap().pairs.insert(key, new_state);
    let _ = save_sync_state(s);
    Ok(report)
}

async fn auto_sync(s: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(SYNC_INTERVAL_SECS)).await;
        let _guard = s.sync_lock.lock().await;
        let pairs = s.settings.read().unwrap().pairs.clone();
        for (i, p) in pairs.iter().enumerate() {
            if !p.enabled {
                continue;
            }
            let _ = sync_pair_inner(&s, i, p).await;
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
    if settings.token.trim().len() < MIN_TOKEN_LEN {
        return Err(format!(
            "La clave de emparejamiento debe tener al menos {MIN_TOKEN_LEN} caracteres"
        ));
    }
    if settings.device_name.trim().is_empty() {
        return Err("Pon un nombre para este dispositivo".into());
    }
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

/// Conecta con otro dispositivo escribiendo su IP (sin depender del broadcast).
#[tauri::command]
async fn add_manual_peer(state: State<'_, Arc<Shared>>, addr: String) -> Result<Peer, String> {
    let (ip, port) = parse_manual(&addr)?;
    let info = probe_retry(&ip, port).await.map_err(|why| {
        format!(
            "No se pudo conectar con {ip}:{port}: {why}. Comprueba que ELink está abierto en ese equipo."
        )
    })?;
    if info.id == state.id {
        return Err("Esa IP es este mismo dispositivo".into());
    }
    let key = format!("{ip}:{port}");
    {
        let mut st = state.settings.write().unwrap();
        if !st.manual_peers.contains(&key) {
            st.manual_peers.push(key);
        }
    }
    persist(&state)?;
    let peer = Peer {
        id: info.id.clone(),
        name: info.name,
        ip,
        port,
        seen: now(),
    };
    state
        .peers
        .write()
        .unwrap()
        .insert(info.id, peer.clone());
    Ok(peer)
}

#[tauri::command]
fn remove_manual_peer(state: State<'_, Arc<Shared>>, addr: String) -> Result<(), String> {
    let (ip, port) = parse_manual(&addr)?;
    {
        let mut st = state.settings.write().unwrap();
        st.manual_peers
            .retain(|a| parse_manual(a).map_or(true, |(i, p)| !(i == ip && p == port)));
    }
    state
        .peers
        .write()
        .unwrap()
        .retain(|_, p| !(p.ip == ip && p.port == port));
    persist(&state)
}

#[derive(Serialize)]
pub struct Diagnostics {
    device_id: String,
    device_name: String,
    local_ips: Vec<String>,
    api_port: u16,
    api_listening: bool,
    discovery_port: u16,
    discovery_listening: bool,
    peers_seen: usize,
}

/// Estado de red para que el usuario (o yo) vea qué falla.
#[tauri::command]
fn diagnostics(state: State<'_, Arc<Shared>>) -> Diagnostics {
    Diagnostics {
        device_id: state.id.clone(),
        device_name: state.settings.read().unwrap().device_name.clone(),
        local_ips: local_ipv4(),
        api_port: API_PORT,
        api_listening: state.api_ok.load(Ordering::SeqCst),
        discovery_port: DISCOVERY_PORT,
        discovery_listening: state.disc_ok.load(Ordering::SeqCst),
        peers_seen: list_peers_inner(&state).len(),
    }
}

fn list_peers_inner(state: &Shared) -> Vec<Peer> {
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
fn list_peers(state: State<'_, Arc<Shared>>) -> Vec<Peer> {
    let n = now();
    let mut v: Vec<Peer> = state
        .peers
        .read()
        .unwrap()
        .values()
        .filter(|p| n.saturating_sub(p.seen) <= PEER_TIMEOUT_SECS)
        .cloned()
        .collect();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    v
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
    push_retry(&r, &local, &remote_path).await?;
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
    pull_retry(&r, &remote_path, Path::new(&local_path), 0).await?;
    if delete_source {
        remote_delete(&r, &remote_path).await?;
    }
    Ok(())
}

#[tauri::command]
async fn remote_move_path(
    state: State<'_, Arc<Shared>>,
    peer_id: String,
    from: String,
    to: String,
) -> Result<(), String> {
    let r = remote_for(&state, &peer_id)?;
    remote_move(&r, &from, &to).await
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
    sync_pair_inner(&state, index, &pair).await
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
fn local_network_status(app: tauri::AppHandle) -> Result<bool, String> {
    tauri_plugin_elink::local_network_status(&app)
}

#[tauri::command]
fn request_local_network(app: tauri::AppHandle) -> Result<bool, String> {
    tauri_plugin_elink::request_local_network(&app)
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

/// Android: consulta la última release pública de GitHub y compara versiones.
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
            assets
                .iter()
                .find(|a| a["name"].as_str().map_or(false, |n| n.ends_with("-android.apk")))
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
            let state_path = dir.join("sync-state.json");

            let mut settings: Settings = std::fs::read_to_string(&config_path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            if settings.token.len() < MIN_TOKEN_LEN {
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
                sync_state: RwLock::new(load_sync_state(&state_path)),
                state_path,
                peers: RwLock::new(HashMap::new()),
                sync_lock: tokio::sync::Mutex::new(()),
                app: app.handle().clone(),
                api_ok: AtomicBool::new(false),
                disc_ok: AtomicBool::new(false),
            });

            app.manage(shared.clone());
            tauri::async_runtime::spawn(run_discovery(shared.clone()));
            tauri::async_runtime::spawn(run_server(shared.clone()));
            tauri::async_runtime::spawn(run_manual_probe(shared.clone()));
            tauri::async_runtime::spawn(auto_sync(shared));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            list_peers,
            add_manual_peer,
            remove_manual_peer,
            diagnostics,
            remote_list,
            upload_file,
            download_file,
            remote_move_path,
            remote_delete_path,
            local_list,
            local_delete,
            sync_now,
            choose_folder,
            app_version,
            default_local_dir,
            storage_access_status,
            request_storage_access,
            local_network_status,
            request_local_network,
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
        std::fs::write(dir.join("top.txt.elink-tmp"), b"x").unwrap();
        let mut paths: Vec<String> = walk(&dir).into_iter().map(|e| e.path).collect();
        paths.sort();
        assert_eq!(paths, vec!["a/b/c.txt".to_string(), "top.txt".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_depends_on_all_fields() {
        let a = sign("clave-secreta-123456", "GET", "/api/list?path=Fotos", 1000);
        assert_eq!(a, sign("clave-secreta-123456", "GET", "/api/list?path=Fotos", 1000));
        assert_ne!(a, sign("otra-clave-1234567890", "GET", "/api/list?path=Fotos", 1000));
        assert_ne!(a, sign("clave-secreta-123456", "PUT", "/api/list?path=Fotos", 1000));
        assert_ne!(a, sign("clave-secreta-123456", "GET", "/api/list?path=Otra", 1000));
        assert_ne!(a, sign("clave-secreta-123456", "GET", "/api/list?path=Fotos", 1001));
    }

    #[test]
    fn ct_eq_works() {
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "abcd"));
    }

    #[test]
    fn decide_new_and_unchanged() {
        assert_eq!(decide(Some(10), Some(10), None), Action::Nothing);
        assert_eq!(decide(Some(10), None, None), Action::Push);
        assert_eq!(decide(None, Some(10), None), Action::Pull);
        assert_eq!(decide(None, None, Some(10)), Action::Nothing);
    }

    #[test]
    fn decide_propagates_deletes_only_when_unchanged() {
        // Local sin cambios desde el último sync y el remoto lo borró → borrar local.
        assert_eq!(decide(Some(50), None, Some(50)), Action::DeleteLocal);
        // Local modificado y remoto borrado → conservar y subir.
        assert_eq!(decide(Some(200), None, Some(50)), Action::Push);
        assert_eq!(decide(None, Some(50), Some(50)), Action::DeleteRemote);
        assert_eq!(decide(None, Some(200), Some(50)), Action::Pull);
    }

    #[test]
    fn decide_newer_wins_and_conflicts() {
        assert_eq!(decide(Some(200), Some(100), Some(100)), Action::Push);
        assert_eq!(decide(Some(100), Some(200), Some(100)), Action::Pull);
        assert_eq!(
            decide(Some(300), Some(200), Some(100)),
            Action::Conflict { local_wins: true }
        );
        assert_eq!(
            decide(Some(200), Some(300), Some(100)),
            Action::Conflict { local_wins: false }
        );
        // Primera vez con ambos lados distintos: gana el más reciente sin conflicto.
        assert_eq!(decide(Some(300), Some(100), None), Action::Push);
    }

    #[test]
    fn conflict_names_keep_extension() {
        assert_eq!(conflict_rel("foto.jpg", 42), "foto (conflicto 42).jpg");
        assert_eq!(conflict_rel("Fotos/2026/a.b.png", 7), "Fotos/2026/a.b (conflicto 7).png");
        assert_eq!(conflict_rel("LEEME", 1), "LEEME (conflicto 1)");
    }
}

#[cfg(test)]
mod net_tests {
    use super::*;

    #[test]
    fn parse_accepts_ip_ip_port_and_pasted_urls() {
        assert_eq!(parse_manual("192.168.1.20").unwrap(), ("192.168.1.20".into(), API_PORT));
        assert_eq!(parse_manual(" 192.168.1.20:47821 ").unwrap(), ("192.168.1.20".into(), 47821));
        assert_eq!(
            parse_manual("http://192.168.1.20:47821/api/info").unwrap(),
            ("192.168.1.20".into(), 47821)
        );
        assert_eq!(parse_manual("https://10.0.0.5/").unwrap(), ("10.0.0.5".into(), API_PORT));
        assert!(parse_manual("pc-de-casa").is_err());
        assert!(parse_manual("192.168.1.20:99999").is_err());
    }

    #[tokio::test]
    async fn probe_reads_identity_from_a_real_server() {
        async fn info() -> Json<InfoResp> {
            Json(InfoResp { id: "abc".into(), name: "PC de prueba".into() })
        }
        let app = Router::new().route("/api/info", get(info));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let got = probe_retry("127.0.0.1", port).await.unwrap();
        assert_eq!(got.id, "abc");
        assert_eq!(got.name, "PC de prueba");
    }

    #[tokio::test]
    async fn probe_reports_a_clear_error_when_nothing_listens() {
        // Puerto libre: nadie escucha, debe devolver un motivo legible.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let e = probe_once("127.0.0.1", port).await.unwrap_err();
        assert!(e.contains("127.0.0.1"), "{e}");
    }
}
