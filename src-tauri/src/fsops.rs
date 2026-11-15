use serde::Serialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// 常用格式 + 专业格式（相机 RAW 的扩展名单独列在 raw::RAW_EXTS）
pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "avif", "heic", "heif", "tif", "tiff", "mp4", "mov", "webm", "m4v",
];

#[derive(Serialize, Clone, Debug)]
pub struct ImgEntry {
    pub path: String,
    pub name: String,
    pub size: u64,
    /// 修改时间（毫秒时间戳）
    pub mtime: i64,
}

pub fn is_image(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
        || crate::raw::is_raw(p)
}

pub fn mtime_ms(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 扫描文件夹第一层的图片（排序交给前端，按名称/时间/大小即时切换不用重扫）
pub fn scan(folder: &Path) -> io::Result<Vec<ImgEntry>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(folder)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_image(&path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        out.push(ImgEntry {
            name: file_name(&path),
            path: path.to_string_lossy().into_owned(),
            size: meta.len(),
            mtime: mtime_ms(&meta),
        });
    }
    Ok(out)
}

/// 目标文件夹里已有同名文件时，依次尝试 name_1.ext、name_2.ext ...
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|i| dir.join(format!("{stem}_{i}{ext}")))
        .find(|c| !c.exists())
        .expect("unique_path 无限序列必有结果")
}

/// 移动文件：同盘直接 rename；跨盘复制后删源，删源失败则撤掉副本，绝不产生重复文件
pub fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("目标已存在：{}", dst.display()),
        ));
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            if !src.is_file() {
                return Err(e);
            }
            fs::copy(src, dst)?;
            if let Err(e2) = fs::remove_file(src) {
                let _ = fs::remove_file(dst);
                return Err(e2);
            }
            Ok(())
        }
    }
}

pub fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
pub fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "shaituqi_test_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_and_move() {
        let d = temp_dir("fsops");
        let src_dir = d.join("src");
        let dst_dir = d.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("a.png"), b"1").unwrap();
        fs::write(src_dir.join("note.txt"), b"x").unwrap();
        fs::write(dst_dir.join("a.png"), b"old").unwrap();

        let scanned = scan(&src_dir).unwrap();
        assert_eq!(scanned.len(), 1, "只扫描图片");

        let dest = unique_path(&dst_dir, "a.png");
        assert_eq!(file_name(&dest), "a_1.png");
        move_file(&src_dir.join("a.png"), &dest).unwrap();
        assert!(!src_dir.join("a.png").exists());
        assert_eq!(fs::read(dst_dir.join("a.png")).unwrap(), b"old", "不能覆盖已有文件");
        assert!(move_file(&dest, &dst_dir.join("a.png")).is_err(), "目标存在时拒绝移动");
        assert!(same_dir(&src_dir, &d.join("src").join("..").join("src")));
        fs::remove_dir_all(&d).unwrap();
    }
}
