use serde_json::Value;
use std::{fs, io, path::Path};

/// 读取 config.json；不存在或损坏时返回空对象（前端负责补默认值）。
/// 未知键原样保留。
pub fn load(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Default::default()))
}

pub fn save(path: &Path, value: &Value) -> io::Result<()> {
    write_atomic(path, serde_json::to_string_pretty(value)?.as_bytes())
}

/// 先写临时文件再替换，避免写一半时崩溃导致配置损坏
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}
