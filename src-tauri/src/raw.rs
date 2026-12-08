//! 相机 RAW 支持。
//!
//! 不做去马赛克（几千万像素的传感器数据解一张要好几秒），而是取出相机写在 RAW 里的 JPEG 预览图：
//! 绝大多数相机会嵌入一张全尺寸或接近全尺寸的预览，和机身屏幕上看到的效果一致，筛图完全够用。
//!
//! - TIFF 结构的 RAW（DNG / CR2 / NEF / ARW / PEF / SRW / ORF / RW2 …）：按 IFD 精确定位预览图，只读需要的几段。
//! - RAF（富士）：文件头里直接写着预览图的位置。
//! - 其它（CR3 等）：在文件里扫描 JPEG 起始标记，取分辨率最大的一张。
//! - 只接受普通 / 渐进 JPEG，拒绝无损 JPEG（RAW 传感器数据常用它，解出来是一张马赛克灰图）。
//! - 一张预览都没有时，交给 Windows 图像组件（装了「Raw 图像扩展」就能解）。
use image::{metadata::Orientation, DynamicImage};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

pub const RAW_EXTS: &[&str] = &[
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "rwl", "pef", "srw",
    "3fr", "fff", "iiq", "erf", "mef", "mos", "kdc", "dcr", "x3f", "mrw",
];

/// 扫描整个文件找预览图时最多读这么大，防止异常文件把内存吃满
const MAX_SCAN: u64 = 400 << 20;
/// 判断一段数据是不是可用的 JPEG 时只读开头这么多
const HEAD: usize = 64 * 1024;

pub fn is_raw(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| RAW_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// 解析 JPEG 头，返回 (完整长度, 宽, 高)。只接受 SOF0/1/2；数据被截断时长度就是切片长度。
pub fn jpeg_info(b: &[u8]) -> Option<(usize, u32, u32)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let (mut i, mut dims) = (2usize, None);
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if m == 0x01 || (0xD0..=0xD8).contains(&m) {
            i += 2;
            continue;
        }
        if m == 0xD9 {
            return None;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 || i + 2 + len > b.len() {
            return None;
        }
        match m {
            0xC0..=0xC2 => {
                if len < 7 {
                    return None;
                }
                let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                if w == 0 || h == 0 {
                    return None;
                }
                dims = Some((w, h));
            }
            // 无损 / 分层 / 算术编码：不是给人看的预览
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xDA => {
                let (w, h) = dims?;
                // 熵编码数据里 0xFF 后面只会跟 0x00 或 RSTn，所以第一个 FF D9 就是结尾
                let mut j = i + 2 + len;
                while j + 1 < b.len() {
                    if b[j] == 0xFF && b[j + 1] == 0xD9 {
                        return Some((j + 2, w, h));
                    }
                    j += 1;
                }
                return Some((b.len(), w, h));
            }
            _ => {}
        }
        i += 2 + len;
    }
    None
}

fn read_at(f: &mut fs::File, off: u64, len: usize) -> io::Result<Vec<u8>> {
    f.seek(SeekFrom::Start(off))?;
    let mut buf = Vec::with_capacity(len);
    f.take(len as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// 在 TIFF 结构里找所有可能是预览 JPEG 的数据段，顺便取 IFD0 的方向
fn tiff_candidates(f: &mut fs::File, file_len: u64) -> Option<(Vec<(u64, u64)>, Option<u16>)> {
    let head = read_at(f, 0, 8).ok()?;
    let le = match head.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_ = |b: &[u8]| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) };
    let u32_ = |b: &[u8]| {
        if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };
    // 标准 TIFF 是 42；ORF 是 "RO"/"RS"，RW2 是 0x55，一样按 IFD 读
    let mut queue = vec![(u32_(&head[4..8]) as u64, true)];
    let (mut seen, mut cands, mut orientation) = (HashSet::new(), Vec::new(), None);
    while let Some((off, is_ifd0)) = queue.pop() {
        if off < 8 || off + 2 > file_len || !seen.insert(off) || seen.len() > 64 {
            continue;
        }
        let n = u16_(&read_at(f, off, 2).ok()?) as usize;
        if n == 0 || n > 1000 {
            continue;
        }
        let raw = read_at(f, off + 2, n * 12 + 4).ok()?;
        if raw.len() < n * 12 + 4 {
            continue;
        }
        let mut tags = std::collections::HashMap::new();
        for e in raw[..n * 12].chunks_exact(12) {
            let (tag, typ, count) = (u16_(&e[0..2]), u16_(&e[2..4]), u32_(&e[4..8]));
            let val = if typ == 3 { u16_(&e[8..10]) as u32 } else { u32_(&e[8..12]) };
            tags.insert(tag, (typ, count, val));
        }
        let get = |t: u16| tags.get(&t).copied();
        if let (Some((_, _, o)), Some((_, _, l))) = (get(0x0201), get(0x0202)) {
            cands.push((o as u64, l as u64));
        }
        // 单条带、JPEG 压缩的图像（NEF / DNG 的预览 IFD 就是这样存的）
        if let (Some((_, 1, o)), Some((_, 1, l)), Some((_, _, c))) = (get(0x0111), get(0x0117), get(0x0103)) {
            if c == 6 || c == 7 {
                cands.push((o as u64, l as u64));
            }
        }
        // 松下 RW2：JpgFromRaw
        if let Some((7, l, o)) = get(0x002E) {
            cands.push((o as u64, l as u64));
        }
        if is_ifd0 {
            orientation = get(0x0112).map(|(_, _, v)| v as u16);
        }
        if let Some((_, count, val)) = get(0x014A) {
            if count == 1 {
                queue.push((val as u64, false));
            } else if count <= 16 {
                if let Ok(b) = read_at(f, val as u64, count as usize * 4) {
                    b.chunks_exact(4).for_each(|c| queue.push((u32_(c) as u64, false)));
                }
            }
        }
        let next = u32_(&raw[n * 12..n * 12 + 4]) as u64;
        if next != 0 {
            queue.push((next, false));
        }
    }
    Some((cands, orientation))
}

