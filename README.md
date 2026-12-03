# Map AI

Ứng dụng desktop native cho Windows và macOS bằng Rust dành cho bốn agent CLI. Chọn thư mục dự án, chọn agent, hỏi đáp hoặc cho agent sửa dự án. Mỗi cuộc trò chuyện giữ riêng thư mục, nhà cung cấp, hồ sơ đăng nhập và mã phiên để tiếp tục đúng ngữ cảnh.

## Mã nguồn và đóng gói

| Đích | Mã nguồn | Lệnh kiểm tra và đóng gói |
| --- | --- | --- |
| Windows x64 | `src/`, `installer/windows/` | `cargo test --locked` và `powershell -ExecutionPolicy Bypass -File scripts/build-windows.ps1` |
| macOS | `src/`, `scripts/` | `cargo test --locked` và `bash scripts/package-macos.sh` |
| Android | [`android/`](android/README.md) | Chạy `./gradlew testDebugUnitTest assembleDebug` trong `android/` (Windows dùng `.\gradlew.bat`) |

Windows và macOS dùng chung dự án Rust. Android là ứng dụng đồng hành,
kết nối với Map AI desktop qua Tailscale. File cài Windows và macOS nằm trong
`dist/`. APK nằm trong `android/app/build/outputs/apk/`. Khi phát hành trên
GitHub, tải các file cài lên mục Releases.

## Bắt đầu

1. Trên Windows, chạy bộ cài trong `dist/windows/`. Trên macOS, mở DMG và kéo Map AI vào Applications.
2. Vào **Tài khoản** và chọn một hãng. Khi chưa có agent, bấm **Cài và đăng nhập**. Nút này hỗ trợ cả bốn agent trên Windows x64, và hỗ trợ Cursor cùng Antigravity trên macOS. Map AI chỉ tải agent khi cần.
3. Bấm **Đăng nhập** để mở luồng chính thức của hãng. Codex, Claude, Cursor và Antigravity dùng luồng xác thực trình duyệt của hãng. Nếu trang Claude hiển thị mã, dán mã vào Map AI. Với mọi hãng, bấm **Thêm và đăng nhập** để giữ riêng từng tài khoản. Bạn có thể bỏ trống tên hồ sơ.
4. Tạo chat và gửi câu hỏi ngay. Map AI dùng một thư mục riêng cho mỗi chat không gắn dự án. Mở thư mục dự án bằng nút **+** khi muốn agent sửa code hoặc chạy lệnh trong dự án. Nút **+** cũng đính kèm đường dẫn tệp và thư mục. Agent có thể đọc các mục đính kèm khi xử lý yêu cầu. Chuyển tab nhà cung cấp để hỏi tiếp trong cùng cuộc trò chuyện. Khi cần chuyển ngữ cảnh sang phiên khác, Map AI gửi lịch sử theo dung lượng tối đa 96 KiB. Với chat rất dài, app giữ yêu cầu gốc và ưu tiên các lượt gần nhất. Agent tiếp tục làm việc trong thư mục dự án đang mở. Có thể chạy tối đa bốn chat cùng lúc. Bấm **Enter** để gửi và **Shift+Enter** để xuống dòng. Mở menu cuộc trò chuyện bằng chuột phải hoặc Control-click.

| Nhà cung cấp | Đăng nhập | Đổi tài khoản |
| --- | --- | --- |
| Codex | Trang ChatGPT trong trình duyệt, mở qua Codex App Server | CLI mặc định hoặc hồ sơ riêng qua `CODEX_HOME` |
| Claude | Trình duyệt, với ô nhập mã trong Map AI khi cần | CLI mặc định hoặc hồ sơ riêng qua `CLAUDE_CONFIG_DIR` |
| Cursor | Trình duyệt qua Cursor Agent | CLI mặc định hoặc hồ sơ riêng (home riêng + lưu đăng nhập ra tệp, không dùng Keychain chung) |
| Antigravity | Google trong trình duyệt qua ACP | CLI mặc định hoặc hồ sơ riêng (home riêng, không đọc Keychain của tài khoản mặc định). Email đọc từ log của CLI |

