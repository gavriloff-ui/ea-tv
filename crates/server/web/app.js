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

// Русское склонение: pluralRu(2, "ролик", "роликов", "роликов") → "роликов".
function pluralRu(n, one, few, many) {
  const m10 = n % 10, m100 = n % 100;
  if (m10 === 1 && m100 !== 11) return one;
  if (m10 >= 2 && m10 <= 4 && (m100 < 12 || m100 > 14)) return few;
  return many;
}

function fmtTime(iso) {
  if (!iso) return "—";
  const d = new Date(iso);
  if (isNaN(d)) return "—";
  return d.toLocaleString("ru-RU");
}

function fmtDur(sec) {
  if (sec == null || !isFinite(sec) || sec <= 0) return "—";
  const s = Math.round(sec);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const mm = h ? String(m).padStart(2, "0") : String(m);
  return h ? `${h}:${mm}:${String(r).padStart(2, "0")}` : `${m}:${String(r).padStart(2, "0")}`;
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
      body.innerHTML = '<tr><td colspan="10" class="hint">Устройств пока нет — запустите плеер на ПК с ТВ.</td></tr>';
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
      const sleepBtn = mkBtn("🌙", "Уснуть", { type: "sleep" });
      ctrl.append(
        mkBtn("⏸", "Пауза", { type: "pause" }),
        mkBtn("▶", "Играть", { type: "play" }),
        mkBtn("⏭", "Следующий ролик", { type: "next" }),
        mkBtn("⟳", "Перезагрузка", { type: "reload" }),
        mkBtn("📷", "Снимок экрана", { type: "screenshot" }),
        sleepBtn,
      );
      // Сон — необратимая команда (ПК не ответит на пульт до пробуждения) —
      // спрашиваем подтверждение.
      sleepBtn.addEventListener("click", async (ev) => {
        ev.stopImmediatePropagation();
        if (!(await askConfirm(`Уснуть «${d.name}»? Пробуждение — по расписанию или кнопкой питания.`, "Уснуть"))) return;
        try {
          await api(`/api/devices/${encodeURIComponent(d.id)}/command`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ type: "sleep" }),
          });
          toast(`«Уснуть» — плеер выполнит за ~5 секунд`);
        } catch (e) {
          toast(e.message, true);
        }
      }, true);
      // Удаление устройства с сервера: при чистых переустановках плеер
      // регистрируется с новым device_id, старая запись иначе остаётся
      // на дашборде навсегда.
      const delBtn = document.createElement("button");
      delBtn.className = "icon danger";
      delBtn.textContent = "🗑";
      delBtn.title = "Удалить устройство с сервера (запись, расписание, команды)";
      delBtn.addEventListener("click", async () => {
        if (!(await askConfirm(`Удалить «${d.name}» с сервера? Расписание и история команд тоже будут стёрты.`, "Удалить"))) return;
        try {
          await api(`/api/devices/${encodeURIComponent(d.id)}`, { method: "DELETE" });
          toast("Устройство удалено");
          refreshDevices();
        } catch (e) {
          toast(e.message, true);
        }
      });
      ctrl.append(delBtn);

      // Время работы плеера (секунды из heartbeat); оффлайн — замораживаем
      // последнее известное значение.
      const up = document.createElement("td");
      up.textContent = fmtUptime(d.uptime_secs, d.status === "offline");
      if (d.uptime_secs) up.title = "С момента запуска плеера (включая время сна)";

      // Расписание сна/пробуждения.
      const sched = document.createElement("td");
      const schedBtn = document.createElement("button");
      schedBtn.className = "icon";
      if (d.schedule) {
        schedBtn.textContent = `⏰ ${d.schedule.sleep_time}–${d.schedule.wake_time}`;
        schedBtn.title = `${daysLabel(d.schedule.days)}. Клик — изменить.`;
      } else {
        schedBtn.textContent = "⏰ Задать";
        schedBtn.title = "Ночной сон и пробуждение по расписанию";
      }
      schedBtn.addEventListener("click", () => openScheduleModal(d));
      sched.appendChild(schedBtn);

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
        up,
        sched,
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

// Время работы: «3д 4ч 12м» / «4ч 12м» / «12м» / «<1м».
function fmtUptime(secs, stale) {
  if (secs == null || !isFinite(secs)) return "—";
  const s = Math.max(0, Math.round(secs));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  let txt;
  if (d) txt = `${d}д ${h}ч`;
  else if (h) txt = `${h}ч ${m}м`;
  else txt = s >= 60 ? `${m}м` : "<1м";
  return stale ? `${txt}*` : txt;
}

// Битовая маска дней работы → короткие названия («Пн, Ср»).
const DAY_NAMES = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
function daysLabel(mask) {
  if (!mask) return "каждый день";
  const names = DAY_NAMES.filter((_, i) => mask & (1 << i));
  return names.length ? names.join(", ") : "каждый день";
}

// Модалка расписания сна/пробуждения.
let schedDevice = null;

function openScheduleModal(d) {
  schedDevice = d;
  const s = d.schedule;
  $("#schedule-title").textContent = `Расписание — ${d.name}`;
  $("#sched-wake").value = s ? s.wake_time : "08:00";
  $("#sched-sleep").value = s ? s.sleep_time : "22:00";
  const mask = s ? s.days : 0;
  $("#sched-days").querySelectorAll("input").forEach((cb) => {
    cb.checked = Boolean(mask & Number(cb.value));
  });
  $("#schedule-modal").hidden = false;
}

function closeScheduleModal() {
  $("#schedule-modal").hidden = true;
  schedDevice = null;
}

$("#sched-cancel").addEventListener("click", closeScheduleModal);
$("#schedule-modal").addEventListener("click", (ev) => {
  if (ev.target === $("#schedule-modal")) closeScheduleModal();
});

$("#sched-save").addEventListener("click", async () => {
  if (!schedDevice) return;
  const wake = $("#sched-wake").value;
  const sleep = $("#sched-sleep").value;
  if (!wake || !sleep) {
    toast("Укажите оба времени", true);
    return;
  }
  const days = Array.from($("#sched-days").querySelectorAll("input:checked"))
    .reduce((acc, cb) => acc | Number(cb.value), 0);
  try {
    await api(`/api/devices/${encodeURIComponent(schedDevice.id)}/schedule`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ wake_time: wake, sleep_time: sleep, days }),
    });
    toast(`Расписание сохранено: отбой ${sleep}, пробуждение ${wake} (${daysLabel(days).toLowerCase()})`);
    closeScheduleModal();
    refreshDevices();
  } catch (e) {
    toast("Не удалось сохранить: " + e.message, true);
  }
});

$("#sched-clear").addEventListener("click", async () => {
  if (!schedDevice) return;
  try {
    await api(`/api/devices/${encodeURIComponent(schedDevice.id)}/schedule`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ wake_time: null, sleep_time: null }),
    });
    toast("Расписание убрано — плеер вернётся к обычному режиму");
    closeScheduleModal();
    refreshDevices();
  } catch (e) {
    toast("Не удалось убрать: " + e.message, true);
  }
});

let mediaSort = { key: "id", dir: 1 }; // dir: 1 — по возрастанию
let mediaSel = new Set();              // выбранные id для массового удаления
let mediaQuery = "";                   // фильтр по имени файла (поиск)
// Вид библиотеки: таблица или плитка; запоминается между визитами.
let mediaView = localStorage.getItem("mediaView") === "grid" ? "grid" : "table";

async function refreshMedia() {
  try {
    media = await api("/api/media");
    connState(true);
  } catch {
    connState(false);
    return;
  }
  renderMedia();
}

