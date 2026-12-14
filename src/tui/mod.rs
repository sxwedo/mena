#![allow(
    clippy::too_many_lines,
    clippy::wildcard_imports,
    clippy::redundant_pub_crate
)]

//! Responsive Terminal User Interface (TUI) components and unified shell.

pub(crate) mod launcher;
pub(crate) mod mcp;
pub(crate) mod memory;
pub(crate) mod session;
pub(crate) mod shell;
pub(crate) mod skill;
pub(crate) mod widgets;

#[cfg(test)]
mod tests;

pub use launcher::{
    select_and_launch_agent, select_continuation_target, select_launch_mode_for_agent,
};
pub(crate) use shell::{SessionLoad, ShellOutcome, TuiHost, run_shell};

#[derive(Default)]
pub(crate) struct BrowseState {
    pub(crate) sessions: Option<session::SessionsApp>,
    pub(crate) skills: Option<skill::SkillsApp>,
    pub(crate) mcp: Option<mcp::McpApp>,
    pub(crate) memories: Option<memory::MemoriesApp>,
}
