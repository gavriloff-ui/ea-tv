// EA-TV дашборд: вкладки, автообновление, REST-вызовы.

const $ = (sel) => document.querySelector(sel);

let media = [];        // список медиа
let playlists = [];    // список плейлистов
let currentPl = null;  // открытый плейлист (PlaylistDetail)
let timer = null;      // интервал автообновления

// ---------- утилиты ----------

function toast(msg, bad = false) {
  const el = $("#toast");
  el.textContent = msg;
  el.className = "toast" + (bad ? " bad" : "");
  el.hidden = false;
  clearTimeout(el._t);
  el._t = setTimeout(() => (el.hidden = true), 3500);
}

function fmtSize(bytes) {
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(0) + " КБ";
  return (bytes / 1024 / 1024).toFixed(1) + " МБ";
}

function fmtTime(iso) {
  if (!iso) return "—";
  const d = new Date(iso);
  if (isNaN(d)) return "—";
  return d.toLocaleString("ru-RU");
}

async function api(url, opts = {}) {
  const res = await fetch(url, opts);
  if (res.status === 204) return null;
  const text = await res.text();
  let data = null;
  if (text) {
    try { data = JSON.parse(text); } catch { /* пусто */ }
  }
  if (!res.ok) {
    const msg = (data && typeof data === "object" && (data.error || data.message)) || text || ("HTTP " + res.status);
    throw new Error(msg);
  }
  return data;
}

function connState(ok) {
  const el = $("#conn");
  el.textContent = ok ? "сервер доступен" : "нет связи с сервером";
  el.className = "conn " + (ok ? "ok" : "bad");
}

// ---------- вкладки ----------

document.querySelectorAll(".tab").forEach((btn) => {
  btn.addEventListener("click", () => {
    document.querySelectorAll(".tab").forEach((b) => b.classList.toggle("active", b === btn));
    document.querySelectorAll(".tab-page").forEach((p) => p.classList.remove("active"));
    $("#tab-" + btn.dataset.tab).classList.add("active");
    loadTab(btn.dataset.tab);
  });
});

function activeTab() {
  return document.querySelector(".tab.active").dataset.tab;
}

function loadTab(name) {
  if (name === "devices") refreshDevices();
  if (name === "media") refreshMedia();
  if (name === "playlists") refreshPlaylists();
}

// ---------- устройства ----------

const STATUS_RU = { playing: "играет", idle: "ожидание", error: "ошибка", offline: "офлайн" };