function sortedMedia() {
  const { key, dir } = mediaSort;
  let arr = media;
  // Поиск по имени файла (регистронезависимый).
  if (mediaQuery) arr = arr.filter((m) => (m.filename || "").toLowerCase().includes(mediaQuery));
  arr = [...arr];
  arr.sort((a, b) => {
    let va = a[key];
    let vb = b[key];
    if (key === "duration") { va = va ?? -1; vb = vb ?? -1; }
    if (key === "uploaded_at") { va = va || ""; vb = vb || ""; }
    let cmp;
    if (typeof va === "number" && typeof vb === "number") cmp = va - vb;
    else cmp = String(va).localeCompare(String(vb), "ru");
    return cmp * dir;
  });
  return arr;
}

let lastMediaSig = null; // подпись данных: перерисовываем таблицу только при изменениях
const thumbBust = {};    // id -> метка времени: сброс кэша браузера после замены миниатюры

function renderMedia(force = false) {
  // Перерисовываем раз в 3 сек автообновлением; если данные не изменились —
  // DOM не трогаем, чтобы клики (в т.ч. «Удалить») не промахивались между
  // mousedown и mouseup из-за подмены элементов.
  const sig = mediaView + "|" + JSON.stringify(
    sortedMedia().map((m) => [m.id, m.filename, m.size, m.duration, m.width, m.height, m.playlist_count, m.uploaded_at]));
  if (!force && sig === lastMediaSig) {
    updateSelUi();
    return;
  }
  lastMediaSig = sig;

  // Индикаторы сортировки в заголовках (важны только для таблицы).
  document.querySelectorAll("#tab-media th.sortable").forEach((th) => {
    const on = th.dataset.key === mediaSort.key;
    th.classList.toggle("sorted", on);
    th.dataset.dir = on ? (mediaSort.dir > 0 ? "asc" : "desc") : "";
  });

  const isGrid = mediaView === "grid";
  $("#media-table-wrap").hidden = isGrid;
  $("#media-grid").hidden = !isGrid;
  $("#media-view").textContent = isGrid ? "☰ Таблица" : "▦ Плитки";

  if (isGrid) renderMediaGrid();
  else renderMediaTable();

  renderMediaStats();
  updateSelUi();
  maybeProbeDims(); // разрешение кадра для старых роликов снимется лениво
}

function renderMediaTable() {
  const body = $("#media-body");
  body.innerHTML = "";
  const arr = sortedMedia();
  if (!arr.length) {
    body.innerHTML = mediaQuery
      ? '<tr><td colspan="8" class="hint">Ничего не найдено.</td></tr>'
      : '<tr><td colspan="8" class="hint">Библиотека пуста — загрузите mp4-ролик или перетащите файлы в окно.</td></tr>';
    return;
  }
  for (const m of arr) {
    const tr = document.createElement("tr");

    const chk = document.createElement("td");
    chk.className = "chk-col";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = mediaSel.has(m.id);
    cb.addEventListener("change", () => {
      if (cb.checked) mediaSel.add(m.id); else mediaSel.delete(m.id);
      updateSelUi();
    });
    chk.appendChild(cb);

    const size = document.createElement("td");
    size.textContent = fmtSize(m.size);
    const dur = document.createElement("td");
    dur.textContent = fmtDur(m.duration);
    const up = document.createElement("td");
    up.textContent = fmtTime(m.uploaded_at);

    const idCell = document.createElement("td");
    idCell.textContent = m.id;
    const thumbCell = document.createElement("td");
    thumbCell.className = "thumb-col";
    thumbCell.appendChild(makeThumbImg(m));

    // Имя: клик — переименовать; под ним разрешение и число плейлистов.
    const name = document.createElement("td");
    name.className = "name-text";
    name.textContent = m.filename;
    name.title = "Кликните, чтобы переименовать";
    name.addEventListener("click", () => renameMedia(name, m));
    const sub = mediaSub(m);
    if (sub) {
      const subEl = document.createElement("div");
      subEl.className = "name-sub";
      subEl.textContent = sub;
      name.appendChild(subEl);
    }

    const acts = document.createElement("td");
    acts.className = "remote";
    acts.append(makeVideoBtn(m), makeAddToPlBtn(m), makeDownloadBtn(m), makeDeleteBtn(m));

    tr.append(chk, idCell, thumbCell, name, size, dur, up, acts);
    body.appendChild(tr);
  }
}

function renderMediaGrid() {
  const grid = $("#media-grid");
  grid.innerHTML = "";
  const arr = sortedMedia();
  if (!arr.length) {
    grid.innerHTML = mediaQuery
      ? '<p class="hint">Ничего не найдено.</p>'
      : '<p class="hint">Библиотека пуста — загрузите mp4-ролик или перетащите файлы в окно.</p>';
    return;
  }
  for (const m of arr) {
    const card = document.createElement("div");
    card.className = "media-card" + (mediaSel.has(m.id) ? " selected" : "");

    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.className = "card-chk";
    cb.checked = mediaSel.has(m.id);
    cb.title = "Выбрать";
    cb.addEventListener("change", () => {
      if (cb.checked) mediaSel.add(m.id); else mediaSel.delete(m.id);
      card.classList.toggle("selected", cb.checked);
      updateSelUi();
    });
    card.appendChild(cb);

    const img = makeThumbImg(m);
    img.className = "card-thumb";
    img.title = "Открыть видео";
    img.addEventListener("click", () => openVideo(m));
    card.appendChild(img);

    const info = document.createElement("div");
    info.className = "card-info";
    const name = document.createElement("div");
    name.className = "card-name name-text";
    name.textContent = m.filename;
    name.title = "Кликните, чтобы переименовать";
    name.addEventListener("click", () => renameMedia(name, m));
    info.appendChild(name);
    const meta = document.createElement("div");
    meta.className = "card-meta";
    meta.textContent = [fmtSize(m.size), fmtDur(m.duration), resolutionOf(m)].filter((s) => s && s !== "—").join(" · ");
    info.appendChild(meta);
    const sub = mediaSub(m);
    if (sub) {
      const subEl = document.createElement("div");
      subEl.className = "card-meta";
      subEl.textContent = sub;
      info.appendChild(subEl);
    }
    const acts = document.createElement("div");
    acts.className = "card-acts";
    acts.append(makeVideoBtn(m), makeAddToPlBtn(m), makeDownloadBtn(m), makeDeleteBtn(m));
    info.appendChild(acts);
    card.appendChild(info);

    grid.appendChild(card);
  }
}

// Подстрочник под именем: разрешение + использование в плейлистах.
function mediaSub(m) {
  const parts = [];
  const res = resolutionOf(m);
  if (res) parts.push(res);
  if (m.playlist_count > 0) parts.push(`в плейлистах: ${m.playlist_count}`);
  return parts.join(" · ");
}

function resolutionOf(m) {
  return m.width && m.height ? `${m.width}×${m.height}` : "";
}

// Миниатюра с ленивой генерацией (общая для таблицы и плиток).
function makeThumbImg(m) {
  const img = document.createElement("img");
  img.loading = "lazy";
  img.alt = "";
  img.dataset.thumbId = m.id;
  img.src = `/media/${m.id}/thumb` + (thumbBust[m.id] ? `?v=${thumbBust[m.id]}` : "");
  // Нет миниатюры на сервере — снимем кадр из видео и сохраним (лениво).
  img.addEventListener("error", () => ensureThumb(m.id), { once: true });
  return img;
}

