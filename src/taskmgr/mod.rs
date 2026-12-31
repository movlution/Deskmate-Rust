//! Task manager: compact Notch panel, full Windows Task Manager replacement
//! window, adaptive sampler, global `Ctrl+Shift+Esc` hook, and process/startup/
//! services/users engines.

pub mod calc;
pub mod endtask;
pub mod history;
pub mod hotkey;
pub mod ifeo;
pub mod panel;
mod rows;
pub mod sampler;
pub mod services;
pub mod startup;
pub(crate) mod sys;
pub mod ui;
pub mod users;
pub mod window;
