//! Local-first developer-agent launcher and catalog for sessions, Skills, and MCP servers.

mod clipboard;
mod continuation;
mod controller;
mod editor;
mod export;
mod fs;
mod mcp;
mod memory;
mod process;
mod session;
pub mod settings;
mod skill;
mod tui;
pub mod ui;
mod view;

use std::io::IsTerminal;

use anyhow::{Result, bail};
use clap::{Args, Subcommand};
pub use mcp::{
    McpAuthentication, McpCatalog, McpDetail, McpListCapability, McpProbe, McpProbeStatus,
    McpPromptArgument, McpRegistration, McpResourceCapability, McpRuntimePrompt,
    McpRuntimeResource, McpRuntimeResourceTemplate, McpRuntimeTool, McpServerCapabilities,
    McpServerIdentity, McpSourceFormat, McpTimeouts, McpToolAnnotations, McpToolPolicy,
    McpTransport, McpValueBinding, McpValueSource,
};
pub use memory::{MemoryCatalog, MemoryDetail, MemoryFile};
pub use process::{AgentKind, ProcessSnapshot};
pub use settings::Settings;
pub use skill::{AgentSkill, SkillCatalog, SkillDetail};

/// Mena command-line arguments.
#[derive(Debug, Args)]
pub struct AgentArgs {
    #[command(subcommand)]
    pub command: Option<AgentCommand>,
}

/// Local developer-agent process and session operations.
#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// Select and launch a developer agent process in the current directory
    #[command(visible_alias = "ag")]
    Agent(AgentLaunchArgs),
    /// Show running developer-agent processes
    Ps(PsArgs),
    /// Manage mena configuration
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// List saved sessions, including sessions without a running process
    #[command(visible_alias = "ss")]
    Sessions(SessionsArgs),
    /// Inspect or list available developer agent skills
    #[command(visible_alias = "sk")]
    Skills(SkillsArgs),
    /// Inspect MCP server registrations and their metadata
    Mcp(McpArgs),
    /// Inspect, edit, or delete agent memory files
    #[command(visible_alias = "ms")]
    Memories(MemoriesArgs),
    /// Check local agent installations, catalogs, live processes, and warnings
    Doctor(DoctorArgs),
}