function makeVideoBtn(m) {
  const play = document.createElement("button");
  play.className = "icon";
  play.textContent = "▶";
  play.title = "Просмотр";
  play.addEventListener("click", () => openVideo(m));
  return play;
}

// «В плейлист…» — быстрое добавление ролика из строки/карточки библиотеки.
let plMenuEl = null;

function makeAddToPlBtn(m) {
  const btn = document.createElement("button");
  btn.className = "icon";
  btn.textContent = "＋";
  btn.title = "Добавить в плейлист";
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    if (plMenuEl) { closePlMenu(); return; }
    openPlMenu(btn, m);
  });
  return btn;
}

function openPlMenu(anchor, m) {
  if (!playlists.length) {
    toast("Плейлистов нет — создайте на вкладке «Плейлисты»", true);
    return;
  }
  const menu = document.createElement("div");
  menu.className = "pl-menu";
  for (const p of playlists) {
    const item = document.createElement("div");
    item.className = "pl-menu-item";
    item.textContent = p.name;
    item.title = `Добавить в «${p.name}»`;
    item.addEventListener("click", async () => {
      closePlMenu();
      try {
        const detail = await api(`/api/playlists/${p.id}`);
        const ids = detail.items.map((it) => it.media_id);
        if (ids.includes(m.id)) {
          toast(`Ролик уже в плейлисте «${p.name}»`);
          return;
        }
        ids.push(m.id);
        await api(`/api/playlists/${p.id}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ items: ids }),
        });
        toast(`Добавлено в «${p.name}»`);
        refreshMedia(); // обновить «в плейлистах: N»
      } catch (e) {
        toast(e.message, true);
      }
    });
    menu.appendChild(item);
  }
  document.body.appendChild(menu);
  const r = anchor.getBoundingClientRect();
  menu.style.left = Math.max(4, Math.min(r.left, window.innerWidth - 230)) + "px";
  menu.style.top = r.bottom + 4 + "px";
  plMenuEl = menu;
  setTimeout(() => document.addEventListener("click", closePlMenu, { once: true }), 0);
}

function closePlMenu() {
  if (plMenuEl) { plMenuEl.remove(); plMenuEl = null; }
}

function makeDownloadBtn(m) {
  const dl = document.createElement("a");
  dl.className = "icon";
  dl.textContent = "⬇";
  dl.title = "Скачать оригинал";
  dl.href = `/api/media/${m.id}/download`;
  dl.download = m.filename;
  return dl;
}

function makeDeleteBtn(m) {
  const del = document.createElement("button");
  del.className = "icon danger";
  del.textContent = "Удалить";
  del.addEventListener("click", async () => {
    if (!(await askConfirm(`Удалить «${m.filename}»?`))) return;
    try {
      await api(`/api/media/${m.id}`, { method: "DELETE" });
      mediaSel.delete(m.id);
      toast("Медиа удалено");
      refreshMedia();
    } catch (e) {
      toast(e.message, true);
    }
  });
  return del;
}

// Переименование файла: contentEditable прямо в ячейке/карточке.
async function renameMedia(el, m) {
  el.contentEditable = "true";
  el.focus();
  document.getSelection().selectAllChildren(el);
  const finish = async (save) => {
    el.contentEditable = "false";
    const val = el.textContent.trim();
    if (save && val && val !== m.filename) {
      try {
        await api(`/api/media/${m.id}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ filename: val }),
        });
        m.filename = val;
        toast("Файл переименован");
      } catch (e) {
        toast("Не удалось переименовать: " + e.message, true);
      }
    }
    renderMedia(true);
  };
  el.onblur = () => finish(true);
  el.onkeydown = (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); el.blur(); }
    if (ev.key === "Escape") {
      el.textContent = m.filename;
      el.onblur = null; el.onkeydown = null; el.blur();
      el.contentEditable = "false";
      renderMedia(true);
    }
  };
}

function renderMediaStats() {
  const stats = $("#media-stats");
  if (!media.length) { stats.hidden = true; return; }
  const totalSize = media.reduce((a, m) => a + (m.size || 0), 0);
  const totalDur = media.reduce((a, m) => a + (m.duration || 0), 0);
  stats.hidden = false;
  stats.textContent = `Всего роликов: ${media.length} · объём: ${fmtSize(totalSize)} · суммарная длительность: ${fmtDur(totalDur)}`;
}

function updateSelUi() {
  const n = mediaSel.size;
  $("#media-del-selected").hidden = n === 0;
  $("#media-del-selected").textContent = n ? `Удалить выбранные (${n})` : "Удалить выбранные";
  const all = $("#media-check-all");
  all.checked = n > 0 && n === media.length;
}

// Сортировка по клику на заголовок.
document.querySelectorAll("#tab-media th.sortable").forEach((th) => {
  th.addEventListener("click", () => {
    const key = th.dataset.key;
    if (mediaSort.key === key) mediaSort.dir *= -1;
    else mediaSort = { key, dir: 1 };
    renderMedia();
  });
});

$("#media-check-all").addEventListener("change", (ev) => {
  mediaSel = ev.target.checked ? new Set(media.map((m) => m.id)) : new Set();
  renderMedia();
});

$("#media-del-selected").addEventListener("click", async () => {
  const ids = [...mediaSel];
  if (!ids.length) return;
  if (!(await askConfirm(`Удалить выбранные ролики (${ids.length})?`))) return;
  let ok = 0;
  const errors = [];
  for (const id of ids) {
    try {
      await api(`/api/media/${id}`, { method: "DELETE" });
      ok++;
      mediaSel.delete(id);
    } catch (e) {
      errors.push(e.message);
    }
  }
  if (errors.length) toast(`Удалено ${ok}, не удалено: ${errors.length} (${errors[0]})`, true);
  else toast(`Удалено роликов: ${ok}`);
  refreshMedia();
});

// ---------- подтверждение действий ----------
// Нативный confirm() браузер может блокировать (настройка «не показывать
// дополнительные диалоги» — тогда он сразу возвращает false), поэтому
// используем собственное модальное окно из разметки панели.

let confirmResolve = null;

function askConfirm(text, yesLabel = "Удалить") {
  $("#confirm-text").textContent = text;
  $("#confirm-yes").textContent = yesLabel;
  $("#confirm-modal").hidden = false;
  $("#confirm-yes").focus();
  return new Promise((resolve) => { confirmResolve = resolve; });
}

function closeConfirm(result) {
  $("#confirm-modal").hidden = true;
  const resolve = confirmResolve;
  confirmResolve = null;
  if (resolve) resolve(result);
}

$("#confirm-yes").addEventListener("click", () => closeConfirm(true));
$("#confirm-no").addEventListener("click", () => closeConfirm(false));
$("#confirm-modal").addEventListener("click", (ev) => {
  if (ev.target === $("#confirm-modal")) closeConfirm(false);
});

// ---------- просмотр видео ----------

let videoShotTarget = null; // медиа, открытое в просмотрщике (для «Миниатюра из кадра»)

function openVideo(m) {
  const v = $("#video-player");
  videoShotTarget = m;
  plPreview = null;
  $("#video-modal").hidden = false;
  v.src = `/media/${m.id}/file`;
  v.play().catch(() => {});
}

function closeVideo() {
  const v = $("#video-player");
  v.pause();
  v.removeAttribute("src");
  v.load();
  $("#video-modal").hidden = true;
  videoShotTarget = null;
  plPreview = null; // предпросмотр плейлиста остановлен
  $("#video-shot").hidden = false;
}

$("#video-close").addEventListener("click", closeVideo);
$("#video-modal").addEventListener("click", (ev) => {
  if (ev.target === $("#video-modal")) closeVideo();
});

