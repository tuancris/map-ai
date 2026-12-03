//! Keyboard shortcuts of the database workspace, modelled on DataGrip's
//! default keymaps (macOS and Windows/Linux).

use eframe::egui::{self, Key, Modifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Run,
    RunAll,
    Stop,
    Explain,
    Format,
    Comment,
    DuplicateLine,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    Find,
    FindNext,
    FindPrevious,
    Save,
    NewQuery,
    CloseTab,
    NextTab,
    PrevTab,
    GoTo,
    Refresh,
    OpenData,
    OpenDdl,
    AddRow,
    DeleteRows,
    DuplicateRow,
    EditCell,
    Help,
}

const MAC: bool = cfg!(target_os = "macos");

fn cmd() -> Modifiers {
    Modifiers::COMMAND
}

fn shift_cmd() -> Modifiers {
    Modifiers::COMMAND | Modifiers::SHIFT
}

fn alt_shift() -> Modifiers {
    Modifiers::ALT | Modifiers::SHIFT
}

/// Bindings of an action; the first one is shown in tooltips and the help sheet.
pub fn bindings(action: Action) -> Vec<(Modifiers, Key)> {
    use Action::*;
    match action {
        Run => vec![(cmd(), Key::Enter)],
        RunAll => vec![(shift_cmd(), Key::Enter)],
        Stop => vec![(cmd(), Key::F2)],
        Explain => vec![(shift_cmd(), Key::E)],
        Format => {
            if MAC {
                vec![(Modifiers::COMMAND | Modifiers::ALT, Key::L), (shift_cmd(), Key::F)]
            } else {
                vec![(Modifiers::CTRL | Modifiers::ALT, Key::L), (shift_cmd(), Key::F)]
            }
        }
        Comment => vec![(cmd(), Key::Slash)],
        DuplicateLine => vec![(cmd(), Key::D)],
        DeleteLine => {
            if MAC {
                vec![(cmd(), Key::Backspace)]
            } else {
                vec![(cmd(), Key::Y)]
            }
        }
        MoveLineUp => vec![(alt_shift(), Key::ArrowUp)],
        MoveLineDown => vec![(alt_shift(), Key::ArrowDown)],
        Find => vec![(cmd(), Key::F)],
        FindNext => {
            if MAC {
                vec![(cmd(), Key::G), (Modifiers::NONE, Key::F3)]
            } else {
                vec![(Modifiers::NONE, Key::F3)]
            }
        }
        FindPrevious => {
            if MAC {
                vec![(shift_cmd(), Key::G), (Modifiers::SHIFT, Key::F3)]
            } else {
                vec![(Modifiers::SHIFT, Key::F3)]
            }
        }
        Save => vec![(cmd(), Key::S)],
        NewQuery => vec![(shift_cmd(), Key::L), (cmd(), Key::T)],
        CloseTab => {
            if MAC {
                vec![(cmd(), Key::W)]
            } else {
                vec![(cmd(), Key::F4), (cmd(), Key::W)]
            }
        }
        NextTab => {
            if MAC {
                vec![(shift_cmd(), Key::CloseBracket), (Modifiers::CTRL, Key::Tab)]
            } else {
                vec![(Modifiers::ALT, Key::ArrowRight), (Modifiers::CTRL, Key::Tab)]
            }
        }
        PrevTab => {
            if MAC {
                vec![(shift_cmd(), Key::OpenBracket), (Modifiers::CTRL | Modifiers::SHIFT, Key::Tab)]
            } else {
                vec![(Modifiers::ALT, Key::ArrowLeft), (Modifiers::CTRL | Modifiers::SHIFT, Key::Tab)]
            }
        }
        GoTo => {
            if MAC {
                vec![(cmd(), Key::O)]
            } else {
                vec![(cmd(), Key::N)]
            }
        }
        Refresh => {
            if MAC {
                vec![(cmd(), Key::R), (Modifiers::NONE, Key::F5)]
            } else {
                vec![(Modifiers::CTRL, Key::F5), (Modifiers::NONE, Key::F5)]
            }
        }
        OpenData => vec![(Modifiers::NONE, Key::F4)],
        OpenDdl => vec![(cmd(), Key::B)],
        AddRow => {
            if MAC {
                vec![(cmd(), Key::N)]
            } else {
                vec![(Modifiers::ALT, Key::Insert)]
            }
        }
        DeleteRows => {
            if MAC {
                vec![(cmd(), Key::Backspace)]
            } else {
                vec![(cmd(), Key::Delete)]
            }
        }
        DuplicateRow => vec![(cmd(), Key::D)],
        EditCell => vec![(Modifiers::NONE, Key::F2)],
        Help => {
            if MAC {
                vec![(shift_cmd(), Key::Slash), (Modifiers::NONE, Key::F1)]
            } else {
                vec![(Modifiers::NONE, Key::F1)]
            }
        }
    }
}