#[derive(Debug, Clone, Default, Args)]
pub struct DoctorArgs {
    /// Emit stable machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Default, Args)]
pub struct MemoriesArgs {
    #[command(subcommand)]
    pub command: Option<MemorySubcommand>,
    /// Filter by provider: claude, codex, cursor, or gemini
    #[arg(long)]
    pub provider: Option<String>,
    /// Filter by scope: user or project
    #[arg(long)]
    pub scope: Option<String>,
    /// Emit stable machine-readable JSON
    #[arg(long)]
    pub json: bool,
    /// Print a plain table instead of opening the interactive browser
    #[arg(long)]
    pub list: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum MemorySubcommand {
    /// Read one uniquely identified memory file
    Inspect {
        /// Memory file name or provider:scope:name selector
        name: String,
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Open one memory file in the configured editor
    Open {
        /// Memory file name or provider:scope:name selector
        name: String,
    },
    /// Delete one memory file after explicit confirmation
    Delete {
        /// Memory file name or provider:scope:name selector
        name: String,
    },
}

/// Mena configuration operations.
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigCommand {
    /// Create ~/.config/mena/config.toml with restrictive permissions
    Init,
}
#[derive(Debug, Clone, Args)]
pub struct AgentLaunchArgs {
    /// Provider to launch (claude, codex, goose, gemini, grok, opencode, pi, omp, cursor, agy, or custom)
    pub provider: Option<String>,
    /// Force launching a fresh new session
    #[arg(long, short = 'n')]
    pub fresh: bool,
    /// Resume the latest saved session in the current directory
    #[arg(long, short = 'r')]
    pub resume: bool,
    /// Resume a specific session by ID or prefix in the current directory
    #[arg(long)]
    pub session: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct PsArgs {
    /// Output structured JSON instead of a human-readable table
    #[arg(long)]
    pub json: bool,
    /// Show full command lines (may contain secrets; use with care)
    #[arg(long)]
    pub verbose: bool,
}

#[derive(Debug, Clone, Default, Args)]
#[allow(clippy::struct_excessive_bools)] // flat CLI flags; grouping them hurts clap output
pub struct SessionsArgs {
    #[command(subcommand)]
    pub command: Option<SessionSubcommand>,
    /// Filter by provider: claude, codex, cursor, gemini, goose, grok, opencode, pi, omp, or agy
    #[arg(long)]
    pub provider: Option<String>,
    /// Show only the most recently updated N sessions
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub limit: Option<u64>,
    /// Emit stable machine-readable JSON
    #[arg(long)]
    pub json: bool,
    /// Print a plain table instead of opening the interactive browser
    #[arg(long)]
    pub list: bool,
    /// Include messageless empty draft sessions
    #[arg(long)]
    pub include_empty: bool,
    /// Include Cursor sessions the client has archived
    #[arg(long)]
    pub include_archived: bool,
    /// Include sessions explicitly identified as subagents by their provider
    #[arg(long)]
    pub include_subagents: bool,
    /// Hide sessions last updated more than this many days ago
    #[arg(long)]
    pub since_days: Option<u64>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SessionSubcommand {
    /// Set a mena-owned display title for one saved session
    Rename {
        /// Saved-session target (`provider:session-id`)
        target: String,
        /// New title; whitespace-only restores the provider-native title
        title: String,
    },
    /// Put a trashed session back. Refuses to overwrite an existing file
    Restore {
        /// `provider:session-id` or the trash directory name
        target: String,
    },
    /// Move a Claude Code project store after its directory was renamed
    Relocate {
        /// Old absolute project path
        from: std::path::PathBuf,
        /// New absolute project path; the directory must already exist
        to: std::path::PathBuf,
        /// Confirmation token from a preview. Omit to print the preview
        #[arg(long)]
        yes: Option<String>,
    },
    /// Search saved transcripts concurrently for a query string
    Search {
        /// Case-insensitive text query
        query: String,
        /// Maximum number of matching sessions to return
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=1000))]
        limit: u16,
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect one saved session and its conversation messages
    Inspect {
        /// Saved-session target (`provider:session-id`) or unique session ID
        target: String,
        /// Include tool calls, thinking traces, and secondary events
        #[arg(long)]
        all: bool,
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Resume one saved session directly in its project directory
    Resume {
        /// Saved-session target (`provider:session-id`) or unique session ID
        target: String,
    },
    /// Export one saved session to Markdown
    Export {
        /// Saved-session target (`provider:session-id`) or unique session ID
        target: String,
        /// Output file path (defaults to `<session>.md` in the current directory)
        #[arg(long, short = 'o')]
        out: Option<std::path::PathBuf>,
        /// Include tool calls, thinking traces, and secondary events
        #[arg(long)]
        all: bool,
    },
    /// List or restore trashed sessions
    Trash {
        #[command(subcommand)]
        command: TrashCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum TrashCommand {
    /// List sessions currently held in mena's trash
    List {
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Put a trashed session back. Refuses to overwrite an existing file
    Restore {
        /// `provider:session-id` or the trash directory name
        target: String,
    },
}

#[derive(Debug, Clone, Default, Args)]
pub struct SkillsArgs {
    #[command(subcommand)]
    pub command: Option<SkillSubcommand>,
    /// Filter by provider: claude, codex, cursor, opencode, omp, pi, gemini, or agents
    #[arg(long)]
    pub provider: Option<String>,
    /// Filter by scope: global or workspace
    #[arg(long)]
    pub scope: Option<String>,
    /// Emit stable machine-readable JSON
    #[arg(long)]
    pub json: bool,
    /// Print a plain table instead of opening the interactive browser
    #[arg(long)]
    pub list: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SkillSubcommand {
    /// Inspect details of a specific skill by name
    Inspect {
        /// Skill name to inspect
        name: String,
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Default, Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub command: Option<McpSubcommand>,
    /// Filter by client provider: claude, codex, cursor, gemini, goose, omp, opencode, or pi
    #[arg(long)]
    pub provider: Option<String>,
    /// Filter by configuration scope: user, local, project, plugin, profile, managed, or shared
    #[arg(long)]
    pub scope: Option<String>,
    /// Filter by configuration source path or suffix
    #[arg(long)]
    pub source: Option<String>,
    /// Emit stable machine-readable JSON
    #[arg(long)]
    pub json: bool,
    /// Print a plain table instead of opening the interactive browser
    #[arg(long)]
    pub list: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum McpSubcommand {
    /// Inspect one uniquely identified MCP registration
    Inspect {
        /// MCP server name or provider:scope:name selector
        name: String,
        /// Connect to the server and discover protocol metadata; never calls tools
        #[arg(long)]
        probe: bool,
        /// Maximum live-probe duration in seconds
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=300))]
        timeout: u64,
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Open the source configuration for one MCP registration
    Open {
        /// MCP server name or provider:scope:name selector
        name: String,
    },
    /// Enable or disable an editable MCP server registration
    Toggle {
        /// MCP server name or provider:scope:name selector
        name: String,
        /// Emit stable machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

/// Execute one `mena` command.
///
/// # Errors
///
/// Returns an error when discovery fails, a target is ambiguous, or
/// an operation is unsupported by the selected agent.
pub fn run(args: AgentArgs, settings: &Settings) -> Result<()> {
    if !matches!(&args.command, Some(AgentCommand::Config { .. })) {
        process::validate_custom_agents(&settings.agent.custom)?;
    }
    match args.command {
        None => {
            if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                controller::run_unified_tui(settings)
            } else {
                bail!("no command provided on a non-interactive stream; run `mena --help`")
            }
        }
        Some(AgentCommand::Config { command }) => match command {
            ConfigCommand::Init => {
                let path = settings::ensure_default_config()?;
                ui::success(format!("created {} (mode 0600)", path.display()));
                Ok(())
            }
        },
        Some(AgentCommand::Agent(args)) => controller::run_agent(&args, settings),
        Some(AgentCommand::Ps(args)) => controller::run_ps(&args, settings),
        Some(AgentCommand::Sessions(args)) => controller::run_sessions(&args, settings),
        Some(AgentCommand::Skills(args)) => controller::run_skills(&args, settings),
        Some(AgentCommand::Mcp(args)) => controller::run_mcp(&args, settings),
        Some(AgentCommand::Memories(args)) => controller::run_memories(&args, settings),
        Some(AgentCommand::Doctor(args)) => controller::run_doctor(&args, settings),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{AgentArgs, AgentCommand, AgentKind, ProcessSnapshot, PsArgs, Settings};
    use crate::process::recognize_agent;
    use crate::settings::{AgentSettings, CustomAgentSettings};

    fn process(executable: &str, command: &[&str]) -> ProcessSnapshot {
        ProcessSnapshot {
            pid: 42,
            parent_pid: Some(1),
            executable: PathBuf::from(executable),
            command: command.iter().map(ToString::to_string).collect(),
            cwd: Some(PathBuf::from("/work/project")),
            started_at: 1,
            run_time: 2,
            status: "sleeping".to_owned(),
        }
    }

    #[test]
    fn recognizes_supported_agent_executables_without_matching_desktop_helpers() {
        let cases = [
            ("/opt/bin/claude", AgentKind::ClaudeCode),
            ("/opt/bin/codex", AgentKind::Codex),
            ("/opt/bin/gemini", AgentKind::GeminiCli),
            ("/opt/bin/opencode", AgentKind::OpenCode),
            ("/opt/bin/pi", AgentKind::Pi),
            ("/opt/bin/omp", AgentKind::OhMyPi),
            ("/opt/bin/cursor-agent", AgentKind::Cursor),
            ("/opt/bin/grok", AgentKind::Grok),
            ("/opt/bin/agy", AgentKind::Antigravity),
        ];

        for (executable, expected) in cases {
            assert_eq!(
                recognize_agent(&process(executable, &[executable])),
                Some(expected),
                "failed to recognize {executable}"
            );
        }

        assert_eq!(
            recognize_agent(&process(
                "/Applications/Cursor.app/Contents/MacOS/Cursor",
                &["Cursor"]
            )),
            None
        );
        assert_eq!(
            recognize_agent(&process(
                "/Applications/ChatGPT.app/Helpers/Codex (Renderer)",
                &["Codex (Renderer)"]
            )),
            None
        );
        // OMP worker daemons outlive their sessions and hold no transcript;
        // they must not look like interactive agents.
        for worker in ["__omp_worker_daemon_broker", "__omp_worker_lsp_mux"] {
            assert_eq!(
                recognize_agent(&process("/opt/bin/omp", &["omp", worker])),
                None,
                "failed to exclude {worker}"
            );
        }
        assert_eq!(
            recognize_agent(&process("/usr/bin/grok-pager", &["grok-pager"])),
            None
        );
        assert_eq!(
            recognize_agent(&process(
                "/Applications/Grok Bot.app/Contents/MacOS/Grok Bot",
                &["Grok Bot"]
            )),
            None
        );
        assert_eq!(
            recognize_agent(&process("/usr/bin/agy-helper", &["agy-helper"])),
            None
        );
        assert_eq!(
            recognize_agent(&process(
                "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
                &["Antigravity"]
            )),
            None
        );
    }

    #[test]
    fn recognizes_node_wrappers_by_package_marker() {
        assert_eq!(
            recognize_agent(&process(
                "/usr/bin/node",
                &["node", "/lib/node_modules/@anthropic-ai/claude-code/cli.js"]
            )),
            Some(AgentKind::ClaudeCode)
        );
        assert_eq!(
            recognize_agent(&process(
                "/usr/bin/node",
                &["node", "/lib/node_modules/@google/gemini-cli/dist/index.js"]
            )),
            Some(AgentKind::GeminiCli)
        );
        assert_eq!(
            recognize_agent(&process(
                "/usr/bin/node",
                &[
                    "node",
                    "/lib/node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js"
                ]
            )),
            Some(AgentKind::OhMyPi)
        );
    }

    #[test]
    fn ps_rejects_invalid_custom_agent_configuration_before_discovery() {
        let settings = Settings {
            agent: AgentSettings {
                custom: BTreeMap::from([(
                    "codex".to_owned(),
                    CustomAgentSettings {
                        executables: vec!["other".to_owned()],
                        command_contains: Vec::new(),
                        resume: Vec::new(),
                    },
                )]),
            },
            ..Settings::default()
        };
        let error = super::run(
            AgentArgs {
                command: Some(AgentCommand::Ps(PsArgs {
                    json: false,
                    verbose: false,
                })),
            },
            &settings,
        )
        .expect_err("invalid custom configuration should fail before process discovery");

        assert!(error.to_string().contains("collides with a built-in"));
    }
}
