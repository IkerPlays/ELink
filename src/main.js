const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

const state = {
  settings: null,
  peers: [],
  peersKey: "",
  peerId: "",
  local: { path: "" },
  remote: { path: "" },
  sel: null, // { side: "local" | "remote", name, path, isDir }
  pairLocal: "",
  shareRootPending: null,
  storageOk: true,
  isMobile: /android|iphone|ipad/i.test(navigator.userAgent),
};

// ---------- utilidades ----------

function el(tag, text, cls) {
  const n = document.createElement(tag);
  if (text !== undefined && text !== null) n.textContent = text;
  if (cls) n.className = cls;
  return n;
}

let toastTimer = null;
function toast(msg, kind = "") {
  const t = $("toast");
  t.textContent = msg;
  t.className = "toast " + kind;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 3800);
}

function errText(e) {
  return typeof e === "string" ? e : (e && e.message) || String(e);
}

/** Llama a un comando y muestra el resultado. Devuelve undefined si falla. */
async function call(cmd, args, okMsg) {
  try {
    const r = await invoke(cmd, args);
    if (okMsg) toast(okMsg, "ok");
    return r;
  } catch (e) {
    const msg = errText(e);
    if (!/cancel/i.test(msg)) toast(msg, "err");
    return undefined;
  }
}

function fmtSize(n) {
  if (n < 1024) return n + " B";
  if (n < 1048576) return (n / 1024).toFixed(1) + " KB";
  if (n < 1073741824) return (n / 1048576).toFixed(1) + " MB";
  return (n / 1073741824).toFixed(2) + " GB";
}

function fmtDate(s) {
  if (!s) return "";
  const d = new Date(s * 1000);
  return d.toLocaleDateString() + " " + d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function joinRel(a, b) {
  return a ? `${a}/${b}` : b;
}

function joinLocal(dir, name) {
  const sep = dir.includes("\\") ? "\\" : "/";
  return dir.replace(/[\\/]+$/, "") + sep + name;
}

function parentLocal(p) {
  const m = p.match(/^(.*)[\\/][^\\/]*$/);
  if (!m) return p;
  if (m[1] === "") return "/";
  return m[1];
}

function parentRel(p) {
  const i = p.lastIndexOf("/");
  return i < 0 ? "" : p.slice(0, i);
}

function baseName(p) {
  return p.split(/[\\/]/).pop();
}

function peerName(id) {
  const p = state.peers.find((x) => x.id === id);
  return p ? p.name : "sin conexión";
}

// ---------- modales ----------

function confirmBox(title, body, okText = "Aceptar", danger = false) {
  return new Promise((resolve) => {
    $("modalTitle").textContent = title;
    $("modalBody").textContent = body;
    const ok = $("modalOk");
    ok.textContent = okText;
    ok.className = danger ? "danger" : "";
    $("modal").hidden = false;
    const done = (v) => {
      $("modal").hidden = true;
      ok.onclick = null;
      $("modalCancel").onclick = null;
      resolve(v);
    };
    ok.onclick = () => done(true);
    $("modalCancel").onclick = () => done(false);
  });
}

// ---------- tutorial ----------

const STEPS = [
  {
    icon: "📶",
    title: "Misma red, dos dispositivos",
    text: "Instala ELink en tu PC y en tu Android, y conéctalos al mismo Wi‑Fi. Se encuentran solos.",
  },
  {
    icon: "🔑",
    title: "Misma clave",
    text: "En Ajustes → Clave de emparejamiento pon la misma clave en los dos. Puedes copiarla con el botón Copiar.",
  },
  {
    icon: "📁",
    title: "Elige carpetas con el selector",
    text: "En Android se abre el selector de carpetas del sistema. Para sincronizar hace falta el acceso a todos los archivos: el aviso de Inicio te lleva a ese permiso.",
  },
  {
    icon: "↔️",
    title: "Copia y mueve archivos",
    text: "En Archivos ves tu carpeta y la del otro dispositivo. Selecciona un archivo y pulsa Enviar o Traer. Activa Mover si quieres que el original se borre.",
  },
  {
    icon: "🔄",
    title: "Sincronización automática",
    text: "En Sync añade pares de carpetas. Se sincronizan solas cada 30 s mientras ambos estén encendidos. Gana el archivo más reciente.",
  },
];

let stepIndex = 0;

function renderStep() {
  const s = STEPS[stepIndex];
  $("stepIcon").textContent = s.icon;
  $("stepTitle").textContent = s.title;
  $("stepText").textContent = s.text;
  const dots = $("stepDots");
  dots.innerHTML = "";
  STEPS.forEach((_, i) => dots.appendChild(el("i", "", i === stepIndex ? "on" : "")));
  $("tutPrev").style.visibility = stepIndex === 0 ? "hidden" : "visible";
  $("tutNext").textContent = stepIndex === STEPS.length - 1 ? "Empezar" : "Siguiente";
}

function openTutorial() {
  stepIndex = 0;
  renderStep();
  $("tutorial").hidden = false;
}

function closeTutorial() {
  $("tutorial").hidden = true;
  localStorage.setItem("elink.tutorialDone", "1");
}

$("tutNext").onclick = () => {
  if (stepIndex === STEPS.length - 1) return closeTutorial();
  stepIndex++;
  renderStep();
};
$("tutPrev").onclick = () => {
  if (stepIndex > 0) stepIndex--;
  renderStep();
};
$("tutSkip").onclick = closeTutorial;
$("openHelp").onclick = openTutorial;
$("openHelp2").onclick = openTutorial;

// ---------- pestañas ----------

function showTab(name) {
  document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("active", t.dataset.tab === name));
  document.querySelectorAll(".tabbtn").forEach((b) => b.classList.toggle("active", b.dataset.go === name));
  window.scrollTo({ top: 0 });
}