// Сохранить текущий кадр просмотра как миниатюру ролика (своя миниатюра).
$("#video-shot").addEventListener("click", async () => {
  const m = videoShotTarget;
  const v = $("#video-player");
  if (!m || !v.videoWidth) { toast("Видео ещё не готово — подождите", true); return; }
  try {
    // Миниатюры в библиотеке небольшие — уменьшаем до 640px по ширине,
    // чтобы не гонять по сети полноразмерный кадр.
    const c = document.createElement("canvas");
    const scale = Math.min(1, 640 / v.videoWidth);
    c.width = Math.max(1, Math.round(v.videoWidth * scale));
    c.height = Math.max(1, Math.round(v.videoHeight * scale));
    c.getContext("2d").drawImage(v, 0, 0, c.width, c.height);
    const blob = await new Promise((res) => c.toBlob(res, "image/jpeg", 0.85));
    if (!blob) { toast("Не удалось снять кадр", true); return; }
    const r = await fetch(`/api/media/${m.id}/thumb`, {
      method: "POST",
      headers: { "Content-Type": "image/jpeg" },
      body: blob,
    });
    if (!r.ok) throw new Error("HTTP " + r.status);
    thumbBust[m.id] = Date.now(); // сброс кэша браузера для новой миниатюры
    toast("Миниатюра обновлена");
    closeVideo();
    renderMedia(true);
  } catch (e) {
    toast("Не удалось сохранить миниатюру: " + e.message, true);
  }
});
document.addEventListener("keydown", (ev) => {
  if (ev.key !== "Escape") return;
  if (!$("#dup-modal").hidden) { closeDup("cancel"); return; }
  if (!$("#schedule-modal").hidden) { closeScheduleModal(); return; }
  if (!$("#confirm-modal").hidden) { closeConfirm(false); return; }
  if (!$("#video-modal").hidden) closeVideo();
});

// ---------- миниатюры в библиотеке ----------
// Сервер хранит миниатюры в data/thumbs/<id>.jpg. У новых роликов кадр
// снимается при выборе файла (см. probeFile/uploadOne). Для старых он
// снимается лениво: браузер открывает видео (Range-запросы), ловит кадр
// на canvas и отправляет на сервер. Не более THUMB_PARALLEL одновременно;
// неудача не повторяется до перезагрузки страницы.

const thumbPending = [];        // id в очереди
const thumbActive = new Set();  // id сейчас генерируются
const thumbHandled = new Set(); // id уже обработан (успех или ошибка)
const THUMB_PARALLEL = 2;

function ensureThumb(id) {
  if (thumbHandled.has(id)) return;
  thumbHandled.add(id);
  if (thumbActive.size < THUMB_PARALLEL) startThumb(id);
  else thumbPending.push(id);
}

function nextThumb() {
  const id = thumbPending.shift();
  if (id != null) startThumb(id);
}

function startThumb(id) {
  thumbActive.add(id);
  const video = document.createElement("video");
  video.preload = "metadata";
  video.muted = true;
  let settled = false;
  const finish = (ok) => {
    if (settled) return;
    settled = true;
    video.removeAttribute("src");
    video.load();
    thumbActive.delete(id);
    if (!ok) {
      // Не вышло — показываем заглушку вместо картинки (таблица или плитка).
      const img = document.querySelector(`img[data-thumb-id="${id}"]`);
      if (img) {
        const ph = document.createElement("div");
        ph.className = img.classList.contains("card-thumb")
          ? "card-thumb placeholder" : "thumb placeholder";
        ph.textContent = "🎬";
        img.replaceWith(ph);
      }
    }
    nextThumb();
  };
  video.onloadedmetadata = () => {
    try {
      video.currentTime = Math.min(1, (video.duration || 2) * 0.25);
    } catch {
      finish(false);
    }
  };
  video.onseeked = async () => {
    try {
      const c = document.createElement("canvas");
      const w = 320;
      const ratio = video.videoWidth ? w / video.videoWidth : 1;
      c.width = w;
      c.height = Math.max(1, Math.round((video.videoHeight || 180) * ratio));
      c.getContext("2d").drawImage(video, 0, 0, c.width, c.height);
      const blob = await new Promise((res) => c.toBlob(res, "image/jpeg", 0.72));
      if (!blob) return finish(false);
      const r = await fetch(`/api/media/${id}/thumb`, {
        method: "POST",
        headers: { "Content-Type": "image/jpeg" },
        body: blob,
      });
      if (!r.ok) return finish(false);
      thumbBust[id] = Date.now();
      const img = document.querySelector(`img[data-thumb-id="${id}"]`);
      if (img) img.src = `/media/${id}/thumb?v=${thumbBust[id]}`;
      finish(true);
    } catch {
      finish(false);
    }
  };
  video.onerror = () => finish(false);
  setTimeout(() => finish(false), 20000); // страховка от зависшей загрузки
  video.src = `/media/${id}/file`;
}

// dataURL -> Blob (отправка миниатюры с canvas на сервер).
function dataUrlToBlob(dataUrl) {
  const comma = dataUrl.indexOf(",");
  const mime = dataUrl.slice(5, comma).split(";")[0] || "image/jpeg";
  const bin = atob(dataUrl.slice(comma + 1));
  const arr = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i);
  return new Blob([arr], { type: mime });
}

// ---------- разрешение и длительность старых роликов ----------
// У роликов, загруженных до появления этих полей, нет width/height/duration:
// снимаем их лениво из метаданных видео и сохраняем через PUT (один раз).
const dimProbed = new Set();

function maybeProbeDims() {
  for (const m of media) {
    if ((m.width && m.height && m.duration) || dimProbed.has(m.id)) continue;
    dimProbed.add(m.id);
    probeDim(m);
  }
}

