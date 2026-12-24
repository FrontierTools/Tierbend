# 构建 Windows 桌面版与 NSIS 安装包（产物输出到 dist\）
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)
$env:CARGO_BUILD_JOBS = "1"
$env:CFLAGS = "-O1"
npx --yes @tauri-apps/cli@^2 build --bundles nsis
New-Item -ItemType Directory -Force dist\portable | Out-Null
Copy-Item target\release\tierbend.exe dist\portable\Tierbend.exe -Force
Copy-Item target\release\WebView2Loader.dll dist\portable\WebView2Loader.dll -Force
Copy-Item target\release\bundle\nsis\Tierbend_*_x64-setup.exe dist\ -Force
Write-Host "Done: dist\Tierbend_*_x64-setup.exe and dist\portable\Tierbend.exe"
