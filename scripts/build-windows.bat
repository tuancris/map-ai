@echo off
rem Map AI - build ban Windows va dua vao muc cap nhat trong app.
rem Bam dup file nay. Can: Rust (MSVC) va NSIS 3 da cai tren may.
setlocal EnableExtensions
chcp 65001 >nul
cd /d "%~dp0.."

rem --- Phien ban lay tu Cargo.toml ---
set "V="
for /f "tokens=2 delims==" %%v in ('findstr /b /c:"version = " Cargo.toml') do if not defined V set "V=%%v"
if not defined V goto :novers
set "V=%V: =%"
set "V=%V:"=%"
echo ===== Map AI %V% =====

rem --- cargo ---
set "CARGO=cargo"
where cargo >nul 2>nul || set "CARGO=%USERPROFILE%\.cargo\bin\cargo.exe"
if not "%CARGO%"=="cargo" if not exist "%CARGO%" goto :nocargo

rem --- rc.exe (de exe co icon va thong tin phien ban) ---
if not defined RC for /f "delims=" %%r in ('dir /b /s "%ProgramFiles(x86)%\Windows Kits\10\bin\rc.exe" 2^>nul ^| findstr /i "\\x64\\rc.exe"') do set "RC=%%r"
if defined RC echo rc.exe: %RC%

rem --- makensis ---
set "NSIS=%ProgramFiles(x86)%\NSIS\makensis.exe"
if not exist "%NSIS%" set "NSIS=%ProgramFiles%\NSIS\makensis.exe"
if not exist "%NSIS%" goto :nonsis

echo.
echo [1/3] cargo build --release ...
"%CARGO%" build --release --locked || goto :fail
if not exist "target\release\mach.exe" goto :fail

echo.
echo [2/3] Tao bo cai NSIS ...
if not exist "dist\windows" mkdir "dist\windows"
copy /y "target\release\mach.exe" "dist\windows\MapAI.exe" >nul || goto :fail
set "SETUP=MapAI-Setup-%V%-x64.exe"
"%NSIS%" -V2 -INPUTCHARSET UTF8 "-DVERSION=%V%" "-DAPP_EXE=%CD%\dist\windows\MapAI.exe" "-DOUT_FILE=%CD%\dist\windows\%SETUP%" "installer\windows\MapAI.nsi" || goto :fail
for %%f in ("dist\windows\MapAI-Setup-*-x64.exe") do if /i not "%%~nxf"=="%SETUP%" del /q "%%f"
>"dist\windows\latest-version" echo %V%
for %%f in ("..\MapAI-Setup-*-x64.exe") do del /q "%%f"
copy /y "dist\windows\%SETUP%" "..\%SETUP%" >nul

echo.
echo [3/3] Dua vao muc cap nhat cua app ...
set "FEED=%APPDATA%\Mach\updates"
if not exist "%FEED%" mkdir "%FEED%"
copy /y "dist\windows\%SETUP%" "%FEED%\%SETUP%" >nul || goto :fail
for %%f in ("%FEED%\MapAI-Setup-*-x64.exe") do if /i not "%%~nxf"=="%SETUP%" del /q "%%f"
>"%FEED%\latest-version" echo %V%

echo.
echo ===== XONG: Map AI %V% da san sang =====
echo Mo Map AI -^> "Kiem tra cap nhat" -^> "Cap nhat va mo lai" (app tu bao sau ~10 giay).
goto :end

:novers
echo LOI: khong doc duoc phien ban trong Cargo.toml.
goto :end
:nocargo
echo LOI: khong tim thay cargo. Cai Rust tai https://rustup.rs
goto :end
:nonsis
echo LOI: khong tim thay NSIS (makensis.exe). Cai NSIS 3 tai https://nsis.sourceforge.io
goto :end
:fail
echo.
echo LOI: build that bai, xem thong bao phia tren.
:end
echo.
pause