function probeDim(m) {
  const video = document.createElement("video");
  video.preload = "metadata";
  video.muted = true;
  let settled = false;
  const finish = (save) => {
    if (settled) return;
    settled = true;
    video.removeAttribute("src");
    video.load();
    if (save) refreshMedia();
  };
  video.onloadedmetadata = async () => {
    const w = video.videoWidth;
    const h = video.videoHeight;
    const d = video.duration;
    if (!w || !h) return finish(false);
    const body = { width: w, height: h };
    if (isFinite(d) && d > 0) body.duration = Math.round(d * 1000) / 1000;
    try {
      await api(`/api/media/${m.id}`, {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      m.width = w;
      m.height = h;
      if (body.duration) m.duration = body.duration;
      finish(true);
    } catch {
      finish(false);
    }
  };
  video.onerror = () => finish(false);
  setTimeout(() => finish(false), 15000); // страховка от зависшей загрузки
  video.src = `/media/${m.id}/file`;
}

// ---------- очередь загрузки ----------
// Каждый выбранный файл показывается карточкой: миниатюра, имя, размер,
// длительность (берётся из метаданных видео в браузере), прогресс загрузки.

let uploadItems = []; // {file, url, duration, thumb, status, xhr, el}

function renderQueue() {
  const ul = $("#upload-queue");
  ul.innerHTML = "";
  ul.hidden = uploadItems.length === 0;
  $("#media-upload").disabled = uploadItems.length === 0 || uploadItems.some((it) => it.status === "uploading");
  $("#media-clear").hidden = uploadItems.length === 0 || uploadItems.some((it) => it.status === "uploading");

  for (const it of uploadItems) {
    const li = document.createElement("li");
    li.className = "up-item " + it.status;

    // Миниатюра (или плейсхолдер, пока не извлечена).
    const thumb = document.createElement(it.thumb ? "img" : "div");
    if (it.thumb) {
      thumb.className = "up-thumb";
      thumb.src = it.thumb;
      thumb.alt = "";
    } else {
      thumb.className = "up-thumb placeholder";
      thumb.textContent = "🎬";
    }
    li.appendChild(thumb);

    const info = document.createElement("div");
    info.className = "up-info";
    const name = document.createElement("div");
    name.className = "up-name";
    name.textContent = it.file.name;
    name.title = it.file.name;
    const meta = document.createElement("div");
    meta.className = "up-meta";
    const dur = it.duration == null ? "" : fmtDur(it.duration);
    meta.textContent = [fmtSize(it.file.size), dur].filter(Boolean).join(" · ");
    info.append(name, meta);
    li.appendChild(info);

    const right = document.createElement("div");
    right.className = "up-right";
    if (it.status === "uploading") {
      const prog = document.createElement("progress");
      prog.max = 100;
      prog.value = it.pct || 0;
      it.progEl = prog;
      right.appendChild(prog);
      // Отмена активной загрузки: xhr.abort() -> статус вернётся в «pending».
      const cancel = document.createElement("button");
      cancel.className = "icon danger";
      cancel.textContent = "×";
      cancel.title = "Отменить загрузку";
      cancel.addEventListener("click", () => {
        if (it.xhr) it.xhr.abort();
      });
      right.appendChild(cancel);
    } else if (it.status === "done") {
      const ok = document.createElement("span");
      ok.className = "up-ok";
      ok.textContent = "✓ загружено";
      right.appendChild(ok);
    } else if (it.status === "error") {
      const err = document.createElement("span");
      err.className = "up-err";
      err.textContent = it.error || "ошибка";
      err.title = it.error || "";
      right.appendChild(err);
      const retry = document.createElement("button");
      retry.className = "icon";
      retry.textContent = "↻";
      retry.title = "Повторить";
      retry.addEventListener("click", () => {
        it.status = "pending";
        it.error = null;
        renderQueue();
      });
      right.appendChild(retry);
    } else {
      // pending
      const x = document.createElement("button");
      x.className = "icon danger";
      x.textContent = "×";
      x.title = "Убрать из очереди";
      x.addEventListener("click", () => {
        URL.revokeObjectURL(it.url);
        uploadItems = uploadItems.filter((y) => y !== it);
        renderQueue();
      });
      right.appendChild(x);
    }
    li.appendChild(right);
    it.el = li;
    ul.appendChild(li);
  }
}

// Извлекает из файла миниатюру и длительность (без блокировки UI).
function probeFile(it) {
  return new Promise((resolve) => {
    const video = document.createElement("video");
    video.preload = "metadata";
    video.muted = true;
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      URL.revokeObjectURL(it.url);
      video.src = "";
      resolve();
    };
    video.onloadedmetadata = () => {
      it.duration = isFinite(video.duration) ? video.duration : null;
      it.width = video.videoWidth || null;
      it.height = video.videoHeight || null;
      // Кадр через ~1 секунду (или в середине) — на canvas.
      video.onseeked = () => {
        try {
          const c = document.createElement("canvas");
          const w = 320; // как при ленивой генерации: хватит и для таблицы, и для очереди
          const ratio = video.videoWidth ? w / video.videoWidth : 1;
          c.width = w;
          c.height = Math.max(1, Math.round((video.videoHeight || 180) * ratio));
          c.getContext("2d").drawImage(video, 0, 0, c.width, c.height);
          it.thumb = c.toDataURL("image/jpeg", 0.72);
        } catch {
          it.thumb = null; // защищённые/битые файлы — просто без картинки
        }
        renderQueue();
        finish();
      };
      try {
        video.currentTime = Math.min(1, (video.duration || 2) * 0.25);
      } catch {
        finish();
      }
    };
    video.onerror = finish; // не mp4 или повреждён — грузим без превью
    setTimeout(finish, 8000); // страховка от зависшего metadata
    video.src = it.url;
  });
}

// Нативный input[type=file] скрыт — его открывает обычная styled-кнопка,
// чтобы не выделяться стилем из остальных элементов панели.
$("#media-pick").addEventListener("click", () => $("#media-file").click());

$("#media-file").addEventListener("change", () => {
  const input = $("#media-file");
  const files = Array.from(input.files || []);
  input.value = "";
  addFiles(files);
});

// Общий приёмщик: выбор через input и перетаскивание в окно. Фильтрует mp4,
// спрашивает про дубликаты (имя+размер уже в библиотеке или в очереди).
async function addFiles(fileList) {
  const fresh = [];
  for (const file of Array.from(fileList || [])) {
    const ext = (file.name.split(".").pop() || "").toLowerCase();
    if (ext !== "mp4") {
      toast(`«${file.name}» пропущен: принимается только mp4`, true);
      continue;
    }
    fresh.push(file);
  }
  if (!fresh.length) return;

  const inQueue = new Set(uploadItems.map((it) => `${it.file.name}|${it.file.size}`));
  const dups = fresh.filter((f) =>
    media.some((m) => m.filename === f.name && m.size === f.size) ||
    inQueue.has(`${f.name}|${f.size}`));
  const unique = fresh.filter((f) => !dups.includes(f));

  if (dups.length) {
    const desc = dups.length === 1 ? `«${dups[0].name}»` : `файлов: ${dups.length}`;
    const action = await askDup(desc);
    if (action === "cancel") return;
    enqueueFiles(action === "anyway" ? fresh : unique);
  } else {
    enqueueFiles(fresh);
  }
}

function enqueueFiles(files) {
  for (const file of files) {
    const it = {
      file, url: URL.createObjectURL(file),
      duration: null, thumb: null, width: null, height: null,
      status: "pending", pct: 0,
    };
    uploadItems.push(it);
    probeFile(it).then(renderQueue); // подставит миниатюру/длительность позже
  }
  renderQueue();
}

// Модальное окно про дубликаты (как askConfirm, без нативного confirm()).
let dupResolve = null;

function askDup(desc) {
  $("#dup-text").textContent =
    `Такой файл уже есть в библиотеке (${desc}). Загрузить заново?`;
  $("#dup-modal").hidden = false;
  $("#dup-skip").focus();
  return new Promise((resolve) => { dupResolve = resolve; });
}

function closeDup(action) {
  $("#dup-modal").hidden = true;
  const resolve = dupResolve;
  dupResolve = null;
  if (resolve) resolve(action);
}

$("#dup-skip").addEventListener("click", () => closeDup("skip"));
$("#dup-anyway").addEventListener("click", () => closeDup("anyway"));
$("#dup-cancel").addEventListener("click", () => closeDup("cancel"));
$("#dup-modal").addEventListener("click", (ev) => {
  if (ev.target === $("#dup-modal")) closeDup("cancel");
});

// Перетаскивание mp4 прямо на вкладку «Библиотека».
const mediaTabEl = $("#tab-media");
let dragDepth = 0;
const hasFiles = (ev) =>
  ev.dataTransfer && Array.from(ev.dataTransfer.types || []).includes("Files");

mediaTabEl.addEventListener("dragenter", (ev) => {
  if (!hasFiles(ev)) return;
  ev.preventDefault();
  dragDepth++;
  mediaTabEl.classList.add("dropping");
});
mediaTabEl.addEventListener("dragover", (ev) => {
  if (hasFiles(ev)) ev.preventDefault();
});
mediaTabEl.addEventListener("dragleave", () => {
  dragDepth = Math.max(0, dragDepth - 1);
  if (!dragDepth) mediaTabEl.classList.remove("dropping");
});
mediaTabEl.addEventListener("drop", (ev) => {
  if (!hasFiles(ev)) return;
  ev.preventDefault();
  dragDepth = 0;
  mediaTabEl.classList.remove("dropping");
  addFiles(ev.dataTransfer.files);
});

// Поиск по имени файла.
$("#media-search").addEventListener("input", () => {
  mediaQuery = $("#media-search").value.trim().toLowerCase();
  renderMedia(true);
});

// Переключатель «таблица ↔ плитки», состояние хранится в localStorage.
$("#media-view").addEventListener("click", () => {
  mediaView = mediaView === "grid" ? "table" : "grid";
  localStorage.setItem("mediaView", mediaView);
  renderMedia(true);
});

$("#media-clear").addEventListener("click", () => {
  for (const it of uploadItems) URL.revokeObjectURL(it.url);
  uploadItems = [];
  renderQueue();
});

$("#media-upload").addEventListener("click", async () => {
  const pending = uploadItems.filter((it) => it.status === "pending" || it.status === "error");
  if (!pending.length) return;
  $("#media-upload").disabled = true;
  let okCount = 0;
  for (const it of pending) {
    const err = await uploadOne(it);
    if (!err) okCount++;
  }
  renderQueue();
  await refreshMedia();
  const bad = uploadItems.filter((it) => it.status === "error").length;
  toast(bad ? `Загружено ${okCount} из ${pending.length}, ошибки показаны в очереди` : `Загружено файлов: ${okCount}`);
  // Успешные убираем через пару секунд, чтобы статус успели увидеть.
  setTimeout(() => {
    for (const it of [...uploadItems]) {
      if (it.status === "done") {
        URL.revokeObjectURL(it.url);
        uploadItems = uploadItems.filter((y) => y !== it);
      }
    }
    renderQueue();
  }, 2500);
});

// Загружает один файл; возвращает текст ошибки или null при успехе.
function uploadOne(it) {
  return new Promise((resolve) => {
    it.status = "uploading";
    it.pct = 0;
    renderQueue();

    const xhr = new XMLHttpRequest();
    it.xhr = xhr;
    const fd = new FormData();
    if (it.duration != null) fd.append("duration", String(it.duration));
    if (it.width) fd.append("width", String(it.width));
    if (it.height) fd.append("height", String(it.height));
    fd.append("file", it.file, it.file.name);
    xhr.open("POST", "/api/media");
    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable) {
        it.pct = Math.round((e.loaded / e.total) * 100);
        if (it.progEl) it.progEl.value = it.pct;
      }
    };
    xhr.onload = () => {
      it.xhr = null;
      if (xhr.status >= 200 && xhr.status < 300) {
        it.status = "done";
        // Кадр, снятый при выборе файла, отправляем на сервер — тогда
        // превью появится в списке библиотеки сразу.
        if (it.thumb) {
          try {
            const saved = JSON.parse(xhr.responseText);
            if (saved && saved.id != null) {
              fetch(`/api/media/${saved.id}/thumb`, {
                method: "POST",
                headers: { "Content-Type": "image/jpeg" },
                body: dataUrlToBlob(it.thumb),
              }).catch(() => {});
            }
          } catch { /* без миниатюры — не критично */ }
        }
        resolve(null);
      } else {
        let msg = "HTTP " + xhr.status;
        try { msg = JSON.parse(xhr.responseText).error || msg; } catch { /* */ }
        it.status = "error";
        it.error = msg;
        resolve(msg);
      }
    };
    xhr.onerror = () => {
      it.xhr = null;
      it.status = "error";
      it.error = "сеть недоступна";
      resolve(it.error);
    };
    xhr.onabort = () => {
      it.xhr = null;
      it.status = "pending";
      resolve("отменено");
    };
    xhr.send(fd);
  });
}