document.querySelectorAll(".tabbtn").forEach((b) => (b.onclick = () => showTab(b.dataset.go)));

// ---------- ajustes ----------

async function loadSettings() {
  state.settings = await call("get_settings");
  if (!state.settings) return;
  $("deviceName").value = state.settings.device_name;
  $("token").value = state.settings.token;
  $("shareShow").textContent = state.settings.share_root || "—";
  state.shareRootPending = null;
  renderPairs();
}

$("saveSettings").onclick = async () => {
  if (!state.settings) return;
  const s = {
    ...state.settings,
    device_name: $("deviceName").value.trim() || state.settings.device_name,
    token: $("token").value.trim() || state.settings.token,
    share_root: state.shareRootPending || state.settings.share_root,
  };
  const ok = await call("save_settings", { settings: s }, "Ajustes guardados");
  if (ok !== undefined) {
    state.settings = s;
    state.shareRootPending = null;
    $("shareShow").textContent = s.share_root;
    if (!state.local.path) loadLocalDefault();
  }
};

$("copyToken").onclick = async () => {
  try {
    await navigator.clipboard.writeText($("token").value);
    toast("Clave copiada", "ok");
  } catch {
    $("token").select();
    toast("Copia la clave manualmente", "err");
  }
};

$("sharePick").onclick = async () => {
  const p = await call("choose_folder");
  if (p) {
    state.shareRootPending = p;
    $("shareShow").textContent = p + "  (pulsa Guardar)";
  }
};

async function checkStorage() {
  // Si la consulta falla en Android, se asume que falta el permiso (antes se ocultaba el aviso).
  const ok = await invoke("storage_access_status").catch(() => null);
  state.storageOk = !state.isMobile || ok === true;
  $("storageBanner").hidden = state.storageOk;
}

$("grantStorage").onclick = async () => {
  const go = await confirmBox(
    "Permitir acceso a archivos",
    "Se abrirán los ajustes de Android. Busca ELink, entra en «Permitir gestión de todos los archivos» y actívalo. Después vuelve a ELink.",
    "Abrir ajustes"
  );
  if (!go) return;
  const ok = await call("request_storage_access");
  if (ok !== undefined) toast("Activa el permiso y vuelve a ELink");
};

// Android 17+: la red local está bloqueada hasta que el usuario concede el permiso.
async function ensureLocalNetwork() {
  if (!state.isMobile) return;
  const granted = await invoke("local_network_status").catch(() => true);
  if (granted) return;
  const r = await invoke("request_local_network").catch((e) => {
    toast(errText(e), "err");
    return false;
  });
  if (r === true) toast("Red local permitida", "ok");
  else if (r === false) toast("Sin permiso de red local no se puede conectar con el PC. Pulsa «Permitir red local».", "err");
}

// ---------- conexión por IP y diagnóstico ----------

