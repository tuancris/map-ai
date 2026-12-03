#!/bin/bash
# Cross-builds Map AI for Windows 10/11 x64 from macOS and wraps it in an NSIS
# installer. Output: dist/windows/MapAI-Setup-<version>-x64.exe.
#
# Needs: a Rust toolchain with the x86_64-pc-windows-gnullvm target, llvm-mingw
# (clang + windres) and makensis (brew install makensis).
set -euo pipefail
# LLVM tools and makensis abort with std::bad_alloc without a UTF-8 locale.
export LC_ALL=en_US.UTF-8 LANG=en_US.UTF-8
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export WINDRES=x86_64-w64-mingw32-windres
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target/windows}"
target=x86_64-pc-windows-gnullvm

version="$(tr -d '\r' < Cargo.toml | sed -nE 's/^version = "([^"]+)"$/\1/p')"
cargo build --release --locked --target "$target"
exe="$CARGO_TARGET_DIR/$target/release/mach.exe"

# Only DLLs that ship with Windows 10/11 are allowed.
llvm-objdump -p "$exe" | sed -nE 's/.*DLL Name: (.*)/\1/p' | while read -r dll; do
    case "$(printf '%s' "$dll" | tr 'A-Z' 'a-z')" in
        api-ms-win-*|advapi32.dll|bcrypt.dll|bcryptprimitives.dll|combase.dll|ncrypt.dll|dwmapi.dll|gdi32.dll|imm32.dll|kernel32.dll|ntdll.dll|ole32.dll|oleaut32.dll|opengl32.dll|shell32.dll|shlwapi.dll|uiautomationcore.dll|user32.dll|uxtheme.dll|comctl32.dll|comdlg32.dll|ws2_32.dll|userenv.dll|crypt32.dll|secur32.dll|propsys.dll) ;;
        *) echo "Unexpected DLL dependency: $dll" >&2; exit 1 ;;
    esac
done

out="$root/dist/windows"
mkdir -p "$out"
setup="$out/MapAI-Setup-$version-x64.exe"
staged="$out/MapAI.exe"
cp "$exe" "$staged"
LC_ALL=en_US.UTF-8 LANG=en_US.UTF-8 makensis -V2 -INPUTCHARSET UTF8 \
    -DVERSION="$version" -DAPP_EXE="$staged" -DOUT_FILE="$setup" \
    installer/windows/MapAI.nsi
printf '%s\n' "$version" > "$out/latest-version"
for previous in "$out"/MapAI-Setup-*-x64.exe; do
    [[ "$previous" == "$setup" ]] || rm -f -- "$previous"
done

printf '%s\n' "$setup"