// ---------- плейлисты ----------

let plAddSel = new Set();   // ролики, отмеченные в списке «добавить»
let plAddQuery = "";        // фильтр списка «добавить»
let plDragIdx = null;       // индекс перетаскиваемой строки очереди
let plPreview = null;       // состояние предпросмотра { queue, idx }

async function refreshPlaylists() {
  try {
    playlists = await api("/api/playlists");
    connState(true);
    // Пока идёт инлайн-переименование или перетаскивание — DOM не трогаем,
    // иначе автообновление подменит элемент под курсором.
    const ul = $("#pl-list");
    if (ul.querySelector(".renaming") || plDragIdx != null) return;
    ul.innerHTML = "";
    if (!playlists.length) {
      ul.innerHTML = '<li class="hint">Плейлистов нет — создайте.</li>';
      currentPl = null;
      $("#pl-editor").hidden = true;
      return;
    }
    for (const p of playlists) {
      const li = document.createElement("li");
      li.dataset.id = p.id;
      if (currentPl && currentPl.playlist.id === p.id) li.classList.add("active");

      const name = document.createElement("span");
      name.className = "pl-name";
      name.textContent = p.name;
      name.title = "Двойной клик — переименовать";

      const meta = document.createElement("span");
      meta.className = "pl-meta";
      const bits = [`${p.item_count} ${pluralRu(p.item_count, "ролик", "роликов", "роликов")}`];
      if (p.total_duration != null && p.total_duration > 0) bits.push(fmtDur(p.total_duration));
      if (p.device_count > 0) bits.push(`📺 ${p.device_count}`);
      meta.textContent = bits.join(" · ");

      // Плейлист по умолчанию: новым устройствам назначается он при
      // регистрации. Звезда переключает пометку (по умолчанию может быть
      // только один — установка снимает её с остальных).
      const star = document.createElement("button");
      star.className = "icon pl-default" + (p.is_default ? " on" : "");
      star.textContent = p.is_default ? "★" : "☆";
      star.title = p.is_default
        ? "Плейлист по умолчанию — новым устройствам назначается он. Клик — снять пометку."
        : "Сделать плейлистом по умолчанию — новым устройствам будет назначен он.";
      star.addEventListener("click", async (ev) => {
        ev.stopPropagation();
        try {
          await api(`/api/playlists/${p.id}/default`, {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ is_default: !p.is_default }),
          });
          toast(p.is_default
            ? "Пометка снята"
            : `«${p.name}» — плейлист по умолчанию: новым устройствам будет назначен он`);
          refreshPlaylists();
        } catch (e) {
          toast(e.message, true);
        }
      });

      li.append(star, name, meta);
      li.addEventListener("click", () => {
        if (!name.isContentEditable) openPlaylist(p.id);
      });
      name.addEventListener("dblclick", (ev) => {
        ev.stopPropagation();
        renamePlaylist(name, p);
      });
      ul.appendChild(li);
    }
    if (!currentPl) await openPlaylist(playlists[0].id);
    // Длительности в очереди зависят от списка media: перерисовываем,
    // если ленивый probe его обновил (кроме случаев переименования/DnD).
    if (currentPl && currentPl.playlist.id && !$("#pl-editor").hidden) {
      renderItems();
      renderPlMeta();
    }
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
    renderPlMeta();
    renderItems();
    renderAddList();
  } catch (e) {
    toast(e.message, true);
  }
}

// Строка со статистикой открытого плейлиста: использование + суммарная длительность.
function renderPlMeta() {
  const p = currentPl.playlist;
  $("#pl-usage").textContent = p.device_count > 0
    ? `используется: ${p.device_count} ${pluralRu(p.device_count, "устройство", "устройства", "устройств")}`
    : "не назначен ни одному устройству";
  let total = 0;
  for (const it of currentPl.items) {
    const m = media.find((x) => x.id === it.media_id);
    if (m && m.duration) total += m.duration;
  }
  $("#pl-meta").textContent =
    `${currentPl.items.length} ${pluralRu(currentPl.items.length, "ролик", "роликов", "роликов")}` +
    (total > 0 ? ` · суммарно ${fmtDur(total)}` : "");
}