pub struct Preview {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub orientation: Orientation,
}

/// 从 RAW 里取出分辨率最大的 JPEG 预览
pub fn preview(path: &Path) -> Option<Preview> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let head = read_at(&mut f, 0, 96).ok()?;
    let mut cands = Vec::new();
    let mut orient = None;
    if head.starts_with(b"FUJIFILMCCD-RAW") && head.len() >= 92 {
        let o = u32::from_be_bytes([head[84], head[85], head[86], head[87]]) as u64;
        let l = u32::from_be_bytes([head[88], head[89], head[90], head[91]]) as u64;
        cands.push((o, l));
    } else if let Some((c, o)) = tiff_candidates(&mut f, len) {
        cands = c;
        orient = o;
    }
    // 定位到的候选里挑像素最多的那张
    let mut best: Option<(u64, u64, u32, u32)> = None;
    for (o, l) in cands {
        if l < 256 || o.checked_add(l).is_none_or(|end| end > len) {
            continue;
        }
        let Ok(h) = read_at(&mut f, o, HEAD.min(l as usize)) else { continue };
        if let Some((_, w, hh)) = jpeg_info(&h) {
            if best.is_none_or(|b| (w as u64 * hh as u64) > b.2 as u64 * b.3 as u64) {
                best = Some((o, l, w, hh));
            }
        }
    }
    let (jpeg, width, height) = match best {
        Some((o, l, w, h)) => (read_at(&mut f, o, l as usize).ok()?, w, h),
        None => scan_largest(&mut f, len)?,
    };
    let orientation = orient
        .and_then(|o| Orientation::from_exif(o as u8))
        .or_else(|| exif_info(path).1.and_then(Orientation::from_exif))
        .or_else(|| orientation_of_jpeg(&jpeg))
        .unwrap_or(Orientation::NoTransforms);
    Some(Preview { jpeg, width, height, orientation })
}

/// 兜底：整个文件里找 FF D8 FF，取分辨率最大的一张（CR3 的全尺寸预览在 mdat 里就是这样找到的）
fn scan_largest(f: &mut fs::File, len: u64) -> Option<(Vec<u8>, u32, u32)> {
    if len > MAX_SCAN {
        return None;
    }
    let data = read_at(f, 0, len as usize).ok()?;
    let mut best: Option<(usize, usize, u32, u32)> = None;
    let (mut i, mut tried) = (0usize, 0);
    while i + 3 < data.len() && tried < 256 {
        if data[i] == 0xFF && data[i + 1] == 0xD8 && data[i + 2] == 0xFF {
            tried += 1;
            if let Some((l, w, h)) = jpeg_info(&data[i..]) {
                if best.is_none_or(|b| (w as u64 * h as u64) > b.2 as u64 * b.3 as u64) {
                    best = Some((i, l, w, h));
                }
            }
        }
        i += 1;
    }
    let (o, l, w, h) = best?;
    Some((data[o..o + l].to_vec(), w, h))
}

fn orientation_of_jpeg(jpeg: &[u8]) -> Option<Orientation> {
    let ex = exif::Reader::new().read_from_container(&mut io::Cursor::new(jpeg)).ok()?;
    field_uint(&ex, 0x0112).and_then(|v| Orientation::from_exif(v as u8))
}

fn field_uint(ex: &exif::Exif, num: u16) -> Option<u32> {
    ex.fields().find(|f| f.ifd_num == exif::In::PRIMARY && f.tag.number() == num).and_then(|f| f.value.get_uint(0))
}

