"""无头 UI 冒烟：生成测试图片 + mock 的 __TAURI__，用 headless Edge（与 WebView2 同内核）截图，不弹任何窗口。
用法：py -3.12 tools/ui_smoke.py    产物在 %TEMP%\\picsieve-ui-test（可用环境变量 UI_TEST_OUT 指定）"""
import json, os, shutil, subprocess, colorsys, tempfile
from PIL import Image, ImageDraw

SRC = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src")
OUT = os.environ.get("UI_TEST_OUT") or os.path.join(tempfile.gettempdir(), "picsieve-ui-test")
EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
shutil.rmtree(OUT, ignore_errors=True)
os.makedirs(os.path.join(OUT, "imgs"))
for f in ("styles.css", "app.js"):
    shutil.copy(os.path.join(SRC, f), OUT)

entries = []
sizes = [(1600, 1200), (1200, 1600), (1920, 1080), (1000, 1000), (2400, 1000), (900, 1400)]
for i in range(19):
    w, h = sizes[i % len(sizes)]
    r, g, b = [int(c * 255) for c in colorsys.hsv_to_rgb(i / 19, .45, .92)]
    r2, g2, b2 = [int(c * 255) for c in colorsys.hsv_to_rgb((i / 19 + .15) % 1, .6, .55)]
    im = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(im)
    for y in range(0, h, 8):
        t = y / h
        d.rectangle([0, y, w, y + 8], fill=(int(r * (1 - t) + r2 * t), int(g * (1 - t) + g2 * t), int(b * (1 - t) + b2 * t)))
    d.ellipse([w * .25, h * .3, w * .75, h * .3 + w * .5], fill=(255, 255, 255))
    name = f"IMG_{20240301 + i}.jpg"
    p = os.path.join(OUT, "imgs", name)
    im.save(p, quality=85)
    entries.append({"path": p, "name": name, "size": os.path.getsize(p), "mtime": 1_733_800_000_000 + i * 3_600_000})