// Список «добавить ролик»: чекбоксы по всем роликам библиотеки с поиском.
// Уже добавленные в плейлист помечаются и отключаются.
function renderAddList() {
  const box = $("#pl-add-list");
  box.innerHTML = "";
  const inPl = new Set(currentPl.items.map((it) => it.media_id));
  const q = plAddQuery.toLowerCase();
  const arr = media.filter((m) => !q || m.filename.toLowerCase().includes(q));
  if (!arr.length) {
    box.innerHTML = '<p class="hint">Ничего не найдено.</p>';
    updateAddSelUi();
    return;
  }
  for (const m of arr) {
    const added = inPl.has(m.id);
    const row = document.createElement("label");
    row.className = "pl-add-row" + (added ? " in-pl" : "");
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = plAddSel.has(m.id);
    cb.disabled = added;
    cb.addEventListener("change", () => {
      if (cb.checked) plAddSel.add(m.id); else plAddSel.delete(m.id);
      updateAddSelUi();
    });
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = `#${m.id} ${m.filename}`;
    const dur = document.createElement("span");
    dur.className = "dur";
    dur.textContent = added ? "✓ в плейлисте" : fmtDur(m.duration);
    row.append(cb, name, dur);
    box.appendChild(row);
  }
  updateAddSelUi();
}

function updateAddSelUi() {
  const n = plAddSel.size;
  const b = $("#pl-add-sel");
  b.textContent = n ? `Добавить выбранные (${n})` : "Добавить выбранные";
  b.disabled = n === 0;
  const inPl = new Set(currentPl.items.map((it) => it.media_id));
  $("#pl-add-all").disabled = media.every((m) => inPl.has(m.id));
}

// Очередь роликов: миниатюра, имя, длительность, перетаскивание и стрелки.
function renderItems() {
  const ol = $("#pl-items");
  ol.innerHTML = "";
  $("#pl-empty").hidden = currentPl.items.length > 0;
  currentPl.items.forEach((it, i) => {
    const m = media.find((x) => x.id === it.media_id);
    const li = document.createElement("li");
    li.draggable = true;

    const pos = document.createElement("span");
    pos.className = "pos";
    pos.textContent = i + 1 + ".";
    li.appendChild(pos);

    if (m) {
      const th = makeThumbImg(m);
      th.className = "item-thumb";
      li.appendChild(th);
    }
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = m ? m.filename : `медиа #${it.media_id}`;
    li.appendChild(name);
    const dur = document.createElement("span");
    dur.className = "dur";
    dur.textContent = fmtDur(m && m.duration);
    li.appendChild(dur);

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

    // Перетаскивание строк для сортировки.
    li.addEventListener("dragstart", (ev) => {
      plDragIdx = i;
      li.classList.add("dragging");
      ev.dataTransfer.effectAllowed = "move";
      ev.dataTransfer.setData("text/plain", String(i));
    });
    li.addEventListener("dragend", () => {
      plDragIdx = null;
      li.classList.remove("dragging");
      ol.querySelectorAll(".drag-over").forEach((x) => x.classList.remove("drag-over"));
    });
    li.addEventListener("dragover", (ev) => {
      if (plDragIdx == null || plDragIdx === i) return;
      ev.preventDefault();
      ev.dataTransfer.dropEffect = "move";
      ol.querySelectorAll(".drag-over").forEach((x) => x.classList.remove("drag-over"));
      li.classList.add("drag-over");
    });
    li.addEventListener("drop", (ev) => {
      ev.preventDefault();
      const from = plDragIdx;
      if (from == null || from === i) return;
      const ids = currentPl.items.map((x) => x.media_id);
      const [moved] = ids.splice(from, 1);
      const r = li.getBoundingClientRect();
      const after = ev.clientY >= r.top + r.height / 2;
      let to = i + (after ? 1 : 0);
      if (to > from) to -= 1; // учитываем удалённый элемент
      ids.splice(Math.max(0, Math.min(ids.length, to)), 0, moved);
      plDragIdx = null;
      savePlaylistItems(ids);
    });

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
    renderPlMeta();
    renderAddList();
    refreshPlaylists(); // обновить счётчики в списке слева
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

// Инлайн-переименование плейлиста прямо в списке слева.
async function renamePlaylist(el, p) {
  if (el.classList.contains("renaming")) return;
  el.contentEditable = "true";
  el.classList.add("renaming");
  el.focus();
  document.getSelection().selectAllChildren(el);
  let done = false;
  const finish = async (save) => {
    if (done) return; // Enter и blur могут сработать вместе — один раз
    done = true;
    el.onblur = null;
    el.onkeydown = null;
    el.contentEditable = "false";
    el.classList.remove("renaming");
    const val = el.textContent.trim();
    if (save && val && val !== p.name) {
      try {
        await api(`/api/playlists/${p.id}`, {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ name: val }),
        });
        toast("Плейлист переименован");
        if (currentPl && currentPl.playlist.id === p.id) {
          currentPl.playlist.name = val;
          $("#pl-edit-name").value = val;
        }
      } catch (e) {
        toast("Не удалось переименовать: " + e.message, true);
      }
    }
    refreshPlaylists();
  };
  el.onblur = () => finish(true);
  el.onkeydown = (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); finish(true); }
    if (ev.key === "Escape") { el.textContent = p.name; finish(false); }
  };
}

// Предпросмотр плейлиста: ролики подряд в общем просмотрщике.
function openPlaylistPreview() {
  if (!currentPl || !currentPl.items.length) {
    toast("Плейлист пуст — предпросматривать нечего", true);
    return;
  }
  const queue = currentPl.items
    .map((it) => media.find((x) => x.id === it.media_id))
    .filter(Boolean);
  if (!queue.length) { toast("Нет роликов для предпросмотра", true); return; }
  plPreview = { queue, idx: 0 };
  $("#video-shot").hidden = true; // снимок кадра в режиме предпросмотра не нужен
  $("#video-modal").hidden = false;
  playPreviewItem();
}

function playPreviewItem() {
  const v = $("#video-player");
  const m = plPreview.queue[plPreview.idx];
  v.src = `/media/${m.id}/file`;
  v.play().catch(() => {});
}

$("#pl-play").addEventListener("click", openPlaylistPreview);

$("#video-player").addEventListener("ended", () => {
  if (!plPreview) return;
  plPreview.idx++;
  if (plPreview.idx >= plPreview.queue.length) {
    toast("Предпросмотр плейлиста завершён");
    closeVideo();
  } else {
    playPreviewItem();
  }
});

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

// Enter в поле названия — создать плейлист.
$("#pl-name").addEventListener("keydown", (ev) => {
  if (ev.key === "Enter") $("#pl-create").click();
});

// Имя плейлиста сохраняется автоматически: Enter или потеря фокуса.
async function savePlName() {
  if (!currentPl) return;
  const name = $("#pl-edit-name").value.trim();
  if (!name) { toast("Название не может быть пустым", true); return; }
  if (name === currentPl.playlist.name) return;
  try {
    await api(`/api/playlists/${currentPl.playlist.id}`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name }),
    });
    currentPl.playlist.name = name;
    toast("Сохранено");
    refreshPlaylists();
  } catch (e) {
    toast(e.message, true);
  }
}
$("#pl-edit-name").addEventListener("keydown", (ev) => {
  if (ev.key === "Enter") { ev.preventDefault(); savePlName(); }
});
$("#pl-edit-name").addEventListener("blur", savePlName);

