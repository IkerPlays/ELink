const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

const state = {
  settings: null,
  peers: [],
  peerId: null,
  remotePath: "",
  selected: null,
};

// ---------- utilidades ----------

function el(tag, text, cls) {
  const n = document.createElement(tag);
  if (text !== undefined) n.textContent = text;
  if (cls) n.className = cls;
  return n;
}

function toast(msg) {
  $("status").textContent = msg;
}

async function attempt(label, fn) {
  toast(label + "…");
  try {
    const r = await fn();
    toast("✔ " + label);
    return r;
  } catch (e) {
    toast("✖ " + label + ": " + e);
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
  return s ? new Date(s * 1000).toLocaleString() : "—";
}

function joinRel(a, b) {
  return a ? `${a}/${b}` : b;
}

function parentRel(p) {
  const i = p.lastIndexOf("/");
  return i < 0 ? "" : p.slice(0, i);
}

function baseName(p) {
  return p.split(/[\\/]/).pop();
}

function joinLocal(dir, name) {
  const sep = dir.includes("\\") ? "\\" : "/";
  return dir.replace(/[\\/]+$/, "") + sep + name;
}

function peerName(id) {
  const p = state.peers.find((x) => x.id === id);
  return p ? p.name : "(sin conexión)";
}

// ---------- ajustes ----------

async function loadSettings() {
  state.settings = await invoke("get_settings");
  $("deviceName").value = state.settings.device_name;
  $("token").value = state.settings.token;
  $("shareRoot").value = state.settings.share_root;
  renderPairs();
}

$("saveSettings").onclick = () =>
  attempt("Guardando", async () => {
    const s = {
      ...state.settings,
      device_name: $("deviceName").value.trim(),
      token: $("token").value.trim(),
      share_root: $("shareRoot").value.trim(),
    };
    await invoke("save_settings", { settings: s });
    state.settings = s;
  });

// ---------- dispositivos ----------

async function refreshPeers() {
  state.peers = await invoke("list_peers").catch(() => []);
  renderPeers();
  renderPeerSelect();
}

function renderPeers() {
  const ul = $("peers");
  ul.innerHTML = "";
  if (!state.peers.length) {
    ul.appendChild(el("li", "Ningún dispositivo ELink visible en la red todavía.", "muted"));
    return;
  }
  for (const p of state.peers) {
    const li = el("li");
    const span = el("span", p.name);
    span.appendChild(el("small", p.ip));
    const b = el("button", "Explorar");
    b.onclick = () => openPeer(p.id);
    li.append(span, b);
    ul.appendChild(li);
  }
}

// ---------- explorador remoto ----------

async function openPeer(id) {
  state.peerId = id;
  state.remotePath = "";
  state.selected = null;
  $("selected").textContent = "ninguno";
  await browse();
}

async function browse() {
  const list = await attempt("Cargando", () =>
    invoke("remote_list", { peerId: state.peerId, path: state.remotePath })
  );
  if (!list) return;
  $("remoteCrumb").textContent = "/" + state.remotePath;
  const tb = $("files");
  tb.innerHTML = "";
  if (state.remotePath) tb.appendChild(row({ name: "..", is_dir: true }, true));
  for (const e of list) tb.appendChild(row(e, false));
}

function row(e, up) {
  const tr = el("tr");
  tr.append(
    el("td", (e.is_dir ? "📁 " : "📄 ") + e.name),
    el("td", e.is_dir ? "" : fmtSize(e.size)),
    el("td", fmtDate(e.modified))
  );
  tr.onclick = () => {
    if (up) {
      state.remotePath = parentRel(state.remotePath);
      state.selected = null;
      $("selected").textContent = "ninguno";
      return browse();
    }
    if (e.is_dir) {
      state.remotePath = joinRel(state.remotePath, e.name);
      state.selected = null;
      $("selected").textContent = "ninguno";
      return browse();
    }
    document.querySelectorAll("#files tr.selected").forEach((r) => r.classList.remove("selected"));
    tr.classList.add("selected");
    state.selected = joinRel(state.remotePath, e.name);
    $("selected").textContent = state.selected;
  };
  return tr;
}

function needsSelection() {
  if (!state.peerId) {
    toast("Primero elige un dispositivo");
    return false;
  }
  return true;
}

$("btnDownload").onclick = async () => {
  if (!needsSelection() || !state.selected) return toast("Selecciona un archivo remoto");
  const dir = $("localPath").value.trim();
  if (!dir) return toast("Indica la carpeta local de destino");
  const ok = await attempt($("moveMode").checked ? "Moviendo" : "Copiando", () =>
    invoke("download_file", {
      peerId: state.peerId,
      remotePath: state.selected,
      localPath: joinLocal(dir, baseName(state.selected)),
      deleteSource: $("moveMode").checked,
    })
  );
  if (ok !== undefined) browse();
};

$("btnUpload").onclick = async () => {
  if (!needsSelection()) return;
  const file = $("localFile").value.trim();
  if (!file) return toast("Indica el archivo local");
  const ok = await attempt($("moveMode").checked ? "Moviendo" : "Enviando", () =>
    invoke("upload_file", {
      peerId: state.peerId,
      localPath: file,
      remotePath: joinRel(state.remotePath, baseName(file)),
      deleteSource: $("moveMode").checked,
    })
  );
  if (ok !== undefined) browse();
};

$("btnDelete").onclick = async () => {
  if (!needsSelection() || !state.selected) return toast("Selecciona un archivo remoto");
  if (!confirm(`¿Borrar ${state.selected} en el otro dispositivo?`)) return;
  const ok = await attempt("Borrando", () =>
    invoke("remote_delete_path", { peerId: state.peerId, path: state.selected })
  );
  if (ok !== undefined) {
    state.selected = null;
    $("selected").textContent = "ninguno";
    browse();
  }
};

// ---------- sincronización ----------

function renderPeerSelect() {
  const sel = $("pairPeer");
  const current = sel.value;
  sel.innerHTML = "";
  for (const p of state.peers) sel.appendChild(el("option", p.name, "")).value = p.id;
  if (current) sel.value = current;
}

function renderPairs() {
  const ul = $("pairs");
  ul.innerHTML = "";
  const pairs = state.settings?.pairs ?? [];
  if (!pairs.length) {
    ul.appendChild(el("li", "No hay carpetas sincronizadas.", "muted"));
    return;
  }
  pairs.forEach((p, i) => {
    const li = el("li");
    const info = el("span", `${p.local}  ⇄  ${peerName(p.peer_id)}:/${p.remote}`);
    const actions = el("div");
    actions.style.display = "flex";
    actions.style.gap = "6px";
    const sync = el("button", "Sincronizar");
    sync.onclick = async () => {
      const r = await attempt("Sincronizando", () => invoke("sync_now", { index: i }));
      if (r) {
        const err = r.errors.length ? ` · ${r.errors.length} errores` : "";
        toast(`✔ ↑${r.uploaded} ↓${r.downloaded} =${r.unchanged}${err}`);
      }
    };
    const rm = el("button", "Quitar", "ghost");
    rm.onclick = async () => {
      const pairs2 = state.settings.pairs.filter((_, j) => j !== i);
      await saveWithPairs(pairs2, "Quitando");
    };
    actions.append(sync, rm);
    li.append(info, actions);
    ul.appendChild(li);
  });
}

async function saveWithPairs(pairs, label) {
  const s = { ...state.settings, pairs };
  const ok = await attempt(label, () => invoke("save_settings", { settings: s }));
  if (ok !== undefined) {
    state.settings = s;
    renderPairs();
  }
}

$("addPair").onclick = () => {
  const peerId = $("pairPeer").value;
  const local = $("pairLocal").value.trim();
  const remote = $("pairRemote").value.trim().replace(/^\/+|\/+$/g, "");
  if (!peerId || !local) return toast("Elige dispositivo y carpeta local");
  saveWithPairs([...state.settings.pairs, { peer_id: peerId, local, remote }], "Añadiendo par");
};

// ---------- actualizaciones ----------

$("checkUpdate").onclick = async () => {
  const v = await invoke("check_update").catch((e) => {
    toast("✖ " + e);
    return undefined;
  });
  if (v === undefined) return;
  if (v) {
    $("updateBtn").hidden = false;
    $("updateBtn").textContent = `Instalar v${v}`;
    toast(`Nueva versión disponible: v${v}`);
  } else {
    toast("Estás al día");
  }
};

$("updateBtn").onclick = async () => {
  const v = await attempt("Instalando actualización", () => invoke("install_update"));
  if (v !== undefined) toast(`Actualizada a v${v}. Reinicia ELink.`);
};

// ---------- arranque ----------

loadSettings();
refreshPeers();
setInterval(refreshPeers, 4000);
