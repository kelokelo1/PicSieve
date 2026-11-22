'use strict';
/* 筛图器 v1.5 前端：所有文件操作走 Rust 命令，图片通过 thumb:// 协议直接加载 */

const TAURI = window.__TAURI__;
const invoke = (cmd, args) => TAURI.core.invoke(cmd, args);
const protoUrl = (p) => TAURI.core.convertFileSrc(p, 'thumb');

const DEFAULTS = {
  image_folder: '', target_folder: '', images_per_page: 8, privacy_delay: 3.0, privacy_mode: 0,
  sort_option: 0, reverse_sort: 0, theme: 'light', category_folders: {},
  boss_key: 'Alt+Q', recycle_days: 30, similar_threshold: 8,
  blur_level: 2, rename_on_classify: 0,
};
const LAYOUTS = { 4: [2, 2], 6: [2, 3], 8: [2, 4], 9: [3, 3], 12: [3, 4], 15: [3, 5], 16: [4, 4] };
const BUCKETS = [256, 384, 512, 768, 1024, 1536];
const HISTORY_MAX = 50;

const S = {
  cfg: { ...DEFAULTS }, dataDir: '', images: [], page: 0, ci: 0, view: 'filter',
  history: [], busy: new Set(), cards: new Map(), bucket: 512, scanning: false,
  modals: [], zoom: null, lastAct: Date.now(), cPre: [], metaToken: 0,
  hoverPath: null, dragPaths: new Set(), conflict: false, watchTimer: 0,
  sharpJobs: new Map(),
};