function renderManual() {
  const ul = $("manualList");
  ul.innerHTML = "";
  const list = (state.settings && state.settings.manual_peers) || [];
  if (!list.length) {
    ul.appendChild(el("li", "No hay dispositivos añadidos por IP.", "muted"));
    return;
  }
  list.forEach((addr) => {
    const li = el("li", "", "pair");
    const info = el("div", "", "info");
    info.append(el("strong", addr));
    const rm = el("button", "Quitar", "small ghost");
    rm.onclick = async () => {
      const ok = await call("remove_manual_peer", { addr });
      if (ok === undefined) return;
      state.settings.manual_peers = state.settings.manual_peers.filter((a) => a !== addr);
      renderManual();
      refreshPeers();
    };
    const acts = el("div", "", "acts");
    acts.append(rm);
    li.append(info, acts);
    ul.appendChild(li);
  });
}

$("addManual").onclick = async () => {
  const v = $("manualIp").value.trim();
  if (!v) return toast("Escribe una IP", "err");
  const p = await call("add_manual_peer", { addr: v });
  if (!p) return;
  $("manualIp").value = "";
  toast(`Conectado con ${p.name}`, "ok");
  state.settings = (await call("get_settings")) || state.settings;
  renderManual();
  refreshPeers();
};

$("allowLocal").onclick = ensureLocalNetwork;

$("manualIp").addEventListener("keydown", (e) => {
  if (e.key === "Enter") $("addManual").click();
});

$("diagBtn").onclick = async () => {
  const d = await call("diagnostics");
  if (!d) return;
  const out = $("diagOut");
  out.hidden = false;
  out.textContent = [
    `Nombre: ${d.device_name}`,
    `ID: ${d.device_id}`,
    `IPs de este equipo: ${d.local_ips.join(", ") || "ninguna (¿sin Wi‑Fi?)"}`,
    `Servidor de archivos (TCP ${d.api_port}): ${d.api_listening ? "OK" : "NO ESCUCHA: otra app usa el puerto o el firewall lo bloquea"}`,
    `Descubrimiento (UDP ${d.discovery_port}): ${d.discovery_listening ? "OK" : "NO ESCUCHA: el firewall lo bloquea o el puerto está ocupado"}`,
    `Dispositivos vistos ahora: ${d.peers_seen}`,
  ].join("\n");
};

window.addEventListener("focus", checkStorage);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) checkStorage();
});

// ---------- actualizaciones ----------

$("checkUpdate").onclick = async () => {
  const v = await call("check_update");
  if (v === undefined) return;
  if (v) {
    $("updateBtn").hidden = false;
    $("updateBtn").textContent = `Instalar v${v}`;
    toast(`Nueva versión disponible: v${v}`, "ok");
  } else {
    $("updateBtn").hidden = true;
    toast("Estás al día", "ok");
  }
};

// Comprobación silenciosa al arrancar: avisa con un banner si hay versión nueva.
async function silentUpdateCheck() {
  const v = await invoke("check_update").catch(() => null);
  if (!v) return;
  $("updateBannerText").textContent = `Hay una nueva versión: v${v}`;
  $("updateBanner").hidden = false;
}

$("updateBannerBtn").onclick = () => {
  showTab("settings");
  $("checkUpdate").click();
};

$("toggleToken").onclick = () => {
  const input = $("token");
  const show = input.type === "password";
  input.type = show ? "text" : "password";
  $("toggleToken").textContent = show ? "Ocultar" : "Mostrar";
};

$("updateBtn").onclick = async () => {
  const ok = await confirmBox(
    "Actualizar ELink",
    state.isMobile
      ? "Se descargará el APK nuevo y se abrirá el instalador de Android."
      : "Se descargará e instalará la nueva versión. Luego reinicia ELink.",
    "Actualizar"
  );
  if (!ok) return;
  const v = await call("install_update");
  if (v !== undefined) toast(state.isMobile ? "Instalador abierto" : `Actualizada a v${v}. Reinicia ELink.`, "ok");
};

// ---------- dispositivos ----------

function peersKeyOf(list) {
  return JSON.stringify(list.map((p) => [p.id, p.name, p.ip]).sort());
}

async function refreshPeers() {
  const list = (await invoke("list_peers").catch(() => [])) || [];
  const key = peersKeyOf(list);
  state.peers = list;
  $("connInfo").textContent = list.length
    ? `${list.length} dispositivo${list.length > 1 ? "s" : ""} cerca`
    : "Buscando dispositivos…";
  $("statPeers").textContent = list.length;
  if (key === state.peersKey) return; // sin cambios: no tocar el DOM
  state.peersKey = key;
  renderPeers();
  renderPeerSelects();
  renderPairs(); // los nombres de los pares dependen de los dispositivos conectados
}

