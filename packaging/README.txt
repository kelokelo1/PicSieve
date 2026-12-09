PicSieve
========

How to run
  Portable (zip): unzip and double-click PicSieve.exe.
    Keep PicSieve.exe and WebView2Loader.dll in the same folder.
  Installer (setup.exe): follow the prompts. No administrator rights are needed.
    It installs to %LOCALAPPDATA%\Programs\PicSieve and can be removed from
    Settings > Apps.

Requirements
  64-bit Windows 10 or 11 with the Microsoft Edge WebView2 Runtime.
  Windows 11 ships with it, and most Windows 10 PCs already have it.
  The installer adds it automatically if it is missing. For the portable
  version, get it here if needed:
  https://developer.microsoft.com/microsoft-edge/webview2/

Where your data is stored
  Settings (config.json), the recycle bin and the thumbnail cache are kept
  next to PicSieve.exe. If that folder is not writable, they are stored in
  %LOCALAPPDATA%\shaituqi instead.

Basic controls
  Left click: move to target folder   Right click: delete   Middle click: zoom
  A / D: previous / next page   Backspace or mouse side button: delete page
  Ctrl+Z: undo   1-9: move to a category folder
  Hide to background (default Alt+Q): hide / show the window

Notes
  Camera RAW files are shown using the JPEG preview embedded by the camera.
  HEIC photos need the "HEIF Image Extensions" from the Microsoft Store.
  PicSieve is not code-signed. If Windows shows "Windows protected your PC",
  click "More info" and then "Run anyway".
