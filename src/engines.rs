use crate::provider::{private, Provider};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const CODEX_RELEASES: &str = "https://releases.openai.com/codex";
const CLAUDE_RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const CURSOR_RELEASES: &str = "https://downloads.cursor.com/lab/";
const AGY_MANIFEST: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
static INSTALLS: [Mutex<()>; Provider::ALL.len()] = [const { Mutex::new(()) }; Provider::ALL.len()];

pub fn supported(provider: Provider) -> bool {
    !provider.builtin() && (cfg!(target_os = "macos") || cfg!(all(windows, target_arch = "x86_64")))
}

pub fn path(root: &Path, provider: Provider) -> PathBuf {
    let engine = root.join("engines").join(provider.executable());
    let file = engine_file(provider);
    if let Ok(version) = fs::read_to_string(engine.join("current")) {
        if let Ok(version) = release_version(version.trim()) {
            let binary = engine.join("versions").join(version).join(&file);
            if crate::platform::is_executable(&binary) {
                return binary;
            }
        }
    }
    engine.join(file)
}

fn engine_file(provider: Provider) -> String {
    let name = provider.executable();
    if provider == Provider::Codex {
        if cfg!(windows) {
            "bin/codex.exe"
        } else {
            "bin/codex"
        }
        .into()
    } else if cfg!(windows) {
        match provider {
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
struct AntigravityRelease {
    version: String,
    url: String,
    sha512: String,
}

#[derive(Deserialize)]
struct CodexRelease {
    tag_name: String,
    assets: Vec<CodexAsset>,
}

#[derive(Deserialize)]
struct CodexAsset {
    name: String,
    digest: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeManifest {
    platforms: HashMap<String, ClaudeAsset>,
}

#[derive(Deserialize)]
struct ClaudeAsset {
    checksum: String,
}

struct Release {
    version: String,
    url: String,
    checksum: Option<Checksum>,
}

enum Checksum {
    Sha256(String),
    Sha512(String),
}

pub fn install(root: &Path, provider: Provider) -> io::Result<()> {
    if provider.find().is_some() {
        return Ok(());
    }
    refresh(root, provider)
}

pub fn refresh(root: &Path, provider: Provider) -> io::Result<()> {
    if !supported(provider) {
        return Err(io::Error::other(
            "Nhà cung cấp này chưa hỗ trợ cài từ Map AI.",
        ));
    }
    let _install = INSTALLS[provider as usize]
        .lock()
        .map_err(|_| io::Error::other("Cập nhật CLI trước đó bị gián đoạn."))?;
    let engines = root.join("engines");
    fs::create_dir_all(&engines)?;
    private(&engines, 0o700)?;
    let engine = engines.join(provider.executable());
    let versions = engine.join("versions");
    fs::create_dir_all(&versions)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stage = engine.join(format!(".install-{}-{stamp}", std::process::id()));
    fs::create_dir(&stage)?;
    let result = (|| {
        let release = latest_release(provider, &stage)?;
        let destination = versions.join(&release.version);
        let binary = destination.join(engine_file(provider));
        if !crate::platform::is_executable(&binary) {
            install_staged(provider, &stage, &release)?;
            fs::rename(stage.join("bin"), &destination).or_else(|error| {
                if crate::platform::is_executable(&binary) {
                    Ok(())
                } else {
                    Err(error)
                }
            })?;
        }
        // Switch paths only after verification. An active CLI can keep using its old package.
        let marker = stage.join("current");
        fs::write(&marker, &release.version)?;
        fs::rename(marker, engine.join("current"))
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

fn release_version(version: &str) -> io::Result<&str> {
    if version.len() <= 80
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        && !version.ends_with('.')
    {
        Ok(version)
    } else {
        Err(io::Error::other(
            "Nhà cung cấp trả về phiên bản CLI không hợp lệ.",
        ))
    }
}

fn cursor_version(script: &str) -> io::Result<&str> {
    let version = script
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("DOWNLOAD_URL=\"")?
                .strip_prefix(CURSOR_RELEASES)?
                .split_once('/')
                .map(|(version, _)| version)
        })
        .ok_or_else(|| io::Error::other("Không tìm thấy phiên bản Cursor CLI."))?;
    release_version(version)
}

fn latest_release(provider: Provider, stage: &Path) -> io::Result<Release> {
    let (os, cursor_arch, agy_arch) = if cfg!(windows) {
        ("windows", "x64", "amd64")
    } else if cfg!(target_arch = "aarch64") {
        ("darwin", "arm64", "arm64")
    } else {
        ("darwin", "x64", "amd64")
    };
    let metadata = stage.join("release");
    match provider {
        Provider::Codex => {
            fetch(
                &format!("{CODEX_RELEASES}/channels/latest"),
                &metadata,
                512_000,
            )?;
            let release: CodexRelease =
                serde_json::from_slice(&fs::read(&metadata)?).map_err(io::Error::other)?;
            let target = if cfg!(windows) {
                "x86_64-pc-windows-msvc"
            } else if cfg!(target_arch = "aarch64") {
                "aarch64-apple-darwin"
            } else {
                "x86_64-apple-darwin"
            };
            let name = format!("codex-package-{target}.tar.gz");
            let version = release_version(release.tag_name.trim_start_matches("rust-v"))?;
            let digest = release
                .assets
                .into_iter()
                .find(|asset| asset.name == name)
                .and_then(|asset| asset.digest)
                .ok_or_else(|| {
                    io::Error::other("Không tìm thấy gói Codex CLI cho nền tảng này.")
                })?;
            let checksum = digest
                .strip_prefix("sha256:")
                .ok_or_else(|| io::Error::other("Thiếu mã kiểm tra SHA-256 của Codex CLI."))?;
            Ok(Release {
                version: version.into(),
                url: format!("{CODEX_RELEASES}/releases/{version}/{name}"),
                checksum: Some(Checksum::Sha256(checksum.into())),
            })
        }
        Provider::Claude => {
            fetch(&format!("{CLAUDE_RELEASES}/latest"), &metadata, 1_000)?;
            let version = fs::read_to_string(&metadata)?;
            let base = format!("{CLAUDE_RELEASES}/{}", release_version(version.trim())?);
            fetch(&format!("{base}/manifest.json"), &metadata, 128_000)?;
            let mut manifest: ClaudeManifest =
                serde_json::from_slice(&fs::read(&metadata)?).map_err(io::Error::other)?;
            let platform = if cfg!(windows) {
                "win32-x64".into()
            } else {
                format!("{os}-{cursor_arch}")
            };
            let asset = manifest.platforms.remove(&platform).ok_or_else(|| {
                io::Error::other("Không tìm thấy gói Claude Code cho nền tảng này.")
            })?;
            Ok(Release {
                version: version.trim().into(),
                url: format!("{base}/{platform}/{}", engine_file(provider)),
                checksum: Some(Checksum::Sha256(asset.checksum)),
            })
        }
        Provider::Grok => {
            // Read the official installer's download URL without running the script.
            fetch("https://cursor.com/install", &metadata, 128_000)?;
            let script = fs::read_to_string(&metadata)?;
            let version = cursor_version(&script)?;
            let kind = if cfg!(windows) { "zip" } else { "tar.gz" };
            Ok(Release {
                version: version.into(),
                url: format!(
                    "{CURSOR_RELEASES}{version}/{os}/{cursor_arch}/agent-cli-package.{kind}"
                ),
                checksum: None,
            })
        }
        Provider::Antigravity => {
            fetch(
                &format!("{AGY_MANIFEST}/{os}_{agy_arch}.json"),
                &metadata,
                128_000,
            )?;
            let release: AntigravityRelease =
                serde_json::from_slice(&fs::read(&metadata)?).map_err(io::Error::other)?;
            if !release
                .url
                .starts_with("https://storage.googleapis.com/antigravity-public/antigravity-cli/")
            {
                return Err(io::Error::other(
                    "Máy chủ Google trả về địa chỉ tải không hợp lệ.",
                ));
            }
            release_version(&release.version)?;
            Ok(Release {
                version: release.version,
                url: release.url,
                checksum: Some(Checksum::Sha512(release.sha512)),
            })
        }
        Provider::Free => unreachable!(),
    }
}

fn install_staged(provider: Provider, stage: &Path, release: &Release) -> io::Result<()> {
    let bin = stage.join("bin");
    fs::create_dir(&bin)?;
    let download = stage.join("engine.download");
    fetch(&release.url, &download, 512_000_000)?;
    if let Some(checksum) = &release.checksum {
        verify_checksum(&download, checksum)?;
    }
    let binary = bin.join(engine_file(provider));
    match provider {
        Provider::Claude => {
            fs::rename(&download, &binary)?;
            private(&binary, 0o700)?;
        }
        Provider::Antigravity if cfg!(windows) => fs::rename(&download, &binary)?,
        _ => {
            let mut tar = tool("/usr/bin/tar", "tar.exe");
            tar.arg("-xf").arg(&download).arg("-C").arg(&bin);
            match provider {
                // Keep the upstream layout so Codex can locate its helpers.
                Provider::Codex => {}
                Provider::Grok => {
                    tar.arg("--strip-components=1");
                }
                Provider::Antigravity => {
                    tar.arg("antigravity");
                }
                _ => unreachable!(),
            }
            check(&mut tar, "Không giải nén được gói CLI.")?;
            if provider == Provider::Antigravity {
                fs::rename(bin.join("antigravity"), &binary)?;
            }
        }
    }
    check(
        crate::platform::cli(&binary).arg("--version"),
        "Agent tải về chưa chạy được.",
    )
}

fn verify_checksum(path: &Path, checksum: &Checksum) -> io::Result<()> {
    use sha2::{Digest, Sha256, Sha512};
    let mut file = fs::File::open(path)?;
    let (actual, expected) = match checksum {
        Checksum::Sha256(expected) => {
            let mut hasher = Sha256::new();
            io::copy(&mut file, &mut hasher)?;
            (format!("{:x}", hasher.finalize()), expected)
        }
        Checksum::Sha512(expected) => {
            let mut hasher = Sha512::new();
            io::copy(&mut file, &mut hasher)?;
            (format!("{:x}", hasher.finalize()), expected)
        }
    };
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(io::Error::other(
            "Gói CLI không khớp mã kiểm tra của nhà cung cấp.",
        ))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_release_comes_from_the_official_download_assignment() {
        let script = "echo 'Installing 2026.01.01-old'\n\
            DOWNLOAD_URL=\"https://downloads.cursor.com/lab/2026.12.10-bbb5732/${OS}/${ARCH}/agent-cli-package.tar.gz\"";
        assert_eq!(cursor_version(script).unwrap(), "2026.12.10-bbb5732");
        assert!(cursor_version("DOWNLOAD_URL=\"https://example.org/1\"").is_err());
        assert!(release_version("../bin").is_err());
        assert!(release_version("1.2.").is_err());
    }

    #[test]
    fn missing_or_invalid_active_package_falls_back_to_legacy_install() {
        let root = std::env::temp_dir().join(format!("mapai-engine-test-{}", std::process::id()));
        let engine = root.join("engines/codex");
        let legacy = engine.join(engine_file(Provider::Codex));
        let active = engine
            .join("versions/0.177.4")
            .join(engine_file(Provider::Codex));
        fs::create_dir_all(active.parent().unwrap()).unwrap();
        fs::write(engine.join("current"), "0.177.4").unwrap();
        assert_eq!(path(&root, Provider::Codex), legacy);
        fs::write(&active, b"").unwrap();
        private(&active, 0o700).unwrap();
        assert_eq!(path(&root, Provider::Codex), active);
        fs::write(engine.join("current"), "../codex").unwrap();
        assert_eq!(path(&root, Provider::Codex), legacy);
        let _ = fs::remove_dir_all(root);
    }
}
