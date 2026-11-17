use crate::{config, fsops};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

/// recycle_map.json 的条目格式
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MapEntry {
    pub original_path: String,
    #[serde(default)]
    pub delete_time: String,
}

#[derive(Serialize, Debug)]
pub struct RecycleItem {
    pub name: String,
    pub path: String,
    pub original_path: String,
    pub delete_time: String,
    pub size: u64,
    pub mtime: i64,
}

pub struct RecycleBin {
    pub dir: PathBuf,
    map_file: PathBuf,
    map: BTreeMap<String, MapEntry>,
}

fn not_found(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, msg)
}

/// 回收站内文件名只能是单层名字，防止前端传入 ..\ 之类的路径
fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "非法的回收站文件名"));
    }
    Ok(())
}

impl RecycleBin {
    pub fn open(dir: PathBuf, map_file: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let map = fs::read_to_string(&map_file)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self { dir, map_file, map }
    }

    /// 清掉回收站里已经不存在对应文件的记录
    pub fn prune(&mut self) -> usize {
        let before = self.map.len();
        let dir = self.dir.clone();
        self.map.retain(|k, _| dir.join(k).is_file());
        let removed = before - self.map.len();
        if removed > 0 {
            let _ = self.save();
        }
        removed
    }

    pub fn save(&self) -> io::Result<()> {
        config::write_atomic(&self.map_file, serde_json::to_string_pretty(&self.map)?.as_bytes())
    }

    /// 把文件移入回收站，返回回收站内的文件名（调用方批量结束后再 save）
    pub fn recycle(&mut self, src: &Path) -> io::Result<String> {
        if !src.is_file() {
            return Err(not_found(format!("找不到文件：{}", src.display())));
        }
        let name = fsops::file_name(src);
        let mut target = self.dir.join(&name);
        if target.exists() {
            let p = Path::new(&name);
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let ext = p
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
            target = fsops::unique_path(&self.dir, &format!("{stem}_{stamp}{ext}"));
        }
        fsops::move_file(src, &target)?;
        let recycled = fsops::file_name(&target);
        self.map.insert(
            recycled.clone(),
            MapEntry {
                original_path: src.to_string_lossy().into_owned(),
                delete_time: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            },
        );
        Ok(recycled)
    }

    /// 恢复到原位置；原位置已有同名文件时自动加序号
    pub fn restore(&mut self, name: &str) -> io::Result<PathBuf> {
        check_name(name)?;
        let src = self.dir.join(name);
        if !src.is_file() {
            return Err(not_found(format!("回收站里已没有 {name}")));
        }
        let entry = self
            .map
            .get(name)
            .cloned()
            .ok_or_else(|| not_found(format!("{name} 没有原始路径记录")))?;
        let orig = PathBuf::from(&entry.original_path);
        let parent = orig.parent().map(Path::to_path_buf).unwrap_or_default();
        fs::create_dir_all(&parent)?;
        let dest = if orig.exists() {
            fsops::unique_path(&parent, &fsops::file_name(&orig))
        } else {
            orig
        };
        fsops::move_file(&src, &dest)?;
        self.map.remove(name);
        Ok(dest)
    }

    /// 彻底删除；names 为 None 表示清空整个回收站
    pub fn purge(&mut self, names: Option<Vec<String>>) -> usize {
        let names = names.unwrap_or_else(|| self.list().into_iter().map(|i| i.name).collect());
        let mut removed = 0;
        for name in names {
            if check_name(&name).is_err() {
                continue;
            }
            let p = self.dir.join(&name);
            if p.is_file() && fs::remove_file(&p).is_ok() {
                removed += 1;
            }
            if !p.exists() {
                self.map.remove(&name);
            }
        }
        let _ = self.save();
        removed
    }

    pub fn list(&self) -> Vec<RecycleItem> {
        let mut items: Vec<RecycleItem> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok().filter(|m| m.is_file())?;
                let path = e.path();
                let name = fsops::file_name(&path);
                let entry = self.map.get(&name);
                Some(RecycleItem {
                    original_path: entry.map(|m| m.original_path.clone()).unwrap_or_default(),
                    delete_time: entry.map(|m| m.delete_time.clone()).unwrap_or_default(),
                    path: path.to_string_lossy().into_owned(),
                    size: meta.len(),
                    mtime: fsops::mtime_ms(&meta),
                    name,
                })
            })
            .collect();
        items.sort_by(|a, b| b.delete_time.cmp(&a.delete_time).then(b.mtime.cmp(&a.mtime)));
        items
    }

    /// 彻底删除删除时间早于 days 天的文件（没有删除时间记录的不动）
    pub fn clean_older(&mut self, days: u32) -> usize {
        let cutoff = chrono::Local::now().timestamp_millis() - days as i64 * 86_400_000;
        let old: Vec<String> = self
            .map
            .iter()
            .filter(|(_, e)| crate::media::parse_dt(&e.delete_time).is_some_and(|t| t < cutoff))
            .map(|(k, _)| k.clone())
            .collect();
        if old.is_empty() {
            return 0;
        }
        self.purge(Some(old))
    }

    pub fn stats(&self) -> (usize, u64) {
        let l = self.list();
        (l.len(), l.iter().map(|i| i.size).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycle_restore_roundtrip() {
        let d = fsops::temp_dir("recycle");
        let pics = d.join("pics");
        fs::create_dir_all(&pics).unwrap();
        // 模拟残留记录：映射里有记录但文件早已不在
        fs::create_dir_all(d.join("bin")).unwrap();
        fs::write(
            d.join("map.json"),
            r#"{"ghost.png":{"original_path":"C:/x/ghost.png","delete_time":"2024-01-01 00:00:00"}}"#,
        )
        .unwrap();
        let mut bin = RecycleBin::open(d.join("bin"), d.join("map.json"));
        assert_eq!(bin.prune(), 1);

        fs::write(pics.join("a.jpg"), b"first").unwrap();
        let n1 = bin.recycle(&pics.join("a.jpg")).unwrap();
        fs::write(pics.join("a.jpg"), b"second").unwrap();
        let n2 = bin.recycle(&pics.join("a.jpg")).unwrap();
        assert_ne!(n1, n2, "同名文件进回收站不能互相覆盖");
        bin.save().unwrap();
        assert_eq!(bin.list().len(), 2);

        let back1 = bin.restore(&n1).unwrap();
        assert_eq!(back1, pics.join("a.jpg"));
        let back2 = bin.restore(&n2).unwrap();
        assert_eq!(fsops::file_name(&back2), "a_1.jpg", "原位置被占用时加序号");
        assert!(bin.restore("..\\evil").is_err());
        assert!(bin.list().is_empty());

        fs::write(pics.join("b.png"), b"b").unwrap();
        bin.recycle(&pics.join("b.png")).unwrap();
        assert_eq!(bin.purge(None), 1);
        assert!(bin.list().is_empty());
        fs::remove_dir_all(&d).unwrap();
    }
}
