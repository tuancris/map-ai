use crate::provider::{private, Provider};
use serde::Deserialize;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

const CURSOR_RELEASE: &str = "2026.12.04-3564be9";
const AGY_MANIFEST: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

pub fn supported(provider: Provider) -> bool {
    if matches!(provider, Provider::Codex | Provider::Claude) {
        return cfg!(all(windows, target_arch = "x86_64"));
    }
    (cfg!(target_os = "macos") || cfg!(windows))
        && matches!(provider, Provider::Grok | Provider::Antigravity)
}

pub fn path(root: &Path, provider: Provider) -> PathBuf {
    root.join("engines")
        .join(provider.executable())
        .join(engine_file(provider))
}

fn engine_file(provider: Provider) -> String {
    let name = provider.executable();
    if cfg!(windows) {
        match provider {
            Provider::Codex => "bin/codex.exe".into(),
            Provider::Grok => format!("{name}.cmd"),
            _ => format!("{name}.exe"),
        }
    } else {
        name.to_owned()
    }
}

/// System tools used for downloading and unpacking (built into Windows 10+).
fn tool(unix: &str, windows: &str) -> Command {
    #[cfg(windows)]
    {
        let _ = unix;
        let mut command = Command::new(crate::platform::system32(windows));
        crate::platform::hidden(&mut command);
        command
    }
    #[cfg(not(windows))]
    {
        let _ = windows;
        Command::new(unix)
    }
}

#[derive(Deserialize)]
struct Release {
    url: String,
    sha512: String,
}

pub fn install(root: &Path, provider: Provider) -> io::Result<()> {
    if !supported(provider) {
        return Err(io::Error::other(
            "Nhà cung cấp này chưa hỗ trợ cài từ Map AI.",
        ));
    }
    if provider.find().is_some() {
        return Ok(());
    }

    let final_bin = path(root, provider);
    let engines = root.join("engines");
    let destination = engines.join(provider.executable());
    fs::create_dir_all(&engines)?;
    private(&engines, 0o700)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stage = engines.join(format!(".install-{}-{stamp}", provider.executable()));
    fs::create_dir(&stage)?;
    let result = install_staged(provider, &stage).and_then(|()| {
        fs::rename(stage.join("bin"), destination).or_else(|error| {
            if final_bin.is_file() {
                Ok(())
            } else {
                Err(error)
            }
        })
    });
    let _ = fs::remove_dir_all(&stage);
    result
}

fn install_staged(provider: Provider, stage: &Path) -> io::Result<()> {
    let bin = stage.join("bin");
    fs::create_dir(&bin)?;
    let (os, cursor_arch, agy_arch) = if cfg!(windows) {
        ("windows", "x64", "amd64")
    } else if cfg!(target_arch = "aarch64") {
        ("darwin", "arm64", "arm64")
    } else {
        ("darwin", "x64", "amd64")
    };
    match provider {
        #[cfg(all(windows, target_arch = "x86_64"))]
        Provider::Codex => {
            let archive = stage.join("codex.tar.gz");
            fetch(
                "https://github.com/openai/codex/releases/download/rust-v0.171.0/codex-package-x86_64-pc-windows-msvc.tar.gz",
                &archive,
                400_000_000,
            )?;
            verify_sha256(
                &archive,
                "669941eff23dd8470fbf85d919a03d80c4e3d35b441e3fcd361c0f8630945be8",
            )?;
            // Keep the upstream layout so Codex can locate its Windows helpers.
            check(
                tool("/usr/bin/tar", "tar.exe")
                    .arg("-xf")
                    .arg(&archive)
                    .arg("-C")
                    .arg(&bin),
                "Không giải nén được Codex CLI.",
            )?;
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        Provider::Claude => {
            let binary = bin.join("claude.exe");
            fetch(
                "https://downloads.claude.ai/claude-code-releases/2.1.330/win32-x64/claude.exe",
                &binary,
                400_000_000,
            )?;
            verify_sha256(
                &binary,
                "fa797c1bc7d4a3511da42622bae53a2b7f1276ae328c668f2bfef44635301caa",
            )?;
        }
        Provider::Grok => {
            let archive = stage.join(if cfg!(windows) {
                "engine.zip"
            } else {
                "engine.tar.gz"
            });
            let kind = if cfg!(windows) { "zip" } else { "tar.gz" };
            fetch(&format!("https://downloads.cursor.com/lab/{CURSOR_RELEASE}/{os}/{cursor_arch}/agent-cli-package.{kind}"), &archive, 400_000_000)?;
            // bsdtar (macOS, Windows 10+) reads both .tar.gz and .zip.
            check(
                tool("/usr/bin/tar", "tar.exe")
                    .arg("-xf")
                    .arg(&archive)
                    .arg("-C")
                    .arg(&bin)
                    .arg("--strip-components=1"),
                "Không giải nén được Grok Agent (Cursor CLI).",
            )?;
        }
        Provider::Antigravity => {
            let manifest = stage.join("release.json");
            fetch(
                &format!("{AGY_MANIFEST}/{os}_{agy_arch}.json"),
                &manifest,
                128_000,
            )?;
            let release: Release =
                serde_json::from_slice(&fs::read(manifest)?).map_err(io::Error::other)?;
            if !release
                .url
                .starts_with("https://storage.googleapis.com/antigravity-public/antigravity-cli/")
            {
                return Err(io::Error::other(
                    "Máy chủ Google trả về địa chỉ tải không hợp lệ.",
                ));
            }
            let download = stage.join("engine.download");
            fetch(&release.url, &download, 400_000_000)?;
            if sha512_hex(&download)? != release.sha512.to_ascii_lowercase() {
                return Err(io::Error::other(
                    "Gói Antigravity không khớp mã kiểm tra của Google.",
                ));
            }
            if cfg!(windows) {
                // The Windows release is the CLI executable itself.
                fs::rename(&download, bin.join("agy.exe"))?;
            } else {
                check(
                    tool("/usr/bin/tar", "tar.exe")
                        .arg("-xzf")
                        .arg(&download)
                        .arg("-C")
                        .arg(&bin)
                        .arg("antigravity"),
                    "Không giải nén được Antigravity.",
                )?;
                fs::rename(bin.join("antigravity"), bin.join("agy"))?;
            }
        }
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        Provider::Codex | Provider::Claude => unreachable!(),
        Provider::Free => unreachable!(),
    }
    check(
        &mut crate::platform::cli(&bin.join(engine_file(provider))).arg("--version"),
        "Agent tải về chưa chạy được.",
    )
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn verify_sha256(path: &Path, expected: &str) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    if format!("{:x}", hasher.finalize()) == expected {
        Ok(())
    } else {
        Err(io::Error::other(
            "Gói agent không khớp mã kiểm tra SHA-256.",
        ))
    }
}

fn sha512_hex(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha512};
    let mut hasher = Sha512::new();
    io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn fetch(url: &str, path: &Path, max_bytes: u64) -> io::Result<()> {
    check(
        tool("/usr/bin/curl", "curl.exe")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "15",
                "--max-time",
                "480",
                "--max-filesize",
            ])
            .arg(max_bytes.to_string())
            .arg("--output")
            .arg(path)
            .arg(url),
        "Không tải được agent. Kiểm tra kết nối và thử lại.",
    )
}

fn check(command: &mut Command, failure: &str) -> io::Result<()> {
    if crate::platform::hidden(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        Ok(())
    } else {
        Err(io::Error::other(failure))
    }
}
