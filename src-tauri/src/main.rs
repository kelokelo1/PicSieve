#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod fsops;
mod media;
mod raw;
mod recycle;
mod thumbs;

use serde::Serialize;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};
use tauri::{window::Color, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

struct AppState {
    data_dir: PathBuf,
    pruned: usize,
    recycle: Mutex<recycle::RecycleBin>,
    thumbs: Arc<thumbs::Thumbs>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
}

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// 数据目录：放在程序旁边（config.json / 回收站 / recycle_map.json）；
/// 程序目录不可写时退回 %LOCALAPPDATA%\shaituqi
fn app_data_dir() -> PathBuf {
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        let probe = dir.join(".write_probe");
        if fs::write(&probe, b"").is_ok() {
            let _ = fs::remove_file(probe);
            return dir;
        }
    }
    let dir = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("shaituqi");
    let _ = fs::create_dir_all(&dir);
    dir
}

#[derive(Serialize)]
struct EnvInfo {
    data_dir: String,
    config: Value,
    pruned: usize,
}

#[tauri::command]
fn get_env(state: State<'_, AppState>) -> EnvInfo {
    EnvInfo {
        data_dir: state.data_dir.to_string_lossy().into_owned(),
        config: config::load(&state.data_dir.join("config.json")),
        pruned: state.pruned,
    }
}

#[tauri::command]
async fn save_config(config: Value, state: State<'_, AppState>) -> CmdResult<()> {
    config::save(&state.data_dir.join("config.json"), &config).map_err(err)
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, title: Option<String>) -> CmdResult<Option<String>> {
    let mut dialog = app.dialog().file();
    if let Some(t) = title {
        dialog = dialog.set_title(t);
    }
    Ok(dialog
        .blocking_pick_folder()
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned()))
}

/// 拖进窗口的是文件时取其所在文件夹
#[tauri::command]
async fn folder_of(path: String) -> CmdResult<String> {
    let p = PathBuf::from(&path);
    if p.is_dir() {
        Ok(path)
    } else {
        p.parent().map(|d| d.to_string_lossy().into_owned()).ok_or_else(|| "无效路径".to_string())
    }
}

#[tauri::command]
async fn scan(folder: String) -> CmdResult<Vec<fsops::ImgEntry>> {
    fsops::scan(Path::new(&folder)).map_err(err)
}

#[tauri::command]
fn same_dir(a: String, b: String) -> bool {
    fsops::same_dir(Path::new(&a), Path::new(&b))
}

/// 移动到 dir；rename=true 时按拍摄时间重命名（分类时可选）
#[tauri::command]
async fn move_to(src: String, dir: String, rename: Option<bool>) -> CmdResult<String> {
    let src = PathBuf::from(src);
    let dir = PathBuf::from(dir);
    if !src.is_file() {
        return Err(format!("找不到文件：{}", src.display()));
    }
    if src.parent().is_some_and(|p| fsops::same_dir(p, &dir)) {
        return Err("目标文件夹就是图片所在的文件夹，请换一个目标文件夹".into());
    }
    fs::create_dir_all(&dir).map_err(err)?;
    let name = if rename.unwrap_or(false) { media::dated_name(&src) } else { fsops::file_name(&src) };
    let dest = fsops::unique_path(&dir, &name);
    fsops::move_file(&src, &dest).map_err(err)?;
    Ok(dest.to_string_lossy().into_owned())
}

/// 撤销移动：把文件从 from 搬回 to（to 已被占用则加序号）
#[tauri::command]
async fn move_back(from: String, to: String) -> CmdResult<String> {
    let from = PathBuf::from(from);
    let to = PathBuf::from(to);
    let parent = to.parent().map(Path::to_path_buf).unwrap_or_default();
    fs::create_dir_all(&parent).map_err(err)?;
    let dest = if to.exists() { fsops::unique_path(&parent, &fsops::file_name(&to)) } else { to };
    fsops::move_file(&from, &dest).map_err(err)?;
    Ok(dest.to_string_lossy().into_owned())
}

