use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const FILE_LIMIT: usize = 192 * 1024;
const PROJECT_LIMIT: usize = 24 * 1024 * 1024;
const ENTRY_LIMIT: usize = 30_000;
const DIFF_LIMIT: usize = 384 * 1024;

#[derive(Deserialize, Serialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub patch: String,
}

pub struct Snapshot {
    files: BTreeMap<PathBuf, String>,
    seen: BTreeSet<PathBuf>,
    complete: bool,
}

fn text(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take((FILE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > FILE_LIMIT || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

impl Snapshot {
    pub fn capture(root: &Path, stop: &AtomicBool) -> Self {
        let mut files = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut dirs = vec![PathBuf::new()];
        let (mut entries, mut bytes) = (0, 0);
        let mut complete = true;
        'scan: while let Some(dir) = dirs.pop() {
            let Ok(children) = fs::read_dir(root.join(&dir)) else {
                complete = false;
                continue;
            };
            for child in children {
                entries += 1;
                if entries > ENTRY_LIMIT || stop.load(Ordering::Acquire) {
                    complete = false;
                    break 'scan;
                }
                let Ok(child) = child else {
                    complete = false;
                    continue;
                };
                let path = dir.join(child.file_name());
                let Ok(kind) = child.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    if !matches!(
                        child.file_name().to_str(),
                        Some(
                            ".git"
                                | ".hg"
                                | ".svn"
                                | "node_modules"
                                | "target"
                                | ".venv"
                                | "__pycache__"
                                | ".next"
                                | "vendor"
                        )
                    ) && !is_reparse_point(&child)
                    {
                        dirs.push(path);
                    }
                } else if kind.is_file() && !is_reparse_point(&child) {
                    seen.insert(path.clone());
                    if let Some(value) = text(&child.path()) {
                        bytes += value.len();
                        if bytes > PROJECT_LIMIT {
                            complete = false;
                            break 'scan;
                        }
                        files.insert(path, value);
                    }
                }
            }
        }
        Self {
            files,
            seen,
            complete,
        }
    }

    pub fn changes(self, root: &Path) -> Vec<FileDiff> {
        // Finish the comparison even when the user stopped the agent midway.
        let after = Self::capture(root, &AtomicBool::new(false));
        let paths: BTreeSet<_> = self.files.keys().chain(after.files.keys()).collect();
        let mut remaining = DIFF_LIMIT;
        let mut output = Vec::new();
        for path in paths {
            let before = self.files.get(path);
            let current = after.files.get(path);
            if before == current {
                continue;
            }
            // Never interpret an unscanned or unreadable path as an addition/deletion.
            if before.is_none() && (!self.complete || self.seen.contains(path))
                || current.is_none()
                    && (!after.complete || after.seen.contains(path) || root.join(path).exists())
            {
                continue;
            }
            let patch = make_patch(
                before.map_or("", String::as_str),
                current.map_or("", String::as_str),
                remaining.min(96 * 1024),
            );
            remaining = remaining.saturating_sub(patch.len());
            output.push(FileDiff {
                path: path.clone(),
                patch,
            });
            if output.len() == 100 || remaining < 1024 {
                break;
            }
        }
        output
    }
}

fn is_reparse_point(entry: &fs::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        entry
            .metadata()
            .map_or(true, |meta| meta.file_attributes() & 0x400 != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = entry;
        false
    }
}

fn make_patch(before: &str, after: &str, limit: usize) -> String {
    let diff = TextDiff::configure()
        .timeout(Duration::from_millis(75))
        .diff_lines(before, after);
    let mut patch = String::new();
    for group in diff.grouped_ops(3) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        use std::fmt::Write;
        let old = first.old_range().start..last.old_range().end;
        let new = first.new_range().start..last.new_range().end;
        let _ = writeln!(
            patch,
            "@@ -{},{} +{},{} @@",
            old.start + usize::from(!old.is_empty()),
            old.len(),
            new.start + usize::from(!new.is_empty()),
            new.len()
        );
        for op in group {
            for change in diff.iter_changes(&op) {
                let line = change.value();
                if patch.len() + line.len() + 2 > limit {
                    patch.push_str("… Phần diff còn lại đã được rút gọn.\n");
                    return patch;
                }
                patch.push(match change.tag() {
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                    ChangeTag::Equal => ' ',
                });
                patch.push_str(line);
                if change.missing_newline() {
                    patch.push_str("\n\\ Không có ký tự xuống dòng cuối tệp\n");
                }
            }
        }
    }
    patch
}

