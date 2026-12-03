# Map AI cho Windows

## Cài đặt (Windows 11 x64)

Bản cài này dành cho máy Intel hoặc AMD x64. Bộ cài không yêu cầu quyền quản trị với thư mục mặc định.

1. Chạy `MapAI-Setup-<phiên bản>-x64.exe`.
2. Bấm **Tiếp**, chọn thư mục cài (mặc định `%LOCALAPPDATA%\Programs\Map AI`, không cần quyền Administrator), bấm **Cài đặt**, rồi **Hoàn tất**.
3. Mở Map AI từ Start Menu hoặc biểu tượng ngoài Desktop.

Vì bản cài chưa được ký số, lần đầu Windows SmartScreen có thể hiện "Windows protected your PC". Bấm **More info** → **Run anyway**.

Gỡ cài đặt: **Settings → Apps → Installed apps → Map AI → Uninstall**. Lịch sử chat và tài khoản trong `%APPDATA%\Mach` được giữ lại.

## Kiểm tra trên Windows 11

Trong tài khoản Windows thử chưa từng cài Map AI, chạy script sau từ thư mục gốc của repo sau khi build bộ cài. Script kiểm tra cài mới vào đường dẫn có dấu cách và chữ Unicode, mở cửa sổ, cập nhật ngầm, tự mở lại, gỡ cài và giữ dữ liệu thử.

```powershell
powershell.exe -NoProfile -File ".\installer\windows\Verify-Windows11.ps1" -InstallerPath ".\dist\windows\MapAI-Setup-0.6.21-x64.exe"
```

Nếu chính sách PowerShell không cho phép chạy script, có thể kiểm tra các bước cài, mở app, cập nhật và gỡ cài bằng giao diện. Bản dựng đã được xác minh định dạng thực thi, thư viện liên kết và cấu trúc NSIS trên macOS. Đăng nhập các agent và dán ảnh cần kiểm tra riêng trong giao diện Windows.

## Cập nhật

- Cách nhanh nhất: chạy bộ cài phiên bản mới. Bộ cài ghi đè đúng thư mục cũ và giữ nguyên dữ liệu.
- Cập nhật ngay trong app: chép `MapAI-Setup-<phiên bản>-x64.exe` và tệp `latest-version` vào `%APPDATA%\Mach\updates`. Map AI kiểm tra thư mục này mỗi 10 giây. Khi có bản mới, app hiện thông báo; bấm **Cập nhật và mở lại** để app tự cài ngầm rồi mở lại.

## Agent

Map AI dùng CLI chính thức của từng hãng:

| Agent | Cách có trên máy |
| --- | --- |
| Codex | **Tài khoản → Codex → Cài và đăng nhập** |
| Claude | **Tài khoản → Claude → Cài và đăng nhập** |
| Cursor | Mở **Tài khoản → Cursor → Cài và đăng nhập**. Map AI tự tải gói chính thức |
| Antigravity | Mở **Tài khoản → Antigravity → Cài và đăng nhập**. Map AI tự tải và kiểm tra mã SHA-512 |

Với Codex và Claude, Map AI tải CLI Windows x64 chính thức, kiểm tra SHA-256 rồi mở trình duyệt để đăng nhập. Nếu Claude hiển thị mã xác thực, dán mã vào Map AI.

Map AI tự tìm CLI trong PATH, `%APPDATA%\npm`, `%USERPROFILE%\.local\bin`, `%LOCALAPPDATA%\Programs` và thư mục WinGet.

## Kiến trúc trên Windows

- Một tệp `MapAI.exe` khoảng 8 MB, giao diện native (egui + OpenGL), không dùng Electron hay WebView, chỉ phụ thuộc DLL có sẵn trong Windows.
- Agent chạy ẩn: không bật cửa sổ console. Khi bấm Dừng hoặc khi agent rảnh, app dùng `taskkill /T` để tắt cả cây tiến trình, kể cả worker-server khoảng 250 MB của Cursor.
- Cursor và Antigravity được giữ "nóng" qua ACP. Claude được khởi động sẵn khi bạn đang gõ. Cursor được chạy thẳng bằng `node.exe` đi kèm, không qua `cmd.exe`.
- Font Segoe UI (có đủ dấu tiếng Việt) và Cascadia Mono được ánh xạ vào bộ nhớ, không chép lên RAM riêng.
- Dán ảnh bằng **Ctrl+V** với cả bốn agent. Hộp chọn tệp/thư mục là hộp thoại gốc của Windows.
- Hồ sơ tài khoản phụ của Cursor và Antigravity có `USERPROFILE` riêng. Các thư mục cá nhân được nối vào hồ sơ bằng junction, nên agent vẫn thấy `.gitconfig`, `.ssh`… của bạn.

## Build từ mã nguồn

Trên macOS (biên dịch chéo): `scripts/package-windows.sh`.

Trên Windows, cài Rust MSVC, Windows SDK và NSIS 3. Chạy lệnh sau từ thư mục gốc của repo:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/build-windows.ps1
```

Bộ cài được tạo trong `dist/windows/`.