#[derive(Serialize)]
struct RecycleOutcome {
    path: String,
    name: Option<String>,
    error: Option<String>,
}

/// 批量删除到回收站：单张失败不影响其它
#[tauri::command]
async fn recycle(paths: Vec<String>, state: State<'_, AppState>) -> CmdResult<Vec<RecycleOutcome>> {
    let mut bin = state.recycle.lock().map_err(err)?;
    let out = paths
        .into_iter()
        .map(|p| match bin.recycle(Path::new(&p)) {
            Ok(name) => RecycleOutcome { path: p, name: Some(name), error: None },
            Err(e) => RecycleOutcome { path: p, name: None, error: Some(e.to_string()) },
        })
        .collect();
    bin.save().map_err(err)?;
    Ok(out)
}

#[derive(Serialize)]
struct RestoreOutcome {
    name: String,
    path: Option<String>,
    error: Option<String>,
}

#[tauri::command]
async fn restore(names: Vec<String>, state: State<'_, AppState>) -> CmdResult<Vec<RestoreOutcome>> {
    let mut bin = state.recycle.lock().map_err(err)?;
    let out = names
        .into_iter()
        .map(|n| match bin.restore(&n) {
            Ok(p) => RestoreOutcome { name: n, path: Some(p.to_string_lossy().into_owned()), error: None },
            Err(e) => RestoreOutcome { name: n, path: None, error: Some(e.to_string()) },
        })
        .collect();
    bin.save().map_err(err)?;
    Ok(out)
}

#[tauri::command]
async fn recycle_list(state: State<'_, AppState>) -> CmdResult<Vec<recycle::RecycleItem>> {
    Ok(state.recycle.lock().map_err(err)?.list())
}

#[tauri::command]
async fn recycle_purge(names: Option<Vec<String>>, state: State<'_, AppState>) -> CmdResult<usize> {
    Ok(state.recycle.lock().map_err(err)?.purge(names))
}

/// 自动清理：彻底删除放进回收站超过 days 天的文件（days=0 不清理）
#[tauri::command]
async fn recycle_clean(days: u32, state: State<'_, AppState>) -> CmdResult<usize> {
    if days == 0 {
        return Ok(0);
    }
    Ok(state.recycle.lock().map_err(err)?.clean_older(days))
}

#[tauri::command]
async fn recycle_stats(state: State<'_, AppState>) -> CmdResult<(usize, u64)> {
    Ok(state.recycle.lock().map_err(err)?.stats())
}

#[derive(Serialize)]
struct ImageMeta {
    width: u32,
    height: u32,
    size: u64,
    mtime: i64,
    shot: Option<i64>,
}

/// 只读文件头拿尺寸和拍摄时间，不解码整张图
#[tauri::command]
async fn image_meta(path: String) -> CmdResult<ImageMeta> {
    let meta = fs::metadata(&path).map_err(err)?;
    let p = Path::new(&path);
    let (width, height) = thumbs::dimensions(p).unwrap_or((0, 0));
    Ok(ImageMeta { width, height, size: meta.len(), mtime: fsops::mtime_ms(&meta), shot: media::shot_time(p) })
}

/// 批量读 EXIF 拍摄时间（按拍摄时间排序用），读不到的返回 null
#[tauri::command]
async fn shot_times(paths: Vec<String>) -> Vec<Option<i64>> {
    tauri::async_runtime::spawn_blocking(move || media::par_map(&paths, media::shot_time)).await.unwrap_or_default()
}

/// 相似图检测：感知哈希距离 ≤ threshold 的归为一组，返回每组的路径
#[tauri::command]
async fn find_similar(paths: Vec<String>, threshold: u32, state: State<'_, AppState>) -> CmdResult<Vec<Vec<String>>> {
    let thumbs = state.thumbs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let hashes = media::par_map(&paths, |p| thumbs.hash_of(p));
        thumbs.save_hashes();
        media::group_similar(&hashes, threshold.min(20))
            .into_iter()
            .map(|g| g.into_iter().map(|i| paths[i].clone()).collect())
            .collect()
    })
    .await
    .map_err(err)
}