async function refreshDevices() {
  // Не перерисовываем, пока пользователь взаимодействует с таблицей
  // (иначе закроется открытый выпадающий список).
  if (document.activeElement && $("#devices-body").contains(document.activeElement)) return;
  try {
    const devices = await api("/api/devices");
    connState(true);
    const body = $("#devices-body");
    body.innerHTML = "";
    if (!devices.length) {
      body.innerHTML = '<tr><td colspan="8" class="hint">Устройств пока нет — запустите плеер на ПК с ТВ.</td></tr>';
      return;
    }
    for (const d of devices) {
      const tr = document.createElement("tr");

      const name = document.createElement("td");
      name.textContent = d.name;
      name.style.cursor = "pointer";
      name.title = "Кликните, чтобы переименовать";
      name.addEventListener("click", () => renameDevice(name, d));

      const status = document.createElement("td");
      status.innerHTML = `<span class="status ${d.status}"></span>`;
      status.lastChild.textContent = STATUS_RU[d.status] || d.status;

      const vol = document.createElement("td");
      const volRange = document.createElement("input");
      volRange.type = "range";
      volRange.min = "0";
      volRange.max = "100";
      volRange.value = String(d.volume);
      volRange.className = "vol-slider";
      const volVal = document.createElement("span");
      volVal.className = "vol-val";
      volVal.textContent = String(d.volume);
      volRange.addEventListener("input", () => (volVal.textContent = volRange.value));
      volRange.addEventListener("change", async () => {
        try {
          await api(`/api/devices/${encodeURIComponent(d.id)}`, {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ volume: Number(volRange.value) }),
          });
          toast(`Громкость: ${volRange.value} — плеер подхватит за ~5 секунд`);
        } catch (e) {
          toast("Не удалось изменить громкость: " + e.message, true);
        }
      });
      vol.append(volRange, volVal);

      // Пульт: play/pause/next/reload/screenshot.
      const ctrl = document.createElement("td");
      ctrl.className = "remote";
      const mkBtn = (label, title, cmd) => {
        const b = document.createElement("button");
        b.className = "icon";
        b.textContent = label;
        b.title = title;
        b.addEventListener("click", async () => {
          try {
            await api(`/api/devices/${encodeURIComponent(d.id)}/command`, {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(cmd),
            });
            toast(`«${title}» — плеер выполнит за ~5 секунд`);
            if (cmd.type === "screenshot") setTimeout(refreshDevices, 6000);
          } catch (e) {
            toast(e.message, true);
          }
        });
        return b;
      };
      ctrl.append(
        mkBtn("⏸", "Пауза", { type: "pause" }),
        mkBtn("▶", "Играть", { type: "play" }),
        mkBtn("⏭", "Следующий ролик", { type: "next" }),
        mkBtn("⟳", "Перезагрузка", { type: "reload" }),
        mkBtn("📷", "Снимок экрана", { type: "screenshot" }),
      );

      // Миниатюра последнего скриншота (cache-bust по screenshot_at).
      const shot = document.createElement("td");
      shot.className = "shot-cell";
      if (d.screenshot_at) {
        const img = document.createElement("img");
        img.className = "shot";
        img.src = `/api/devices/${encodeURIComponent(d.id)}/screenshot?t=${encodeURIComponent(d.screenshot_at)}`;
        img.title = `Снимок от ${fmtTime(d.screenshot_at)} — клик, чтобы открыть`;
        img.addEventListener("click", () => window.open(img.src, "_blank"));
        shot.appendChild(img);
      } else {
        shot.innerHTML = '<span class="hint">нет снимка</span>';
      }

      // Назначение плейлиста — выпадающий список.
      const plCell = document.createElement("td");
      const sel = document.createElement("select");
      const none = document.createElement("option");
      none.value = "";
      none.textContent = "— не назначен —";
      sel.appendChild(none);
      for (const p of playlists) {
        const opt = document.createElement("option");
        opt.value = String(p.id);
        opt.textContent = p.name;
        sel.appendChild(opt);
      }
      sel.value = d.playlist_id ? String(d.playlist_id) : "";
      sel.addEventListener("change", async () => {
        const pid = sel.value ? Number(sel.value) : null;
        try {
          await api(`/api/devices/${encodeURIComponent(d.id)}/playlist`, {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ playlist_id: pid }),
          });
          toast(pid ? "Плейлист назначен — плеер подхватит за ~5 секунд" : "Плейлист снят");
          refreshDevices();
        } catch (e) {
          toast(e.message, true);
          refreshDevices();
        }
      });
      plCell.appendChild(sel);

      tr.append(
        name,
        document.createElement("td").appendChild(document.createTextNode(d.ip || "—")).parentNode,
        plCell,
        vol,
        status,
        document.createElement("td").appendChild(document.createTextNode(fmtTime(d.last_seen))).parentNode,
        ctrl,
        shot,
      );
      body.appendChild(tr);
    }
  } catch (e) {
    connState(false);
  }
}

