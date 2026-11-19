//! 缩略图：按需生成 + 磁盘缓存，通过自定义协议 thumb:// 直接喂给 WebView。
//! 前端地址形如 http://thumb.localhost/<urlencode(路径)>?s=512&v=<mtime>
//! s=0 表示原图（放大查看/单张视图/GIF/视频），由浏览器 GPU 解码；视频支持 Range 分段读取。
//! HEIC 浏览器不认识，s=0 时由后端用 Windows WIC 转成 JPEG。
//! 另外负责相似图检测用的感知哈希（pHash）与其磁盘缓存。

use image::{
    codecs::{
        jpeg::JpegEncoder,
        png::{CompressionType, FilterType as PngFilter, PngEncoder},
    },
    metadata::Orientation,
    DynamicImage, ImageDecoder, ImageReader,
};
use percent_encoding::percent_decode_str;
use std::{
    collections::{hash_map::DefaultHasher, HashMap},
    fs,
    hash::{Hash, Hasher},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Condvar, Mutex,
    },
};
use tauri::http::{Request, Response, Uri};

pub struct Thumbs {
    dir: PathBuf,
    slots: Mutex<usize>,
    cv: Condvar,
    seq: AtomicU64,
    hash_file: PathBuf,
    hashes: Mutex<HashMap<String, u64>>,
    sharp_file: PathBuf,
    sharp: Mutex<HashMap<String, f32>>,
}

/// 限制同时解码的数量，避免一次翻很多页时把 CPU/内存打满
struct Permit<'a>(&'a Thumbs);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.slots.lock().unwrap() += 1;
        self.0.cv.notify_one();
    }
}

fn to_io<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default()
}

pub fn mime_of(p: &Path) -> &'static str {
    match ext(p).as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "heic" | "heif" => "image/heic",
        "tif" | "tiff" => "image/tiff",
        // MOV 多数是 H.264，按 mp4 交给 Chromium 能直接播放
        "mp4" | "m4v" | "mov" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

/// WebView 能直接显示的格式；HEIC / TIFF / 相机 RAW 不行，必须由后端转码
fn browser_ok(p: &Path) -> bool {
    !matches!(ext(p).as_str(), "heic" | "heif" | "tif" | "tiff") && !crate::raw::is_raw(p)
}

pub fn cache_key(path: &Path, len: u64, mtime: i64, size: u32) -> String {
    let mut h = DefaultHasher::new();
    path.to_string_lossy().to_lowercase().hash(&mut h);
    len.hash(&mut h);
    mtime.hash(&mut h);
    size.hash(&mut h);
    format!("{:016x}", h.finish())
}

pub struct Thumb {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    /// 缓存文件扩展名；None 表示直接返回原图、不需要缓存
    pub cache_ext: Option<&'static str>,
}

/// 用 jpeg-decoder 的 DCT 缩放解码：输出尺寸是不小于 size 的最小 1/2^n 档；不支持的像素格式返回 None
fn decode_jpeg_scaled(path: &Path, size: u32) -> Option<DynamicImage> {
    decode_jpeg_reader(io::BufReader::new(fs::File::open(path).ok()?), size)
}

fn decode_jpeg_reader<R: Read>(r: R, size: u32) -> Option<DynamicImage> {
    let mut dec = jpeg_decoder::Decoder::new(r);
    dec.read_info().ok()?;
    let target = size.min(u16::MAX as u32) as u16;
    let (w, h) = dec.scale(target, target).ok()?;
    let pixels = dec.decode().ok()?;
    let (w, h) = (w as u32, h as u32);
    match dec.info()?.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, pixels).map(DynamicImage::ImageRgb8),
        jpeg_decoder::PixelFormat::L8 => image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::ImageLuma8),
        _ => None,
    }
}

/// Windows 图像组件：系统装了「HEIF 图像扩展」「AV1 视频扩展」就能解 HEIC/AVIF
#[cfg(windows)]
mod wic {
    use image::{DynamicImage, RgbaImage};
    use std::path::Path;
    use windows::{
        core::{Interface, HSTRING},
        Win32::{
            Foundation::GENERIC_READ,
            Graphics::Imaging::*,
            System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
        },
    };

