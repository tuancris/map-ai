# Builds Map AI natively on Windows (Rust MSVC toolchain + NSIS) and publishes
# the installer to the in-app update feed (%APPDATA%\Mach\updates).
# After it finishes, open Map AI > "Kiểm tra cập nhật" > "Cập nhật và mở lại".
#
# Usage: double-click scripts\build-windows.bat, or
#   powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
Write-Host "== Map AI $version ==" -ForegroundColor Cyan

# cargo
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    $candidate = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path $candidate) { $cargo = $candidate } else { throw 'Không tìm thấy cargo (Rust). Cài Rust tại https://rustup.rs' }
} else { $cargo = $cargo.Source }

# rc.exe so the exe gets its icon, version info and manifest.
if (-not $env:RC) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path $kits) {
        $rc = Get-ChildItem $kits -Recurse -Filter rc.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\rc\.exe$' } |
            Sort-Object FullName -Descending | Select-Object -First 1
        if ($rc) { $env:RC = $rc.FullName; Write-Host "rc.exe: $($rc.FullName)" }
    }
}

# makensis
$makensis = @(
    (Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'),
    (Join-Path $env:ProgramFiles 'NSIS\makensis.exe')
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $makensis) { throw 'Không tìm thấy NSIS (makensis.exe). Cài NSIS 3 tại https://nsis.sourceforge.io' }

Write-Host '-- cargo build --release' -ForegroundColor Cyan
& $cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "cargo build lỗi (mã $LASTEXITCODE)" }
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$exe = Join-Path $targetDir 'release\mach.exe'
if (-not (Test-Path $exe)) { throw "Không thấy $exe" }

$out = Join-Path $root 'dist\windows'
New-Item -ItemType Directory -Force -Path $out | Out-Null
$staged = Join-Path $out 'MapAI.exe'
Copy-Item $exe $staged -Force
$setupName = "MapAI-Setup-$version-x64.exe"
$setup = Join-Path $out $setupName

Write-Host '-- makensis' -ForegroundColor Cyan
& $makensis -V2 -INPUTCHARSET UTF8 "-DVERSION=$version" "-DAPP_EXE=$staged" "-DOUT_FILE=$setup" (Join-Path $root 'installer\windows\MapAI.nsi')
if ($LASTEXITCODE -ne 0) { throw "makensis lỗi (mã $LASTEXITCODE)" }
Get-ChildItem $out -Filter 'MapAI-Setup-*-x64.exe' | Where-Object { $_.Name -ne $setupName } |
    Sort-Object LastWriteTime -Descending | Select-Object -Skip 1 | Remove-Item -Force
Set-Content -Path (Join-Path $out 'latest-version') -Value $version -Encoding ascii

# Publish to the in-app update feed. Installer first, version file last, so the
# app never sees a version whose installer is still being copied.
$feed = Join-Path $env:APPDATA 'Mach\updates'
New-Item -ItemType Directory -Force -Path $feed | Out-Null
Copy-Item $setup (Join-Path $feed $setupName) -Force
Get-ChildItem $feed -Filter 'MapAI-Setup-*-x64.exe' | Where-Object { $_.Name -ne $setupName } |
    Sort-Object LastWriteTime -Descending | Select-Object -Skip 1 | Remove-Item -Force
Set-Content -Path (Join-Path $feed 'latest-version') -Value $version -Encoding ascii

Write-Host ''
Write-Host "XONG: Map AI $version đã sẵn sàng cập nhật." -ForegroundColor Green
Write-Host "Mở Map AI -> 'Kiểm tra cập nhật' -> 'Cập nhật và mở lại' (app tự hiện thông báo trong ~10 giây)."
