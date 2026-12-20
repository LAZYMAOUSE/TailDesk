# TailDesk 建置腳本（Windows）
#
# 用法：
#   .\build.ps1            # release 版，輸出到 .\dist
#   .\build.ps1 test       # 跑單元測試
#   .\build.ps1 check      # 只做型別檢查
#
# 若已安裝 Visual Studio「使用 C++ 的桌面開發」＋ Windows SDK，會用 MSVC 工具鏈；
# 否則自動改用 rustup 的 GNU 工具鏈（不需要額外安裝 Visual Studio）。
param([string]$Action = "release")
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$hasSdk = Test-Path "${env:ProgramFiles(x86)}\Windows Kits\10\Lib"
if ($hasSdk) {
    $tc = @()
    Write-Host "使用 MSVC 工具鏈" -ForegroundColor Cyan
} else {
    $gnu = "stable-x86_64-pc-windows-gnu"
    if (-not (rustup toolchain list | Select-String $gnu)) {
        Write-Host "安裝 GNU 工具鏈…" -ForegroundColor Yellow
        rustup toolchain install $gnu --profile minimal
    }
    $sc = Join-Path $env:USERPROFILE ".rustup\toolchains\$gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained"
    $env:PATH = "$sc;$env:PATH"   # 讓 windows-sys / getrandom 找得到 dlltool.exe
    $tc = @("+$gnu")
    Write-Host "未偵測到 Windows SDK，使用 GNU 工具鏈" -ForegroundColor Cyan
}

switch ($Action) {
    "test"  { cargo @tc test --workspace }
    "check" { cargo @tc check --workspace }
    default {
        cargo @tc build --release --workspace
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        New-Item -ItemType Directory -Force dist | Out-Null
        Copy-Item target\release\taildesk-host.exe, target\release\taildesk-viewer.exe dist\ -Force
        Write-Host "`n完成：" -ForegroundColor Green
        Get-ChildItem dist | ForEach-Object { "  {0,-22} {1,6:N2} MB" -f $_.Name, ($_.Length / 1MB) }
    }
}
exit $LASTEXITCODE