    fn frame(path: &Path) -> Option<(IWICImagingFactory, IWICBitmapFrameDecode, u32, u32)> {
        unsafe {
            // 每个工作线程首次使用时初始化 COM；重复调用返回 S_FALSE，无害
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let name = HSTRING::from(path.as_os_str());
            let decoder = factory
                .CreateDecoderFromFilename(&name, None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h).ok()?;
            Some((factory, frame, w, h))
        }
    }

    pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
        frame(path).map(|(_, _, w, h)| (w, h))
    }

    /// 解码并缩放到最长边不超过 max（max=0 表示不缩放）
    pub fn decode(path: &Path, max: u32) -> Option<DynamicImage> {
        let (factory, frame, w, h) = frame(path)?;
        if w == 0 || h == 0 {
            return None;
        }
        let scale = if max == 0 { 1.0 } else { (max as f64 / w.max(h) as f64).min(1.0) };
        let (tw, th) = (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1));
        unsafe {
            let source: IWICBitmapSource = if (tw, th) != (w, h) {
                let scaler = factory.CreateBitmapScaler().ok()?;
                scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
                scaler.cast().ok()?
            } else {
                frame.cast().ok()?
            };
            let conv = factory.CreateFormatConverter().ok()?;
            conv.Initialize(&source, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
                .ok()?;
            let mut buf = vec![0u8; (tw * th * 4) as usize];
            conv.CopyPixels(std::ptr::null(), tw * 4, &mut buf).ok()?;
            RgbaImage::from_raw(tw, th, buf).map(DynamicImage::ImageRgba8)
        }
    }
}

/// 内存里的 JPEG（RAW 的内嵌预览）按 DCT 缩放解码，不支持的像素格式退回普通解码
pub fn decode_jpeg_bytes(bytes: &[u8], size: u32) -> io::Result<DynamicImage> {
    if let Some(img) = decode_jpeg_reader(io::Cursor::new(bytes), size) {
        return Ok(img);
    }
    image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).map_err(to_io)
}

/// Windows 图像组件解码（HEIC / AVIF / TIFF，以及装了「Raw 图像扩展」时的相机 RAW）
pub fn wic_decode(path: &Path, size: u32) -> Option<DynamicImage> {
    #[cfg(windows)]
    {
        wic::decode(path, size)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, size);
        None
    }
}

/// 尽量便宜地解码到不小于 size：RAW 取内嵌预览 → JPEG 走 DCT 缩放 → image 库 → Windows WIC
pub fn decode_any(path: &Path, size: u32) -> io::Result<DynamicImage> {
    if crate::raw::is_raw(path) {
        return crate::raw::decode(path, size);
    }
    if mime_of(path) == "image/jpeg" {
        if let Some(img) = decode_jpeg_scaled(path, size) {
            return Ok(img);
        }
    }
    let first = ImageReader::open(path)?.with_guessed_format()?.decode();
    match first {
        Ok(img) => Ok(img),
        Err(e) => {
            #[cfg(windows)]
            if let Some(img) = wic::decode(path, size.saturating_mul(2)) {
                return Ok(img);
            }
            Err(to_io(e))
        }
    }
}

/// 只读文件头取尺寸（HEIC 等交给 WIC）
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    if crate::raw::is_raw(path) {
        return crate::raw::dimensions(path).or_else(|| wic_decode(path, 0).map(|i| (i.width(), i.height())));
    }
    if let Ok(d) = image::image_dimensions(path) {
        return Some(d);
    }
    #[cfg(windows)]
    {
        wic::dimensions(path)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn encode_thumb(t: &DynamicImage) -> io::Result<Thumb> {
    let mut buf = Vec::with_capacity(96 * 1024);
    // 截图常是 RGBA 但 alpha 全不透明，这种按 JPEG 存，体积小、编码快
    let real_alpha = t.color().has_alpha() && t.to_rgba8().pixels().any(|p| p[3] < 255);
    if real_alpha {
        t.to_rgba8()
            .write_with_encoder(PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilter::Adaptive))
            .map_err(to_io)?;
        Ok(Thumb { bytes: buf, mime: "image/png", cache_ext: Some("png") })
    } else {
        t.to_rgb8().write_with_encoder(JpegEncoder::new_with_quality(&mut buf, 85)).map_err(to_io)?;
        Ok(Thumb { bytes: buf, mime: "image/jpeg", cache_ext: Some("jpg") })
    }
}

