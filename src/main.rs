use std::io::IsTerminal;

use anyhow::Result;
use clap::{CommandFactory, Parser};
use mena::AgentArgs;

#[derive(Debug, Parser)]
#[command(
    name = "mena",
    author,
    version,
    about = "Launch developer agents and inspect running processes, sessions, skills, and MCP servers"
)]
struct Cli {
    #[command(flatten)]
    args: AgentArgs,
}

fn main() -> std::process::ExitCode {
    mena::ui::exit_code(execute())
}

fn execute() -> Result<()> {
    let cli = Cli::parse();
    if cli.args.command.is_none()
        && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
    {
        Cli::command().print_help()?;
        println!();
        return Ok(());
    }
    let settings = mena::Settings::load()?;
    mena::run(cli.args, &settings)
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};
    use mena::AgentCommand;

    use super::Cli;

    #[test]
    fn command_tree_is_internally_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn config_init_has_no_user_options() {
        let command = Cli::command();
        let config = command
            .get_subcommands()
            .find(|subcommand| subcommand.get_name() == "config")
            .expect("config command");
        let init = config
            .get_subcommands()
            .find(|subcommand| subcommand.get_name() == "init")
            .expect("config init command");

        assert_eq!(init.get_arguments().count(), 0);
    }

    #[test]
    fn documented_commands_parse() {
        for invocation in [
            vec!["mena"],
            vec!["mena", "doctor", "--json"],
            vec!["mena", "config", "init"],
            vec!["mena", "agent"],
            vec!["mena", "ag"],
            vec!["mena", "ag", "claude", "-n"],
            vec!["mena", "ag", "goose"],
            vec!["mena", "ag", "omp", "--resume"],
            vec!["mena", "ag", "codex", "--session", "session-123"],
            vec!["mena", "ps"],
            vec!["mena", "ps", "--json"],
            vec!["mena", "sessions"],
            vec!["mena", "ss"],
            vec![
                "mena",
                "sessions",
                "--provider",
                "claude",
                "--limit",
                "10",
                "--json",
            ],
            vec!["mena", "ss", "search", "auth", "--limit", "10", "--json"],
            vec!["mena", "ss", "inspect", "codex:123", "--all", "--json"],
            vec!["mena", "ss", "resume", "codex:123"],
            vec!["mena", "ss", "export", "codex:123", "-o", "out.md", "--all"],
            vec!["mena", "ss", "trash", "list", "--json"],
            vec!["mena", "ss", "trash", "restore", "codex:123"],
            vec!["mena", "mcp", "toggle", "context7", "--json"],
            vec!["mena", "sk"],
            vec![
                "mena",
                "sk",
                "--provider",
                "claude",
                "--scope",
                "workspace",
                "--json",
            ],
            vec!["mena", "sk", "inspect", "ponytail", "--json"],
            vec!["mena", "memories"],
            vec!["mena", "ms"],
            vec![
                "mena",
                "ms",
                "--provider",
                "claude",
                "--scope",
                "user",
                "--json",
            ],
            vec!["mena", "ms", "inspect", "CLAUDE.md", "--json"],
            vec!["mena", "ms", "open", "codex:user:AGENTS.md"],
            vec!["mena", "ms", "delete", "CLAUDE.local.md"],
            vec!["mena", "mcp"],
            vec!["mena", "mcp", "open", "context7"],
            vec!["mena", "mcp", "--provider", "codex", "open", "context7"],
            vec![
                "mena",
                "mcp",
                "--provider",
                "codex",
                "--scope",
                "user",
                "--json",
            ],
            vec![
                "mena",
                "mcp",
                "--provider",
                "claude",
                "inspect",
                "context7",
                "--probe",
                "--timeout",
                "15",
                "--json",
            ],
            vec![
                "mena",
                "sk",
                "--provider",
                "codex",
                "--scope",
                "global",
                "inspect",
                "ponytail",
                "--json",
            ],
            vec!["mena", "skills"],
        ] {
            Cli::try_parse_from(&invocation)
                .unwrap_or_else(|error| panic!("failed to parse {invocation:?}: {error}"));
        }
    }

    #[test]
    fn ss_is_equivalent_to_sessions() {
        let cli = Cli::try_parse_from([
            "mena",
            "ss",
            "--provider",
            "codex",
            "--limit",
            "12",
            "--json",
        ])
        .expect("ss should parse as the sessions command");

        let Some(AgentCommand::Sessions(args)) = cli.args.command else {
            panic!("ss did not resolve to sessions");
        };
        assert_eq!(args.provider.as_deref(), Some("codex"));
        assert_eq!(args.limit, Some(12));
        assert!(args.json);
        assert!(!args.include_subagents);
        let cli =
            Cli::try_parse_from(["mena", "ss", "--include-subagents"]).expect("subagent flag");
        let Some(AgentCommand::Sessions(args)) = cli.args.command else {
            panic!("expected sessions");
        };
        assert!(args.include_subagents);
    }
    #[test]
    fn ag_is_equivalent_to_agent() {
        let cli = Cli::try_parse_from(["mena", "ag", "claude", "-n"])
            .expect("ag should parse as the agent command");

        let Some(AgentCommand::Agent(args)) = cli.args.command else {
            panic!("ag did not resolve to agent");
        };
        assert_eq!(args.provider.as_deref(), Some("claude"));
        assert!(args.fresh);
    }

    #[test]
    fn ps_parses_json_and_verbose_output() {
        let cli =
            Cli::try_parse_from(["mena", "ps", "--json", "--verbose"]).expect("ps should parse");

        let Some(AgentCommand::Ps(args)) = cli.args.command else {
            panic!("ps did not resolve to process listing");
        };
        assert!(args.json);
        assert!(args.verbose);
    }

    #[test]
    fn sk_is_equivalent_to_skills() {
        let cli = Cli::try_parse_from([
            "mena",
            "sk",
            "--provider",
            "claude",
            "--scope",
            "global",
            "--json",
        ])
        .expect("sk should parse as the skills command");

        let Some(AgentCommand::Skills(args)) = cli.args.command else {
            panic!("sk did not resolve to skills");
        };
        assert_eq!(args.provider.as_deref(), Some("claude"));
        assert_eq!(args.scope.as_deref(), Some("global"));
        assert!(args.json);
    }

    #[test]
    fn ms_is_equivalent_to_memories() {
        let cli = Cli::try_parse_from([
            "mena",
            "ms",
            "--provider",
            "claude",
            "--scope",
            "project",
            "--json",
        ])
        .expect("ms should parse as the memories command");

        let Some(AgentCommand::Memories(args)) = cli.args.command else {
            panic!("ms did not resolve to memories");
        };
        assert_eq!(args.provider.as_deref(), Some("claude"));
        assert_eq!(args.scope.as_deref(), Some("project"));
        assert!(args.json);
    }

    #[test]
    fn memory_selector_and_subcommands_parse() {
        let cli = Cli::try_parse_from(["mena", "ms", "open", "codex:user:AGENTS.md"])
            .expect("memory open should parse");
        let Some(AgentCommand::Memories(args)) = cli.args.command else {
            panic!("ms did not resolve to memories");
        };
        let Some(mena::MemorySubcommand::Open { name }) = args.command else {
            panic!("open subcommand was not parsed");
        };
        assert_eq!(name, "codex:user:AGENTS.md");
    }

    #[test]
    fn mcp_inspect_supports_explicit_live_metadata_discovery() {
        let cli = Cli::try_parse_from([
            "mena",
            "mcp",
            "--provider",
            "codex",
            "--scope",
            "project",
            "inspect",
            "docs",
            "--probe",
            "--timeout",
            "20",
            "--json",
        ])
        .expect("MCP inspection should parse");

        let Some(AgentCommand::Mcp(args)) = cli.args.command else {
            panic!("mcp did not resolve to the MCP catalog command");
        };
        assert_eq!(args.provider.as_deref(), Some("codex"));
        assert_eq!(args.scope.as_deref(), Some("project"));
        let Some(mena::McpSubcommand::Inspect {
            name,
            probe,
            timeout,
            json,
        }) = args.command
        else {
            panic!("inspect subcommand was not parsed");
        };
        assert_eq!(name, "docs");
        assert!(probe);
        assert_eq!(timeout, 20);
        assert!(json);
    }
}