/* ---------------- 工具 ---------------- */
const $ = (sel, root = document) => root.querySelector(sel);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const collator = new Intl.Collator('zh-CN', { numeric: true, sensitivity: 'base' });
const baseName = (p) => String(p).split(/[\\/]/).pop();
const normDir = (p) => String(p || '').replace(/\//g, '\\').replace(/\\+$/, '').toLowerCase();
const parentDir = (p) => String(p).replace(/[\\/][^\\/]*$/, '');
const isGif = (e) => /\.gif$/i.test(e.name);
const isVideo = (e) => /\.(mp4|mov|webm|m4v)$/i.test(e.name);
const isHeic = (e) => /\.(heic|heif)$/i.test(e.name);
const isTiff = (e) => /\.tiff?$/i.test(e.name);
/** 相机 RAW（和后端 raw.rs 的 RAW_EXTS 保持一致）：显示的是相机写在文件里的 JPEG 预览 */
const RAW_RE = /\.(dng|cr2|cr3|crw|nef|nrw|arw|srf|sr2|raf|orf|rw2|rwl|pef|srw|3fr|fff|iiq|erf|mef|mos|kdc|dcr|x3f|mrw)$/i;
const isRaw = (e) => RAW_RE.test(e.name);
const rawLabel = (e) => (e.name.match(RAW_RE)?.[1] || 'RAW').toUpperCase();
const pad = (n) => String(n).padStart(2, '0');

function fmtSize(b) {
  if (b < 1024) return `${b}B`;
  if (b < 1048576) return `${(b / 1024).toFixed(1)}KB`;
  return `${(b / 1048576).toFixed(1)}MB`;
}
function fmtTime(ms) {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}
function thumbSrc(e, bucket) {
  return isGif(e) ? origSrc(e) : `${protoUrl(e.path)}?s=${bucket}&v=${e.mtime}`;
}
function origSrc(e) { return `${protoUrl(e.path)}?s=0&v=${e.mtime}`; }

/* ---------------- 清晰度 / 模糊检测 ---------------- */
/**
 * 清晰度分数低于这个值算「可能模糊」：1 宽松 / 2 标准 / 3 严格（分数由后端在统一 1024px 尺寸上计算）。
 * 校准：本机 37 张图原图最低一成在 1900 以上；人为模糊 σ=2 后中位数 28、最高一成 60；σ=1 后 300~860。
 */
const BLUR_THRESH = { 1: 30, 2: 80, 3: 200 };
const isBlurry = (e) => !!+S.cfg.blur_level && e.sharp != null && e.sharp < (BLUR_THRESH[+S.cfg.blur_level] || BLUR_THRESH[2]);
const sharpLabel = (e) => `${Math.round(e.sharp)}${isBlurry(e) ? '（可能模糊）' : ''}`;
function markBlur(el, e) {
  const b = el.querySelector('.badge.blur');
  if (b) b.hidden = !isBlurry(e);
}
function updateStageBlur() {
  const e = current();
  $('#stageBlur').hidden = !(e && isBlurry(e));
}
/** 一组相似图里保留哪张：清晰度高的优先；差距在 5% 以内算一样清楚，再比像素和体积 */
function pickBest(g) {
  return g.reduce((b, e) => {
    const sb = b.sharp ?? -1, se = e.sharp ?? -1;
    if (se > sb * 1.05 && se - sb > 1) return e;
    if (sb > se * 1.05 && sb - se > 1) return b;
    return (e.px - b.px || e.size - b.size) > 0 ? e : b;
  });
}
/**
 * 让后端给图片打清晰度分（多线程，结果缓存在磁盘，同一张只算一次），拿到后补上「模糊」角标。
 * force=true 时即使关闭了模糊提示也计算（相似图要用）。返回的 Promise 在这些图都有分数后完成。
 */
function requestSharpness(list, force = false) {
  if (!force && !+S.cfg.blur_level) return Promise.resolve();
  const need = list.filter((e) => e && !isVideo(e) && e.sharp === undefined && !S.sharpJobs.has(e.path));
  if (need.length) {
    const job = invoke('sharpness', { paths: need.map((e) => e.path) })
      .then((res) => {
        need.forEach((e, i) => {
          e.sharp = res[i] ?? null;
          const el = S.cards.get(e.path);
          if (el) markBlur(el, e);
        });
        const c = current();
        if (S.view === 'classify' && c && need.includes(c)) { fillInfo(c); updateStageBlur(); }
      })
      .catch(() => need.forEach((e) => { e.sharp = null; }))
      .finally(() => need.forEach((e) => S.sharpJobs.delete(e.path)));
    need.forEach((e) => S.sharpJobs.set(e.path, job));
  }
  return Promise.all(list.filter((e) => e && S.sharpJobs.has(e.path)).map((e) => S.sharpJobs.get(e.path)));
}
/** 图片/视频元素：视频静音、只预读元数据，显示第一帧 */
function mediaEl(e, src, cls = '') {
  if (isVideo(e)) {
    const v = h('video', { class: cls, muted: true, preload: 'metadata', playsinline: true, draggable: 'false' });
    v.muted = true;
    v.src = `${src}#t=0.1`;
    return v;
  }
  return h('img', { class: cls, alt: '', draggable: 'false', decoding: 'async', src });
}

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'html') el.innerHTML = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of kids.flat()) {
    if (c == null || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

const ICONS = {
  folder: '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2h7.5A2.5 2.5 0 0 1 21 9.5v7a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 16.5z"/>',
  target: '<circle cx="12" cy="12" r="8.5"/><circle cx="12" cy="12" r="4.5"/><circle cx="12" cy="12" r=".8" fill="currentColor"/>',
  move: '<path d="M4 12h15"/><path d="m13 6 6 6-6 6"/>',
  trash: '<path d="M4 7h16"/><path d="M9 7V4.5h6V7"/><path d="m6 7 1 12.5h10L18 7"/><path d="M10 11v5M14 11v5"/>',
  zoom: '<circle cx="11" cy="11" r="7"/><path d="m20 20-4-4"/><path d="M11 8v6M8 11h6"/>',
  undo: '<path d="M9 14 4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H12"/>',
  left: '<path d="m15 18-6-6 6-6"/>',
  right: '<path d="m9 18 6-6-6-6"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M4.6 4.6 6 6M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4 6 18M18 6l1.4-1.4"/>',
  moon: '<path d="M20.5 13.2A8.5 8.5 0 1 1 10.8 3.5a6.6 6.6 0 0 0 9.7 9.7z"/>',
  eyeoff: '<path d="m3 3 18 18"/><path d="M10.6 5.1A9.6 9.6 0 0 1 12 5c6 0 9.5 7 9.5 7a16 16 0 0 1-3 3.9M6.6 6.6C4 8.4 2.5 12 2.5 12S6 19 12 19a9.4 9.4 0 0 0 5.4-1.6"/><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2"/>',
  settings: '<path d="M4 6.5h9M17 6.5h3M4 12h3M11 12h9M4 17.5h11M19 17.5h1"/><circle cx="15" cy="6.5" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="17.5" r="2"/>',
  refresh: '<path d="M20.5 12a8.5 8.5 0 1 1-2.5-6"/><path d="M20.5 3.5V9H15"/>',
  sort: '<path d="M7 4v16"/><path d="m3.5 16.5 3.5 3.5 3.5-3.5"/><path d="M14 6h7M14 12h5M14 18h3"/>',
  sortup: '<path d="M7 20V4"/><path d="M3.5 7.5 7 4l3.5 3.5"/><path d="M14 6h3M14 12h5M14 18h7"/>',
  plus: '<path d="M12 5v14M5 12h14"/>',
  x: '<path d="M18 6 6 18M6 6l12 12"/>',
  grid: '<rect x="4" y="4" width="7" height="7" rx="2"/><rect x="13" y="4" width="7" height="7" rx="2"/><rect x="4" y="13" width="7" height="7" rx="2"/><rect x="13" y="13" width="7" height="7" rx="2"/>',
  tag: '<path d="M3.5 12.6V4.5a1 1 0 0 1 1-1h8.1l7.9 7.9a1.5 1.5 0 0 1 0 2.1l-6 6a1.5 1.5 0 0 1-2.1 0z"/><circle cx="8.5" cy="8.5" r="1.5"/>',
  image: '<rect x="3.5" y="3.5" width="17" height="17" rx="3"/><circle cx="9" cy="9" r="1.8"/><path d="m20.5 15-5-5-11 10.5"/>',
  copy: '<rect x="8" y="8" width="12" height="12" rx="2.5"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
  external: '<path d="M14 4h6v6"/><path d="M20 4 11 13"/><path d="M18 14v4.5a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 4 18.5v-11A1.5 1.5 0 0 1 5.5 6H10"/>',
  warn: '<path d="M12 3.5 2.5 20h19z"/><path d="M12 10v4.5M12 17.5v.5"/>',
  info: '<circle cx="12" cy="12" r="8.5"/><path d="M12 11v5.5M12 7.5v.5"/>',
  similar: '<rect x="3.5" y="6.5" width="11" height="11" rx="2.5"/><path d="M9.5 3.5h8.5a2.5 2.5 0 0 1 2.5 2.5v8.5"/>',
  play: '<path d="M8 5.5v13l10.5-6.5z"/>',
};
const icon = (name) =>
  `<svg class="ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${ICONS[name] || ''}</svg>`;
function hydrateIcons(root = document) {
  root.querySelectorAll('i[data-icon]').forEach((i) => { i.outerHTML = icon(i.dataset.icon); });
}

function toast(msg, type = 'info', ms = 2600) {
  const t = h('div', { class: `toast ${type}` }, msg);
  $('#toasts').append(t);
  requestAnimationFrame(() => t.classList.add('show'));
  setTimeout(() => { t.classList.remove('show'); setTimeout(() => t.remove(), 260); }, ms);
}

let saveTimer = 0;
function saveCfg() {
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => invoke('save_config', { config: S.cfg }).catch((e) => toast(`保存配置失败：${e}`, 'error')), 250);
}

/* ---------------- 弹窗 ---------------- */
function openModal({ title, iconName = 'info', danger = false, body, actions = [], left = [], wide = false, onClose }) {
  const back = h('div', { class: 'modal-back' });
  const closeBtn = h('button', { class: 'icon-btn', title: '关闭', html: icon('x') });
  const box = h('div', { class: `modal${wide ? ' wide' : ''}` },
    h('div', { class: 'modal-head' },
      h('div', { class: `badge-ico${danger ? ' danger' : ''}`, html: icon(iconName) }), h('h2', null, title), closeBtn),
    h('div', { class: 'modal-body' }, body),
    (actions.length || left.length) ? h('div', { class: 'modal-foot' }, h('div', { class: 'left' }, left), actions) : null);
  back.append(box);
  const entry = { el: back, onClose };
  closeBtn.onclick = () => closeModal(entry);
  back.addEventListener('mousedown', (e) => { if (e.target === back) closeModal(entry); });
  $('#layer').append(back);
  S.modals.push(entry);
  return { box, close: () => closeModal(entry) };
}
function closeModal(entry = S.modals[S.modals.length - 1]) {
  const i = S.modals.indexOf(entry);
  if (i < 0) return;
  S.modals.splice(i, 1);
  entry.el.classList.add('closing');
  setTimeout(() => entry.el.remove(), 150);
  entry.onClose?.();
}
function confirmBox(title, message, okText = '确定', danger = false) {
  return new Promise((resolve) => {
    let done = false;
    const finish = (v) => { if (!done) { done = true; resolve(v); } };
    const ok = h('button', { class: `btn ${danger ? 'danger solid' : 'primary'}` }, okText);
    const cancel = h('button', { class: 'btn' }, '取消');
    const m = openModal({ title, iconName: 'warn', danger, body: h('p', null, message), actions: [cancel, ok], onClose: () => finish(false) });
    ok.onclick = () => { finish(true); m.close(); };
    cancel.onclick = () => m.close();
    setTimeout(() => ok.focus(), 50);
  });
}

/* ---------------- 状态 / 列表 ---------------- */
const perPage = () => +S.cfg.images_per_page || 8;
const layout = () => LAYOUTS[perPage()] || [2, 4];
const totalPages = () => Math.max(1, Math.ceil(S.images.length / perPage()));
const pageItems = (p = S.page) => (p < 0 ? [] : S.images.slice(p * perPage(), (p + 1) * perPage()));
const current = () => S.images[S.ci];

function sortImages() {
  const k = +S.cfg.sort_option;
  const cmp = k === 1 ? (a, b) => a.mtime - b.mtime
    : k === 2 ? (a, b) => a.size - b.size
    : k === 3 ? (a, b) => (a.shot ?? a.mtime) - (b.shot ?? b.mtime) || collator.compare(a.name, b.name)
    : (a, b) => collator.compare(a.name, b.name);
  S.images.sort(cmp);
  if (+S.cfg.reverse_sort) S.images.reverse();
}

/** 按拍摄时间排序前补齐 EXIF 拍摄时间（读不到的用修改时间代替），每张只读一次 */
async function ensureShotTimes(list = S.images) {
  if (+S.cfg.sort_option !== 3) return;
  const need = list.filter((e) => e.shot === undefined);
  if (!need.length) return;
  const times = await invoke('shot_times', { paths: need.map((e) => e.path) }).catch(() => []);
  need.forEach((e, i) => { e.shot = times[i] ?? null; });
}

/** 从列表里取出若干路径，返回 {entry,pos}（pos 是取出前的下标，用于撤销时原位插回） */
function takeEntries(paths) {
  const set = new Set(paths);
  const out = [];
  S.images.forEach((e, i) => { if (set.has(e.path)) out.push({ entry: e, pos: i }); });
  S.images = S.images.filter((e) => !set.has(e.path));
  out.forEach((o) => S.cards.delete(o.entry.path));
  return out;
}
function insertEntries(list) {
  [...list].sort((a, b) => a.pos - b.pos)
    .forEach(({ entry, pos }) => S.images.splice(Math.min(pos, S.images.length), 0, entry));
}
function pushHistory(op) {
  S.history.push(op);
  if (S.history.length > HISTORY_MAX) S.history.shift();
}
function render() {
  if (S.view === 'filter') renderGrid(); else renderClassifier();
}

async function scan() {
  if (!S.cfg.image_folder) { S.images = []; render(); invoke('watch_folder', { folder: '' }).catch(() => {}); return; }
  S.scanning = true;
  render();
  try {
    S.images = await invoke('scan', { folder: S.cfg.image_folder });
    await ensureShotTimes();
    sortImages();
  } catch (e) {
    S.images = [];
    toast(`扫描失败：${e}`, 'error', 4000);
  }
  S.page = 0; S.ci = 0; S.cards.clear(); S.scanning = false;
  render();
  invoke('watch_folder', { folder: S.cfg.image_folder }).catch((e) => console.warn('watch', e));
}

/**
 * 文件夹有变化（别的程序放进新图、外部删除/改名）时合并进列表：
 * 已有的图片保持原位和当前页，新图按排序规则插入，消失的图移除。自己的移动/删除不会引起任何变化。
 */
async function mergeScan() {
  if (!S.cfg.image_folder || S.scanning) return;
  if (S.busy.size) { scheduleMerge(); return; }
  let fresh;
  try { fresh = await invoke('scan', { folder: S.cfg.image_folder }); } catch { return; }
  const now = new Map(fresh.map((e) => [e.path, e]));
  const old = new Set(S.images.map((e) => e.path));
  const added = fresh.filter((e) => !old.has(e.path) && !S.busy.has(e.path));
  const before = S.images.length;
  const keep = current()?.path;
  S.images = S.images.filter((e) => now.has(e.path) || S.busy.has(e.path));
  const removed = before - S.images.length;
  if (!added.length && !removed) return;
  if (added.length) {
    await ensureShotTimes(added);
    const sorted = [...S.images, ...added];
    const tmp = S.images; S.images = sorted; sortImages();
    // 新图放到排序后的位置，老图之间的相对顺序不变
    const addedSet = new Set(added.map((e) => e.path));
    const order = S.images.map((e) => e.path);
    S.images = tmp;
    for (const e of added) {
      const idx = order.indexOf(e.path);
      const nextOld = order.slice(idx + 1).find((p) => !addedSet.has(p));
      const at = nextOld ? S.images.findIndex((x) => x.path === nextOld) : S.images.length;
      S.images.splice(at < 0 ? S.images.length : at, 0, e);
    }
  }
  if (keep) S.ci = Math.max(0, S.images.findIndex((e) => e.path === keep));
  if (added.length) toast(`文件夹里新增了 ${added.length} 张`, 'info', 1800);
  render();
}
function scheduleMerge() {
  clearTimeout(S.watchTimer);
  S.watchTimer = setTimeout(mergeScan, 700);
}

/* ---------------- 筛选视图 ---------------- */
function computeBucket() {
  const g = $('#grid');
  const [r, c] = layout();
  if (!g.clientWidth) return S.bucket;
  const need = Math.max(g.clientWidth / c, g.clientHeight / r) * (window.devicePixelRatio || 1);
  return BUCKETS.find((b) => b >= need) || 2048;
}

function makeCard(e, bucket) {
  const el = h('figure', { class: 'card', draggable: 'true', title: `${e.name}\n${fmtSize(e.size)} | ${fmtTime(e.mtime)}\n拖出窗口可以把图片发给其它软件` });
  el.dataset.path = e.path;
  const badge = isVideo(e) ? '视频' : isGif(e) ? 'GIF' : isHeic(e) ? 'HEIC' : isRaw(e) ? rawLabel(e) : isTiff(e) ? 'TIFF' : '';
  el.innerHTML = `<div class="thumb"><div class="skeleton"></div></div>
    <figcaption></figcaption>${badge ? `<span class="badge">${badge}</span>` : ''}<span class="badge blur" hidden title="清晰度偏低，可能拍糊了">模糊</span>
    <div class="actions"><button data-act="move" title="移动到目标文件夹">${icon('move')}</button><button data-act="delete" title="删除到回收站">${icon('trash')}</button><button data-act="zoom" title="放大查看">${icon('zoom')}</button></div>`;
  el.querySelector('figcaption').textContent = e.name;
  const m = mediaEl(e, isVideo(e) ? origSrc(e) : thumbSrc(e, bucket));
  if (isVideo(e)) {
    m.onloadeddata = () => el.classList.add('loaded');
    // 悬停时静音预览播放
    el.addEventListener('mouseenter', () => m.play().catch(() => {}));
    el.addEventListener('mouseleave', () => { m.pause(); });
  } else {
    m.onload = () => el.classList.add('loaded');
  }
  m.onerror = () => el.classList.add('failed');
  el.querySelector('.thumb').append(m);
  el._bucket = bucket;
  el._mtime = e.mtime;
  return el;
}
/** 复用已经建好的卡片（含已加载的图片），翻页/删除后不会重新加载 */
function cardFor(e, bucket) {
  let el = S.cards.get(e.path);
  if (!el || el._bucket !== bucket || el._mtime !== e.mtime) {
    el = makeCard(e, bucket);
    S.cards.set(e.path, el);
  }
  el.classList.remove('leaving');
  markBlur(el, e);
  return el;
}

function stateBox(iconName, title, text, btn) {
  return h('div', { class: 'state-box' },
    iconName === 'spinner' ? h('div', { class: 'spinner' }) : h('div', { class: 'big-ico', html: icon(iconName) }),
    h('h3', null, title), text ? h('p', null, text) : null, btn || null);
}

function renderGrid() {
  const g = $('#grid');
  const [r, c] = layout();
  g.style.gridTemplateColumns = `repeat(${c}, minmax(0, 1fr))`;
  g.style.gridTemplateRows = `repeat(${r}, minmax(0, 1fr))`;
  S.page = Math.min(Math.max(0, S.page), totalPages() - 1);
  const empty = S.scanning || !S.images.length;
  g.classList.toggle('is-empty', empty);
  if (S.scanning) {
    g.replaceChildren(stateBox('spinner', '正在扫描图片…'));
  } else if (!S.cfg.image_folder) {
    g.replaceChildren(stateBox('folder', '选择一个图片文件夹开始筛选', '也可以直接把文件夹拖进窗口',
      h('button', { class: 'btn primary', onclick: pickSource, html: `${icon('folder')}选择文件夹` })));
  } else if (!S.images.length) {
    g.replaceChildren(stateBox('image', '这个文件夹里没有图片了', S.cfg.image_folder,
      h('button', { class: 'btn', onclick: pickSource, html: `${icon('folder')}换一个文件夹` })));
  } else {
    S.bucket = computeBucket();
    g.replaceChildren(...pageItems().map((e, i) => {
      const el = cardFor(e, S.bucket);
      el.style.setProperty('--i', Math.min(i, 10)); // 启动时卡片依次入场的序号
      return el;
    }));
    // 等缩略图先加载，再在后台给本页和下一页打清晰度分
    const batch = [...pageItems(), ...pageItems(S.page + 1)];
    setTimeout(() => requestSharpness(batch), 300);
  }
  updatePager();
  prefetchAround();
}

/** 预先建好前后一页的卡片，图片在后台加载，翻页时直接显示 */
function prefetchAround() {
  const keep = new Set();
  for (const p of [S.page - 1, S.page, S.page + 1]) {
    for (const e of pageItems(p)) {
      keep.add(e.path);
      if (p !== S.page) cardFor(e, S.bucket);
    }
  }
  for (const k of [...S.cards.keys()]) if (!keep.has(k)) S.cards.delete(k);
}

function updatePager() {
  const tp = totalPages();
  $('#pageLabel').textContent = `第 ${S.page + 1} 页 / 共 ${tp} 页 · ${S.images.length} 张`;
  $('#prevBtn').disabled = S.page <= 0;
  $('#nextBtn').disabled = S.page >= tp - 1;
  $('#undoBtn').disabled = !S.history.length;
  $('#deletePageBtn').disabled = !S.images.length;
  renderStrip();
}

/** 筛选页底栏的分类条：鼠标停在某张图上按 1-9，直接归类到对应文件夹，不用切到分类页 */
function renderStrip() {
  const box = $('#hint');
  const cats = catEntries().slice(0, 9);
  if (!cats.length) {
    box.className = 'hint';
    box.textContent = '左键 移动 · 右键 删除 · 中键 放大 · A / D 翻页 · Backspace / 鼠标侧键 删除本页 · Ctrl+Z 撤销';
    return;
  }
  box.className = 'hint strip';
  box.replaceChildren(h('span', { class: 'strip-tip' }, '悬停 + 数字键归类'),
    ...cats.map(([name, path], i) => {
      const chip = h('span', { class: `strip-cat${isSourceDir(path) ? ' bad' : ''}`, title: isSourceDir(path) ? `${path}\n这就是当前的图片文件夹，归类不会生效` : path },
        h('kbd', null, i + 1), name);
      return chip;
    }));
}
function flashStrip(i) {
  const chip = $('#hint').querySelectorAll('.strip-cat')[i];
  if (!chip) return;
  chip.classList.remove('flash'); void chip.offsetWidth; chip.classList.add('flash');
}

function go(delta) {
  const next = Math.min(Math.max(0, S.page + delta), totalPages() - 1);
  if (next !== S.page) { S.page = next; renderGrid(); }
}

async function fadeOut(paths) {
  let any = false;
  for (const p of paths) {
    const el = S.cards.get(p);
    if (el && el.isConnected) { el.classList.add('leaving'); any = true; }
  }
  if (any) await sleep(170);
}
const unfade = (paths) => paths.forEach((p) => S.cards.get(p)?.classList.remove('leaving'));

/* ---------------- 文件操作 ---------------- */
/** 移动到 dir，成功返回新路径；rename=true 时按拍摄时间重命名 */
async function moveImage(path, dir = S.cfg.target_folder, rename = false) {
  if (!dir) { toast('请先选择目标文件夹', 'warn'); pickTarget(); return false; }
  if (S.busy.has(path)) return false;
  S.busy.add(path);
  try {
    if (S.view === 'filter') await fadeOut([path]);
    const dest = await invoke('move_to', { src: path, dir, rename });
    const [t] = takeEntries([path]);
    if (t) pushHistory({ type: 'move', entry: t.entry, pos: t.pos, dest, page: S.page, ci: S.ci });
    render();
    return dest;
  } catch (e) {
    unfade([path]);
    toast(`移动失败：${e}`, 'error', 4000);
    return false;
  } finally {
    S.busy.delete(path);
  }
}

async function deletePaths(paths) {
  paths = paths.filter((p) => !S.busy.has(p));
  if (!paths.length) return;
  paths.forEach((p) => S.busy.add(p));
  try {
    if (S.view === 'filter') await fadeOut(paths);
    const res = await invoke('recycle', { paths });
    const nameOf = new Map(res.filter((r) => r.name).map((r) => [r.path, r.name]));
    const taken = takeEntries([...nameOf.keys()]);
    if (taken.length) {
      pushHistory({ type: 'delete', items: taken.map((t) => ({ ...t, name: nameOf.get(t.entry.path) })), page: S.page, ci: S.ci });
    }
    const bad = res.filter((r) => r.error);
    if (bad.length) { unfade(bad.map((b) => b.path)); toast(`${bad.length} 张删除失败：${bad[0].error}`, 'error', 4000); }
    render();
  } catch (e) {
    unfade(paths);
    toast(`删除失败：${e}`, 'error', 4000);
  } finally {
    paths.forEach((p) => S.busy.delete(p));
  }
}
const deletePage = () => deletePaths(pageItems().map((e) => e.path));

async function undo() {
  const op = S.history.pop();
  if (!op) { toast('没有可以撤销的操作'); return; }
  try {
    if (op.type === 'move') {
      const p = await invoke('move_back', { from: op.dest, to: op.entry.path });
      insertEntries([{ entry: { ...op.entry, path: p, name: baseName(p) }, pos: op.pos }]);
    } else {
      const res = await invoke('restore', { names: op.items.map((i) => i.name) });
      const back = [];
      res.forEach((r, i) => {
        if (r.path) back.push({ entry: { ...op.items[i].entry, path: r.path, name: baseName(r.path) }, pos: op.items[i].pos });
      });
      insertEntries(back);
      const bad = res.filter((r) => r.error);
      if (bad.length) toast(`${bad.length} 张未能恢复：${bad[0].error}`, 'error', 4000);
    }
    S.page = op.page;
    S.ci = op.ci ?? S.ci;
    toast('已撤销', 'ok', 1400);
    render();
  } catch (e) {
    S.history.push(op);
    toast(`撤销失败：${e}`, 'error', 4000);
  }
}

/* ---------------- 文件夹选择 ---------------- */
function updateChips() {
  for (const [id, key] of [['src', 'image_folder'], ['dst', 'target_folder']]) {
    const v = S.cfg[key];
    $(`#${id}Val`).textContent = v || '未选择';
    $(`#${id}Chip`).classList.toggle('unset', !v);
    $(`#${id}Chip`).title = v || (id === 'src' ? '选择图片文件夹' : '选择目标文件夹');
  }
  $('#dstChip').classList.toggle('conflict', S.conflict);
  if (S.conflict) $('#dstChip').title = `${S.cfg.target_folder}\n目标文件夹和图片文件夹是同一个，左键移动不会生效，请换一个目标文件夹`;
}
/** 路径是否就是当前图片文件夹（只做字符串比较，够用于界面提示；真正的判断在后端） */
const isSourceDir = (p) => !!S.cfg.image_folder && normDir(p) === normDir(S.cfg.image_folder);
async function checkConflict() {
  const { image_folder: a, target_folder: b } = S.cfg;
  S.conflict = !!(a && b) && (normDir(a) === normDir(b) || await invoke('same_dir', { a, b }).catch(() => false));
  updateChips();
  return S.conflict;
}
async function setSource(folder) {
  S.cfg.image_folder = folder;
  S.history = [];
  saveCfg(); updateChips();
  if (await checkConflict()) toast('图片文件夹和目标文件夹是同一个：左键移动不会生效，记得换一个目标文件夹', 'warn', 4200);
  await scan();
}
async function pickSource() {
  const p = await invoke('pick_folder', { title: '选择要筛选的图片文件夹' });
  if (p) await setSource(p);
}
async function pickTarget() {
  const p = await invoke('pick_folder', { title: '选择目标文件夹（筛选出的图片移动到这里）' });
  if (!p) return;
  S.cfg.target_folder = p;
  saveCfg(); updateChips();
  if (await checkConflict()) toast('目标文件夹就是图片文件夹：移动等于原地不动，所以会被拒绝。请换一个目标文件夹', 'warn', 4200);
  else toast('目标文件夹已设置', 'ok', 1400);
}

/* ---------------- 分类视图 ---------------- */
function renderClassifier() {
  const n = S.images.length;
  S.ci = Math.min(Math.max(0, S.ci), Math.max(0, n - 1));
  $('#cCount').textContent = n ? `${S.ci + 1} / ${n}` : '0 / 0';
  const stage = $('#stage');
  const img = $('#stageImg');
  const vid = $('#stageVideo');
  const e = current();
  stage.classList.toggle('empty', !e);
  if (!e) {
    img.removeAttribute('src'); img.dataset.src = ''; img.classList.remove('ready');
    vid.pause(); vid.removeAttribute('src'); vid.dataset.src = ''; vid.classList.remove('ready');
    $('#stageEmpty').replaceChildren(S.scanning ? stateBox('spinner', '正在扫描图片…')
      : stateBox('image', S.cfg.image_folder ? '没有待分类的图片了' : '先选择一个图片文件夹', S.cfg.image_folder || '',
        h('button', { class: 'btn primary', onclick: pickSource, html: `${icon('folder')}选择文件夹` })));
    $('#cInfo').replaceChildren();
  } else if (isVideo(e)) {
    const src = origSrc(e);
    img.classList.remove('ready'); img.dataset.src = '';
    if (vid.dataset.src !== src) {
      vid.dataset.src = src; vid.classList.remove('ready');
      vid.src = src;
      vid.onloadeddata = () => { if (vid.dataset.src === src) vid.classList.add('ready'); };
    }
    fillInfo(e);
    preloadNeighbors();
  } else {
    const src = origSrc(e);
    vid.pause(); vid.classList.remove('ready'); vid.dataset.src = ''; vid.removeAttribute('src');
    if (img.dataset.src !== src) {
      img.dataset.src = src;
      // 先在内存里解码好再换上，避免切换时闪白
      const pre = new Image();
      pre.src = src;
      pre.decode().catch(() => {}).finally(() => {
        if (img.dataset.src === src) { img.src = src; img.classList.add('ready'); }
      });
    }
    fillInfo(e);
    preloadNeighbors();
  }
  renderCats();
  updateStageBlur();
}

function preloadNeighbors() {
  requestSharpness([S.ci, S.ci + 1, S.ci + 2, S.ci - 1].map((i) => S.images[i]).filter(Boolean));
  S.cPre = [S.ci + 1, S.ci + 2, S.ci - 1].map((i) => S.images[i]).filter((e) => e && !isVideo(e)).map((e) => {
    const im = new Image();
    im.src = origSrc(e);
    im.decode().catch(() => {});
    return im;
  });
}

function fillInfo(e) {
  const token = ++S.metaToken;
  const rows = (dims, shot) => [
    ['文件名', e.name], ['尺寸', dims], ['大小', fmtSize(e.size)], e.sharp != null ? ['清晰度', sharpLabel(e)] : null,
    shot ? ['拍摄时间', fmtTime(shot)] : null,
    ['修改时间', fmtTime(e.mtime)], ['路径', e.path],
  ].filter(Boolean).flatMap(([k, v]) => [h('dt', null, k), h('dd', null, v)]);
  $('#cInfo').replaceChildren(...rows('…', e.shot));
  if (isVideo(e)) {
    $('#cInfo').replaceChildren(...rows('视频', null));
    return;
  }
  invoke('image_meta', { path: e.path }).then((m) => {
    const dims = m.width ? `${m.width} × ${m.height}${isRaw(e) ? '（机内预览）' : ''}` : '未知';
    if (token === S.metaToken) $('#cInfo').replaceChildren(...rows(dims, m.shot));
  }).catch(() => {});
}

function catEntries() { return Object.entries(S.cfg.category_folders || {}); }

function renderCats() {
  const list = $('#catList');
  const cats = catEntries();
  if (!cats.length) {
    list.replaceChildren(h('div', { class: 'cat-empty' }, '还没有分类文件夹。', h('br'), '点「添加子文件夹」选一个父文件夹，它下面的每个子文件夹都会变成一个分类。'));
    return;
  }
  list.replaceChildren(...cats.map(([name, path], i) => {
    const del = h('button', { class: 'cat-del', title: '移除这个分类（不会删除文件夹）', html: icon('x') });
    const bad = isSourceDir(path);
    const row = h('div', { class: `cat${bad ? ' bad' : ''}`, title: bad ? `${path}\n这就是当前的图片文件夹，归类不会生效` : `归类到 ${path}` },
      h('kbd', null, i < 9 ? i + 1 : '·'),
      h('div', { class: 'cat-text' }, h('span', { class: 'cat-name' }, name), h('span', { class: 'cat-path' }, bad ? '与图片文件夹相同' : path)),
      del);
    row.onclick = () => classifyTo(i);
    del.onclick = (ev) => {
      ev.stopPropagation();
      delete S.cfg.category_folders[name];
      saveCfg(); renderCats();
    };
    return row;
  }));
}

async function classifyTo(index, path = current()?.path) {
  const cats = catEntries();
  if (!path || index >= cats.length) return;
  const [name, dir] = cats[index];
  if (S.view === 'filter') flashStrip(index);
  else {
    const row = $('#catList').children[index];
    row?.classList.remove('flash'); void row?.offsetWidth; row?.classList.add('flash');
  }
  const rename = !!+S.cfg.rename_on_classify;
  const dest = await moveImage(path, dir, rename);
  if (dest) toast(rename ? `已归类到「${name}」，改名为 ${baseName(dest)}` : `已归类到「${name}」`, 'ok', rename ? 1800 : 1100);
}

function addCategory(name, path) {
  const cats = S.cfg.category_folders;
  if (Object.values(cats).some((p) => normDir(p) === normDir(path))) return false;
  let key = name, n = 2;
  while (key in cats) key = `${name} (${n++})`;
  cats[key] = path;
  return true;
}
async function addCategoryParent() {
  const folder = await invoke('pick_folder', { title: '选择父文件夹（它的子文件夹会成为分类）' });
  if (!folder) return;
  const subs = await invoke('subfolders', { folder });
  if (!subs.length) { toast('这个文件夹没有子文件夹，可以用「添加单个」', 'warn', 3200); return; }
  const added = subs.filter(([n, p]) => addCategory(n, p)).length;
  saveCfg(); renderCats();
  toast(added ? `新增 ${added} 个分类` : '这些子文件夹都已经在列表里了', added ? 'ok' : 'info');
}
async function addCategoryOne() {
  const folder = await invoke('pick_folder', { title: '选择一个分类文件夹' });
  if (!folder) return;
  if (addCategory(baseName(folder), folder)) { saveCfg(); renderCats(); toast('已添加分类', 'ok', 1400); }
  else toast('这个文件夹已经在列表里了');
}

function cStep(d) {
  const n = S.images.length;
  const next = Math.min(Math.max(0, S.ci + d), Math.max(0, n - 1));
  if (next !== S.ci) { S.ci = next; renderClassifier(); }
}

/* ---------------- 放大查看 ---------------- */
function openZoom(path) {
  const e = S.images.find((x) => x.path === path);
  if (!e) return;
  if (isVideo(e)) { openVideo(e); return; }
  const ov = h('div', { class: 'zoom' });
  ov.innerHTML = `<img alt="" draggable="false"><div class="spinner"></div>
    <div class="zoom-bar"><span class="z-name"></span><span class="z-dim"></span><span class="z-pct"></span>
    <span class="z-hint">滚轮缩放 · 拖动平移 · 双击适应窗口 · 0 原始大小 · Esc 关闭</span>
    <button class="icon-btn z-close" title="关闭（Esc）">${icon('x')}</button></div>`;
  $('#layer').append(ov);
  const img = ov.querySelector('img');
  const z = { el: ov, img, s: 1, x: 0, y: 0, w: 0, h: 0, fit: 1 };
  S.zoom = z;
  ov.querySelector('.z-name').textContent = e.name;
  img.onload = () => {
    z.w = img.naturalWidth; z.h = img.naturalHeight;
    img.style.width = `${z.w}px`; img.style.height = `${z.h}px`;
    ov.querySelector('.z-dim').textContent = `${z.w} × ${z.h}`;
    fitZoom();
    ov.classList.add('ready');
  };
  img.onerror = () => { toast('无法打开这张图片', 'error'); closeZoom(); };
  img.src = origSrc(e);

  ov.addEventListener('wheel', (ev) => { ev.preventDefault(); zoomAt(ev.clientX, ev.clientY, Math.exp(-ev.deltaY * 0.0015)); }, { passive: false });
  let drag = null;
  ov.addEventListener('pointerdown', (ev) => {
    if (ev.button !== 0 || ev.target.closest('.zoom-bar')) return;
    drag = { x: ev.clientX - z.x, y: ev.clientY - z.y };
    ov.setPointerCapture(ev.pointerId);
    ov.classList.add('dragging');
  });
  ov.addEventListener('pointermove', (ev) => { if (drag) { z.x = ev.clientX - drag.x; z.y = ev.clientY - drag.y; applyZoom(); } });
  const endDrag = () => { drag = null; ov.classList.remove('dragging'); };
  ov.addEventListener('pointerup', endDrag);
  ov.addEventListener('pointercancel', endDrag);
  ov.addEventListener('dblclick', (ev) => { if (!ev.target.closest('.zoom-bar')) fitZoom(); });
  ov.addEventListener('auxclick', (ev) => { if (ev.button === 1) closeZoom(); });
  ov.addEventListener('contextmenu', (ev) => { ev.preventDefault(); closeZoom(); });
  ov.querySelector('.z-close').onclick = closeZoom;
  z.onResize = () => fitZoom();
  window.addEventListener('resize', z.onResize);
}
/** 视频用系统播放控件全屏播放，不做缩放平移 */
function openVideo(e) {
  const ov = h('div', { class: 'zoom video ready' });
  ov.innerHTML = `<video controls autoplay></video>
    <div class="zoom-bar"><span class="z-name"></span><span class="z-hint">空格 播放/暂停 · Esc / 右键 关闭</span>
    <button class="icon-btn z-close" title="关闭（Esc）">${icon('x')}</button></div>`;
  ov.querySelector('.z-name').textContent = e.name;
  const v = ov.querySelector('video');
  v.src = origSrc(e);
  v.onerror = () => toast('这个视频的编码 WebView 播放不了，可以用「打开」交给系统播放器', 'error', 4000);
  $('#layer').append(ov);
  const z = { el: ov, video: v, onResize: () => {} };
  S.zoom = z;
  ov.addEventListener('auxclick', (ev) => { if (ev.button === 1) closeZoom(); });
  ov.addEventListener('contextmenu', (ev) => { ev.preventDefault(); closeZoom(); });
  ov.querySelector('.z-close').onclick = closeZoom;
}
function applyZoom() {
  const z = S.zoom;
  z.img.style.transform = `translate(${z.x}px, ${z.y}px) scale(${z.s})`;
  z.el.querySelector('.z-pct').textContent = `${Math.round(z.s * 100)}%`;
}
function fitZoom() {
  const z = S.zoom;
  if (!z || !z.w) return;
  const W = innerWidth, H = innerHeight - 64;
  z.fit = Math.min(W / z.w, H / z.h, 1);
  z.s = z.fit; z.x = (W - z.w * z.s) / 2; z.y = (H - z.h * z.s) / 2;
  applyZoom();
}
function zoomAt(cx, cy, factor) {
  const z = S.zoom;
  if (!z || !z.w) return;
  const ns = Math.min(Math.max(z.s * factor, z.fit * 0.25, 0.02), 32);
  const k = ns / z.s;
  z.x = cx - (cx - z.x) * k; z.y = cy - (cy - z.y) * k; z.s = ns;
  applyZoom();
}
function closeZoom() {
  const z = S.zoom;
  if (!z) return;
  window.removeEventListener('resize', z.onResize);
  z.video?.pause();
  z.el.remove();
  S.zoom = null;
}
function zoomKey(e) {
  const cx = innerWidth / 2, cy = (innerHeight - 64) / 2;
  if (e.key === 'Escape') closeZoom();
  else if (S.zoom.video) {
    if (e.key !== ' ' || e.target === S.zoom.video) return;
    S.zoom.video.paused ? S.zoom.video.play() : S.zoom.video.pause();
  }
  else if (e.key === '+' || e.key === '=') zoomAt(cx, cy, 1.25);
  else if (e.key === '-') zoomAt(cx, cy, 0.8);
  else if (e.key === 'r' || e.key === 'R') fitZoom();
  else if (e.key === '0') zoomAt(cx, cy, 1 / S.zoom.s);
  else return;
  e.preventDefault();
}

/* ---------------- 回收站 ---------------- */
async function openRecycle() {
  const st = { items: [], sel: new Set(), active: null };
  const list = h('div', { class: 'r-list' });
  const pvBox = h('div', { class: 'pv' }, '选择左侧的文件预览');
  const meta = h('div', { class: 'r-meta' });
  const body = h('div', { class: 'recycle' }, list, h('div', { class: 'r-preview' }, pvBox, meta));
  const selAll = h('button', { class: 'btn sm' }, '全选');
  const purgeSel = h('button', { class: 'btn sm danger' }, '彻底删除所选');
  const clearAll = h('button', { class: 'btn danger' }, '清空回收站');
  const restoreSel = h('button', { class: 'btn primary', html: `${icon('undo')}恢复所选` });
  const m = openModal({ title: '回收站', iconName: 'trash', wide: true, body, left: [selAll, purgeSel], actions: [clearAll, restoreSel] });
  const titleEl = m.box.querySelector('.modal-head h2');

  function preview(it) {
    st.active = it;
    list.querySelectorAll('.r-row').forEach((r) => r.classList.toggle('active', r._item === it));
    if (!it) { pvBox.replaceChildren('选择左侧的文件预览'); meta.replaceChildren(); return; }
    pvBox.replaceChildren(isVideo(it) ? Object.assign(mediaEl(it, `${protoUrl(it.path)}?s=0&v=${it.mtime}`), { controls: true })
      : h('img', { src: `${protoUrl(it.path)}?s=1024&v=${it.mtime}`, alt: '' }));
    meta.replaceChildren(h('div', null, h('b', null, it.name)), h('div', null, `原位置：${it.original_path || '（没有记录，无法恢复）'}`),
      h('div', null, `删除时间：${it.delete_time || '未知'} · ${fmtSize(it.size)}`));
  }
  function draw() {
    const total = st.items.reduce((s, i) => s + i.size, 0);
    const auto = +S.cfg.recycle_days ? ` · 超过 ${S.cfg.recycle_days} 天自动彻底删除` : '';
    titleEl.textContent = `回收站 · ${st.items.length} 个文件 · ${fmtSize(total)}${auto}`;
    restoreSel.disabled = purgeSel.disabled = !st.sel.size;
    clearAll.disabled = !st.items.length;
    selAll.textContent = st.sel.size && st.sel.size === st.items.length ? '取消全选' : '全选';
    if (!st.items.length) { list.replaceChildren(stateBox('trash', '回收站是空的')); preview(null); return; }
    list.replaceChildren(...st.items.map((it) => {
      const cb = h('input', { type: 'checkbox' });
      cb.checked = st.sel.has(it.name);
      cb.onclick = (ev) => { ev.stopPropagation(); cb.checked ? st.sel.add(it.name) : st.sel.delete(it.name); draw(); };
      const row = h('div', { class: 'r-row' }, cb,
        isVideo(it) ? mediaEl(it, `${protoUrl(it.path)}?s=0&v=${it.mtime}`)
          : h('img', { src: `${protoUrl(it.path)}?s=256&v=${it.mtime}`, alt: '', loading: 'lazy', decoding: 'async' }),
        h('div', { class: 'r-text' }, h('span', { class: 'r-name' }, it.name),
          h('span', { class: 'r-sub' }, `${it.delete_time || '时间未知'} · ${it.original_path || '无原始路径'}`)));
      row._item = it;
      row.onclick = () => preview(it);
      return row;
    }));
    preview(st.items.includes(st.active) ? st.active : st.items[0]);
  }
  async function load() {
    st.items = await invoke('recycle_list');
    const names = new Set(st.items.map((i) => i.name));
    [...st.sel].forEach((n) => { if (!names.has(n)) st.sel.delete(n); });
    draw();
  }
  selAll.onclick = () => {
    if (st.sel.size === st.items.length) st.sel.clear(); else st.items.forEach((i) => st.sel.add(i.name));
    draw();
  };
  restoreSel.onclick = async () => {
    const chosen = st.items.filter((i) => st.sel.has(i.name));
    const res = await invoke('restore', { names: chosen.map((i) => i.name) });
    const folder = normDir(S.cfg.image_folder);
    let back = 0;
    res.forEach((r, i) => {
      if (!r.path) return;
      back++;
      if (folder && normDir(parentDir(r.path)) === folder) {
        S.images.push({ path: r.path, name: baseName(r.path), size: chosen[i].size, mtime: chosen[i].mtime });
      }
    });
    sortImages();
    const bad = res.filter((r) => r.error);
    toast(bad.length ? `恢复 ${back} 个，${bad.length} 个失败：${bad[0].error}` : `已恢复 ${back} 个文件`, bad.length ? 'warn' : 'ok', 3200);
    st.sel.clear();
    await load(); render();
  };
  purgeSel.onclick = async () => {
    if (!(await confirmBox('彻底删除', `确定要彻底删除选中的 ${st.sel.size} 个文件吗？这一步无法撤销。`, '彻底删除', true))) return;
    const n = await invoke('recycle_purge', { names: [...st.sel] });
    st.sel.clear(); toast(`已彻底删除 ${n} 个文件`, 'ok'); await load();
  };
  clearAll.onclick = async () => {
    if (!(await confirmBox('清空回收站', `确定要彻底删除回收站里的全部 ${st.items.length} 个文件吗？这一步无法撤销。`, '全部删除', true))) return;
    const n = await invoke('recycle_purge', { names: null });
    st.sel.clear(); toast(`已彻底删除 ${n} 个文件`, 'ok'); await load();
  };
  await load();
}

/* ---------------- 相似图 ---------------- */
/**
 * 后端给每张图算感知哈希（结果缓存在磁盘，第二次几乎瞬间），哈希距离小的归为一组。
 * 每组默认保留分辨率/体积最大的一张，其余勾选为待删除；删除走回收站，可以 Ctrl+Z 撤销。
 */
async function openSimilar() {
  const pool = S.images.filter((e) => !isVideo(e));
  if (pool.length < 2) { toast('至少要有两张图片才能找相似图', 'warn'); return; }
  const st = { groups: [], del: new Set(), sharpest: new Set() };
  const body = h('div', { class: 'similar' }, stateBox('spinner', `正在比对 ${pool.length} 张图片…`, '第一次会慢一些，结果会缓存下来'));
  const level = h('select', null, ...[[4, '非常像（几乎一样）'], [8, '很像（连拍、转存）'], [12, '比较像（宽松）']]
    .map(([v, t]) => h('option', { value: v }, t)));
  level.value = String([4, 8, 12].includes(+S.cfg.similar_threshold) ? +S.cfg.similar_threshold : 8);
  const delBtn = h('button', { class: 'btn danger solid', html: `${icon('trash')}删除所选` });
  const info = h('span', { class: 'muted' });
  const m = openModal({ title: '相似图', iconName: 'similar', wide: true, body,
    left: [h('span', { class: 'select' }, level), info], actions: [delBtn] });
  const byPath = new Map(pool.map((e) => [e.path, e]));

  function draw() {
    delBtn.disabled = !st.del.size;
    info.textContent = st.groups.length ? `${st.groups.length} 组 · 勾选 ${st.del.size} 张待删除 · 默认保留每组最清晰的一张` : '';
    if (!st.groups.length) { body.replaceChildren(stateBox('similar', '没有找到相似的图片', '可以换成更宽松的相似程度再试')); return; }
    body.replaceChildren(...st.groups.map((g, gi) => h('div', { class: 'sim-group' },
      h('div', { class: 'sim-head' }, `第 ${gi + 1} 组 · ${g.length} 张`),
      h('div', { class: 'sim-row' }, ...g.map((e) => {
        const marked = st.del.has(e.path);
        const cell = h('div', { class: `sim-cell${marked ? ' marked' : ''}`, title: `${e.path}\n点击切换 保留 / 删除 · 中键放大` },
          h('img', { src: thumbSrc(e, 384), alt: '', decoding: 'async' }),
          h('span', { class: 'sim-tag' }, marked ? '删除' : st.sharpest.has(e.path) ? '保留 · 最清晰' : '保留'),
          h('div', { class: 'sim-meta' }, h('b', null, e.name), h('span', null, `${e.dims || ''} ${fmtSize(e.size)}`),
            e.sharp != null ? h('span', { class: isBlurry(e) ? 'sim-blur' : null }, `清晰度 ${sharpLabel(e)}`) : null));
        cell.onclick = () => { marked ? st.del.delete(e.path) : st.del.add(e.path); draw(); };
        cell.onauxclick = (ev) => { if (ev.button === 1) { ev.preventDefault(); openZoom(e.path); } };
        return cell;
      })))));
  }
  async function run() {
    body.replaceChildren(stateBox('spinner', `正在比对 ${pool.length} 张图片…`, '第一次会慢一些，结果会缓存下来'));
    delBtn.disabled = true;
    const groups = await invoke('find_similar', { paths: pool.map((e) => e.path), threshold: +level.value });
    st.groups = groups.map((g) => g.map((p) => byPath.get(p)).filter(Boolean)).filter((g) => g.length > 1);
    // 读尺寸和清晰度：默认保留最清晰的那张；清晰度差不多（5% 以内）时保留像素多、体积大的
    const all = st.groups.flat();
    await Promise.all([requestSharpness(all, true), ...all.map((e) => invoke('image_meta', { path: e.path }).then((mm) => {
      e.px = mm.width * mm.height; e.dims = mm.width ? `${mm.width}×${mm.height}` : '';
    }).catch(() => { e.px = 0; }))]);
    st.del.clear();
    st.sharpest.clear();
    for (const g of st.groups) {
      const best = pickBest(g);
      const top = Math.max(...g.map((e) => e.sharp ?? -1));
      if (top > 0) g.forEach((e) => { if (e.sharp === top) st.sharpest.add(e.path); });
      g.forEach((e) => { if (e !== best) st.del.add(e.path); });
    }
    draw();
  }
  level.onchange = () => { S.cfg.similar_threshold = +level.value; saveCfg(); run().catch((e) => toast(`比对失败：${e}`, 'error')); };
  delBtn.onclick = async () => {
    const paths = [...st.del];
    await deletePaths(paths);
    toast(`已把 ${paths.length} 张放进回收站，可以 Ctrl+Z 撤销`, 'ok', 2600);
    m.close();
  };
  await run();
}

/* ---------------- 设置 ---------------- */
function openSettings() {
  const sel = h('select', null, ...Object.entries(LAYOUTS).map(([n, [r, c]]) => h('option', { value: n }, `${n} 张（${r}×${c}）`)));
  sel.value = String(perPage());
  const delay = h('input', { type: 'number', min: '1', max: '120', step: '0.5' });
  delay.value = S.cfg.privacy_delay;
  // 隐藏到后台快捷键：点进输入框后直接按组合键录入；Backspace 清空表示关闭
  const boss = h('input', { type: 'text', class: 'keycap', readonly: true, placeholder: '未设置（关闭）' });
  boss.value = S.cfg.boss_key || '';
  boss.addEventListener('keydown', (ev) => {
    ev.preventDefault(); ev.stopPropagation();
    if (ev.key === 'Backspace' || ev.key === 'Delete') { boss.value = ''; return; }
    if (['Control', 'Shift', 'Alt', 'Meta'].includes(ev.key)) return;
    const mods = [ev.ctrlKey && 'Ctrl', ev.altKey && 'Alt', ev.shiftKey && 'Shift', ev.metaKey && 'Super'].filter(Boolean);
    if (!mods.length && !/^F\d+$/.test(ev.key)) { toast('快捷键至少要带一个 Ctrl / Alt / Shift（F1-F12 除外）', 'warn'); return; }
    const key = ev.code.startsWith('Key') ? ev.code.slice(3) : ev.code.startsWith('Digit') ? ev.code.slice(5)
      : ev.code === 'Backquote' ? '`' : ev.code === 'Space' ? 'Space' : ev.code;
    boss.value = [...mods, key].join('+');
  });
  const days = h('select', null, ...[[0, '不自动清理'], [7, '7 天'], [15, '15 天'], [30, '30 天'], [90, '90 天']]
    .map(([v, t]) => h('option', { value: v }, t)));
  days.value = String([0, 7, 15, 30, 90].includes(+S.cfg.recycle_days) ? +S.cfg.recycle_days : 30);
  const blur = h('select', null, ...[[0, '关闭'], [1, '宽松：只标明显糊的'], [2, '标准'], [3, '严格：轻微糊也标']]
    .map(([v, t]) => h('option', { value: v }, t)));
  blur.value = String([0, 1, 2, 3].includes(+S.cfg.blur_level) ? +S.cfg.blur_level : 2);
  const ren = h('select', null, h('option', { value: 0 }, '保持原文件名'), h('option', { value: 1 }, '按拍摄时间重命名'));
  ren.value = +S.cfg.rename_on_classify ? '1' : '0';
  const clearBtn = h('button', { class: 'btn sm' }, '清空缩略图缓存');
  clearBtn.onclick = async () => { const n = await invoke('clear_thumbs'); S.cards.clear(); toast(`已清理 ${n} 个缓存文件`, 'ok'); };
  const dataLink = h('span', { class: 'path-link', title: '在资源管理器中打开' }, S.dataDir);
  dataLink.onclick = () => invoke('open_path', { path: S.dataDir });
  const body = h('div', { class: 'form' },
    h('label', { class: 'field' }, h('span', null, '每页显示', h('small', null, '网格的行列数随之变化')), h('span', { class: 'select' }, sel)),
    h('label', { class: 'field' }, h('span', null, '防窥延迟（秒）', h('small', null, '开启防窥后，多久不动鼠标就遮住画面')), delay),
    h('label', { class: 'field' }, h('span', null, '隐藏到后台', h('small', null, '任何时候按下这个快捷键，窗口都会立刻隐藏到后台，再按一次恢复')), boss),
    h('label', { class: 'field' }, h('span', null, '回收站自动清理', h('small', null, '启动时彻底删除放进回收站超过这个天数的文件')), h('span', { class: 'select' }, days)),
    h('label', { class: 'field' }, h('span', null, '模糊提示', h('small', null, '给拍糊的图片加「模糊」角标；相似图默认保留最清晰的一张')), h('span', { class: 'select' }, blur)),
    h('label', { class: 'field' }, h('span', null, '归类时重命名', h('small', null, '改成 2024-03-01_143022.jpg；没有拍摄时间就用修改时间，Ctrl+Z 会恢复原名')), h('span', { class: 'select' }, ren)),
    h('div', { class: 'field' }, h('span', null, '缩略图缓存', h('small', null, '缩略图保存在磁盘上，再次打开同一文件夹几乎瞬间显示')), clearBtn),
    h('div', { class: 'field' }, h('span', null, '数据位置', dataLink)),
    h('div', { class: 'keys' },
      ...[['左键 / 右键 / 中键', '移动 / 删除 / 放大'], ['A / D、← / →', '上一页 / 下一页（分类模式为上一张 / 下一张）'],
        ['Backspace、鼠标侧键', '删除本页全部图片'], ['Ctrl + Z', '撤销上一步（最多 50 步）'],
        ['1 - 9', '分类页归类当前图；筛选页归类鼠标停留的那张'], ['拖动图片', '拖出窗口，发给资源管理器 / 微信 / PS 等软件'],
        [S.cfg.boss_key || '隐藏到后台', '隐藏到后台 / 恢复窗口']]
        .flatMap(([k, v]) => [h('b', null, k), h('span', null, v)])));
  const reset = h('button', { class: 'btn ghost' }, '恢复默认');
  const cancel = h('button', { class: 'btn' }, '取消');
  const save = h('button', { class: 'btn primary' }, '保存');
  const m = openModal({ title: '设置', iconName: 'settings', body, left: [reset], actions: [cancel, save] });
  reset.onclick = () => {
    sel.value = String(DEFAULTS.images_per_page); delay.value = DEFAULTS.privacy_delay;
    boss.value = DEFAULTS.boss_key; days.value = String(DEFAULTS.recycle_days);
    blur.value = String(DEFAULTS.blur_level); ren.value = String(DEFAULTS.rename_on_classify);
  };
  cancel.onclick = () => m.close();
  save.onclick = async () => {
    if (boss.value !== (S.cfg.boss_key || '')) {
      try { await invoke('set_boss_key', { accel: boss.value }); }
      catch (e) {
        invoke('set_boss_key', { accel: S.cfg.boss_key || '' }).catch(() => {});
        toast(String(e), 'error', 4200); return;
      }
      S.cfg.boss_key = boss.value;
    }
    S.cfg.recycle_days = +days.value;
    S.cfg.blur_level = +blur.value;
    S.cfg.rename_on_classify = +ren.value;
    const first = S.page * perPage();
    S.cfg.images_per_page = +sel.value;
    S.cfg.privacy_delay = Math.min(120, Math.max(1, +delay.value || DEFAULTS.privacy_delay));
    S.page = Math.floor(first / perPage());
    saveCfg(); m.close(); render();
    toast('设置已保存', 'ok', 1400);
  };
}

/* ---------------- 工具栏 / 主题 / 防窥 ---------------- */
function applyTheme() {
  const dark = S.cfg.theme === 'dark';
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  $('#themeBtn').innerHTML = icon(dark ? 'sun' : 'moon');
}
function syncToolbar() {
  $('#sortSel').value = String(+S.cfg.sort_option || 0);
  const rev = !!+S.cfg.reverse_sort;
  $('#reverseBtn').innerHTML = icon(rev ? 'sort' : 'sortup');
  $('#reverseBtn').classList.toggle('on', rev);
  $('#reverseBtn').title = rev ? '当前：倒序（点击切换为正序）' : '当前：正序（点击切换为倒序）';
  $('#privacyBtn').classList.toggle('on', !!+S.cfg.privacy_mode);
}
async function resort() {
  const keep = current()?.path;
  if (+S.cfg.sort_option === 3 && S.images.some((e) => e.shot === undefined)) {
    toast('正在读取照片的拍摄时间…', 'info', 1200);
    await ensureShotTimes();
  }
  sortImages();
  S.page = 0;
  S.ci = Math.max(0, S.images.findIndex((e) => e.path === keep));
  saveCfg(); syncToolbar(); render();
}
function switchView(view) {
  if (view === S.view) return;
  if (view === 'classify') S.ci = Math.min(S.page * perPage(), Math.max(0, S.images.length - 1));
  else S.page = Math.floor(S.ci / perPage());
  S.view = view;
  document.querySelectorAll('#tabs button').forEach((b) => b.classList.toggle('active', b.dataset.view === view));
  $('#filterView').classList.toggle('active', view === 'filter');
  $('#classifyView').classList.toggle('active', view === 'classify');
  render();
}
function activity() {
  S.lastAct = Date.now();
  $('#privacy').classList.remove('show');
}

/* ---------------- 事件绑定 ---------------- */
function bind() {
  $('#srcChip').onclick = pickSource;
  $('#dstChip').onclick = pickTarget;
  $('#tabs').onclick = (e) => { const b = e.target.closest('button'); if (b) switchView(b.dataset.view); };
  $('#sortSel').onchange = (e) => { S.cfg.sort_option = +e.target.value; resort(); };
  $('#reverseBtn').onclick = () => { S.cfg.reverse_sort = +S.cfg.reverse_sort ? 0 : 1; resort(); };
  $('#refreshBtn').onclick = () => scan();
  $('#privacyBtn').onclick = () => {
    S.cfg.privacy_mode = +S.cfg.privacy_mode ? 0 : 1;
    saveCfg(); syncToolbar(); activity();
    toast(+S.cfg.privacy_mode ? `防窥已开启：${S.cfg.privacy_delay} 秒不动鼠标会遮住画面` : '防窥已关闭', 'info', 2200);
  };
  $('#themeBtn').onclick = () => { S.cfg.theme = S.cfg.theme === 'dark' ? 'light' : 'dark'; applyTheme(); saveCfg(); };
  $('#recycleBtn').onclick = () => openRecycle().catch((e) => toast(`打开回收站失败：${e}`, 'error'));
  $('#similarBtn').onclick = () => openSimilar().catch((e) => toast(`找相似图失败：${e}`, 'error'));
  $('#settingsBtn').onclick = openSettings;
  $('#prevBtn').onclick = () => go(-1);
  $('#nextBtn').onclick = () => go(1);
  $('#undoBtn').onclick = undo;
  $('#deletePageBtn').onclick = deletePage;

  const grid = $('#grid');
  grid.addEventListener('click', (e) => {
    const card = e.target.closest('.card');
    if (!card) return;
    const p = card.dataset.path;
    const act = e.target.closest('[data-act]');
    if (!act) { moveImage(p); return; }
    e.stopPropagation();
    if (act.dataset.act === 'move') moveImage(p);
    else if (act.dataset.act === 'delete') deletePaths([p]);
    else openZoom(p);
  });
  grid.addEventListener('contextmenu', (e) => {
    const card = e.target.closest('.card');
    if (card) { e.preventDefault(); deletePaths([card.dataset.path]); }
  });
  grid.addEventListener('auxclick', (e) => {
    const card = e.target.closest('.card');
    if (card && e.button === 1) { e.preventDefault(); openZoom(card.dataset.path); }
  });
  // 记住鼠标停在哪张卡片上，用于「悬停 + 数字键」归类
  grid.addEventListener('mouseover', (e) => { S.hoverPath = e.target.closest('.card')?.dataset.path || null; });
  grid.addEventListener('mouseleave', () => { S.hoverPath = null; });
  // 拖出窗口：取消网页内拖动，改由后端发起系统拖放，对方软件收到的是文件
  const dragOut = (path) => {
    if (!path) return;
    S.dragPaths = new Set([path]);
    invoke('start_drag', { paths: [path] }).catch((err) => toast(`拖放失败：${err}`, 'error'));
  };
  grid.addEventListener('dragstart', (e) => {
    e.preventDefault();
    dragOut(e.target.closest?.('.card')?.dataset.path);
  });
  $('#stage').setAttribute('draggable', 'true');
  $('#stage').addEventListener('dragstart', (e) => {
    e.preventDefault();
    if (!e.target.closest('.nav')) dragOut(current()?.path);
  });

  // 分类视图
  $('#cPrev').onclick = () => cStep(-1);
  $('#cNext').onclick = () => cStep(1);
  $('#stage').addEventListener('auxclick', (e) => { if (e.button === 1 && current()) openZoom(current().path); });
  $('#stage').addEventListener('dblclick', (e) => { if (current() && !e.target.closest('.nav')) openZoom(current().path); });
  $('#cOpen').onclick = () => current() && invoke('open_path', { path: current().path });
  $('#cReveal').onclick = () => current() && invoke('reveal', { path: current().path });
  $('#cCopy').onclick = async () => {
    if (!current()) return;
    try { const p = await invoke('copy_to_sub', { path: current().path }); toast(`已复制到 ${p}`, 'ok', 3200); }
    catch (e) { toast(`复制失败：${e}`, 'error'); }
  };
  $('#cDelete').onclick = () => current() && deletePaths([current().path]);
  $('#catAddParent').onclick = () => addCategoryParent().catch((e) => toast(`添加失败：${e}`, 'error'));
  $('#catAddOne').onclick = () => addCategoryOne().catch((e) => toast(`添加失败：${e}`, 'error'));

  // 全局：屏蔽浏览器右键菜单、中键自动滚动、侧键后退
  document.addEventListener('contextmenu', (e) => { if (!(e.target instanceof Element && e.target.closest('input, textarea'))) e.preventDefault(); });
  window.addEventListener('mousedown', (e) => { activity(); if (e.button === 1 || e.button === 3 || e.button === 4) e.preventDefault(); });
  window.addEventListener('mouseup', (e) => {
    if (e.button !== 3 && e.button !== 4) return;
    e.preventDefault();
    if (!S.modals.length && !S.zoom) { if (S.view === 'filter') deletePage(); else if (current()) deletePaths([current().path]); }
  });
  window.addEventListener('mousemove', activity, { passive: true });
  window.addEventListener('wheel', activity, { passive: true });

  document.addEventListener('keydown', (e) => {
    activity();
    if (S.zoom) { zoomKey(e); return; }
    if (S.modals.length) { if (e.key === 'Escape') closeModal(); return; }
    if (e.target instanceof Element && e.target.closest('input, select, textarea')) return;
    const k = e.key.toLowerCase();
    if ((e.ctrlKey || e.metaKey) && k === 'z') { e.preventDefault(); undo(); return; }
    if (e.ctrlKey || e.altKey || e.metaKey || e.repeat && (e.key === 'Backspace' || e.key === 'Delete')) return;
    if (S.view === 'filter') {
      if (k === 'a' || e.key === 'ArrowLeft') go(-1);
      else if (k === 'd' || e.key === 'ArrowRight') go(1);
      else if (e.key === 'Backspace' || e.key === 'Delete') { e.preventDefault(); deletePage(); }
      else if (/^[1-9]$/.test(e.key)) {
        if (!catEntries().length) toast('还没有分类文件夹：到「分类」页添加后，就能在这里悬停按数字键归类', 'info', 3200);
        else if (!S.hoverPath || !S.images.some((x) => x.path === S.hoverPath)) toast('把鼠标停在要归类的图片上，再按数字键', 'info', 1800);
        else if (+e.key <= catEntries().length) classifyTo(+e.key - 1, S.hoverPath);
      }
    } else {
      if (k === 'a' || e.key === 'ArrowLeft') cStep(-1);
      else if (k === 'd' || e.key === 'ArrowRight') cStep(1);
      else if (/^[1-9]$/.test(e.key)) classifyTo(+e.key - 1);
      else if (e.key === 'Backspace' || e.key === 'Delete') { e.preventDefault(); if (current()) deletePaths([current().path]); }
      else if (e.key === ' ' && current()) { e.preventDefault(); openZoom(current().path); }
    }
  });

  let resizeTimer = 0;
  window.addEventListener('resize', () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => { if (S.view === 'filter' && computeBucket() !== S.bucket) renderGrid(); }, 160);
  });

  // 把文件夹（或其中一张图片）拖进窗口 = 设为图片文件夹
  TAURI.event.listen('tauri://drag-drop', async (ev) => {
    const paths = ev.payload?.paths || [];
    const p = paths[0];
    if (!p) return;
    // 自己拖出去又落回窗口里的，忽略
    if (paths.every((x) => S.dragPaths.has(x))) { S.dragPaths.clear(); return; }
    try { await setSource(await invoke('folder_of', { path: p })); toast('已切换图片文件夹', 'ok', 1400); }
    catch (e) { toast(`无法打开：${e}`, 'error'); }
  });
  TAURI.event.listen('folder-changed', (ev) => { if (normDir(ev.payload) === normDir(S.cfg.image_folder)) scheduleMerge(); });
  // 隐藏到后台时暂停所有视频并清掉悬停状态
  TAURI.event.listen('boss', (ev) => {
    if (ev.payload) document.querySelectorAll('video').forEach((v) => v.pause());
    S.hoverPath = null;
  });

  setInterval(() => {
    if (+S.cfg.privacy_mode && Date.now() - S.lastAct > (+S.cfg.privacy_delay || 3) * 1000) $('#privacy').classList.add('show');
  }, 200);
}

