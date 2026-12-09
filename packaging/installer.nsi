; PicSieve installer (NSIS 3, called by build.ps1 -Package)
;   makensis /DVERSION=1.5.0 /DSRC=<staging folder> /DOUTFILE=<output> [/DWV2_SETUP=<WebView2 bootstrapper>] installer.nsi
;
; - Per-user install to %LOCALAPPDATA%\Programs\PicSieve: no admin rights, no UAC prompt.
;   The folder is writable, so settings / recycle bin / cache stay next to the exe, same as the portable build.
; - Upgrading only replaces program files and never touches user data.
; - Uninstall keeps user data by default (the recycle bin may still hold deleted photos).
; - Installs the WebView2 runtime silently if it is missing.

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef SRC
  !error "Pass /DSRC=<folder containing PicSieve.exe>"
!endif
!ifndef OUTFILE
  !define OUTFILE "PicSieve-v${VERSION}-windows-x64-setup.exe"
!endif

!define APP_ID "PicSieve"
!define APP_NAME "PicSieve"
!define PUBLISHER "kelokelo1"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"
!define WV2_GUID "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "${APP_NAME} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP_ID}"
InstallDirRegKey HKCU "Software\${APP_ID}" "InstallDir"
BrandingText "${APP_NAME} ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "FileDescription" "${APP_NAME} Setup"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "LegalCopyright" "Copyright (c) 2026 ${PUBLISHER}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!define MUI_ICON "..\src-tauri\icons\icon.ico"
!define MUI_UNICON "..\src-tauri\icons\icon.ico"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_NODESC
!define MUI_FINISHPAGE_RUN "$INSTDIR\PicSieve.exe"
!define MUI_FINISHPAGE_RUN_TEXT "立即运行 ${APP_NAME}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "${APP_NAME} 只支持 64 位 Windows 10 / 11。"
    Abort
  ${EndIf}
FunctionEnd

Section "${APP_NAME}（必需）" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"

  retry:
  ClearErrors
  Delete "$INSTDIR\PicSieve.exe"
  ${If} ${FileExists} "$INSTDIR\PicSieve.exe"
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${APP_NAME} 正在运行，请先关闭它，然后点「重试」。" IDRETRY retry
    Abort
  ${EndIf}

  File "${SRC}\PicSieve.exe"
  File "${SRC}\WebView2Loader.dll"
  File "${SRC}\README.txt"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\PicSieve.exe"

  WriteRegStr HKCU "Software\${APP_ID}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\PicSieve.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" $0

  Call EnsureWebView2
SectionEnd

Section "桌面快捷方式" SecDesktop
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\PicSieve.exe"
SectionEnd

Function EnsureWebView2
  ; The 32-bit view maps HKLM\SOFTWARE\Microsoft to WOW6432Node, where WebView2 registers itself
  SetRegView 32
  ReadRegStr $0 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\${WV2_GUID}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    ReadRegStr $0 HKCU "Software\Microsoft\EdgeUpdate\Clients\${WV2_GUID}" "pv"
  ${EndIf}
  ${If} $0 != ""
  ${AndIf} $0 != "0.0.0.0"
    DetailPrint "已检测到 WebView2 运行时 $0"
    Return
  ${EndIf}
!ifdef WV2_SETUP
  DetailPrint "正在安装 Microsoft Edge WebView2 运行时（需要联网，约 1 分钟）…"
  InitPluginsDir
  File "/oname=$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" "${WV2_SETUP}"
  ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /silent /install' $1
  ${If} $1 != 0
    MessageBox MB_ICONEXCLAMATION "WebView2 运行时安装失败（代码 $1）。$\n${APP_NAME} 需要它才能运行，请稍后到下面的网址手动安装：$\nhttps://developer.microsoft.com/microsoft-edge/webview2/"
  ${EndIf}
!else
  MessageBox MB_ICONEXCLAMATION "没有检测到 WebView2 运行时，${APP_NAME} 需要它才能运行。$\n点「确定」打开下载页面。"
  ExecShell "open" "https://developer.microsoft.com/microsoft-edge/webview2/"
!endif
FunctionEnd

Section "Uninstall"
  retry:
  ClearErrors
  Delete "$INSTDIR\PicSieve.exe"
  ${If} ${FileExists} "$INSTDIR\PicSieve.exe"
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "${APP_NAME} 正在运行，请先关闭它，然后点「重试」。" IDRETRY retry
    Abort
  ${EndIf}
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$INSTDIR\.write_probe"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "$DESKTOP\${APP_NAME}.lnk"

  ; User data is kept by default, including silent uninstall (/S)
  ${If} ${FileExists} "$INSTDIR\config.json"
  ${OrIf} ${FileExists} "$INSTDIR\回收站\*.*"
  ${OrIf} ${FileExists} "$INSTDIR\cache\*.*"
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "要同时删除设置、回收站和缩略图缓存吗？$\n$\n回收站里可能还有你删掉但没彻底清空的图片，删除后无法恢复。$\n选「否」会保留这些文件，重新安装后可以继续使用。" /SD IDNO IDNO keep
    RMDir /r "$INSTDIR\回收站"
    RMDir /r "$INSTDIR\cache"
    Delete "$INSTDIR\config.json"
    Delete "$INSTDIR\recycle_map.json"
    Delete "$INSTDIR\*.tmp"
  ${EndIf}
  keep:
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\${APP_ID}"
SectionEnd