/// 生成缩略图：带 EXIF 方向校正；原图本来就够小时直接返回原图字节
pub fn make_thumb(path: &Path, size: u32) -> io::Result<Thumb> {
    // RAW 的扩展名要先判断：CR2 / NEF / DNG 的文件头就是 TIFF，交给通用流程会被当成普通 TIFF 解
    if crate::raw::is_raw(path) {
        let img = crate::raw::decode(path, size)?;
        let t = if img.width() > size || img.height() > size { img.thumbnail(size, size) } else { img };
        return encode_thumb(&t);
    }
    let probe = ImageReader::open(path)?.with_guessed_format()?.into_decoder();
    let (orientation, small) = match probe {
        Ok(mut d) => {
            let o = d.orientation().unwrap_or(Orientation::NoTransforms);
            let (w, h) = d.dimensions();
            (o, w <= size && h <= size && o == Orientation::NoTransforms)
        }
        Err(_) => (Orientation::NoTransforms, false),
    };
    if small && browser_ok(path) {
        return Ok(Thumb { bytes: fs::read(path)?, mime: mime_of(path), cache_ext: None });
    }
    let mut img = decode_any(path, size)?;
    img.apply_orientation(orientation);
    let t = if img.width() > size || img.height() > size { img.thumbnail(size, size) } else { img };
    encode_thumb(&t)
}

/// 拖到其它软件时跟着鼠标的小图（PNG）；视频/解不了的图返回 None，由调用方换成程序图标
pub fn drag_preview(path: &Path) -> Option<Vec<u8>> {
    if mime_of(path).starts_with("video/") {
        return None;
    }
    let img = decode_any(path, 160).ok()?.thumbnail(160, 160);
    let mut buf = Vec::new();
    img.to_rgba8()
        .write_with_encoder(PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilter::Adaptive))
        .ok()?;
    Some(buf)
}

/// 64 位 DCT 感知哈希：32×32 灰度 → 取左上 8×8 低频系数 → 与中位数比较
pub fn phash(path: &Path) -> Option<u64> {
    let img = decode_any(path, 64).ok()?;
    let g = image::imageops::resize(&img.to_luma8(), 32, 32, image::imageops::FilterType::Triangle);
    let px: Vec<f32> = g.pixels().map(|p| p[0] as f32).collect();
    Some(dct_hash(&px))
}

/// 清晰度打分时统一缩放到的最长边（分数和分辨率有关，统一尺寸后不同图片才能比较）
pub const SHARP_SIDE: u32 = 1024;