async function init() {
  hydrateIcons();
  const env = await invoke('get_env');
  S.dataDir = env.data_dir;
  S.cfg = { ...DEFAULTS, ...env.config };
  if (!S.cfg.category_folders || typeof S.cfg.category_folders !== 'object') S.cfg.category_folders = {};
  if (!LAYOUTS[S.cfg.images_per_page]) S.cfg.images_per_page = DEFAULTS.images_per_page;
  applyTheme(); updateChips(); syncToolbar(); bind();
  requestAnimationFrame(() => requestAnimationFrame(() => document.documentElement.classList.remove('booting')));
  if (env.pruned) toast(`已清理 ${env.pruned} 条失效的回收站记录`, 'info', 3200);
  if (S.cfg.boss_key) {
    invoke('set_boss_key', { accel: S.cfg.boss_key }).catch((e) => toast(`隐藏到后台快捷键没有生效：${e}`, 'warn', 4200));
  }
  if (+S.cfg.recycle_days) {
    invoke('recycle_clean', { days: +S.cfg.recycle_days }).then((n) => {
      if (n) toast(`回收站里 ${n} 个超过 ${S.cfg.recycle_days} 天的文件已彻底删除`, 'info', 3600);
    }).catch(() => {});
  }
  checkConflict();
  await scan();
  window.__splashDone?.();
}

init().catch((e) => {
  window.__splashDone?.();
  document.body.replaceChildren(h('pre', { class: 'fatal' }, `筛图器启动失败：\n${e?.stack || e}`));
});