function renderPeers() {
  const ul = $("peers");
  ul.innerHTML = "";
  if (!state.peers.length) {
    ul.appendChild(el("li", "Ningún dispositivo ELink visible. Abre ELink en el otro equipo con la misma Wi‑Fi y clave.", "muted"));
    return;
  }
  for (const p of state.peers) {
    const li = el("li");
    const info = el("div", "", "info");
    const name = el("strong");
    name.append(el("span", "", "dot"), document.createTextNode(p.name));
    info.append(name, el("small", p.ip));
    const acts = el("div", "", "acts");
    const b = el("button", "Archivos", "small");
    b.onclick = () => {
      state.peerId = p.id;
      $("peerSelect").value = p.id;
      showTab("files");
      browseRemote("");
    };
    acts.appendChild(b);
    li.append(info, acts);
    ul.appendChild(li);
  }
}

function fillSelect(sel, keepValue) {
  const prev = keepValue || sel.value;
  sel.innerHTML = "";
  if (!state.peers.length) {
    sel.appendChild(el("option", "— ninguno —"));
    sel.value = "";
    return;
  }
  for (const p of state.peers) {
    const o = el("option", p.name);
    o.value = p.id;
    sel.appendChild(o);
  }
  sel.value = state.peers.some((p) => p.id === prev) ? prev : state.peers[0].id;
}

function renderPeerSelects() {
  fillSelect($("peerSelect"), state.peerId);
  fillSelect($("pairPeer"));
  const cur = $("peerSelect").value;
  if (cur !== state.peerId) {
    state.peerId = cur;
    browseRemote("");
  }
  if (!state.peerId && state.peers.length) {
    state.peerId = state.peers[0].id;
    $("peerSelect").value = state.peerId;
    browseRemote("");
  }
}

$("peerSelect").onchange = () => {
  state.peerId = $("peerSelect").value;
  state.sel = null;
  updateActions();
  browseRemote("");
};

// ---------- explorador local ----------

async function loadLocalDefault() {
  const dir = await call("default_local_dir");
  if (dir) browseLocal(dir);
}

async function browseLocal(path) {
  const list = await call("local_list", { path });
  if (!list) return;
  state.local.path = path;
  state.sel = state.sel && state.sel.side === "local" ? null : state.sel;
  $("localCrumb").textContent = path;
  renderList($("localList"), list, "local");
  updateActions();
}

$("localUp").onclick = () => {
  if (state.local.path) browseLocal(parentLocal(state.local.path));
};

$("localPick").onclick = async () => {
  const p = await call("choose_folder");
  if (p) browseLocal(p);
};

// ---------- explorador remoto ----------

async function browseRemote(path) {
  if (!state.peerId) {
    $("remoteList").innerHTML = "";
    $("remoteList").appendChild(el("li", "Elige un dispositivo arriba.", "empty"));
    $("remoteCrumb").textContent = "—";
    return;
  }
  const list = await call("remote_list", { peerId: state.peerId, path });
  if (!list) {
    $("remoteList").innerHTML = "";
    $("remoteList").appendChild(el("li", "No se puede leer ese dispositivo ahora.", "empty"));
    return;
  }
  state.remote.path = path;
  state.sel = state.sel && state.sel.side === "remote" ? null : state.sel;
  $("remoteCrumb").textContent = "/" + path;
  $("remoteTitle").textContent = peerName(state.peerId);
  renderList($("remoteList"), list, "remote");
  updateActions();
}

$("remoteUp").onclick = () => browseRemote(parentRel(state.remote.path));
$("remoteRefresh").onclick = () => browseRemote(state.remote.path);

// ---------- listas y selección ----------

function renderList(ul, list, side) {
  ul.innerHTML = "";
  if (!list.length) {
    ul.appendChild(el("li", "Carpeta vacía", "empty"));
    return;
  }
  for (const e of list) {
    const li = el("li");
    const isSel = state.sel && state.sel.side === side && state.sel.name === e.name;
    if (isSel) li.classList.add("sel");
    const name = el("span", (e.is_dir ? "📁 " : "📄 ") + e.name, "name");
    const meta = el("span", e.is_dir ? fmtDate(e.modified) : `${fmtSize(e.size)} · ${fmtDate(e.modified)}`, "meta");
    li.append(name, meta);
    li.onclick = () => {
      if (e.is_dir) {
        if (side === "local") browseLocal(joinLocal(state.local.path, e.name));
        else browseRemote(joinRel(state.remote.path, e.name));
        return;
      }
      state.sel = {
        side,
        name: e.name,
        isDir: false,
        path: side === "local" ? joinLocal(state.local.path, e.name) : joinRel(state.remote.path, e.name),
      };
      renderList(ul, list, side);
      updateActions();
    };
    ul.appendChild(li);
  }
}

