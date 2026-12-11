//! Windows adapters with no dependency on feature state or rendering.

pub(crate) mod shell;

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