/// 批量清晰度分数（越大越清晰，结果缓存在磁盘）；视频/解不了的返回 null
#[tauri::command]
async fn sharpness(paths: Vec<String>, state: State<'_, AppState>) -> CmdResult<Vec<Option<f32>>> {
    let thumbs = state.thumbs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let out = media::par_map(&paths, |p| thumbs.sharpness_of(p));
        thumbs.save_hashes();
        out
    })
    .await
    .map_err(err)
}

/// 复制一份到图片所在目录的「复制」子文件夹
#[tauri::command]
async fn copy_to_sub(path: String) -> CmdResult<String> {
    let src = PathBuf::from(&path);
    let dir = src.parent().ok_or("无效路径")?.join("复制");
    fs::create_dir_all(&dir).map_err(err)?;
    let dest = fsops::unique_path(&dir, &fsops::file_name(&src));
    fs::copy(&src, &dest).map_err(err)?;
    Ok(dest.to_string_lossy().into_owned())
}

#[tauri::command]
async fn open_path(path: String) -> CmdResult<()> {
    Command::new("explorer").arg(path).spawn().map(|_| ()).map_err(err)
}

#[tauri::command]
async fn reveal(path: String) -> CmdResult<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        Command::new("explorer").raw_arg(format!("/select,\"{path}\"")).spawn().map(|_| ()).map_err(err)
    }
    #[cfg(not(windows))]
    {
        let dir = Path::new(&path).parent().map(Path::to_path_buf).unwrap_or_default();
        Command::new("xdg-open").arg(dir).spawn().map(|_| ()).map_err(err)
    }
}

/// 列出第一层子文件夹，用于批量添加分类
#[tauri::command]
async fn subfolders(folder: String) -> CmdResult<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = fs::read_dir(&folder)
        .map_err(err)?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| (fsops::file_name(&e.path()), e.path().to_string_lossy().into_owned()))
        .filter(|(n, _)| n != "复制")
        .collect();
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    Ok(out)
}

#[tauri::command]
async fn clear_thumbs(state: State<'_, AppState>) -> CmdResult<usize> {
    Ok(state.thumbs.clear())
}

/// 监听图片文件夹：有新增/删除/改名时通知前端（前端做防抖与合并，不会打乱当前页）
#[tauri::command]
fn watch_folder(folder: String, app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    use notify::{EventKind, RecursiveMode, Watcher};
    let mut slot = state.watcher.lock().map_err(err)?;
    *slot = None;
    if folder.is_empty() || !Path::new(&folder).is_dir() {
        return Ok(());
    }
    let tag = folder.clone();
    let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            if matches!(ev.kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_)) {
                let _ = app.emit("folder-changed", &tag);
            }
        }
    })
    .map_err(err)?;
    w.watch(Path::new(&folder), RecursiveMode::NonRecursive).map_err(err)?;
    *slot = Some(w);
    Ok(())
}

/// 隐藏到后台：注册全局快捷键（空字符串表示关闭）
#[tauri::command]
fn set_boss_key(accel: String, app: tauri::AppHandle) -> CmdResult<()> {
    let gs = app.global_shortcut();
    gs.unregister_all().map_err(err)?;
    let accel = accel.trim();
    if accel.is_empty() {
        return Ok(());
    }
    gs.register(accel).map_err(|e| format!("快捷键 {accel} 注册失败（格式不对或被其它程序占用）：{e}"))
}

fn toggle_main(app: &tauri::AppHandle) {
    let Some(w) = app.get_webview_window("main") else { return };
    if w.is_visible().unwrap_or(true) && !w.is_minimized().unwrap_or(false) {
        let _ = app.emit("boss", true);
        let _ = w.hide();
    } else {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        let _ = app.emit("boss", false);
    }
}