fn field_text(ex: &exif::Exif, num: u16) -> Option<String> {
    ex.fields().find(|f| f.ifd_num == exif::In::PRIMARY && f.tag.number() == num).and_then(|f| match &f.value {
        exif::Value::Ascii(v) => v.first().map(|s| String::from_utf8_lossy(s).into_owned()),
        _ => None,
    })
}

/// 容错解析：字段指到读进来的范围外也尽量保留其它字段
fn parse_tiff(mut b: Vec<u8>) -> Option<exif::Exif> {
    if b.len() < 8 {
        return None;
    }
    // ORF / RW2 的魔数不是 42，改成标准值后按普通 TIFF 解析
    match &b[..2] {
        b"II" => (b[2], b[3]) = (42, 0),
        b"MM" => (b[2], b[3]) = (0, 42),
        _ => return None,
    }
    let mut r = exif::Reader::new();
    r.continue_on_error(true);
    match r.read_raw(b) {
        Ok(ex) => Some(ex),
        Err(exif::Error::PartialResult(p)) => Some(p.into_inner().0),
        Err(_) => None,
    }
}

/// RAW 的 EXIF：(拍摄时间毫秒, 方向)。只读文件开头，按拍摄时间排序时一个文件夹几百张也很快
pub fn exif_info(path: &Path) -> (Option<i64>, Option<u8>) {
    let Ok(mut f) = fs::File::open(path) else { return (None, None) };
    let Ok(head) = read_at(&mut f, 0, 4 << 20) else { return (None, None) };
    let mut found: Vec<exif::Exif> = Vec::new();
    if head.starts_with(b"FUJIFILMCCD-RAW") && head.len() >= 92 {
        // 富士：EXIF 在嵌入的 JPEG 里
        let o = u32::from_be_bytes([head[84], head[85], head[86], head[87]]) as u64;
        if let Ok(j) = read_at(&mut f, o, 256 * 1024) {
            if let Ok(ex) = exif::Reader::new().read_from_container(&mut io::Cursor::new(j)) {
                found.push(ex);
            }
        }
    } else if head.get(4..8) == Some(b"ftyp") {
        // CR3（ISO 媒体格式）：CMT1 是 IFD0，CMT2 是 Exif IFD，各是一段完整的 TIFF
        for tag in [b"CMT1", b"CMT2"] {
            if let Some(p) = head.windows(4).position(|w| w == tag) {
                if p >= 4 {
                    let size = u32::from_be_bytes([head[p - 4], head[p - 3], head[p - 2], head[p - 1]]) as usize;
                    if size > 8 && p - 4 + size <= head.len() {
                        if let Some(ex) = parse_tiff(head[p + 4..p - 4 + size].to_vec()) {
                            found.push(ex);
                        }
                    }
                }
            }
        }
    } else if let Some(ex) = parse_tiff(head) {
        found.push(ex);
    }
    let shot = found
        .iter()
        .find_map(|ex| field_text(ex, 0x9003).and_then(|s| crate::media::parse_dt(&s)))
        .or_else(|| found.iter().find_map(|ex| field_text(ex, 0x0132).and_then(|s| crate::media::parse_dt(&s))));
    let orient = found.iter().find_map(|ex| field_uint(ex, 0x0112)).map(|v| v as u8);
    (shot, orient)
}

/// 解码 RAW 到不小于 size（已按方向转正）。预览图太小（比如手机 DNG 只带 256px 缩略图）时优先用 WIC 解完整 RAW
pub fn decode(path: &Path, size: u32) -> io::Result<DynamicImage> {
    let pv = preview(path);
    let small = pv.as_ref().is_none_or(|p| p.width.max(p.height) < size.min(1600));
    if small {
        if let Some(img) = crate::thumbs::wic_decode(path, size) {
            return Ok(img);
        }
    }
    let p = pv.ok_or_else(|| {
        io::Error::new(io::ErrorKind::Unsupported, "这个 RAW 没有内嵌预览图（可以安装 Windows 的「Raw 图像扩展」）")
    })?;
    let mut img = crate::thumbs::decode_jpeg_bytes(&p.jpeg, size)?;
    img.apply_orientation(p.orientation);
    Ok(img)
}

