//! Recognises a password prompt sitting in front of the terminal cursor, so the
//! saved password of the host can be offered (Enter fills it in).
//!
//! Matching is deliberately narrow: the text must end with `:` (optionally
//! followed by spaces) and name a password or passphrase. Prompts that ask to
//! *choose* a password (`New password:`, `Retype password:` …) never match, so
//! the saved secret is not suggested when a user changes their password.

/// The last line before the cursor, read from the terminal grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    /// Text of the prompt (ANSI already stripped by the terminal emulator).
    pub text: String,
    /// Absolute grid line of the cursor; with `text` it tells a repeated prompt
    /// (same line) from a new one asking again after a wrong password.
    pub line: i64,
}

/// Words that mean the prompt asks for a *new* or *repeated* secret.
const REJECT: &[&str] = &[
    "new", "retype", "re-enter", "reenter", "confirm", "verify", "current", "old", "again",
    "repeat", "change", "changing",
];

/// Only the tail of a long line is considered (a prompt follows long output).
const TAIL: usize = 160;

pub fn is_password_prompt(line: &str) -> bool {
    let trimmed = line.trim_end();
    let Some(body) = trimmed.strip_suffix(':') else {
        return false;
    };
    let start = body
        .char_indices()
        .rev()
        .nth(TAIL - 1)
        .map(|(index, _)| index)
        .unwrap_or(0);
    let tail = body[start..].to_lowercase();
    if tail.contains("empty for no passphrase") {
        return false;
    }
    let words: Vec<&str> = tail
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '\''))
        .filter(|word| !word.is_empty())
        .collect();
    if words.iter().any(|word| REJECT.contains(word)) {
        return false;
    }
    // `user's password`, `[sudo] password for x`, `Password`, `passphrase for key`.
    let names_secret = words.iter().any(|word| {
        let word = word.rsplit('\'').next().unwrap_or(word);
        matches!(word, "password" | "passphrase" | "passwd" | "pass")
            && (word != "pass" || tail.contains("pass phrase"))
    }) || words.iter().any(|word| word.ends_with("'s") && tail.contains("password"));
    names_secret
}

/// `user@host` named by an ssh/git prompt (`git@github.com's password:`), used to
/// avoid offering this host's password to a prompt from a different machine.
pub fn named_target(line: &str) -> Option<&str> {
    let line = line.trim_end();
    let candidate = line
        .split_whitespace()
        .find(|word| word.contains('@') && word.ends_with("'s"))?;
    let target = candidate.trim_end_matches("'s").trim_start_matches(['(', '[']);
    (!target.is_empty()).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_common_prompts() {
        for prompt in [
            "[sudo] password for cris:",
            "[sudo] password for cris: ",
            "Password:",
            "password:",
            "Enter password:",
            "root@10.0.0.2's password:",
            "Enter passphrase for key '/home/u/.ssh/id_ed25519':",
            "Password for 'https://user@github.com':",
            "doas (cris@box) password:",
            "[sudo: authenticate] Password:",
            "Enter PEM pass phrase:",
            "Mật khẩu cũ rồi... Password:",
        ] {
            assert!(is_password_prompt(prompt), "{prompt}");
        }
    }

    #[test]
    fn ignores_new_password_and_ordinary_output() {
        for line in [
            "New password:",
            "Retype new password:",
            "Re-enter new password:",
            "Confirm password:",
            "Verify password:",
            "Current password:",
            "Enter passphrase (empty for no passphrase):",
            "Enter same passphrase again:",
            "Password changed",
            "password: ok",
            "cris@server:~$ ",
            "Username:",
            "Changing password for cris. Current password:",
        ] {
            assert!(!is_password_prompt(line), "{line}");
        }
    }

    #[test]
    fn reads_the_target_of_ssh_prompts() {
        assert_eq!(named_target("root@10.0.0.2's password:"), Some("root@10.0.0.2"));
        assert_eq!(named_target("[sudo] password for cris:"), None);
    }
}