/// 前端把启动画面画好后调用：这时才显示窗口，用户看到的第一帧就是启动画面，没有白屏
#[tauri::command]
fn app_ready(window: tauri::WebviewWindow) {
    if window.is_visible().unwrap_or(false) {
        return;
    }
    let _ = window.show();
    if !window.is_maximized().unwrap_or(true) {
        let _ = window.maximize();
    }
    let _ = window.set_focus();
}

/// 把图片拖到其它软件（资源管理器、微信、PS…）：发起系统原生拖放，对方收到的是文件副本
#[tauri::command]
fn start_drag(paths: Vec<String>, window: tauri::WebviewWindow) -> CmdResult<()> {
    let files: Vec<PathBuf> = paths.iter().map(PathBuf::from).filter(|p| p.is_file()).collect();
    let first = files.first().cloned().ok_or("文件不存在")?;
    let preview = thumbs::drag_preview(&first).unwrap_or_else(|| include_bytes!("../../src/icon.png").to_vec());
    let w = window.clone();
    window
        .run_on_main_thread(move || {
            let _ = drag::start_drag(
                &w,
                drag::DragItem::Files(files),
                drag::Image::Raw(preview),
                |_result, _pos| {},
                drag::Options { skip_animatation_on_cancel_or_failure: true, ..Default::default() },
            );
        })
        .map_err(err)
}

fn main() {
    let data_dir = app_data_dir();
    let mut bin = recycle::RecycleBin::open(data_dir.join("回收站"), data_dir.join("recycle_map.json"));
    let pruned = bin.prune();
    let thumbs = Arc::new(thumbs::Thumbs::new(data_dir.join("cache").join("thumbs")));
    let proto_thumbs = thumbs.clone();
    // 启动前就按保存的主题决定窗口底色，并在页面脚本运行前告诉前端主题，深色启动不会先闪浅色
    let dark = config::load(&data_dir.join("config.json")).get("theme").and_then(Value::as_str) == Some("dark");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, ev| {
                    if ev.state == ShortcutState::Pressed {
                        toggle_main(app);
                    }
                })
                .build(),
        )
        .manage(AppState { data_dir, pruned, recycle: Mutex::new(bin), thumbs, watcher: Mutex::new(None) })
        .setup(move |app| {
            let cfg = app.config().app.windows.iter().find(|w| w.label == "main").cloned().ok_or("缺少 main 窗口配置")?;
            let (bg, theme) = if dark { (Color(13, 15, 19, 255), "dark") } else { (Color(243, 244, 248, 255), "light") };
            let window = tauri::WebviewWindowBuilder::from_config(app.handle(), &cfg)?
                .background_color(bg)
                .initialization_script(format!("window.__BOOT_THEME = '{theme}';"))
                .build()?;
            // 保险：前端万一没调用 app_ready（脚本出错），2.5 秒后也把窗口显示出来
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(2500));
                if !window.is_visible().unwrap_or(true) {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            });
            Ok(())
        })
        .register_asynchronous_uri_scheme_protocol("thumb", move |_ctx, request, responder| {
            let thumbs = proto_thumbs.clone();
            tauri::async_runtime::spawn_blocking(move || responder.respond(thumbs::serve(&thumbs, &request)));
        })
        .invoke_handler(tauri::generate_handler![
            get_env,
            save_config,
            pick_folder,
            folder_of,
            scan,
            same_dir,
            move_to,
            move_back,
            recycle,
            restore,
            recycle_list,
            recycle_purge,
            recycle_clean,
            recycle_stats,
            image_meta,
            shot_times,
            find_similar,
            sharpness,
            copy_to_sub,
            open_path,
            reveal,
            subfolders,
            clear_thumbs,
            watch_folder,
            set_boss_key,
            start_drag,
            app_ready
        ])
        .run(tauri::generate_context!())
        .expect("筛图器启动失败");
}