$("#pl-dup").addEventListener("click", async () => {
  if (!currentPl) return;
  try {
    const pl = await api(`/api/playlists/${currentPl.playlist.id}/duplicate`, { method: "POST" });
    toast(`Создана копия «${pl.name}»`);
    currentPl = null;
    await refreshPlaylists();
    openPlaylist(pl.id);
  } catch (e) {
    toast(e.message, true);
  }
});

$("#pl-clear").addEventListener("click", async () => {
  if (!currentPl || !currentPl.items.length) return;
  if (!(await askConfirm(`Убрать все ролики (${currentPl.items.length}) из плейлиста?`, "Очистить"))) return;
  savePlaylistItems([]);
});

$("#pl-delete").addEventListener("click", async () => {
  if (!currentPl) return;
  if (!(await askConfirm(`Удалить плейлист «${currentPl.playlist.name}»?`))) return;
  try {
    await api(`/api/playlists/${currentPl.playlist.id}`, { method: "DELETE" });
    toast("Плейлист удалён");
    currentPl = null;
    refreshPlaylists();
  } catch (e) {
    toast(e.message, true);
  }
});

$("#pl-add-search").addEventListener("input", (ev) => {
  plAddQuery = ev.target.value.trim();
  renderAddList();
});

$("#pl-add-sel").addEventListener("click", () => {
  addItemsToPl([...plAddSel]);
});

$("#pl-add-all").addEventListener("click", () => {
  const inPl = new Set(currentPl.items.map((it) => it.media_id));
  addItemsToPl(media.filter((m) => !inPl.has(m.id)).map((m) => m.id));
});

async function addItemsToPl(ids) {
  if (!currentPl || !ids.length) return;
  const have = new Set(currentPl.items.map((it) => it.media_id));
  const add = ids.filter((id) => !have.has(id));
  if (!add.length) { toast("Все выбранные ролики уже в плейлисте"); return; }
  const next = currentPl.items.map((it) => it.media_id).concat(add);
  await savePlaylistItems(next);
  plAddSel.clear();
  toast(`Добавлено роликов: ${add.length}`);
}

// ---------- автообновление ----------

async function refreshAll() {
  const tab = activeTab();
  // Статус обновлений — раз в 10 циклов (~30 секунд), запрос лёгкий.
  if (++updatePoll % 10 === 1) refreshUpdate();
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

// ---------- номер сборки ----------

// Версия сервера и хэш коммита сборки — один раз при загрузке панели.
api("/api/version")
  .then((v) => {
    if (v && v.version) {
      const el = $("#version");
      el.textContent = `v${v.version} · ${v.build}`;
      el.title = `Версия ${v.version}, сборка из коммита ${v.build}`;
    }
  })
  .catch(() => {});

// ---------- автообновление сервера ----------

// Бейдж в шапке: доступен ли новый релиз (опрос раз в ~30 секунд).
// Клик — подтверждение и перезапуск сервера с новым exe.
let updateStatus = null;
let updatePoll = 0;

async function refreshUpdate() {
  const s = await api("/api/update/status").catch(() => null);
  if (!s) return;
  updateStatus = s;
  const btn = $("#update-btn");
  if (s.update_available) {
    btn.hidden = false;
    btn.className = "update-btn";
    btn.textContent = `⬆ v${s.latest}`;
    btn.title =
      `Доступна версия ${s.latest} (сейчас v${s.version}).` +
      (s.player_cached ? " Плееры обновятся с сервера сами." : "");
  } else if (s.error) {
    // Обновления не найдены из-за ошибки сети — показываем значок с причиной.
    btn.hidden = false;
    btn.className = "update-btn bad";
    btn.textContent = "⬆ ?";
    btn.title = `Проверка обновлений не удалась: ${s.error}`;
  } else {
    btn.hidden = true;
  }
  // Этап 11: кнопка «↩ Откат» — когда есть резервная копия .old.exe.
  const rb = $("#rollback-btn");
  if (s.can_rollback) {
    rb.hidden = false;
    rb.title = s.rolled_back
      ? `Версия ${s.rolled_back} уже откатывалась автоматически. Откатить сервер на предыдущую версию`
      : "Откатить сервер на предыдущую версию (резервная копия .old.exe)";
  } else {
    rb.hidden = true;
  }
}

$("#update-btn").addEventListener("click", async () => {
  const s = updateStatus;
  if (!s || !s.update_available) return;
  if (
    !(await askConfirm(
      `Обновить сервер до v${s.latest}? Сервер перезапустится примерно на 10 секунд — панель и плееры будут временно недоступны.`,
      "Обновить"
    ))
  )
    return;
  try {
    const r = await api("/api/update/apply", { method: "POST" });
    toast(r.message || "Сервер обновляется и перезапускается…");
    // Сервер уходит на перезапуск: через 15 секунд пробуем переподключиться.
    setTimeout(() => location.reload(), 15000);
  } catch (e) {
    toast("Не удалось обновить: " + e.message, true);
  }
});

// Кнопка «↩ Откат» (этап 11): вернуть предыдущую версию из .old.exe.
$("#rollback-btn").addEventListener("click", async () => {
  if (
    !(await askConfirm(
      "Откатить сервер на предыдущую версию? Сервер перезапустится примерно на 10 секунд — панель и плееры будут временно недоступны.",
      "Откатить"
    ))
  )
    return;
  try {
    const r = await api("/api/update/rollback", { method: "POST" });
    toast(r.message || "Сервер откатывается и перезапускается…");
    setTimeout(() => location.reload(), 15000);
  } catch (e) {
    toast("Откат не удался: " + e.message, true);
  }
});

// Кнопка «⟳ Проверить»: принудительная проверка последнего релиза —
// не ждать фоновый цикл (раз в 30 минут).
$("#check-btn").addEventListener("click", async () => {
  const btn = $("#check-btn");
  if (btn.disabled) return;
  btn.disabled = true;
  const label = btn.textContent;
  btn.textContent = "⟳ Проверка…";
  try {
    const r = await api("/api/update/check", { method: "POST" });
    // Статус берём из только что закешированного результата.
    await refreshUpdate();
    const s = updateStatus;
    if (s && s.update_available) {
      toast(`Доступна версия v${s.latest} — нажмите «⬆» для обновления.`);
    } else {
      const cur = (r && r.version) || (s && s.version) || "?";
      toast(`Установлена последняя версия v${cur}.`);
    }
  } catch (e) {
    toast("Проверка не удалась: " + e.message, true);
  } finally {
    btn.disabled = false;
    btn.textContent = label;
  }
});

// Кнопка «⬇ Скачать плеер»: сервер генерирует launcher (.ps1) со своим
// адресом — скачать и запустить на чистом ТВ-ПК ПКМ → «Запустить с помощью PowerShell».
$("#player-installer").addEventListener("click", () => {
  location.href = "/api/installer";
});

// Скрипт полного удаления плеера с ТВ-ПК (тест циклов чистой установки).
$("#player-uninstaller").addEventListener("click", () => {
  location.href = "/api/uninstaller";
});

refreshUpdate();

// Первый рендер активной вкладки + периодическое обновление раз в 3 секунды.
Promise.all([
  api("/api/media").then((m) => (media = m)).catch(() => {}),
  api("/api/playlists").then((p) => (playlists = p)).catch(() => {}),
]).then(refreshDevices);
timer = setInterval(refreshAll, 3000);