/// Consumes the shortcut if it was pressed this frame (exact modifiers).
pub fn pressed(ctx: &egui::Context, action: Action) -> bool {
    ctx.input_mut(|input| {
        bindings(action).into_iter().any(|(mods, key)| {
            let hit = input.events.iter().position(|event| {
                matches!(event, egui::Event::Key { key: k, pressed: true, modifiers, .. }
                    if *k == key && modifiers.matches_exact(mods))
            });
            match hit {
                Some(index) => {
                    input.events.remove(index);
                    true
                }
                None => false,
            }
        })
    })
}

/// Whether a key event (already read by a widget) is one of the action's bindings.
pub fn is(action: Action, key: Key, modifiers: Modifiers) -> bool {
    bindings(action).into_iter().any(|(mods, k)| k == key && modifiers.matches_exact(mods))
}

fn key_name(key: Key) -> &'static str {
    match key {
        Key::Enter => "Enter",
        Key::Backspace => if MAC { "Delete" } else { "Backspace" },
        Key::Delete => if MAC { "Fn+Delete" } else { "Delete" },
        Key::Insert => "Insert",
        Key::Tab => "Tab",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Slash => "/",
        _ => key.name(),
    }
}

/// `⌥⌘L` on macOS, `Ctrl+Alt+L` elsewhere.
pub fn describe(mods: Modifiers, key: Key) -> String {
    let mut out = String::new();
    if MAC {
        if mods.ctrl && !mods.mac_cmd {
            out.push_str("Ctrl+");
        }
        if mods.alt {
            out.push_str("Option+");
        }
        if mods.shift {
            out.push_str("Shift+");
        }
        if mods.mac_cmd || mods.command {
            out.push('⌘');
        }
    } else {
        if mods.ctrl || mods.command {
            out.push_str("Ctrl+");
        }
        if mods.alt {
            out.push_str("Alt+");
        }
        if mods.shift {
            out.push_str("Shift+");
        }
    }
    out.push_str(key_name(key));
    out
}

/// Primary binding as text, for tooltips.
pub fn label(action: Action) -> String {
    bindings(action).first().map(|(m, k)| describe(*m, *k)).unwrap_or_default()
}

/// Tooltip text: "Chạy (⌘Enter)".
pub fn tip(text: &str, action: Action) -> String {
    format!("{text}  ({})", label(action))
}

/// Groups shown in the shortcut sheet.
pub fn sheet() -> Vec<(&'static str, Vec<(Action, &'static str)>)> {
    use Action::*;
    vec![
        (
            "Chạy query",
            vec![(Run, "Chạy câu tại con trỏ / đoạn chọn"), (RunAll, "Chạy cả script"), (Stop, "Dừng câu lệnh đang chạy"), (Explain, "Explain")],
        ),
        (
            "Soạn thảo",
            vec![
                (Format, "Định dạng SQL"),
                (Comment, "Comment / bỏ comment dòng"),
                (DuplicateLine, "Nhân bản dòng"),
                (DeleteLine, "Xoá dòng"),
                (MoveLineUp, "Đưa dòng lên"),
                (MoveLineDown, "Đưa dòng xuống"),
                (Find, "Tìm trong query"),
                (FindNext, "Kết quả tìm kế tiếp"),
                (FindPrevious, "Kết quả tìm trước"),
                (Save, "Lưu query / lưu thay đổi dữ liệu"),
            ],
        ),
        (
            "Tab và điều hướng",
            vec![
                (NewQuery, "Query mới"),
                (CloseTab, "Đóng tab"),
                (NextTab, "Tab kế tiếp"),
                (PrevTab, "Tab trước"),
                (GoTo, "Đi tới bảng / đối tượng"),
                (OpenData, "Mở dữ liệu đối tượng đang chọn"),
                (OpenDdl, "Mở DDL đối tượng đang chọn"),
                (Refresh, "Làm mới"),
            ],
        ),
        (
            "Lưới dữ liệu",
            vec![(EditCell, "Sửa ô"), (AddRow, "Thêm dòng"), (DuplicateRow, "Nhân bản dòng"), (DeleteRows, "Xoá dòng đã chọn"), (Save, "Lưu thay đổi")],
        ),
        ("Khác", vec![(Help, "Bảng phím tắt")]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_follow_the_platform() {
        let run = label(Action::Run);
        if MAC {
            assert_eq!(run, "⌘Enter");
            assert_eq!(label(Action::Format), "Option+⌘L");
        } else {
            assert_eq!(run, "Ctrl+Enter");
            assert_eq!(label(Action::Format), "Ctrl+Alt+L");
        }
    }

    #[test]
    fn every_action_has_a_binding() {
        for (_, actions) in sheet() {
            for (action, _) in actions {
                assert!(!bindings(action).is_empty(), "{action:?}");
            }
        }
    }
}