/// 清晰度：缩到最长边 1024 → 灰度 → 拉普拉斯算子 → 分 8×8 块分别算方差 → 取最清晰的 4 块的平均。
/// 只看最清晰的几块，所以背景虚化、主体清楚的照片不会被误判成模糊。视频返回 None。
pub fn sharpness(path: &Path) -> Option<f32> {
    if mime_of(path).starts_with("video/") {
        return None;
    }
    let img = decode_any(path, SHARP_SIDE).ok()?;
    let img = if img.width().max(img.height()) > SHARP_SIDE {
        img.resize(SHARP_SIDE, SHARP_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    Some(tile_sharpness(&img.to_luma8()))
}

pub fn tile_sharpness(g: &image::GrayImage) -> f32 {
    const T: usize = 8;
    let (w, h) = (g.width() as usize, g.height() as usize);
    if w < 3 * T || h < 3 * T {
        return 0.0;
    }
    let px = g.as_raw();
    let (mut sum, mut sq, mut n) = ([0f64; T * T], [0f64; T * T], [0u32; T * T]);
    for y in 1..h - 1 {
        let row = (y * T / h) * T;
        for x in 1..w - 1 {
            let i = y * w + x;
            let l = 4.0 * px[i] as f64 - px[i - 1] as f64 - px[i + 1] as f64 - px[i - w] as f64 - px[i + w] as f64;
            let t = row + x * T / w;
            sum[t] += l;
            sq[t] += l * l;
            n[t] += 1;
        }
    }
    let mut v: Vec<f64> = (0..T * T)
        .filter(|&t| n[t] > 0)
        .map(|t| {
            let m = sum[t] / n[t] as f64;
            sq[t] / n[t] as f64 - m * m
        })
        .collect();
    v.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let k = v.len().clamp(1, 4);
    (v[..k].iter().sum::<f64>() / k as f64) as f32
}

fn dct_hash(px: &[f32]) -> u64 {
    let mut c = [[0f32; 32]; 8];
    for (u, row) in c.iter_mut().enumerate() {
        for (x, v) in row.iter_mut().enumerate() {
            *v = ((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 64.0).cos();
        }
    }
    let mut rows = [[0f32; 8]; 32];
    for y in 0..32 {
        for u in 0..8 {
            rows[y][u] = (0..32).map(|x| px[y * 32 + x] * c[u][x]).sum();
        }
    }
    let mut coef = [0f32; 64];
    for v in 0..8 {
        for u in 0..8 {
            coef[v * 8 + u] = (0..32).map(|y| rows[y][u] * c[v][y]).sum();
        }
    }
    let mut sorted = coef[1..].to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = sorted[sorted.len() / 2];
    coef.iter().enumerate().fold(0u64, |h, (i, &v)| if v > median { h | (1 << i) } else { h })
}

impl Thumbs {
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
        let base = dir.parent().map(Path::to_path_buf).unwrap_or_else(|| dir.clone());
        let hash_file = base.join("phash.json");
        let hashes = fs::read_to_string(&hash_file)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, String>>(&s).ok())
            .map(|m| m.into_iter().filter_map(|(k, v)| u64::from_str_radix(&v, 16).ok().map(|h| (k, h))).collect())
            .unwrap_or_default();
        let sharp_file = base.join("sharpness.json");
        let sharp = fs::read_to_string(&sharp_file)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, f32>>(&s).ok())
            .unwrap_or_default();
        Self {
            dir,
            slots: Mutex::new(n),
            cv: Condvar::new(),
            seq: AtomicU64::new(0),
            hash_file,
            hashes: Mutex::new(hashes),
            sharp_file,
            sharp: Mutex::new(sharp),
        }
    }

    fn acquire(&self) -> Permit<'_> {
        let mut slots = self.slots.lock().unwrap();
        while *slots == 0 {
            slots = self.cv.wait(slots).unwrap();
        }
        *slots -= 1;
        Permit(self)
    }

    /// size=0：浏览器能显示的格式直接给原图，HEIC 转成 4096 以内的 JPEG
    pub fn get(&self, path: &Path, size: u32) -> io::Result<(Vec<u8>, &'static str)> {
        let meta = fs::metadata(path)?;
        if size == 0 && browser_ok(path) {
            return Ok((fs::read(path)?, mime_of(path)));
        }
        let size = if size == 0 { 4096 } else { size };
        let key = cache_key(path, meta.len(), crate::fsops::mtime_ms(&meta), size);
        for (ext, mime) in [("jpg", "image/jpeg"), ("png", "image/png")] {
            if let Ok(bytes) = fs::read(self.dir.join(format!("{key}.{ext}"))) {
                return Ok((bytes, mime));
            }
        }
        let made = {
            let _permit = self.acquire();
            make_thumb(path, size)
        };
        let thumb = match made {
            Ok(t) => t,
            // 解不了但浏览器认识（例如没装 AV1 扩展的 AVIF）：把原图交给 WebView 自己解
            Err(_) if browser_ok(path) && mime_of(path).starts_with("image/") => {
                return Ok((fs::read(path)?, mime_of(path)));
            }
            Err(e) => return Err(e),
        };
        if let Some(ext) = thumb.cache_ext {
            let target = self.dir.join(format!("{key}.{ext}"));
            let tmp = self.dir.join(format!("{key}.{}.tmp", self.seq.fetch_add(1, Ordering::Relaxed)));
            if fs::write(&tmp, &thumb.bytes).is_ok() && fs::rename(&tmp, &target).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
        Ok((thumb.bytes, thumb.mime))
    }

    /// 感知哈希（带缓存）；视频和解码失败的返回 None
    pub fn hash_of(&self, path: &Path) -> Option<u64> {
        let meta = fs::metadata(path).ok()?;
        let key = cache_key(path, meta.len(), crate::fsops::mtime_ms(&meta), u32::MAX);
        if let Some(h) = self.hashes.lock().ok()?.get(&key) {
            return Some(*h);
        }
        let h = {
            let _permit = self.acquire();
            phash(path)?
        };
        self.hashes.lock().ok()?.insert(key, h);
        Some(h)
    }

    /// 清晰度（带缓存，文件改动后自动重算）；视频和解码失败的返回 None
    pub fn sharpness_of(&self, path: &Path) -> Option<f32> {
        let meta = fs::metadata(path).ok()?;
        let key = cache_key(path, meta.len(), crate::fsops::mtime_ms(&meta), u32::MAX - 1);
        if let Some(s) = self.sharp.lock().ok()?.get(&key) {
            return Some(*s);
        }
        let s = {
            let _permit = self.acquire();
            sharpness(path)?
        };
        self.sharp.lock().ok()?.insert(key, s);
        Some(s)
    }

    /// 把感知哈希和清晰度缓存写回磁盘
    pub fn save_hashes(&self) {
        if let Ok(map) = self.hashes.lock() {
            let out: HashMap<&String, String> = map.iter().map(|(k, v)| (k, format!("{v:016x}"))).collect();
            if let Ok(s) = serde_json::to_string(&out) {
                let _ = crate::config::write_atomic(&self.hash_file, s.as_bytes());
            }
        }
        if let Ok(map) = self.sharp.lock() {
            let out: HashMap<&String, f32> = map.iter().map(|(k, v)| (k, (v * 10.0).round() / 10.0)).collect();
            if let Ok(s) = serde_json::to_string(&out) {
                let _ = crate::config::write_atomic(&self.sharp_file, s.as_bytes());
            }
        }
    }

    pub fn clear(&self) -> usize {
        fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| fs::remove_file(e.path()).is_ok())
            .count()
    }
}