function updateActions() {
  const s = state.sel;
  $("selectedInfo").textContent = s ? `${s.name} (${s.side === "local" ? "este" : "remoto"})` : "nada";
  $("btnSend").disabled = !(s && s.side === "local" && state.peerId);
  $("btnFetch").disabled = !(s && s.side === "remote");
  $("btnDelete").disabled = !s;
}

$("btnSend").onclick = async () => {
  const s = state.sel;
  if (!s || s.side !== "local") return;
  const move = $("moveMode").checked;
  const ok = await call(
    "upload_file",
    {
      peerId: state.peerId,
      localPath: s.path,
      remotePath: joinRel(state.remote.path, s.name),
      deleteSource: move,
    },
    move ? "Movido al otro dispositivo" : "Enviado"
  );
  if (ok !== undefined) {
    state.sel = null;
    browseLocal(state.local.path);
    browseRemote(state.remote.path);
  }
};

$("btnFetch").onclick = async () => {
  const s = state.sel;
  if (!s || s.side !== "remote") return;
  if (!state.local.path) return toast("Elige una carpeta local primero", "err");
  const move = $("moveMode").checked;
  const ok = await call(
    "download_file",
    {
      peerId: state.peerId,
      remotePath: s.path,
      localPath: joinLocal(state.local.path, s.name),
      deleteSource: move,
    },
    move ? "Movido a este dispositivo" : "Traído a este dispositivo"
  );
  if (ok !== undefined) {
    state.sel = null;
    browseLocal(state.local.path);
    browseRemote(state.remote.path);
  }
};

$("btnDelete").onclick = async () => {
  const s = state.sel;
  if (!s) return;
  const where = s.side === "local" ? "de este dispositivo" : "del otro dispositivo";
  const ok = await confirmBox("Borrar", `¿Borrar «${s.name}» ${where}? No se puede deshacer.`, "Borrar", true);
  if (!ok) return;
  const done = s.side === "local"
    ? await call("local_delete", { path: s.path }, "Borrado")
    : await call("remote_delete_path", { peerId: state.peerId, path: s.path }, "Borrado");
  if (done !== undefined) {
    state.sel = null;
    browseLocal(state.local.path);
    browseRemote(state.remote.path);
  }
};

// ---------- sincronización ----------

function renderPairs() {
  const ul = $("pairs");
  ul.innerHTML = "";
  const pairs = (state.settings && state.settings.pairs) || [];
  $("statPairs").textContent = pairs.length;
  if (!pairs.length) {
    ul.appendChild(el("li", "Todavía no hay carpetas sincronizadas.", "muted"));
    return;
  }
  pairs.forEach((p, i) => {
    const li = el("li", "", p.enabled === false ? "pair off" : "pair");
    const info = el("div", "", "info");
    const last = lastResult(i);
    info.append(
      el("strong", p.local),
      el("small", `⇄ ${peerName(p.peer_id)} : /${p.remote || "(compartida)"}`),
      el("small", last ? last : "Aún no se ha sincronizado", "muted")
    );
    const prog = el("div", "", "progress");
    prog.id = `prog-${i}`;
    prog.hidden = true;
    prog.append(el("div", "", "bar"));
    info.appendChild(prog);

    const acts = el("div", "", "acts");
    const toggle = el("button", p.enabled === false ? "Activar" : "Pausar", "small ghost");
    toggle.onclick = () => {
      const pairs2 = state.settings.pairs.map((x, j) => (j === i ? { ...x, enabled: x.enabled === false } : x));
      savePairs(pairs2, p.enabled === false ? "Sincronización activada" : "Sincronización pausada");
    };
    const sync = el("button", "Sincronizar", "small");
    sync.onclick = () => syncOne(i);
    const rm = el("button", "Quitar", "small ghost");
    rm.onclick = async () => {
      const ok = await confirmBox("Quitar sincronización", "Deja de sincronizar esta carpeta. Los archivos no se borran.", "Quitar", true);
      if (!ok) return;
      const pairs2 = state.settings.pairs.filter((_, j) => j !== i);
      await savePairs(pairs2, "Sincronización quitada");
    };
    acts.append(toggle, sync, rm);
    li.append(info, acts);
    ul.appendChild(li);
  });
}