mock = """
<script>
window.__ERR = [];
window.addEventListener('error', e => window.__ERR.push(String(e.message)));
window.addEventListener('unhandledrejection', e => window.__ERR.push('reject: ' + (e.reason && e.reason.stack || e.reason)));
const Q = new URLSearchParams(location.search);
const ENTRIES = %s;
const CFG = { image_folder: 'D:\\\\shaituqi_build\\\\ui-test\\\\imgs', target_folder: 'D:\\\\照片\\\\精选', images_per_page: +(Q.get('n') || 8),
  theme: Q.get('theme') || 'light', privacy_mode: 0, category_folders: { '风景': 'D:\\\\照片\\\\风景', '人像': 'D:\\\\照片\\\\人像', '截图': 'D:\\\\照片\\\\截图', '待定': 'D:\\\\照片\\\\待定' } };
window.__CALLS = [];
window.__TAURI__ = {
  core: {
    convertFileSrc: p => 'file:///' + p.replace(/\\\\/g, '/'),
    invoke: async (cmd, args) => {
      window.__CALLS.push(cmd);
      switch (cmd) {
        case 'get_env': return { data_dir: 'C:\\\\PicSieve', config: CFG, pruned: 0 };
        case 'scan': return ENTRIES.map(e => ({ ...e }));
        case 'image_meta': return { width: 1600, height: 1200, size: 1, mtime: 1, shot: 1733700000000 };
        case 'same_dir': return false;
        case 'shot_times': return args.paths.map((p, i) => i %% 3 ? 1733000000000 - i * 1000 : null);
        case 'find_similar': return [ENTRIES.slice(0, 3).map(e => e.path), ENTRIES.slice(5, 7).map(e => e.path)];
        case 'recycle_clean': return 0;
        case 'sharpness': return args.paths.map((p, i) => i %% 4 === 1 ? 12 : 400);
        case 'set_boss_key': case 'watch_folder': case 'start_drag': case 'app_ready': return null;
        case 'move_to': return 'D:\\\\照片\\\\精选\\\\' + args.src.split('\\\\').pop();
        case 'move_back': return args.to;
        case 'recycle': return args.paths.map((p, i) => ({ path: p, name: 'r' + i + '.jpg', error: null }));
        case 'restore': return args.names.map(n => ({ name: n, path: 'D:\\\\x\\\\' + n, error: null }));
        case 'recycle_list': return ENTRIES.slice(0, 6).map((e, i) => ({ name: e.name, path: e.path, original_path: e.path, delete_time: '2026-12-10 11:0' + i + ':00', size: e.size, mtime: e.mtime }));
        default: return null;
      }
    },
  },
  event: { listen: async () => () => {} },
};
window.__ACT = async () => {
  const a = Q.get('act');
  const wait = ms => new Promise(r => setTimeout(r, ms));
  const click = s => document.querySelector(s).click();
  const count = () => document.querySelectorAll('#grid .card').length;
  const steps = [];
  if (a === 'classify') click('#tabs [data-view=classify]');
  if (a === 'recycle') click('#recycleBtn');
  if (a === 'settings') click('#settingsBtn');
  if (a === 'similar') click('#similarBtn');
  if (a === 'zoom') document.querySelector('.card [data-act=zoom]').click();
  if (a === 'hover') document.querySelector('.card').classList.add('force-hover');
  if (a === 'flow') {   // 交互冒烟：右键删除 -> 左键移动 -> 撤销两次 -> 翻页 -> 分类数字键
    const first = () => document.querySelector('#grid .card').dataset.path.split('\\\\').pop();
    steps.push('start ' + first() + ' ' + document.querySelector('#pageLabel').textContent);
    document.querySelector('.card').dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
    await wait(400); steps.push('after delete ' + first() + ' ' + document.querySelector('#pageLabel').textContent);
    document.querySelector('.card').click();
    await wait(400); steps.push('after move ' + first() + ' ' + document.querySelector('#pageLabel').textContent);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true })); await wait(200);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true })); await wait(200);
    steps.push('after 2x undo ' + first() + ' ' + document.querySelector('#pageLabel').textContent);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'd', bubbles: true })); await wait(200);
    steps.push('after D ' + first() + ' ' + document.querySelector('#pageLabel').textContent);
    click('#tabs [data-view=classify]'); await wait(200);
    steps.push('classify ' + document.querySelector('#cCount').textContent);
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '2', bubbles: true })); await wait(300);
    steps.push('after key 2 ' + document.querySelector('#cCount').textContent);
    // 回到筛选页：悬停第 2 张按 1，应归类掉这一张
    click('#tabs [data-view=filter]'); await wait(200);
    const second = document.querySelectorAll('#grid .card')[1];
    second.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    const target = second.dataset.path.split('\\\\').pop();
    document.dispatchEvent(new KeyboardEvent('keydown', { key: '1', bubbles: true })); await wait(400);
    steps.push('hover-key moved ' + target + ' gone=' + ![...document.querySelectorAll('#grid .card')].some(c => c.dataset.path.endsWith(target)) + ' ' + document.querySelector('#pageLabel').textContent);
    steps.push('strip ' + document.querySelectorAll('#hint .strip-cat').length);
    document.querySelector('#sortSel').value = '3'; document.querySelector('#sortSel').dispatchEvent(new Event('change')); await wait(300);
    steps.push('shot sort first ' + first());
  }
  await wait(700);
  const report = { errors: window.__ERR, calls: [...new Set(window.__CALLS)], cards: count(),
    blur: document.querySelectorAll('#grid .badge.blur:not([hidden])').length,
    splashLeft: !!document.getElementById('splash'), splashing: document.documentElement.classList.contains('splashing'),
    simTags: [...document.querySelectorAll('.sim-tag')].map(t => t.textContent).join('|'),
    loaded: document.querySelectorAll('#grid .card.loaded').length, page: document.querySelector('#pageLabel').textContent, steps };
  document.body.setAttribute('data-report', JSON.stringify(report));
};
setTimeout(() => window.__ACT(), 900);
</script>
""" % json.dumps(entries, ensure_ascii=False)

html = open(os.path.join(SRC, "index.html"), encoding="utf-8-sig").read()
html = html.replace('<script src="app.js"></script>', mock + '<script src="app.js"></script>')
# 无头模式下合成器动画走真实时间，截图会截到过渡中间：测试页关闭动画
html += ("<style>*,*::before,*::after{transition:none!important;animation:none!important}"
         ".card.force-hover{transform:translateY(-2px);border-color:var(--primary);"
         "box-shadow:0 0 0 3px var(--primary-2),var(--shadow)}.card.force-hover .actions{opacity:1;transform:translate(-50%,0)}</style>")
open(os.path.join(OUT, "index.html"), "w", encoding="utf-8").write(html)

shots = [("light", "theme=light&act=hover"), ("dark", "theme=dark&n=12"), ("classify", "theme=light&act=classify"),
         ("recycle", "theme=dark&act=recycle"), ("settings", "theme=light&act=settings"), ("zoom", "theme=light&act=zoom"),
         ("similar", "theme=light&act=similar"), ("flow", "theme=light&act=flow")]
url0 = "file:///" + OUT.replace("\\", "/") + "/index.html?"
for name, q in shots:
    common = [EDGE, "--headless=new", "--disable-gpu", "--hide-scrollbars", f"--user-data-dir={os.path.join(OUT, 'profile')}",
              "--allow-file-access-from-files", "--window-size=1600,960", "--virtual-time-budget=8000", "--no-first-run"]
    subprocess.run(common + [f"--screenshot={os.path.join(OUT, name + '.png')}", url0 + q], capture_output=True, timeout=120)
    dom = subprocess.run(common + ["--dump-dom", url0 + q], capture_output=True, timeout=120).stdout.decode("utf-8", "replace")
    i = dom.find('data-report="')
    rep = dom[i + 13: dom.find('"', i + 13)].replace("&quot;", '"') if i >= 0 else "NO REPORT"
    print(name, rep[:900])