async function renameDevice(td, d) {
  td.contentEditable = "true";
  td.focus();
  document.getSelection().selectAllChildren(td);
  const finish = async (save) => {
    td.contentEditable = "false";
    const val = td.textContent.trim();
    if (save && val && val !== d.name) {
      try {
        await api(`/api/devices/${encodeURIComponent(d.id)}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ name: val }),
        });
        toast("Устройство переименовано");
      } catch (e) {
        toast("Не удалось переименовать: " + e.message, true);
      }
    }
    refreshDevices();
  };
  td.onblur = () => finish(true);
  td.onkeydown = (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); td.blur(); }
    if (ev.key === "Escape") { td.textContent = d.name; td.onblur = null; td.onkeydown = null; td.blur(); td.contentEditable = "false"; refreshDevices(); }
  };
}

// ---------- библиотека ----------

async function refreshMedia() {
  try {
    media = await api("/api/media");
    connState(true);
    const body = $("#media-body");
    body.innerHTML = "";
    if (!media.length) {
      body.innerHTML = '<tr><td colspan="5" class="hint">Библиотека пуста — загрузите mp4-ролик.</td></tr>';
      return;
    }
    for (const m of media) {
      const tr = document.createElement("tr");
      tr.innerHTML = `
        <td>${m.id}</td>
        <td></td>
        <td>${fmtSize(m.size)}</td>
        <td>${fmtTime(m.uploaded_at)}</td>
        <td></td>`;
      tr.children[1].textContent = m.filename;

      const del = document.createElement("button");
      del.className = "icon danger";
      del.textContent = "Удалить";
      del.addEventListener("click", async () => {
        if (!confirm(`Удалить «${m.filename}»?`)) return;
        try {
          await api(`/api/media/${m.id}`, { method: "DELETE" });
          toast("Медиа удалено");
          refreshMedia();
        } catch (e) {
          toast(e.message, true);
        }
      });
      tr.children[4].appendChild(del);
      body.appendChild(tr);
    }
  } catch {
    connState(false);
  }
}

$("#media-upload").addEventListener("click", () => {
  const input = $("#media-file");
  const file = input.files[0];
  if (!file) { toast("Выберите mp4-файл", true); return; }

  const btn = $("#media-upload");
  const prog = $("#media-progress");
  btn.disabled = true;
  prog.hidden = false;
  prog.value = 0;

  const xhr = new XMLHttpRequest();
  const fd = new FormData();
  fd.append("file", file);
  xhr.open("POST", "/api/media");
  xhr.upload.onprogress = (e) => {
    if (e.lengthComputable) prog.value = Math.round((e.loaded / e.total) * 100);
  };
  xhr.onload = () => {
    btn.disabled = false;
    prog.hidden = true;
    input.value = "";
    if (xhr.status >= 200 && xhr.status < 300) {
      toast("Ролик загружен");
      refreshMedia();
    } else {
      let msg = "HTTP " + xhr.status;
      try { msg = JSON.parse(xhr.responseText).error || msg; } catch { /* */ }
      toast(msg, true);
    }
  };
  xhr.onerror = () => {
    btn.disabled = false;
    prog.hidden = true;
    toast("Ошибка загрузки", true);
  };
  xhr.send(fd);
});

// ---------- плейлисты ----------

async function refreshPlaylists() {
  try {
    playlists = await api("/api/playlists");
    connState(true);
    const ul = $("#pl-list");
    ul.innerHTML = "";
    if (!playlists.length) {
      ul.innerHTML = '<li class="hint">Плейлистов нет — создайте.</li>';
      currentPl = null;
      $("#pl-editor").hidden = true;
      return;
    }
    for (const p of playlists) {
      const li = document.createElement("li");
      li.textContent = p.name;
      li.dataset.id = p.id;
      if (currentPl && currentPl.playlist.id === p.id) li.classList.add("active");
      li.addEventListener("click", () => openPlaylist(p.id));
      ul.appendChild(li);
    }
    if (!currentPl) openPlaylist(playlists[0].id);
  } catch {
    connState(false);
  }
}

async function openPlaylist(id) {
  try {
    currentPl = await api(`/api/playlists/${id}`);
    connState(true);
    document.querySelectorAll("#pl-list li").forEach((li) =>
      li.classList.toggle("active", Number(li.dataset.id) === id));
    $("#pl-editor").hidden = false;
    $("#pl-edit-name").value = currentPl.playlist.name;
    renderItems();
    fillMediaSelect();
  } catch (e) {
    toast(e.message, true);
  }
}

function fillMediaSelect() {
  const sel = $("#pl-add-media");
  sel.innerHTML = "";
  for (const m of media) {
    const opt = document.createElement("option");
    opt.value = m.id;
    opt.textContent = `#${m.id} ${m.filename}`;
    sel.appendChild(opt);
  }
}

function renderItems() {
  const ol = $("#pl-items");
  ol.innerHTML = "";
  $("#pl-empty").hidden = currentPl.items.length > 0;
  currentPl.items.forEach((it, i) => {
    const m = media.find((x) => x.id === it.media_id);
    const li = document.createElement("li");
    li.innerHTML = `<span class="pos">${i + 1}.</span><span class="name"></span>`;
    li.children[1].textContent = m ? m.filename : `медиа #${it.media_id}`;

    const up = document.createElement("button");
    up.className = "icon";
    up.textContent = "↑";
    up.disabled = i === 0;
    up.addEventListener("click", () => moveItem(i, -1));

    const down = document.createElement("button");
    down.className = "icon";
    down.textContent = "↓";
    down.disabled = i === currentPl.items.length - 1;
    down.addEventListener("click", () => moveItem(i, +1));

    const del = document.createElement("button");
    del.className = "icon danger";
    del.textContent = "×";
    del.addEventListener("click", () => removeItem(i));

    li.append(up, down, del);
    ol.appendChild(li);
  });
}

async function savePlaylistItems(items) {
  try {
    currentPl = await api(`/api/playlists/${currentPl.playlist.id}`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ items }),
    });
    renderItems();
  } catch (e) {
    toast(e.message, true);
  }
}