// Resultado de la última sincronización de cada par (se guarda en el navegador).
function lastResult(i) {
  try {
    const r = JSON.parse(localStorage.getItem(`elink.last.${i}`) || "null");
    if (!r) return "";
    const when = new Date(r.at).toLocaleString();
    return `Última sync ${when}: ↑${r.uploaded} ↓${r.downloaded} ✕${r.deleted} ⚠${r.conflicts}`;
  } catch {
    return "";
  }
}

function saveLastResult(i, r) {
  localStorage.setItem(`elink.last.${i}`, JSON.stringify({ at: Date.now(), ...r }));
}

// Barra de progreso: el backend emite "sync-progress" por cada archivo.
function showProgress(i, done, total) {
  const box = $(`prog-${i}`);
  if (!box) return;
  box.hidden = false;
  box.firstChild.style.width = total ? `${Math.round((done / total) * 100)}%` : "100%";
  if (done >= total) setTimeout(() => (box.hidden = true), 600);
}

if (window.__TAURI__ && window.__TAURI__.event) {
  window.__TAURI__.event.listen("sync-progress", (e) => {
    const { pair, done, total } = e.payload;
    showProgress(pair, done, total);
  });
}

async function syncOne(i) {
  const pairs = (state.settings && state.settings.pairs) || [];
  if (pairs[i] && pairs[i].enabled === false) return toast("Esta sincronización está pausada", "err");
  const r = await call("sync_now", { index: i });
  if (!r) return;
  saveLastResult(i, r);
  renderPairs();
  const parts = [`↑${r.uploaded}`, `↓${r.downloaded}`, `✕${r.deleted}`, `=${r.unchanged}`];
  if (r.conflicts) parts.push(`⚠ ${r.conflicts} conflicto(s)`);
  if (r.guarded) parts.push("protección activada");
  if (r.errors.length) parts.push(`${r.errors.length} error(es)`);
  toast(parts.join("  "), r.errors.length || r.guarded ? "err" : "ok");
}

$("syncAll").onclick = async () => {
  const pairs = (state.settings && state.settings.pairs) || [];
  if (!pairs.length) return toast("No hay carpetas que sincronizar", "err");
  for (let i = 0; i < pairs.length; i++) {
    if (pairs[i].enabled !== false) await syncOne(i);
  }
};

async function savePairs(pairs, okMsg) {
  const s = { ...state.settings, pairs };
  const ok = await call("save_settings", { settings: s }, okMsg);
  if (ok !== undefined) {
    state.settings = s;
    renderPairs();
  }
}

$("pairPick").onclick = async () => {
  const p = await call("choose_folder");
  if (p) {
    state.pairLocal = p;
    $("pairLocalShow").textContent = p;
  }
};

$("addPair").onclick = async () => {
  const peer = $("pairPeer").value;
  const local = state.pairLocal;
  const remote = $("pairRemote").value.trim().replace(/^\/+|\/+$/g, "");
  if (!peer) return toast("Elige un dispositivo conectado", "err");
  if (!local) return toast("Elige la carpeta de este dispositivo", "err");
  const dup = state.settings.pairs.some((p) => p.peer_id === peer && p.local === local && p.remote === remote);
  if (dup) return toast("Esa sincronización ya existe", "err");
  await savePairs([...state.settings.pairs, { peer_id: peer, local, remote, enabled: true }], "Sincronización añadida");
  state.pairLocal = "";
  $("pairLocalShow").textContent = "Ninguna elegida";
  $("pairRemote").value = "";
};

// ---------- arranque ----------

async function init() {
  await loadSettings();
  renderManual();
  await ensureLocalNetwork();
  silentUpdateCheck();
  const v = await call("app_version");
  if (v) {
    $("versionText").textContent = v;
    $("statVersion").textContent = v;
  }
  await checkStorage();
  await loadLocalDefault();
  await refreshPeers();
  setInterval(refreshPeers, 4000);
  setInterval(checkStorage, 15000);
  if (!localStorage.getItem("elink.tutorialDone")) openTutorial();
}

init();