/// Accept file references with optional :line[:column], #L… or Windows separators.
pub fn reference(target: &str) -> Option<PathBuf> {
    let target = target.trim().trim_matches(['<', '>', '\x60']);
    let target = target.strip_prefix("file://").unwrap_or(target);
    let target = target.split('#').next()?;
    let mut target = target.trim_matches(['<', '>']);
    for _ in 0..2 {
        if let Some((path, number)) = target.rsplit_once(':') {
            if !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit()) {
                target = path;
            }
        }
    }
    if target.is_empty() || target.contains("://") {
        return None;
    }
    let target = target.replace('\\', "/").replace("%20", " ");
    Some(PathBuf::from(
        target
            .strip_prefix("/")
            .filter(|path| cfg!(windows) && path.as_bytes().get(1) == Some(&b':'))
            .unwrap_or(&target),
    ))
}

pub fn is_local_reference(target: &str) -> bool {
    reference(target).is_some_and(|path| {
        path.extension()
            .and_then(|part| part.to_str())
            .is_some_and(|extension| {
                !extension.is_empty()
                    && extension.len() <= 16
                    && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
    }) && !target.contains(['=', '\"', '\''])
}

/// Current Git diff of one file and the repository path Git reported for it.
pub struct GitDiff {
    pub path: Option<PathBuf>,
    pub patch: String,
}

/// Older turns have no before-image. Show the current Git diff separately.
pub fn current_git_diff(root: &Path, target: &Path) -> Option<GitDiff> {
    use std::{
        io::Read,
        path::Component,
        process::{Command, Stdio},
    };
    let target = target.strip_prefix(root).unwrap_or(target);
    if !target
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let mut command = Command::new("git");
    let mut child = crate::platform::hidden(&mut command)
        .current_dir(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "--literal-pathspecs",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
        ])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut output = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(96 * 1024)
        .read_to_end(&mut output);
    let truncated = output.len() == 96 * 1024;
    if truncated || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    if read.is_err() || (!status.success() && !truncated) || output.is_empty() {
        return None;
    }
    let output = String::from_utf8_lossy(&output);
    let offset = output.find("\n@@ ")?;
    let path = output[..offset]
        .lines()
        .find_map(|line| line.strip_prefix("+++ b/"))
        .or_else(|| {
            output[..offset]
                .lines()
                .find_map(|line| line.strip_prefix("--- a/"))
        })
        .map(|path| PathBuf::from(path.trim_end_matches('\r')));
    let mut patch = output[offset + 1..].to_owned();
    if truncated {
        patch.push_str("\n… Phần diff còn lại đã được rút gọn.");
    }
    Some(GitDiff { path, patch })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_per_turn_modifications_additions_and_deletions_without_git() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "mapai-diff-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("menu.xml"), "existing user edit\nold menu\n").unwrap();
        fs::write(root.join("remove.rs"), "deleted\n").unwrap();
        fs::write(root.join("binary.png"), b"\0\x01").unwrap();
        let before = Snapshot::capture(&root, &AtomicBool::new(false));
        fs::write(root.join("menu.xml"), "existing user edit\nnew menu\n").unwrap();
        fs::remove_file(root.join("remove.rs")).unwrap();
        fs::write(root.join("add.rs"), "added\n").unwrap();
        fs::write(root.join("binary.png"), b"\0\x02").unwrap();
        let files = before.changes(&root);
        for name in ["menu.xml", "remove.rs", "add.rs", "binary.png"] {
            if root.join(name).is_file() {
                fs::remove_file(root.join(name)).unwrap();
            }
        }
        fs::remove_dir(root).unwrap();
        assert_eq!(files.len(), 3);
        assert!(files[0].patch.contains("+added"));
        assert!(files[1]
            .patch
            .contains(" existing user edit\n-old menu\n+new menu"));
        assert!(files[2].patch.contains("-deleted"));
    }

    #[test]
    fn resolves_file_references_and_avoids_ambiguous_basenames() {
        let paths = [FileDiff {
            path: PathBuf::from("views/menu.xml"),
            patch: String::new(),
        }];
        assert!(matching_file(&paths, None, "menu.xml:12:3").is_some());
        assert!(matching_file(&paths, None, "views/menu.xml#L4").is_some());
        assert!(!is_local_reference("https://example.com/menu.xml"));
        assert!(!is_local_reference("settings.enabled=False"));
        let second = FileDiff {
            path: PathBuf::from("other/menu.xml"),
            patch: String::new(),
        };
        assert!(matching_file(
            &[paths.into_iter().next().unwrap(), second],
            None,
            "menu.xml"
        )
        .is_none());
    }
}

pub fn matching_file<'a>(
    changes: &'a [FileDiff],
    root: Option<&Path>,
    target: &str,
) -> Option<&'a Path> {
    let path = reference(target)?;
    let path = root
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(&path);
    if let Some(file) = changes.iter().find(|file| file.path == path) {
        return Some(&file.path);
    }
    if path.is_absolute() {
        return None;
    }
    let mut matches = changes.iter().filter(|file| file.path.ends_with(path));
    let file = matches.next()?;
    matches.next().is_none().then_some(file.path.as_path())
}
