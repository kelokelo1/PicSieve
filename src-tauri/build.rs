use std::path::PathBuf;

/// 唯一的程序清单：Tauri 需要的 Common-Controls v6（系统对话框）+ MinGW 默认清单里的长路径支持和普通权限
const APP_MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*" />
    </dependentAssembly>
  </dependency>
  <asmv3:application>
    <asmv3:windowsSettings xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">
      <longPathAware>true</longPathAware>
    </asmv3:windowsSettings>
  </asmv3:application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v2">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>"#;

fn main() {
    // MinGW 的 windres 打不开含中文的路径：把图标复制到（纯 ASCII 的）OUT_DIR 再交给它
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let icon = out.join("app-icon.ico");
    std::fs::copy("icons/icon.ico", &icon).expect("复制图标失败");
    println!("cargo:rerun-if-changed=icons/icon.ico");

    // gnu 工具链的 gcc 会自动链接 default-manifest.o，它和 Tauri 的清单语言相同，
    // 链接器报 “multiple non-default manifests” 并把两份都塞进 exe（Windows 用哪份不确定）。
    // 用 -B 让 gcc 先找到一个空的 default-manifest.o，exe 里就只剩上面这一份清单。
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let gnu = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if windows && gnu {
        let dir = out.join("no-default-manifest");
        std::fs::create_dir_all(&dir).expect("创建目录失败");
        // 最小的 x86-64 COFF 目标文件：只有 20 字节文件头，没有任何节
        let mut coff = vec![0u8; 20];
        coff[0..2].copy_from_slice(&0x8664u16.to_le_bytes());
        std::fs::write(dir.join("default-manifest.o"), coff).expect("写入空目标文件失败");
        println!("cargo:rustc-link-arg=-B{}", dir.display());
    }

    let windows_attrs = tauri_build::WindowsAttributes::new().window_icon_path(icon).app_manifest(APP_MANIFEST);
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows_attrs))
        .expect("tauri-build 失败");
}