Khi agent đang trả lời, **Enter** đưa tin mới vào hàng đợi của cuộc trò chuyện. Map AI tự gửi theo thứ tự sau khi lượt đang chạy kết thúc. Bấm **Gửi ngay** cạnh một tin chờ để dừng lượt hiện tại và đưa tin đó lên đầu hàng đợi. App giữ phần phản hồi đã nhận. Nếu muốn tiếp tục việc cũ, hãy gửi một yêu cầu tiếp tục.

Khi agent sửa tệp văn bản trong dự án, bấm tên tệp trong câu trả lời hoặc dưới lượt đó để mở diff bên phải. Dòng bị bỏ có nền đỏ, dòng được thêm có nền xanh. Các lượt đã lưu từ bản cũ có thể xem thay đổi Git hiện tại nếu tệp vẫn có diff so với HEAD.

Các hồ sơ riêng được đặt tên bằng chữ và số, ví dụ `cong-viec` hoặc `ca-nhan`. Sau khi đăng nhập hồ sơ, chọn email trên đầu chat hoặc trong bảng Tài khoản. Hồ sơ đang dùng có nhãn **Đang hoạt động**. Nhấp chuột phải vào hồ sơ Codex, Claude hoặc Cursor để xóa khỏi Map AI. CLI giữ thông tin đăng nhập theo cơ chế của hãng. Chọn email của hồ sơ ngay trong chat để hỏi tiếp. Nếu CLI cung cấp email, Map AI ghi nhớ email kể cả sau khi đăng xuất. Dùng một hồ sơ riêng cho mỗi tài khoản muốn chuyển qua lại. Khi đăng xuất rồi đổi tài khoản bên ngoài Map AI ở hồ sơ CLI mặc định, tạo chat mới để tránh dùng lại phiên của tài khoản cũ.

Dùng **Model** trên đầu chat để chọn model và mức suy luận khi CLI hỗ trợ. Lựa chọn được lưu theo hồ sơ. Sau khi đăng nhập Codex hoặc chuyển hồ sơ, Map AI tự đọc danh sách mới và chọn **Mặc định CLI**. **Làm mới model** đọc lại danh sách và bỏ lựa chọn đã hết quyền sử dụng.

Map AI hiển thị kết quả chat và hoạt động sửa/chạy lệnh từ CLI. Các tính năng chuyên biệt của từng ứng dụng như lịch sử ChatGPT web, trình soạn thảo Cursor hay tính năng IDE của Antigravity thuộc các ứng dụng đó. Tính năng agent được cấp theo tài khoản, cấu hình và hạn mức của hãng. Một số lệnh cần xác nhận có thể bị CLI từ chối trong chế độ headless. Xem hoạt động trong chat và dùng luồng tương tác của CLI nếu hãng cần xác nhận.

## Database

Bấm biểu tượng database trên thanh dọc bên trái (hoặc **⌘2**, trên Windows là **Ctrl+2**).

- **Kết nối mới** hỗ trợ 20 loại: PostgreSQL, MySQL, MariaDB, SQLite, SQL Server, ClickHouse, Supabase, Neon, TimescaleDB, CockroachDB, YugabyteDB, Redshift, Greenplum, openGauss, TiDB, PlanetScale, OceanBase, Apache Doris, StarRocks và Azure SQL. Các loại cùng giao thức dùng chung một driver Rust native (không Java, không WebView).
  - Tab **SSH** chọn một máy chủ đã lưu ở màn SSH để đi qua tunnel; mật khẩu và khoá dùng chung vault đã mã hoá. Host/cổng khi đó là địa chỉ database nhìn từ máy chủ SSH.
  - Tab **SSL**: Tắt, Ưu tiên, Bắt buộc (chấp nhận chứng chỉ tự ký) hoặc Xác minh chứng chỉ.
  - Tab **Nâng cao**: chế độ chỉ đọc, chế độ production (hỏi lại trước câu lệnh ghi), màu nhãn, thời gian chờ, SQL chạy khi kết nối.
