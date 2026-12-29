//! Layer 1 Windows OS adapters with zero dependency on UI, rendering, dock,
//! settings, or feature modules.
//!
//! Every shared Win32/COM/DWM/Shell boundary lives here under one owner so
//! features stay modular and never conflict with default Windows behavior.

pub(crate) mod clock;
pub(crate) mod cursor;
pub(crate) mod dpapi;
pub(crate) mod dwm;
pub(crate) mod explorer;
pub(crate) mod keyhook;
pub(crate) mod process;
pub(crate) mod registry;
pub(crate) mod shell;
pub(crate) mod win_facts;

#[cfg(test)]
mod tests {
    #[test]
    fn shell_adapter_does_not_depend_on_ui_or_features() {
        for source in [include_str!("shell/mod.rs"), include_str!("shell/icons.rs")] {
            for import in source.split("crate::").skip(1) {
                assert!(import.starts_with("log;"), "unexpected Shell dependency: {}", import.lines().next().unwrap_or(""));
            }
        }
    }
}
