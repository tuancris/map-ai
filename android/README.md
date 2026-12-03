# Map AI cho Android

App điều khiển Map AI trên máy tính từ điện thoại. Máy tính vẫn chạy agent và sửa code, điện thoại chỉ là màn hình chat thứ hai.

```text
Điện thoại ──ws:// qua Tailscale──► Map AI (src/remote) ──► hàng đợi chat như khi gõ trên máy
```

## Dùng

1. Cài Tailscale trên máy tính và điện thoại, đăng nhập cùng một tài khoản.
2. Map AI trên máy tính: **Cài đặt › Điện thoại › Cho phép điện thoại kết nối**.
3. Mở app trên điện thoại, chọn **Quét mã QR**.

## Build

Cần JDK 17 trở lên và Android SDK Platform 35. Đặt `ANDROID_HOME` hoặc
để Android Studio tạo `local.properties` trỏ đến SDK. Chạy trong thư mục
`android/`:

```sh
./gradlew testDebugUnitTest assembleDebug
./gradlew assembleRelease
```

Trên Windows, dùng `.\gradlew.bat`. Gradle ghi APK vào `app/build/outputs/apk/`.

Bản release được ký bằng khóa khai báo trong `keystore.properties` (không đưa vào git). **Hãy sao lưu file `.jks` và `keystore.properties`**: Android chỉ cho cập nhật app khi bản mới được ký bằng đúng khóa cũ.

## Cấu trúc

| Tệp | Vai trò |
| --- | --- |
| `data/Protocol.kt` | Message JSON, khớp với `src/remote/protocol.rs` |
| `data/Connection.kt` | WebSocket, tự nối lại khi rớt mạng, giữ trạng thái chat |
| `service/RunWatchService.kt` | Giữ kết nối khi tắt màn hình lúc agent chạy, báo khi xong |
| `ui/` | Màn ghép nối, danh sách chat, màn chat, Markdown |

Khi đổi giao thức, sửa cả hai phía và tăng `VERSION` / `PROTOCOL_VERSION` nếu bản cũ không đọc được.

## Thử trên máy không có Tailscale

Đặt `MAPAI_REMOTE_BIND=127.0.0.1` trước khi chạy Map AI để bridge nghe trên localhost. Emulator Android gọi máy tính qua `10.0.2.2`.
