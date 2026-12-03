# Kiến trúc Goddard và bản macOS của Map AI

Khảo sát checkout Goddard `a2d28967` trong thư mục do người dùng cung cấp. Map AI được viết riêng bằng Rust. Tham chiếu bên dưới là đường dẫn trong checkout Goddard.

| Tầng Goddard | Mã nguồn và vai trò |
| --- | --- |
| Giao diện | `src/main.rs` gọi ứng dụng GPUI trong `src/lib.rs`. `waku-ui` giữ theme, input và renderer Markdown. `src/app/transcript_view.rs` dựng hàng hội thoại theo vùng nhìn thấy và cache dữ liệu từng lượt. |
| Client và tiến trình nền | `waku-client/src/client.rs` trao đổi WebSocket với daemon, theo dõi request và sự kiện theo phiên, có handshake và cursor để nối lại. `waku-daemon` và `waku-server` xử lý nhiệm vụ cục bộ, remote, luồng Git, tự động hóa và đồng bộ trạng thái. |
| Hợp đồng runtime | `waku-protocol` định nghĩa message và cấu hình. `waku-runtime/src/contract.rs` định nghĩa hành động, trạng thái yêu cầu và cấu hình đã áp dụng. `waku-runtime-host` có thể chạy driver riêng. `waku-store` lưu dữ liệu bền vững và migration. |
| Tích hợp Codex | `waku-runtime-codex/src/lib.rs` và `waku-drivers/src/driver/codex.rs` chạy App Server qua stdio, theo dõi thread, turn và các yêu cầu xác nhận. |
| Tích hợp Claude | `waku-drivers/src/driver/claude.rs` dùng CLI lâu sống với input/output stream JSON và kênh xin phép. |
| Tích hợp Cursor | `waku-drivers/src/driver/mod.rs` điều phối riêng qua ACP. `driver/acp.rs` xử lý phiên dài, kết quả, tiến trình và các yêu cầu quyền. |
| Tích hợp Antigravity | `src/agy.rs` gắn giao diện terminal của `agy` vào Goddard và dùng trạng thái phiên từ chính CLI. |
| Chức năng mở rộng | `waku-workspace`, `waku-git`, `waku-exec`, `waku-sessions` và `waku-boss` đảm nhiệm worktree, checkpoint, subprocess, nhập phiên và điều phối. Goddard đồng thời có server chia sẻ và công cụ điều khiển máy tùy chọn. |

## Thiết kế bản đầu

```text
Cửa sổ Rust / egui
    ├─ Lịch sử cục bộ và lựa chọn tài khoản
    └─ Worker cho mỗi lượt chạy
         └─ CLI chính thức trong thư mục dự án
              └─ JSONL → văn bản, hoạt động, mã phiên
```

Một tiến trình cho giao diện và một CLI cho mỗi lượt đang chạy giảm công việc lúc app rảnh. Lượt tiếp theo truyền mã phiên do hãng trả về. Map AI đặt chế độ toàn quyền qua cấu hình của từng CLI cho cả phiên mới và phiên tiếp nối. Thư mục dự án quyết định nơi chạy CLI và phạm vi ghi diff theo lượt.

Những phần cần bổ sung nếu mở rộng vượt bản đầu gồm hộp thoại xác nhận tương tác qua App Server/ACP, quản lý nhiều tài khoản hoàn chỉnh cho từng hãng, hiển thị diff theo lượt và đưa phần chọn thư mục/đăng nhập sang Windows. Bản hiện tại chỉ đóng gói và kiểm tra trên macOS.

### Nguồn kỹ thuật

- [Goddard](https://github.com/goddard-ai/goddard)
- [Codex authentication](https://developers.openai.com/codex/auth) và [Codex non-interactive mode](https://developers.openai.com/codex/noninteractive)
- [Claude Code CLI](https://code.claude.com/docs/en/cli-reference)
- [Cursor CLI authentication](https://cursor.com/docs/cli/reference/authentication) và [Cursor output format](https://cursor.com/docs/cli/reference/output-format)
- [Antigravity CLI headless](https://antigravity.google/docs/cli/headless/) và [execution modes](https://antigravity.google/docs/cli/modes/)