pub fn parse_request(uri: &Uri) -> (PathBuf, u32) {
    let raw = uri.path().trim_start_matches('/');
    let path = PathBuf::from(percent_decode_str(raw).decode_utf8_lossy().into_owned());
    let size = uri
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("s=")))
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0)
        .min(4096);
    (path, size)
}

/// 视频每次最多给 4MB，配合 Range 边播边读，不会把整部视频读进内存
const VIDEO_CHUNK: u64 = 4 << 20;

struct Served {
    status: u16,
    bytes: Vec<u8>,
    mime: &'static str,
    content_range: Option<String>,
}

pub fn read_range(path: &Path, range: Option<&str>) -> io::Result<(u16, Vec<u8>, Option<String>)> {
    let Some(spec) = range.and_then(|r| r.trim().strip_prefix("bytes=")) else {
        return Ok((200, fs::read(path)?, None));
    };
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let (s, e) = spec.split_once('-').unwrap_or((spec, ""));
    let (start, mut end) = if s.trim().is_empty() {
        let n: u64 = e.trim().parse().unwrap_or(0);
        (len.saturating_sub(n), len.saturating_sub(1))
    } else {
        let st: u64 = s.trim().parse().unwrap_or(0);
        (st, e.trim().parse::<u64>().unwrap_or(u64::MAX).min(len.saturating_sub(1)))
    };
    if len == 0 || start >= len || end < start {
        return Ok((416, Vec::new(), Some(format!("bytes */{len}"))));
    }
    if mime_of(path).starts_with("video/") {
        end = end.min(start + VIDEO_CHUNK - 1);
    }
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; (end - start + 1) as usize];
    f.read_exact(&mut buf)?;
    Ok((206, buf, Some(format!("bytes {start}-{end}/{len}"))))
}