/// 转正后的预览尺寸（信息栏显示用）
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    let p = preview(path)?;
    let swap = matches!(
        p.orientation,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    );
    Some(if swap { (p.height, p.width) } else { (p.width, p.height) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::jpeg::JpegEncoder, ImageBuffer, Rgb};

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(w, h, |x, y| Rgb([(x % 251) as u8, (y % 241) as u8, 90]));
        let mut b = Vec::new();
        img.write_with_encoder(JpegEncoder::new_with_quality(&mut b, 80)).unwrap();
        b
    }

    fn entry(tag: u16, typ: u16, count: u32, val: u32) -> Vec<u8> {
        let mut e = Vec::new();
        e.extend(tag.to_le_bytes());
        e.extend(typ.to_le_bytes());
        e.extend(count.to_le_bytes());
        if typ == 3 {
            e.extend((val as u16).to_le_bytes());
            e.extend([0, 0]);
        } else {
            e.extend(val.to_le_bytes());
        }
        e
    }

    /// 合成一个 TIFF 结构的 RAW：IFD0 带小缩略图和方向 6，SubIFD 里放大预览，另一个 SubIFD 放假的无损 JPEG 传感器数据
    fn fake_tiff_raw() -> Vec<u8> {
        let (small, big) = (jpeg(320, 240), jpeg(1600, 1200));
        let lossless = [0xFFu8, 0xD8, 0xFF, 0xC3, 0, 11, 8, 0x10, 0, 0x20, 0, 1, 1, 0x11, 0, 0xFF, 0xD9].to_vec();
        let ifd0 = 8u32;
        let ifd0_len = 2 + 4 * 12 + 4;
        let sub_arr = ifd0 + ifd0_len;
        let sub1 = sub_arr + 8;
        let sub_len = 2 + 3 * 12 + 4;
        let sub2 = sub1 + sub_len;
        let data = sub2 + sub_len;
        let (o_small, o_big) = (data, data + small.len() as u32);
        let o_loss = o_big + big.len() as u32;
        let mut f = b"II*\0".to_vec();
        f.extend(ifd0.to_le_bytes());
        f.extend(4u16.to_le_bytes());
        f.extend(entry(0x0112, 3, 1, 6));
        f.extend(entry(0x014A, 4, 2, sub_arr));
        f.extend(entry(0x0201, 4, 1, o_small));
        f.extend(entry(0x0202, 4, 1, small.len() as u32));
        f.extend(0u32.to_le_bytes());
        f.extend(sub1.to_le_bytes());
        f.extend(sub2.to_le_bytes());
        for (o, l) in [(o_big, big.len()), (o_loss, lossless.len())] {
            f.extend(3u16.to_le_bytes());
            f.extend(entry(0x0103, 3, 1, 7));
            f.extend(entry(0x0111, 4, 1, o));
            f.extend(entry(0x0117, 4, 1, l as u32));
            f.extend(0u32.to_le_bytes());
        }
        assert_eq!(f.len() as u32, data);
        f.extend(small);
        f.extend(big);
        f.extend(lossless);
        f
    }

    #[test]
    fn tiff_raw_preview() {
        let d = crate::fsops::temp_dir("raw");
        let p = d.join("DSC_0001.NEF");
        fs::write(&p, fake_tiff_raw()).unwrap();
        assert!(is_raw(&p));
        let pv = preview(&p).expect("应找到预览");
        assert_eq!((pv.width, pv.height), (1600, 1200), "取最大的预览，跳过无损 JPEG");
        assert_eq!(pv.orientation, Orientation::Rotate90);
        assert_eq!(dimensions(&p), Some((1200, 1600)), "竖拍要转正");
        let img = decode(&p, 512).unwrap();
        assert!(img.height() > img.width(), "解出来的图已经转正");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn raf_and_scan_preview() {
        let d = crate::fsops::temp_dir("raw2");
        // 富士 RAF：文件头 84/88 字节处是预览的位置和长度（大端）
        let big = jpeg(1200, 800);
        let mut raf = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
        raf.resize(160, 0);
        raf[84..88].copy_from_slice(&160u32.to_be_bytes());
        raf[88..92].copy_from_slice(&(big.len() as u32).to_be_bytes());
        raf.extend(&big);
        fs::write(d.join("a.RAF"), &raf).unwrap();
        let pv = preview(&d.join("a.RAF")).unwrap();
        assert_eq!((pv.width, pv.height), (1200, 800));
        // 不认识的结构（模拟 CR3）：扫描出最大的 JPEG，前后的垃圾数据和小缩略图都要跳过
        let mut cr3 = vec![0u8, 0, 0, 24];
        cr3.extend(b"ftypcrx ");
        cr3.extend(vec![0xFF, 0xD8, 0xFF, 0x00, 0x12]);
        cr3.extend(jpeg(160, 120));
        cr3.extend((0..5000u32).map(|i| (i * 7 % 256) as u8));
        cr3.extend(jpeg(2000, 1500));
        cr3.extend([1, 2, 3, 4]);
        fs::write(d.join("b.CR3"), &cr3).unwrap();
        let pv = preview(&d.join("b.CR3")).unwrap();
        assert_eq!((pv.width, pv.height), (2000, 1500));
        assert!(jpeg_info(&pv.jpeg).is_some_and(|(l, _, _)| l == pv.jpeg.len()), "预览要截到 EOI 为止");
        fs::remove_dir_all(&d).unwrap();
    }
}