- Cây bên trái: kết nối → database → schema → Bảng, View, Materialized view, Hàm, Thủ tục, Sequence, Kiểu, Trigger. Ô lọc tìm nhanh trong mọi đối tượng đã tải. Bấm đúp bảng để xem dữ liệu, bấm đúp hàm/thủ tục để mở DDL trong query. Chuột phải để tạo/xoá database, tạo bảng/view/hàm/thủ tục từ mẫu, xuất/nhập, làm rỗng hoặc xoá đối tượng, xem phiên đang chạy.
- **Query**: chọn kết nối, database và schema ngay trên thanh công cụ. **⌘Enter** chạy câu tại con trỏ hoặc đoạn đang chọn, **Shift+⌘Enter** chạy cả script, **⌘/** comment dòng, **Shift+⌘F** định dạng SQL. Gợi ý tên bảng, cột (kể cả qua alias `p.`) và từ khoá. Kết quả lớn được lấy theo trang 500 dòng bằng cursor phía máy chủ (bấm **Tải thêm**), nên RAM không tăng theo kích thước bảng; bấm **Dừng** để huỷ câu lệnh trên máy chủ. Có Explain, mở/lưu file `.sql`, xuất kết quả.
- **Dữ liệu bảng**: lọc bằng điều kiện WHERE, bấm tiêu đề cột để sắp xếp, phân trang. Bảng có khoá chính sửa được trực tiếp: bấm đúp ô để sửa, chuột phải để đặt NULL, nhân bản hoặc xoá dòng, **Thêm dòng** để chèn. **Lưu** hiện trước các câu lệnh sẽ chạy trong một transaction.
- **Cấu trúc**: cột, index, ràng buộc, trigger và DDL đầy đủ (mở được trong query).
- **Xuất** CSV, TSV, JSON, SQL INSERT, Markdown, đọc theo lô và ghi thẳng ra file (PostgreSQL CSV dùng `COPY`). **Nhập CSV** vào bảng với cột khớp theo tên (PostgreSQL dùng `COPY FROM STDIN`).
- **Phiên đang chạy**: xem các kết nối tới máy chủ và kết thúc phiên đang giữ lock.

### Phím tắt (theo DataGrip)

Nhấn `Shift+⌘/` (Windows: `F1`) để xem toàn bộ. Hay dùng nhất:

| Việc | macOS | Windows |
|---|---|---|
| Chạy câu tại con trỏ / đoạn chọn | `⌘Enter` | `Ctrl+Enter` |
| Chạy cả script | `Shift+⌘Enter` | `Ctrl+Shift+Enter` |
| Dừng câu lệnh | `⌘F2` | `Ctrl+F2` |
| Query mới | `Shift+⌘L` | `Ctrl+Shift+L` |
| Đi tới bảng / đối tượng | `⌘O` | `Ctrl+N` |
| Định dạng SQL | `Option+⌘L` | `Ctrl+Alt+L` |
| Comment dòng | `⌘/` | `Ctrl+/` |
| Nhân bản / xoá dòng | `⌘D` / `⌘Delete` | `Ctrl+D` / `Ctrl+Y` |
| Đóng tab / tab kế / tab trước | `⌘W` / `Shift+⌘]` / `Shift+⌘[` | `Ctrl+F4` / `Alt+Right` / `Alt+Left` |
| Mở dữ liệu / DDL của đối tượng đang chọn | `F4` / `⌘B` | `F4` / `Ctrl+B` |

### Sao lưu và khôi phục PostgreSQL

Chuột phải vào database → **Sao lưu…**. Mặc định là **Về database local**: chọn kết nối PostgreSQL trên máy này và tên database mới, bấm **Bắt đầu sao lưu**. Map AI tạo database mới rồi nạp dữ liệu vào đó trong một lượt; không cần tự tạo database và restore như pgAdmin.

- Kết nối qua SSH: pg_dump chạy ngay trên máy chủ, nén zstd tại chỗ (lùi về lz4/gzip nếu máy chủ không hỗ trợ), nên chỉ dữ liệu đã nén đi qua mạng. Mật khẩu database được truyền qua một tệp tạm riêng tư trên máy chủ, không xuất hiện trong danh sách tiến trình.
- Dữ liệu tải về được đổ thẳng vào pg_restore trong lúc đang tải, nên thời gian khôi phục chồng lên thời gian truyền.
- Mặc định bỏ owner, quyền và tablespace để bản sao chạy được với user local. **Tuỳ chọn nâng cao** có đủ lựa chọn như pgAdmin: định dạng, mức nén, số luồng, chỉ cấu trúc/chỉ dữ liệu, các mục không lưu, INSERT thay COPY, chọn hoặc bỏ schema/bảng, bỏ dữ liệu của một số bảng.
- **Chỉ lưu file** ghi file custom/tar/thư mục/SQL. **Khôi phục từ file…** nạp file của pg_dump hoặc file `.sql` vào database mới hoặc có sẵn.
- Cần pg_dump/pg_restore trên máy này (Homebrew `postgresql@16`, Postgres.app hoặc bộ cài EnterpriseDB trên Windows); Map AI tự tìm và chọn bản phù hợp với phiên bản máy chủ.
- MySQL/MariaDB dùng mysqldump (có thể nạp luôn vào database local), SQLite dùng `VACUUM INTO`, SQL Server dùng `BACKUP DATABASE` trên máy chủ.

Tác vụ sao lưu hiện trong một tab riêng với từng bước, tốc độ, nhật ký và nút huỷ.

## SSH và quản lý tệp

Bấm biểu tượng terminal trên thanh dọc bên trái (hoặc **⌘3**, trên Windows là **Ctrl+3**) để mở màn SSH. **⌘1** mở chat, **⌘2** mở Database. Ba màn chạy độc lập cùng lúc; phiên SSH vẫn giữ kết nối khi bạn chuyển qua lại.

- **Máy chủ mới** lưu tên, nhóm, địa chỉ, cổng, tên đăng nhập và cách xác thực: mật khẩu, khoá SSH (OpenSSH, PEM, PuTTY, có passphrase) hoặc ssh-agent. Trên Windows, ssh-agent là OpenSSH Agent hoặc Pageant. Bấm vào thẻ máy chủ để kết nối. Chuột phải để mở thêm phiên, mở trình quản lý tệp, sửa, nhân bản, sao chép lệnh `ssh` hoặc xoá.
- Lần đầu kết nối, Map AI hiện dấu vân tay SHA-256 của máy chủ để bạn xác nhận. Máy chủ đã có trong `~/.ssh/known_hosts` thì không hỏi lại. Khi khoá máy chủ thay đổi, Map AI cảnh báo trước khi cho kết nối tiếp.
- Khi terminal hỏi mật khẩu (`sudo`, `git`, `ssh`…) và máy chủ có mật khẩu đã lưu, một gợi ý hiện ngay dưới con trỏ. Bấm **Enter** để điền mật khẩu, **Esc** để bỏ qua. Gõ phím khác thì gợi ý tự đóng để bạn tự nhập. Map AI không gợi ý ở các câu hỏi đặt mật khẩu mới (`New password`, `Retype`…). Với máy chủ dùng khoá SSH, bạn vẫn có thể lưu mật khẩu để dùng cho sudo.
- Terminal hỗ trợ 256 màu và truecolor, chuột trong `htop`/`vim`/`tmux`, bracketed paste, gõ tiếng Việt bằng bộ gõ và lịch sử cuộn 10 000 dòng. Kéo chuột để chọn chữ. **⌘C** để sao chép. Trên Windows, **Ctrl+C** sao chép khi có chữ đang chọn, còn không thì ngắt lệnh như bình thường.
- **Tệp · SFTP** mở hai cột: máy này bên trái, máy chủ bên phải. Kéo tệp hoặc thư mục giữa hai cột để tải lên hoặc tải về. Có thể thả tệp từ Finder/Explorer vào cột máy chủ. Bấm đúp để mở thư mục. Bấm vào đường dẫn để nhập đường dẫn khác. Map AI truyền nhiều tệp song song qua cùng kết nối, hiển thị tiến độ, tốc độ và cho huỷ. Tệp tải về được ghi tạm rồi mới đổi tên, nên khi lỗi hoặc huỷ sẽ không để lại tệp dở dang.
- Mật khẩu, khoá và passphrase được mã hoá ChaCha20-Poly1305 trong `ssh_vault.json`. Khoá của vault nằm trong tệp `vault.key` chỉ tài khoản của bạn đọc được (macOS) hoặc được Windows bảo vệ bằng DPAPI. Map AI không bao giờ hỏi mật khẩu hệ thống hay master password.
- Màn SSH không chạy gì cho tới khi bạn mở nó. Kết nối mạng chạy trên hai luồng nền, chỉ khởi động khi có phiên đầu tiên.

## Hạn mức sử dụng

Bấm **Hạn mức** cạnh bộ chọn model để mở bảng số dư và thời gian đặt lại của tài khoản đang dùng. Map AI đọc dữ liệu qua agent của Codex, Claude và Antigravity. Các gói có thể trả về các chu kỳ khác nhau. Với Cursor, mục này mở trang sử dụng chính thức theo loại gói.

## Lịch sử

- Nhấp chuột phải vào chat để đổi tên, ghim, bỏ ghim hoặc xóa. Chat ghim nằm trên cùng.
- Dán ảnh bằng **⌘V** trong ô nhập. Cả bốn agent nhận tối đa bốn ảnh dán mỗi tin. Map AI nén ảnh ngoài luồng giao diện, lưu ảnh tạm trong thư mục dữ liệu và chỉ gửi khi bấm **Gửi**. Khi đổi agent, ngữ cảnh chuyển tiếp là văn bản gần đây. Có thể dán lại ảnh nếu cần agent mới xem ảnh trực tiếp.

- Nhấp chuột phải vào chat rồi chọn **Xóa cuộc trò chuyện**. Với Codex, Map AI cũng yêu cầu CLI xóa bản ghi phiên khi có mã phiên. Các phiên cũ của Claude và các phiên Cursor hoặc Antigravity lưu bên nhà cung cấp được quản lý tại đó.
- Map AI gọi Claude Code với `--no-session-persistence`. Khi hỏi tiếp, app gửi lại phần gần đây của cuộc trò chuyện để Claude có ngữ cảnh. Claude vẫn nhận prompt và dữ liệu cần xử lý để trả lời.

- Map AI dùng phiên tạm cho Codex và thư mục hồ sơ riêng cho Cursor cùng Antigravity. Khi nâng cấp từ 0.4.14, đăng nhập lại hồ sơ mặc định của Cursor hoặc Antigravity trong Map AI để dùng thư mục mới. Lịch sử Map AI vẫn nằm trên máy và các lượt mới vẫn gửi prompt qua CLI của hãng.
- Khi đính kèm, Map AI lưu đường dẫn thay vì sao chép tệp. Việc agent đọc nội dung qua CLI vẫn tuân theo quyền của CLI.

## Giao diện

Mở **Cài đặt → Giao diện** ở cuối thanh bên để chọn **Sáng** hoặc **Tối**. Map AI áp dụng ngay và ghi nhớ lựa chọn trên máy.

## Cập nhật trên máy này

Mục **Cài đặt → Cập nhật** hiện phiên bản đang dùng. Map AI kiểm tra bản phát hành cục bộ mỗi 10 giây và hiện thông báo khi có bản mới. Với app đã cài trong Applications, bấm **Cập nhật và mở lại** để tự thay phiên bản. Có thể mở DMG nếu muốn cài tay. Khi chuyển từ Mạch 0.1.x sang Map AI, chỉ mở một app tại một thời điểm vì hai bản dùng chung lịch sử và hồ sơ.

Script đóng gói đặt DMG đã xác minh và số phiên bản vào thư mục `updates` trong thư mục dữ liệu. Nó dọn các DMG Map AI cũ trong `dist` và nguồn cập nhật sau khi xuất bản bản mới. Tăng phiên bản trong Cargo.toml khi phát hành để bản đang chạy nhận ra bản mới.

## Kiến trúc

Nghiên cứu cấu trúc và giới hạn của Goddard trong [ARCHITECTURE.md](ARCHITECTURE.md).

- Rust và egui/Glow vẽ cửa sổ qua nền tảng native, chạy không cần Electron hoặc WebView.
- Cursor và Antigravity chạy qua ACP (`cursor-agent acp`, `agy acp`): một tiến trình được giữ "nóng" giữa các lượt và khởi động sẵn khi bạn bắt đầu gõ, nên bỏ qua ~2,5 s khởi động CLI mỗi lượt. Tối đa 2 agent nóng, tự tắt cả nhóm tiến trình sau 3 phút rảnh hoặc khi thoát app (kể cả `worker-server` ~250 MB của Cursor). Nếu CLI không hỗ trợ ACP, app quay về chế độ `--print`.
- Claude được khởi động sẵn một tiến trình dự phòng khi đang gõ (bỏ ~1,2 s khởi động); tiến trình này tự tắt sau 90 s nếu không dùng. Codex App Server khởi động ~0,06 s nên không cần giữ nóng.
- Lượt chạy kết thúc ngay khi CLI gửi kết quả cuối, không chờ CLI tự thoát (tiết kiệm 0,3–1,4 s). Câu trả lời phụ thuộc vào model, mạng và máy chủ của hãng.
- Worker đọc JSON theo dòng, chuẩn hóa phản hồi, hoạt động và mã phiên. Codex App Server gửi chữ từng phần ngay khi model sinh ra, cùng với trạng thái dùng công cụ. Giao diện chỉ vẽ lại khi có sự kiện, bỏ qua dựng các lượt nằm ngoài màn hình (dùng chiều cao đã đo), hiển thị Markdown theo từng khối để khi stream chỉ khối cuối được dàn lại. Font hệ thống được ánh xạ bằng mmap nên không tốn RAM riêng.
- Bản ghi được lưu cục bộ tại `~/Library/Application Support/Mach`. Biến `MACH_DATA_DIR` cho phép chọn thư mục dữ liệu khác khi chạy từ Terminal.
- Map AI chạy cả bốn CLI với quyền của tài khoản hệ điều hành đang mở app. Agent có thể đọc và sửa tệp, chạy lệnh và truy cập mạng ngay cả khi chat chưa gắn dự án. Kết nối SSH dùng cấu hình và thông tin xác thực SSH của máy.

## Bản Windows

Cùng một mã nguồn cho cả macOS và Windows. Mọi khác biệt giữa hai hệ nằm trong `src/platform.rs` và `src/install_update_windows.rs`. Chạy `scripts/package-windows.sh` trên Mac để biên dịch chéo `MapAI.exe` (Windows 10/11 x64), tạo bộ cài NSIS `MapAI-Setup-<phiên bản>-x64.exe` trong `dist/windows/`. Hướng dẫn cài và cập nhật trên Windows nằm trong `installer/windows/README-Windows.md`.

Trên chính máy Windows (đã cài Rust MSVC và NSIS 3), bấm đúp `scripts/build-windows.bat`: script biên dịch bản release, tạo bộ cài NSIS và chép bộ cài cùng tệp `latest-version` vào `%APPDATA%\Mach\updates`, để app hiện thông báo **Cập nhật và mở lại**.

## Build và kiểm tra trên Mac

Cần macOS, Rust 1.89 trở lên, Xcode Command Line Tools và `dmgbuild`. Có thể trỏ `DMGBUILD_BIN` tới bản `dmgbuild` trong môi trường Python riêng.

```sh
cargo test --locked
scripts/package-macos.sh
```

Bản thử ký ad hoc và dành cho máy cá nhân. Để chạy kiểm tra tích hợp Codex có dùng hạn mức tài khoản đã đăng nhập, chạy `cargo test --locked authenticated_codex_edits_and_resumes -- --ignored`. Bài thử tạo tệp trong thư mục tạm, đọc lại bằng lệnh terminal và tiếp tục đúng phiên.

Để thử Claude Code bằng CLI đã đăng nhập, chạy `cargo test --locked authenticated_claude_edits_and_resumes -- --ignored`. Bài thử tạo một tệp trong thư mục tạm và tiếp tục phiên Claude.