fn serve_inner(thumbs: &Thumbs, path: &Path, size: u32, range: Option<&str>) -> io::Result<Served> {
    if size == 0 && browser_ok(path) {
        let (status, bytes, content_range) = read_range(path, range)?;
        return Ok(Served { status, bytes, mime: mime_of(path), content_range });
    }
    let (bytes, mime) = thumbs.get(path, size)?;
    Ok(Served { status: 200, bytes, mime, content_range: None })
}

pub fn serve(thumbs: &Thumbs, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let (path, size) = parse_request(request.uri());
    let range = request.headers().get("range").and_then(|v| v.to_str().ok());
    let builder = Response::builder().header("Access-Control-Allow-Origin", "*").header("Accept-Ranges", "bytes");
    match serve_inner(thumbs, &path, size, range) {
        Ok(s) => {
            let mut b = builder
                .status(s.status)
                .header("Content-Type", s.mime)
                .header("Cache-Control", "max-age=31536000, immutable");
            if let Some(cr) = s.content_range {
                b = b.header("Content-Range", cr);
            }
            b.body(s.bytes)
        }
        Err(e) => builder.status(404).header("Content-Type", "text/plain; charset=utf-8").body(e.to_string().into_bytes()),
    }
    .unwrap_or_else(|_| Response::new(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb, Rgba};
    use std::time::Instant;

    fn noise(seed: &mut u32) -> u8 {
        *seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (*seed >> 24) as u8
    }

    #[test]
    fn parse_uri() {
        let uri: Uri = "http://thumb.localhost/C%3A%5CUsers%5C%E5%9B%BE.png?s=512&v=1".parse().unwrap();
        let (p, s) = parse_request(&uri);
        assert_eq!(p, PathBuf::from("C:\\Users\\图.png"));
        assert_eq!(s, 512);
    }

    #[test]
    fn range_reads() {
        let d = crate::fsops::temp_dir("range");
        let v = d.join("clip.mp4");
        fs::write(&v, (0..100u8).collect::<Vec<_>>()).unwrap();
        let (st, b, cr) = read_range(&v, Some("bytes=10-19")).unwrap();
        assert_eq!((st, b.len(), cr.as_deref()), (206, 10, Some("bytes 10-19/100")));
        let (_, b, cr) = read_range(&v, Some("bytes=90-")).unwrap();
        assert_eq!((b[0], cr.as_deref()), (90, Some("bytes 90-99/100")));
        let (_, b, _) = read_range(&v, Some("bytes=-5")).unwrap();
        assert_eq!(b, vec![95, 96, 97, 98, 99]);
        assert_eq!(read_range(&v, Some("bytes=200-")).unwrap().0, 416);
        assert_eq!(read_range(&v, None).unwrap().1.len(), 100);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn phash_similarity() {
        let d = crate::fsops::temp_dir("phash");
        // 用低频的明暗起伏模拟真实照片（棋盘格这种高频图案会让感知哈希失真，不具代表性）
        let scene = |shift: f32, other: bool| -> ImageBuffer<Rgb<u8>, Vec<u8>> {
            ImageBuffer::from_fn(1600, 1200, |x, y| {
                let (fx, fy) = (x as f32 + shift, y as f32);
                // 多个频率叠加 + 渐变，频谱接近自然照片
                let v = if other {
                    120.0 + 45.0 * (fx / 95.0).cos() * (fy / 70.0 + 1.0).sin() + 30.0 * ((fx - fy) / 160.0).sin()
                        - 25.0 * (fy / 1200.0) + 20.0 * (fx / 55.0 + fy / 300.0).cos()
                } else {
                    110.0 + 50.0 * (fx / 260.0).sin() * (fy / 190.0).cos() + 30.0 * ((fx + fy) / 140.0).sin()
                        + 25.0 * (fx / 75.0 - fy / 110.0).cos() + 40.0 * (fx / 1600.0)
                };
                Rgb([v as u8, (v * 0.8) as u8, (255.0 - v * 0.5) as u8])
            })
        };
        scene(0.0, false).save(d.join("a.jpg")).unwrap();
        // 同一场景：重新压缩 + 缩小 + 轻微平移（模拟连拍/转存）
        image::imageops::resize(&scene(12.0, false), 1200, 900, image::imageops::FilterType::Triangle).save(d.join("b.png")).unwrap();
        scene(0.0, true).save(d.join("c.jpg")).unwrap();
        let (a, b, c) = (phash(&d.join("a.jpg")).unwrap(), phash(&d.join("b.png")).unwrap(), phash(&d.join("c.jpg")).unwrap());
        let (ab, ac) = ((a ^ b).count_ones(), (a ^ c).count_ones());
        println!("[phash] 相似图距离 {ab}，不同图距离 {ac}");
        assert!(ab <= 9, "相似图距离应很小：{ab}");
        assert!(ac >= 20, "不同图距离应很大：{ac}");
        fs::remove_dir_all(&d).unwrap();
    }

    /// 清晰度：模糊后分数明显下降；只有一小块清楚（背景虚化）也算清晰
    #[test]
    fn sharpness_scores() {
        use image::{imageops, GrayImage, Luma};
        let mut seed = 3u32;
        let sharp: GrayImage = ImageBuffer::from_fn(1024, 768, |x, y| {
            let edge = if (x / 37 + y / 23) % 2 == 0 { 170.0 } else { 70.0 };
            let v = edge + 25.0 * ((x as f32) / 9.0).sin() + (noise(&mut seed) as f32 - 128.0) * 0.08;
            Luma([v.clamp(0.0, 255.0) as u8])
        });
        let s0 = tile_sharpness(&sharp);
        let s1 = tile_sharpness(&imageops::blur(&sharp, 1.5));
        let s3 = tile_sharpness(&imageops::blur(&sharp, 3.5));
        // 主体清楚、背景很糊：只在中间 200×200 保留原图
        let mut bokeh = imageops::blur(&sharp, 4.0);
        imageops::replace(&mut bokeh, &imageops::crop_imm(&sharp, 400, 280, 200, 200).to_image(), 400, 280);
        let sb = tile_sharpness(&bokeh);
        println!("[sharp] 清晰 {s0:.0}，轻微模糊 {s1:.0}，明显模糊 {s3:.0}，背景虚化 {sb:.0}");
        assert!(s0 > s1 * 2.0 && s1 > s3 * 2.0, "模糊越重分数越低");
        assert!(sb > s0 * 0.5, "主体清楚的虚化照片不能被当成模糊：{sb} vs {s0}");
    }

    /// 校准用：对真实文件夹里的图打分，并对比人为加模糊后的分数（只打印数字分布，不输出图片）
    /// SHARP_DIR=... cargo test --release sharp_survey -- --ignored --nocapture
    #[test]
    #[ignore]
    fn sharp_survey() {
        let dir = std::env::var("SHARP_DIR").expect("需要 SHARP_DIR");
        let files: Vec<_> = crate::fsops::scan(Path::new(&dir)).unwrap().into_iter().filter(|e| !e.name.ends_with(".gif")).take(80).collect();
        let mut cols: [Vec<f32>; 4] = Default::default();
        for e in &files {
            let Ok(img) = decode_any(Path::new(&e.path), SHARP_SIDE) else { continue };
            let img = if img.width().max(img.height()) > SHARP_SIDE { img.resize(SHARP_SIDE, SHARP_SIDE, image::imageops::FilterType::Triangle) } else { img };
            let g = img.to_luma8();
            for (i, sigma) in [0.0f32, 1.0, 2.0, 3.5].iter().enumerate() {
                cols[i].push(tile_sharpness(&if *sigma > 0.0 { image::imageops::blur(&g, *sigma) } else { g.clone() }));
            }
        }
        for (label, mut c) in ["原图", "模糊σ1.0", "模糊σ2.0", "模糊σ3.5"].into_iter().zip(cols) {
            c.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p = |q: f32| c[((c.len() - 1) as f32 * q) as usize];
            println!("[survey] {label}: n={} p10={:.0} p25={:.0} p50={:.0} p75={:.0} p90={:.0}", c.len(), p(0.1), p(0.25), p(0.5), p(0.75), p(0.9));
        }
    }

    /// 16 位 TIFF（扫描仪、Lightroom/PS 导出常见）：能出缩略图，原图请求会被转成 JPEG
    #[test]
    fn tiff_16bit() {
        let d = crate::fsops::temp_dir("tiff");
        let img: ImageBuffer<Rgb<u16>, Vec<u16>> = ImageBuffer::from_fn(1800, 1200, |x, y| Rgb([(x * 36) as u16, (y * 54) as u16, 30000]));
        let p = d.join("scan.TIF");
        img.save(&p).unwrap();
        assert!(crate::fsops::is_image(&p) && !browser_ok(&p));
        assert_eq!(dimensions(&p), Some((1800, 1200)));
        let t = Thumbs::new(d.join("cache").join("thumbs"));
        let (thumb, mime) = t.get(&p, 512).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(image::load_from_memory(&thumb).unwrap().width(), 512);
        let (orig, mime) = t.get(&p, 0).unwrap();
        assert_eq!((mime, image::load_from_memory(&orig).unwrap().width()), ("image/jpeg", 1800), "原图请求转成同尺寸 JPEG");
        fs::remove_dir_all(&d).unwrap();
    }

    /// 性能基准：4032x3024 手机照片 + 2560x1440 截图（cargo test --release -- --nocapture）
    #[test]
    fn thumb_bench() {
        let d = crate::fsops::temp_dir("thumbs");
        let mut seed = 7u32;
        let photo: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(4032, 3024, |x, y| {
            let n = noise(&mut seed) / 4;
            Rgb([(x / 16) as u8 ^ n, (y / 12) as u8, n.wrapping_add((x ^ y) as u8)])
        });
        let photo_path = d.join("photo.jpg");
        photo.save(&photo_path).unwrap();
        let shot: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_fn(2560, 1440, |x, y| Rgba([(x / 10) as u8, (y / 6) as u8, 128, 255]));
        let shot_path = d.join("shot.png");
        shot.save(&shot_path).unwrap();

        let t = Thumbs::new(d.join("cache").join("thumbs"));
        for (label, p) in [("照片 4032x3024 JPG", &photo_path), ("截图 2560x1440 PNG", &shot_path)] {
            let a = Instant::now();
            let (cold, mime) = t.get(p, 512).unwrap();
            let cold_ms = a.elapsed().as_secs_f64() * 1000.0;
            let b = Instant::now();
            let (warm, _) = t.get(p, 512).unwrap();
            let warm_ms = b.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(cold.len(), warm.len());
            assert_eq!(mime, "image/jpeg", "不透明图片缩略图应输出 JPEG");
            let c = Instant::now();
            assert!(t.hash_of(p).is_some());
            let hash_ms = c.elapsed().as_secs_f64() * 1000.0;
            let c2 = Instant::now();
            assert!(t.sharpness_of(p).is_some());
            let sharp_ms = c2.elapsed().as_secs_f64() * 1000.0;
            println!(
                "[bench] {label}: 缩略图首次 {cold_ms:.1}ms, 命中缓存 {warm_ms:.2}ms, {}KB; 感知哈希 {hash_ms:.1}ms; 清晰度 {sharp_ms:.1}ms",
                cold.len() / 1024
            );
        }
        t.save_hashes();
        assert!(Thumbs::new(d.join("cache").join("thumbs")).hash_of(&photo_path).is_some(), "哈希缓存应能重新读回");
        assert!(d.join("cache").join("sharpness.json").is_file(), "清晰度缓存应写到磁盘");
        let (orig, mime) = t.get(&photo_path, 0).unwrap();
        assert_eq!(mime, "image/jpeg");
        assert_eq!(orig.len() as u64, fs::metadata(&photo_path).unwrap().len());
        assert_eq!(t.clear(), 2);
        fs::remove_dir_all(&d).unwrap();
    }
}
