//! `memoryos setup`, the agent hooks and their installer, the stdio MCP proxy, and the commands that
//! talk to a running server. They read `credentials.json`, with `MEMORYOS_URL` and
//! `MEMORYOS_API_KEY` as overrides. See `docs/SPEC.md` section 3.
//!
//! The server binary flattens [`Command`] into its own command line and calls [`run`].

mod api;
mod capture;
mod client;
mod config;
mod credentials;
mod doc;
mod files;
mod hook;
mod host;
mod insight;
mod install;
mod knowledge;
mod login;
mod mcp;
mod outbox;
mod page;
mod reflect;
pub mod settings;
mod setup;
mod standalone;
mod stats;
mod turns;

use std::path::PathBuf;

use clap::{Args, Subcommand};
use memoryos_sdk::Scope;
use uuid::Uuid;

pub use insight::InsightCommand;
pub use install::Agent;
pub use login::{account_url, logged_in, open_browser, Login};
pub use page::PageCommand;
pub use reflect::{ReflectArgs, Schedule};
pub use setup::Reranker;
pub use setup::LOCAL_TENANT;
pub use standalone::is_loopback_bind;

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Search memories.
    Recall {
        query: String,
        #[command(flatten)]
        scopes: Scopes,
        #[arg(long)]
        limit: Option<i64>,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Show current facts related to a statement you may commit.
    Candidates {
        statement: String,
        #[command(flatten)]
        scopes: Scopes,
        #[arg(long)]
        limit: Option<i64>,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Commit facts from a CommitRequest JSON document.
    Commit {
        /// File holding the JSON. Reads stdin when absent or `-`.
        file: Option<PathBuf>,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Review quarantined facts. Needs an admin key.
    #[command(subcommand)]
    Quarantine(QuarantineCommand),
    /// List, read, write and delete knowledge pages. The scope defaults to the first hook scope.
    #[command(subcommand)]
    Page(PageCommand),
    /// List, read and retire insights: what several facts mean together, written by the agent.
    #[command(subcommand)]
    Insight(InsightCommand),
    /// Print what memory needs the agent to synthesize, with the instructions, for a host to run
    /// as a prompt. `--run` gives it to the host CLI headless; `--schedule nightly` does that at
    /// 02:00.
    Reflect(ReflectArgs),
    /// Agent hooks and their installer.
    #[command(subcommand)]
    Hook(HookCommand),
    /// Connect this computer to a MemoryOS server you sign in to with Google. Opens the browser.
    Login {
        /// The server's address. Default: https://memoryos.feryadi.dev
        url: Option<String>,
        /// Also add the hooks and the MCP server to this agent, for every project.
        #[arg(long, value_enum)]
        agent: Option<Agent>,
        /// Print the address instead of opening the browser.
        #[arg(long)]
        no_open: bool,
    },
    /// Disconnect this computer from that server and return to the connection it had before.
    Logout {
        /// Forget the keys here even when the server cannot be told to revoke them.
        #[arg(long)]
        force: bool,
    },
    /// Use the memory on this computer, with nothing to sign in to: starts the local server, connects
    /// the agents here to it and opens its page. A login is kept for `--off`.
    Standalone {
        /// Turn it off, and return to the connection used before without signing in again.
        #[arg(long)]
        off: bool,
        /// Print the address without opening a browser.
        #[arg(long, conflicts_with = "off")]
        no_open: bool,
    },
    /// Start MemoryOS in Docker and connect an agent to it. Safe to run again.
    Setup(SetupArgs),
    /// Remove what the installer added: every agent's global hooks and MCP, the nightly reflect,
    /// the running server and this program. Data and credentials stay unless `--delete-data`.
    Uninstall(UninstallArgs),
    /// Stdio MCP server for an agent, forwarding to the running server with the agent key.
    Mcp,
    /// Show saves queued while the server could not take them, and those that failed.
    Outbox {
        /// Send the queued saves now, instead of waiting for `memoryos mcp` to send them.
        #[arg(long)]
        flush: bool,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Count MemoryOS tool use and prompt cache reads in Claude Code transcripts. Prints counts
    /// only, never transcript text.
    Stats {
        /// Directory of per-project transcript folders. Default: `~/.claude/projects`.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Only transcripts modified in the last N days.
        #[arg(long, default_value_t = 14)]
        days: u64,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// The agent to connect. Without it, `--uninstall` covers every agent.
    #[arg(long, value_enum, required_unless_present = "uninstall")]
    pub agent: Option<Agent>,
    /// Use this project's configuration, in the current directory. This is the default.
    #[arg(long, conflicts_with = "global")]
    pub project: bool,
    /// Use the user's configuration under the home directory.
    #[arg(long)]
    pub global: bool,
    /// Run the server on this machine with SQLite instead of Docker and Postgres.
    #[arg(long, conflicts_with = "uninstall")]
    pub local: bool,
    /// With `--local`: the reranking model to use, a name from `memoryos reranker list`, or `off`.
    /// Without it, a new install gets the default model and a later run keeps what is set.
    #[arg(long, requires = "local")]
    pub reranker: Option<Reranker>,
    /// Remove the hooks and MCP configuration. Data stays unless `--delete-data` is given.
    #[arg(long)]
    pub uninstall: bool,
    /// With `--uninstall`: also delete the database, the model cache and the credentials.
    #[arg(long, requires = "uninstall")]
    pub delete_data: bool,
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    /// Also delete the database, the credentials, the model cache and the hook state.
    #[arg(long)]
    pub delete_data: bool,
    /// Print what would be removed and change nothing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct Scopes {
    /// Scope to search, like `user:u1`. Repeat it or separate with commas.
    #[arg(long = "scope", value_delimiter = ',', required = true)]
    pub scopes: Vec<Scope>,
}

#[derive(Debug, Subcommand)]
pub enum QuarantineCommand {
    /// List quarantined facts.
    List {
        #[command(flatten)]
        scopes: Scopes,
        #[arg(long)]
        limit: Option<i64>,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Approve a quarantined fact.
    Approve {
        id: Uuid,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Reject a quarantined fact.
    Reject {
        id: Uuid,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum HookCommand {
    /// Print recalled memories, and the titles and sections of pages related to the working
    /// folder, for the host's context. Never fails the host.
    SessionStart(HookArgs),
    /// Print memories and page titles related to the user's prompt that this session has not shown
    /// yet, and a reminder to save when the prompt seems to state a fact. Never fails the host.
    Prompt(HookArgs),
    /// Periodically ask the host to save durable facts, or to reflect when stale insights and
    /// ready topics wait (`MEMORYOS_REFLECT_BACKLOG`, default 3). For agy it also does what
    /// `session-end` does, since agy has no session end hook. Never fails the host.
    Stop(HookArgs),
    /// At session end, keep the user's typed prompts locally when the session saved nothing, for
    /// the next session start to show. Never fails the host.
    SessionEnd(HookArgs),
    /// The same as `session-end`, before the host compacts the conversation. Never fails the host.
    PreCompact(HookArgs),
    /// Add the hooks and the MCP server to an agent's configuration.
    Install(InstallArgs),
    /// Remove what `hook install` added.
    Uninstall(InstallArgs),
}

#[derive(Debug, Args)]
pub struct HookArgs {
    /// The agent running the hook, for its stdin, output and transcript formats.
    #[arg(long, value_enum, default_value = "claude-code")]
    pub agent: Agent,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    #[arg(long, value_enum)]
    pub agent: Agent,
    /// Use this project's configuration, in the current directory. This is the default.
    #[arg(long, conflicts_with = "global")]
    pub project: bool,
    /// Use the user's configuration under the home directory.
    #[arg(long)]
    pub global: bool,
    /// Print what would change and write nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// Returns a message for the caller to print when a command fails. Hook commands always return
/// `Ok`, having already logged any failure.
/// The server URL and key `memoryos ui` forwards with.
/// For the "Open in editor" button of `memoryos ui`: [`knowledge::edit`] with the UI's key. With
/// `approve`, a key that may not approve is retried without it, so the edit waits for review.
pub async fn edit_page_in_editor(
    base_url: &str,
    key: String,
    scope: &Scope,
    slug: &str,
    editor: &str,
) -> Result<String, String> {
    let api = api::Api::new(base_url, key, std::time::Duration::from_secs(30))?;
    knowledge::edit(&api, scope, slug, knowledge::Approve::IfAllowed, editor).await
}

/// The editor command for `memoryos ui`, from its environment.
pub fn editor_command() -> Result<String, String> {
    knowledge::editor_command(&config::process_env)
}

pub fn ui_connection() -> Result<(String, String), String> {
    let env: config::Env<'_> = &config::process_env;
    Ok((config::base_url(env)?, config::ui_key(env)?))
}

pub fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Hook(HookCommand::SessionStart(args)) => {
            hook::run_session_start(args.agent);
            Ok(())
        }
        Command::Hook(HookCommand::Prompt(args)) => {
            hook::run_prompt(args.agent);
            Ok(())
        }
        Command::Hook(HookCommand::Stop(args)) => {
            hook::run_stop(args.agent);
            Ok(())
        }
        Command::Hook(HookCommand::SessionEnd(args) | HookCommand::PreCompact(args)) => {
            hook::run_capture(args.agent);
            Ok(())
        }
        Command::Login {
            url,
            agent,
            no_open,
        } => login::login(url.as_deref(), agent, !no_open),
        Command::Logout { force } => login::logout(force),
        Command::Standalone { off, no_open } => standalone::run(off, !no_open),
        Command::Setup(args) => setup::run(&args),
        Command::Uninstall(args) => setup::run_uninstall_all(&args),
        Command::Mcp => mcp::run(),
        Command::Outbox { flush, json } => outbox::run(flush, json),
        Command::Stats { dir, days, json } => stats::run(dir.as_deref(), days, json),
        Command::Hook(HookCommand::Install(args)) => install::run_install(&args),
        Command::Hook(HookCommand::Uninstall(args)) => install::run_uninstall(&args),
        Command::Recall {
            query,
            scopes,
            limit,
            json,
        } => client::recall(&query, scopes.scopes, limit, json),
        Command::Candidates {
            statement,
            scopes,
            limit,
            json,
        } => client::candidates(&statement, &scopes.scopes, limit, json),
        Command::Commit { file, json } => client::commit(file.as_deref(), json),
        Command::Quarantine(QuarantineCommand::List {
            scopes,
            limit,
            json,
        }) => client::quarantine_list(&scopes.scopes, limit, json),
        Command::Quarantine(QuarantineCommand::Approve { id, json }) => client::approve(id, json),
        Command::Quarantine(QuarantineCommand::Reject { id, json }) => client::reject(id, json),
        Command::Page(command) => page::run(command),
        Command::Insight(command) => insight::run(command),
        Command::Reflect(args) => reflect::run(&args),
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Command,
    }

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        let all = std::iter::once("memoryos").chain(args.iter().copied());
        Cli::try_parse_from(all).map(|cli| cli.command)
    }

    #[test]
    fn the_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn scopes_repeat_or_split_on_commas() {
        let command = parse(&[
            "recall",
            "q",
            "--scope",
            "user:a,agent:b",
            "--scope",
            "shared:c",
        ])
        .expect("ok");
        let Command::Recall { scopes, .. } = command else {
            panic!("wrong command");
        };
        assert_eq!(
            scopes.scopes,
            [Scope::user("a"), Scope::agent("b"), Scope::shared("c")]
        );
    }

    #[test]
    fn a_scope_is_required_and_validated() {
        assert!(parse(&["recall", "q"]).is_err());
        assert!(parse(&["recall", "q", "--scope", "nope"]).is_err());
    }

    #[test]
    fn project_and_global_conflict() {
        let args = [
            "hook",
            "install",
            "--agent",
            "opencode",
            "--project",
            "--global",
        ];
        assert!(parse(&args).is_err());
    }

    #[test]
    fn agents_use_their_published_names() {
        assert!(parse(&["hook", "install", "--agent", "claude-code"]).is_ok());
        assert!(parse(&["hook", "uninstall", "--agent", "opencode", "--dry-run"]).is_ok());
        assert!(parse(&["hook", "install", "--agent", "pi"]).is_ok());
        assert!(parse(&["hook", "install", "--agent", "codex", "--global"]).is_ok());
        assert!(parse(&["hook", "install", "--agent", "agy"]).is_ok());
        assert!(parse(&["hook", "install", "--agent", "agentos", "--global"]).is_ok());
        assert!(parse(&["hook", "install", "--agent", "other"]).is_err());
    }

    #[test]
    fn the_capture_hooks_have_their_host_event_names() {
        assert!(matches!(
            parse(&["hook", "session-end"]),
            Ok(Command::Hook(HookCommand::SessionEnd(HookArgs {
                agent: Agent::ClaudeCode
            })))
        ));
        assert!(matches!(
            parse(&["hook", "pre-compact"]),
            Ok(Command::Hook(HookCommand::PreCompact(_)))
        ));
    }

    #[test]
    fn hooks_take_the_agent_and_default_to_claude_code() {
        assert!(matches!(
            parse(&["hook", "prompt", "--agent", "agy"]),
            Ok(Command::Hook(HookCommand::Prompt(HookArgs {
                agent: Agent::Agy
            })))
        ));
        assert!(matches!(
            parse(&["hook", "session-start"]),
            Ok(Command::Hook(HookCommand::SessionStart(HookArgs {
                agent: Agent::ClaudeCode
            })))
        ));
        assert!(parse(&["hook", "stop", "--agent", "other"]).is_err());
    }

    #[test]
    fn setup_needs_an_agent_unless_uninstalling() {
        assert!(parse(&["setup"]).is_err());
        assert!(parse(&["setup", "--agent", "opencode", "--project"]).is_ok());
        assert!(parse(&["setup", "--agent", "pi"]).is_ok());
        assert!(parse(&["setup", "--agent", "opencode", "--project", "--global"]).is_err());
        assert!(parse(&["setup", "--uninstall"]).is_ok());
        assert!(parse(&["setup", "--uninstall", "--delete-data"]).is_ok());
        let local = ["setup", "--local", "--agent", "codex", "--reranker", "off"];
        assert!(parse(&local).is_ok());
        assert!(parse(&["setup", "--agent", "codex", "--reranker", "off"]).is_err());
        assert!(parse(&["setup", "--local", "--agent", "codex", "--reranker", "big"]).is_err());
    }

    #[test]
    fn uninstall_takes_delete_data_and_dry_run_and_no_agent() {
        assert!(parse(&["uninstall"]).is_ok());
        assert!(parse(&["uninstall", "--delete-data", "--dry-run"]).is_ok());
        assert!(parse(&["uninstall", "--agent", "codex"]).is_err());
    }

    #[test]
    fn stats_defaults_to_fourteen_days() {
        let Command::Stats { dir, days, json } = parse(&["stats"]).expect("ok") else {
            panic!("wrong command");
        };
        assert_eq!((dir, days, json), (None, 14, false));
        assert!(parse(&["stats", "--days", "3", "--dir", "/x", "--json"]).is_ok());
        assert!(parse(&["stats", "--days", "-1"]).is_err());
    }

    #[test]
    fn page_commands_are_reachable() {
        assert!(matches!(
            parse(&["page", "list"]),
            Ok(Command::Page(PageCommand::List { .. }))
        ));
        assert!(matches!(
            parse(&["page", "read", "deploy", "--version", "1"]),
            Ok(Command::Page(PageCommand::Read { .. }))
        ));
        assert!(matches!(
            parse(&["page", "write", "deploy", "--title", "Deploy"]),
            Ok(Command::Page(PageCommand::Write { .. }))
        ));
        assert!(matches!(
            parse(&["page", "delete", "deploy", "--scope", "shared:team"]),
            Ok(Command::Page(PageCommand::Delete { .. }))
        ));
    }

    #[test]
    fn insight_commands_are_reachable() {
        assert!(matches!(
            parse(&["insight", "list", "--scope", "agent:a", "--level", "guidance"]),
            Ok(Command::Insight(InsightCommand::List { .. }))
        ));
        assert!(parse(&["insight", "list", "--level", "rule"]).is_err());
        assert!(parse(&["insight", "list", "--status", "stale", "--json"]).is_ok());
        let id = Uuid::nil().to_string();
        assert!(matches!(
            parse(&["insight", "read", &id]),
            Ok(Command::Insight(InsightCommand::Read { .. }))
        ));
        assert!(
            parse(&["insight", "retire", &id]).is_err(),
            "a reason is required"
        );
        assert!(matches!(
            parse(&["insight", "retire", &id, "--reason", "moved on"]),
            Ok(Command::Insight(InsightCommand::Retire { .. }))
        ));
    }

    #[test]
    fn reflect_takes_a_scope_a_run_or_a_schedule() {
        let Command::Reflect(args) = parse(&["reflect"]).expect("ok") else {
            panic!("wrong command");
        };
        assert!(args.scopes.is_empty() && !args.run && args.schedule.is_none());
        assert_eq!(args.agent, Agent::ClaudeCode);
        assert!(parse(&["reflect", "--scope", "agent:a,shared:t", "--limit", "20"]).is_ok());
        assert!(parse(&["reflect", "--limit", "21"]).is_err());
        assert!(parse(&["reflect", "--limit", "0"]).is_err());
        let Command::Reflect(args) =
            parse(&["reflect", "--schedule", "nightly", "--agent", "opencode"]).expect("ok")
        else {
            panic!("wrong command");
        };
        assert_eq!(
            (args.schedule, args.agent),
            (Some(Schedule::Nightly), Agent::Opencode)
        );
        assert!(parse(&["reflect", "--schedule", "off"]).is_ok());
        assert!(parse(&["reflect", "--schedule", "weekly"]).is_err());
        assert!(parse(&["reflect", "--schedule", "off", "--run"]).is_err());
        assert!(parse(&["reflect", "--schedule", "off", "--scope", "agent:a"]).is_err());
        assert!(parse(&["reflect", "--run", "--json"]).is_err());
        assert!(parse(&["reflect", "--run", "--scope", "agent:a"]).is_ok());
    }

    #[test]
    fn delete_data_is_only_valid_with_uninstall() {
        assert!(parse(&["setup", "--agent", "opencode", "--delete-data"]).is_err());
    }
}
