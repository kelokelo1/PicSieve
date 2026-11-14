# 编译 release 版，并把 exe 复制到项目根目录（config.json / 回收站 / 缓存都放在 exe 旁边）
#   ./build.ps1            只编译并更新 ./筛图器.exe
#   ./build.ps1 -Package   另外打包 dist\PicSieve-v<版本>-windows-x64.zip，用于发布到 GitHub Releases
# 注意：gnu 工具链不会把 WebView2Loader.dll 静态链接进 exe，它必须和 exe 放在一起
param([switch]$Package)
$root = $PSScriptRoot
Set-Location "$root\src-tauri"

# MinGW 的 ld 不支持含中文等非 ASCII 字符的路径：项目在这种路径下、又没有本地 .cargo 配置时，把编译产物放到纯英文目录
if ($root -match '[^\x00-\x7F]' -and -not $env:CARGO_TARGET_DIR -and -not (Test-Path '.cargo\config.toml')) {
    $env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'picsieve-target'
}

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "编译失败" }

$target = (cargo metadata --format-version 1 --no-deps --offline | ConvertFrom-Json).target_directory
$exe = Join-Path $target 'release\shaituqi.exe'
$dll = Get-ChildItem $target -Recurse -Filter WebView2Loader.dll |
    Where-Object { $_.DirectoryName -like '*\out\x64' } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $dll) { throw "找不到 x64 版 WebView2Loader.dll" }

if (Get-Process 筛图器 -ErrorAction SilentlyContinue) {
    Write-Warning "筛图器正在运行，没有替换项目根目录的 exe（关掉程序后重新执行本脚本）"
} else {
    Copy-Item $exe "$root\筛图器.exe" -Force
    Copy-Item $dll.FullName "$root\WebView2Loader.dll" -Force
    Write-Host "完成：$root\筛图器.exe（附带 WebView2Loader.dll）"
}

if ($Package) {
    $ver = (Get-Content "$root\src-tauri\tauri.conf.json" -Raw -Encoding UTF8 | ConvertFrom-Json).version
    $name = "PicSieve-v$ver-windows-x64"
    $dist = Join-Path $root 'dist'
    $stage = Join-Path $dist $name
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
    New-Item $stage -ItemType Directory -Force | Out-Null
    Copy-Item $exe "$stage\PicSieve.exe"
    Copy-Item $dll.FullName $stage
    Copy-Item "$root\packaging\README.txt" $stage

    # 1) 免安装版 zip
    $zip = Join-Path $dist "$name.zip"
    Remove-Item $zip -ErrorAction SilentlyContinue
    Compress-Archive -Path $stage -DestinationPath $zip
    Write-Host "已打包免安装版：$zip"

    # 2) NSIS 安装版：makensis 和 WebView2 引导器找不到就下载到 .tools（已在 .gitignore 里）
    $tools = Join-Path $root '.tools'
    $ProgressPreference = 'SilentlyContinue'
    $makensis = @($env:MAKENSIS, (Get-Command makensis -ErrorAction SilentlyContinue).Source,
        "${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$tools\nsis\makensis.exe") | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $makensis) {
        Write-Host "下载 NSIS 3.10（便携版，不安装到系统）…"
        New-Item $tools -ItemType Directory -Force | Out-Null
        Invoke-WebRequest 'https://downloads.sourceforge.net/project/nsis/NSIS%203/3.10/nsis-3.10.zip' -OutFile "$tools\nsis.zip" -UseBasicParsing -UserAgent 'Wget'
        Expand-Archive "$tools\nsis.zip" "$tools\nsis-tmp" -Force
        Move-Item (Get-ChildItem "$tools\nsis-tmp" -Recurse -Filter makensis.exe | Select-Object -First 1).Directory.FullName "$tools\nsis"
        Remove-Item "$tools\nsis.zip", "$tools\nsis-tmp" -Recurse -Force
        $makensis = "$tools\nsis\makensis.exe"
    }
    $wv2 = "$tools\MicrosoftEdgeWebview2Setup.exe"
    if (-not (Test-Path $wv2)) {
        New-Item $tools -ItemType Directory -Force | Out-Null
        Invoke-WebRequest 'https://go.microsoft.com/fwlink/p/?LinkId=2124703' -OutFile $wv2 -UseBasicParsing
    }
    if ((Get-AuthenticodeSignature $wv2).Status -ne 'Valid') { throw "WebView2 引导安装器的签名无效：$wv2" }
    $setup = Join-Path $dist "$name-setup.exe"
    & $makensis /V2 /INPUTCHARSET UTF8 "/DVERSION=$ver" "/DSRC=$stage" "/DOUTFILE=$setup" "/DWV2_SETUP=$wv2" "$root\packaging\installer.nsi"
    if ($LASTEXITCODE -ne 0) { throw "生成安装程序失败" }
    Write-Host "已打包安装版：$setup"

    # 校验和
    $sums = foreach ($f in $zip, $setup) { "$((Get-FileHash $f -Algorithm SHA256).Hash.ToLower())  $(Split-Path $f -Leaf)" }
    Get-ChildItem $dist -Filter '*.sha256' | Remove-Item
    $sums | Set-Content (Join-Path $dist 'SHA256SUMS.txt') -Encoding ascii
    $sums | ForEach-Object { Write-Host "SHA256 $_" }
}
