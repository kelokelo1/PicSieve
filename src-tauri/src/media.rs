//! 批量并行工具与 EXIF 拍摄时间（相似图哈希在 thumbs.rs，和缩略图共用解码与限流）
use std::{fs, io, path::Path};

/// 把 paths 分成若干块，多线程执行 f，结果顺序与输入一致
pub fn par_map<T: Send>(paths: &[String], f: impl Fn(&Path) -> Option<T> + Sync) -> Vec<Option<T>> {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
    let chunk = paths.len().div_ceil(n).max(1);
    let f = &f;
    std::thread::scope(|s| {
        let hs: Vec<_> = paths
            .chunks(chunk)
            .map(|c| (c.len(), s.spawn(move || c.iter().map(|p| f(Path::new(p))).collect::<Vec<_>>())))
            .collect();
        hs.into_iter()
            .flat_map(|(len, h)| h.join().unwrap_or_else(|_| (0..len).map(|_| None).collect()))
            .collect()
    })
}

/// 解析 "2024:03:01 12:30:00" / "2024-03-01 12:30:00" 为本地时间毫秒
pub fn parse_dt(s: &str) -> Option<i64> {
    use chrono::TimeZone;
    let d: Vec<u32> = s.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
    if d.len() < 6 || d[0] < 1900 {
        return None;
    }
    let nd = chrono::NaiveDate::from_ymd_opt(d[0] as i32, d[1], d[2])?.and_hms_opt(d[3], d[4], d[5])?;
    chrono::Local.from_local_datetime(&nd).earliest().map(|t| t.timestamp_millis())
}

/// EXIF 拍摄时间（DateTimeOriginal，退回 DateTime）；只读文件头，很快
pub fn shot_time(path: &Path) -> Option<i64> {
    if crate::raw::is_raw(path) {
        return crate::raw::exif_info(path).0;
    }
    let mut r = io::BufReader::new(fs::File::open(path).ok()?);
    let ex = exif::Reader::new().read_from_container(&mut r).ok()?;
    let f = ex
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| ex.get_field(exif::Tag::DateTime, exif::In::PRIMARY))?;
    match &f.value {
        exif::Value::Ascii(v) => parse_dt(&String::from_utf8_lossy(v.first()?)),
        _ => None,
    }
}

/// 把哈希按汉明距离分组（并查集），只返回 2 张以上的组，组内和组间都保持输入顺序
pub fn group_similar(hashes: &[Option<u64>], threshold: u32) -> Vec<Vec<usize>> {
    let n = hashes.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for i in 0..n {
        let Some(a) = hashes[i] else { continue };
        for j in i + 1..n {
            if let Some(b) = hashes[j] {
                if (a ^ b).count_ones() <= threshold {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    if ri != rj {
                        parent[rj.max(ri)] = ri.min(rj);
                    }
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for i in 0..n {
        if hashes[i].is_some() {
            let r = find(&mut parent, i);
            groups.entry(r).or_default().push(i);
        }
    }
    groups.into_values().filter(|g| g.len() > 1).collect()
}

/// 归类时用的新文件名：拍摄时间（没有 EXIF 就用修改时间）格式化成 2024-03-01_143022.jpg，扩展名转小写。
/// 同一秒连拍重名时由调用方的 unique_path 加 _1、_2。
pub fn dated_name(path: &Path) -> String {
    use chrono::TimeZone;
    let ms = shot_time(path).or_else(|| fs::metadata(path).ok().map(|m| crate::fsops::mtime_ms(&m)).filter(|&t| t > 0));
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase())).unwrap_or_default();
    match ms.and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single()) {
        Some(t) => format!("{}{ext}", t.format("%Y-%m-%d_%H%M%S")),
        None => crate::fsops::file_name(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_times() {
        assert!(parse_dt("2024:03:01 12:30:00").is_some());
        assert_eq!(parse_dt("2024:03:01 12:30:00"), parse_dt("2024-03-01 12:30:00"));
        assert!(parse_dt("0000:00:00 00:00:00").is_none());
    }

    #[test]
    fn grouping() {
        let h = [Some(0b0000u64), Some(0b0001), None, Some(u64::MAX), Some(0b0011), Some(u64::MAX - 1)];
        assert_eq!(group_similar(&h, 2), vec![vec![0, 1, 4], vec![3, 5]]);
        assert!(group_similar(&h, 0).is_empty());
    }

    #[test]
    fn dated_names() {
        use chrono::TimeZone;
        let d = crate::fsops::temp_dir("dated");
        let p = d.join("IMG_0001.JPG");
        fs::write(&p, b"not really a jpeg").unwrap();
        let t = chrono::Local.with_ymd_and_hms(2024, 3, 1, 14, 30, 22).unwrap();
        let st = std::time::UNIX_EPOCH + std::time::Duration::from_millis(t.timestamp_millis() as u64);
        fs::File::options().write(true).open(&p).unwrap().set_modified(st).unwrap();
        assert_eq!(dated_name(&p), "2024-03-01_143022.jpg", "没有 EXIF 时用修改时间，扩展名转小写");
        fs::write(d.join("2024-03-01_143022.jpg"), b"x").unwrap();
        assert_eq!(crate::fsops::file_name(&crate::fsops::unique_path(&d, &dated_name(&p))), "2024-03-01_143022_1.jpg");
        fs::remove_dir_all(&d).unwrap();
    }
}
