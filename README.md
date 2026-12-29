# Map AI

**A lightweight desktop workspace for four AI agents, SSH, and databases.**

Keep Codex, Claude Code, Grok (Cursor Agent), and Antigravity available without leaving four desktop interfaces open, plus a built-in free agent that needs no account. Map AI runs each agent through its CLI and gives it a native desktop chat with streaming replies, image attachments, and file diffs. Switch agents in the same conversation and carry recent context forward.

The Windows and macOS interface is built in Rust with egui. It has no embedded browser or Electron runtime. The same window also handles SSH, SFTP, and SQL, so you can work with the agent, open a server terminal, and inspect a database from one workspace.

## Memory footprint

| Setup | RAM for the desktop interface | What stays open |
| --- | ---: | --- |
| Four separate agent apps or editors | **~4 GB** if each uses ~1 GB | Four desktop interfaces |
| Map AI with all four agent integrations available | **~66 MiB** measured at idle on Windows | One native Map AI window |

Map AI was measured on Windows x64 with a fresh profile and no agent session running, using the process's private working set. A separate check of an existing Map AI session on the same machine showed ~92 MiB for the main window. The 4 GB figure is an estimate for the scenario above. Running agent CLIs use additional RAM, and their footprint varies by provider and task.

[Download Map AI](https://github.com/tuancris/map-ai/releases/latest)

## What you can do

- **Work with multiple AI agents.** Switch providers in the same conversation and carry recent context forward. Each chat keeps its project folder, provider, account profile, and session context.
- **Manage servers.** Open SSH terminals and transfer files over SFTP without leaving the workspace. Saved connections support SSH keys, agent authentication, or passwords.
- **Work with databases.** Browse schemas, run SQL, inspect and edit rows, and export results. Connect directly or through an SSH tunnel, with read-only access and confirmation before writes on configured production connections.
- **Try HTTP APIs.** Paste a cURL command to create a request, send it, read the formatted response, and copy the request back out as cURL.
- **Continue from your phone.** Pair the Android companion with your desktop over Tailscale to follow and continue AI conversations.

## Download

Check [GitHub Releases](https://github.com/tuancris/map-ai/releases) for available installers and the Android companion APK.

- **Windows** — Run the x64 setup executable.
- **macOS** — Open the DMG and drag Map AI to Applications. The build is ad hoc signed.
- **Android** — Install the APK, sign in to Tailscale on both devices, and enable phone connections in desktop Settings. Scan the pairing QR code from the Android app.

## Get started

1. Open Accounts (**Tài khoản**), select a provider, and sign in through its browser authentication flow. If Claude shows an authorization code, paste it into Map AI. **Cài và đăng nhập** installs the required CLI for all four providers on Windows x64 and for Grok and Antigravity on macOS. The **Miễn phí** provider works immediately with no sign-in.
2. Start a chat, or use **+** to open a project folder and attach files or directories by path. Chats without a project use their own working directory. Up to four chats can run at once.
3. Use **Enter** to send a message and **Shift+Enter** for a line break. While a turn runs, new messages queue in order. Use **Gửi ngay** to interrupt the current turn, keep its partial response, and send that queued message next.
4. Select any text in the conversation and press **Ctrl+C** on Windows or **Cmd+C** on macOS. Hover over a citation to see its destination. Click a web citation to open it in your default browser, or a changed file to open its diff.
5. Paste up to four images per message into the composer using **Ctrl+V** or **Cmd+V**. Map AI processes images in the background and sends them with the message. When switching providers, recent text transfers as context. Paste images again if the new provider needs them.

### Providers and accounts

| Provider | Sign-in flow | Account profiles |
| --- | --- | --- |
| Codex | ChatGPT browser sign-in through Codex App Server | Default CLI profile or an isolated profile via `CODEX_HOME` |
| Claude | Browser sign-in with a code prompt in Map AI when needed | Default CLI profile or an isolated profile via `CLAUDE_CONFIG_DIR` |
| Grok | Browser sign-in through Cursor Agent (Cursor now ships Grok) | Default CLI profile or an isolated home with file-based login |
| Antigravity | Google browser sign-in through ACP | Default CLI profile or an isolated home |
| Miễn phí | None. Built-in agent on Kilo AI Gateway free models | Not needed |

The **Miễn phí** provider is a small agent built into Map AI. It calls free models through the public [Kilo AI Gateway](https://kilo.ai/docs/gateway) (`kilo-auto/free` by default) and runs shell, file and search tools in the chat's folder. Kilo limits anonymous use to about 200 requests per hour per IP, and free upstream models may log prompts, so do not send secrets through it. When a model is rate limited, Map AI switches to another free model. Image attachments are not supported.

Use **Thêm và đăng nhập** to add separate accounts and switch between them from the chat header. Model and reasoning options are stored per profile where supported. Open **Hạn mức** to view available usage and reset times for Codex, Claude, and Antigravity, or to open Grok's (Cursor) usage page.

In **Tài khoản**, open **Phân tích** next to a signed-in Claude or Codex account to see its current five-hour limit and the last recorded window. The device table shows tokens reported by agents run from Map AI and each device's share of those recorded tokens. The provider's account-wide percentage can include usage from other apps, and its subscription budget has no fixed conversion to raw tokens.

For a combined view, select the same private shared or synced folder on each desktop under **Thư mục đồng bộ**. Map AI shares device names, local IPs, usage counters, and quota snapshots for tracked accounts. Keep the folder accessible only to the people who should see those statistics. History begins when Map AI starts recording usage.

Switch providers within the same conversation to continue the work. When context needs to move between sessions, Map AI sends up to 96 KiB of history and prioritizes the original request and recent turns. Chats can be renamed, pinned, or deleted from their context menu. Consecutive messages to the same agent and account continue its CLI session, so the agent keeps the files and command output it has already read. Claude Code and Codex store those sessions as plain text under their own folders on your machine (`~/.claude`, `~/.codex`, or the account profile folder), and deleting a chat in Map AI deletes them too. Map AI starts a new session from the history after a failed turn, or when a large session has been idle for over an hour. Cursor and Antigravity retention follows each CLI's behavior.

## Database workspace

Open the database icon in the sidebar or press **Ctrl+2** on Windows or **Cmd+2** on macOS.

- Connect to PostgreSQL, MySQL, MariaDB, SQLite, SQL Server, ClickHouse, Supabase, Neon, TimescaleDB, CockroachDB, YugabyteDB, Redshift, Greenplum, openGauss, TiDB, PlanetScale, OceanBase, Apache Doris, StarRocks, or Azure SQL.
- Configure SSH tunnels, TLS verification, connection timeouts, read-only mode, and confirmation before writes on production connections.
- Browse schemas and database objects, inspect DDL, edit tables with primary keys, and preview changes before committing them in a transaction.
- Run SQL with completion, formatting, Explain, cancellation, and paginated results. Export CSV, TSV, JSON, SQL INSERT, or Markdown, or import CSV by column name.
- Back up PostgreSQL to a local database or a file with `pg_dump` and `pg_restore`. Over SSH, Map AI can compress the dump on the server and stream it into the restore process. MySQL and MariaDB use `mysqldump`, SQLite uses `VACUUM INTO`, and SQL Server uses `BACKUP DATABASE`.

| Action | macOS | Windows |
| --- | --- | --- |
| Run selection or statement at cursor | Cmd+Enter | Ctrl+Enter |
| Run script | Shift+Cmd+Enter | Ctrl+Shift+Enter |
| Stop query | Cmd+F2 | Ctrl+F2 |
| New query | Shift+Cmd+L | Ctrl+Shift+L |
| Find database object | Cmd+O | Ctrl+N |
| Format SQL | Option+Cmd+L | Ctrl+Alt+L |
| Show all shortcuts | Shift+Cmd+/ | F1 |

## API workspace

Open the API icon in the sidebar or press **Ctrl+4** on Windows or **Cmd+4** on macOS.

- Press **Ctrl+O** to import cURL (bash, CMD, or PowerShell line continuations) or a Postman collection or environment file. cURL can also be pasted straight into the address bar. Export any folder as a Postman v2.1 collection.
- Edit query parameters, headers, authentication, and JSON, XML, HTML, text, form-data, urlencoded, binary, or GraphQL bodies. Tables have descriptions and bulk editing.
- Organize requests in nested folders by dragging them.
- Send with **Ctrl+Enter**. Responses show status, time, size, cookies, and headers, with JSON formatting, search, copy, and save.
- Add tests for status, time, headers, and JSON values, and save values such as a login token into variables for the next request. Postman scripts are not run.
- Switch environments, reuse values such as `{{baseUrl}}`, and generate `{{$guid}}` or `{{$timestamp}}`.
- Copy any request as cURL, Python, or JavaScript.
- Everything saves automatically in `api.json` in the app data folder. That file and exported collections are not encrypted, so tokens you enter are stored as plain text.

## SSH and SFTP

Open the terminal icon in the sidebar or press **Ctrl+3** on Windows or **Cmd+3** on macOS. SSH sessions stay connected as you switch workspaces.

- Save servers with a password, SSH key, or agent authentication. Map AI verifies host keys and reports changes before reconnecting.
- Use the terminal with true color, mouse input, bracketed paste, and 10,000 lines of scrollback. On Windows, **Ctrl+C** copies a selection or interrupts the command when there is no selection.
- Transfer files and directories with the two-pane SFTP browser. Transfers show progress, speed, and cancellation. Downloads are renamed into place after they finish.
- Saved credentials use an encrypted local vault. On macOS, the vault key is readable only by your account. On Windows, DPAPI protects it.

## Build from source

| Target | Requirements | Build and test |
| --- | --- | --- |
| Windows x64 | Rust MSVC, Windows SDK, NSIS 3 | `cargo test --locked` and `powershell -ExecutionPolicy Bypass -File scripts/build-windows.ps1` |
| macOS | Rust, Xcode Command Line Tools, `dmgbuild` | `cargo test --locked` and `bash scripts/package-macos.sh` |
| Android | JDK 17+, Android SDK Platform 35 | Run `./gradlew testDebugUnitTest assembleDebug` in `android/`. On Windows use `.\gradlew.bat`. |

Windows and macOS share the Rust code in `src/`. Desktop installers are written to `dist/`. Android code lives in [android/](android/) and Gradle places APKs in `android/app/build/outputs/apk/`. The Android release signing key and its configuration belong outside Git.

Desktop packaging also stages installers for the local in-app update feed. From 0.6.27 the app also checks [GitHub Releases](https://github.com/tuancris/map-ai/releases) every 30 minutes, downloads this platform's installer, verifies its SHA-256 digest, and shows the update dialog. Earlier builds need one manual install from GitHub.

See [ARCHITECTURE.md](ARCHITECTURE.md) for the desktop architecture and [installer/windows/README-Windows.md](installer/windows/README-Windows.md) for the Windows installer. Map AI uses egui and native platform integration. It stores desktop history locally and runs provider CLIs under the account that opened the app.

## Credits

Map AI is maintained by [tuancris](https://github.com/tuancris). Claude Code contributed to the original desktop implementation, the Android companion and its desktop bridge, and the saved SSH and database integrations.

## License

Map AI is released under the [MIT License](LICENSE). Vendored dependencies retain their own license notices.