function moveItem(i, dir) {
  const ids = currentPl.items.map((it) => it.media_id);
  const j = i + dir;
  if (j < 0 || j >= ids.length) return;
  [ids[i], ids[j]] = [ids[j], ids[i]];
  savePlaylistItems(ids);
}

function removeItem(i) {
  const ids = currentPl.items.map((it) => it.media_id);
  ids.splice(i, 1);
  savePlaylistItems(ids);
}

$("#pl-create").addEventListener("click", async () => {
  const name = $("#pl-name").value.trim();
  if (!name) { toast("Введите название", true); return; }
  try {
    const pl = await api("/api/playlists", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name }),
    });
    $("#pl-name").value = "";
    toast("Плейлист создан");
    currentPl = null;
    await refreshPlaylists();
    openPlaylist(pl.id);
  } catch (e) {
    toast(e.message, true);
  }
});

$("#pl-save").addEventListener("click", async () => {
  if (!currentPl) return;
  const name = $("#pl-edit-name").value.trim();
  if (!name) { toast("Название не может быть пустым", true); return; }
  try {
    await api(`/api/playlists/${currentPl.playlist.id}`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name }),
    });
    toast("Сохранено");
    refreshPlaylists();
    openPlaylist(currentPl.playlist.id);
  } catch (e) {
    toast(e.message, true);
  }
});

$("#pl-delete").addEventListener("click", async () => {
  if (!currentPl) return;
  if (!confirm(`Удалить плейлист «${currentPl.playlist.name}»?`)) return;
  try {
    await api(`/api/playlists/${currentPl.playlist.id}`, { method: "DELETE" });
    toast("Плейлист удалён");
    currentPl = null;
    refreshPlaylists();
  } catch (e) {
    toast(e.message, true);
  }
});

$("#pl-add").addEventListener("click", async () => {
  if (!currentPl) return;
  const sel = $("#pl-add-media");
  const mid = Number(sel.value);
  if (!mid) { toast("Нет медиа для добавления — сначала загрузите ролик", true); return; }
  const ids = currentPl.items.map((it) => it.media_id);
  ids.push(mid);
  savePlaylistItems(ids);
});

// ---------- автообновление ----------

async function refreshAll() {
  const tab = activeTab();
  if (tab === "devices") {
    // плейлисты нужны для отображения имён — подтянем тихо
    api("/api/playlists").then((p) => (playlists = p)).catch(() => {});
    refreshDevices();
  } else if (tab === "media") {
    refreshMedia();
  } else if (tab === "playlists") {
    await api("/api/media").then((m) => (media = m)).catch(() => {});
    refreshPlaylists();
  }
}

// Первый рендер активной вкладки + периодическое обновление раз в 3 секунды.
Promise.all([
  api("/api/media").then((m) => (media = m)).catch(() => {}),
  api("/api/playlists").then((p) => (playlists = p)).catch(() => {}),
]).then(refreshDevices);
timer = setInterval(refreshAll, 3000);