# egui-winit 0.32.3

Vendored from crates.io. The keyboard input handler emits a paste event for
image and Finder clipboards only while the destination window owns keyboard
focus. Losing focus discards pending paste events.

Copy shortcuts use the keyboard layout's unmodified key so Ctrl+C and Cmd+C
can emit the same copy event when modifiers change the reported character.
