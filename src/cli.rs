use crate::ui::theme::Theme;
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

#[derive(Debug, Parser)]
#[command(
    name = "acp-tui",
    version,
    about = "Terminal UI for Agent Client Protocol (ACP) agents",
    long_about = "Terminal UI for Agent Client Protocol (ACP) agents.\n\nAgents come from acp.json (JetBrains format, `agent_servers`). Lookup order: --acp-json, $ACP_TUI_ACP_JSON, ~/.config/acp-tui/acp.json, ~/.jetbrains/acp.json."
)]
pub struct Cli {
    #[command(subcommand)]
    pub subcommand: Option<CliSubcommand>,

    /// Agent name from acp.json `agent_servers` (case-insensitive)
    #[arg(short = 'a', long = "agent", env = "ACP_TUI_AGENT")]
    pub agent: Option<String>,

    /// Path to the acp.json file
    #[arg(long = "acp-json", global = true)]
    pub acp_json: Option<PathBuf>,

    /// Working directory for the session (defaults to current directory)
    #[arg(short = 'C', long = "cwd")]
    pub cwd: Option<PathBuf>,

    /// Additional workspace directories to expose to the ACP session
    #[arg(long = "add-dir")]
    pub add_dirs: Vec<PathBuf>,

    /// Initial session mode (for example auto-review, plan, ask, yolo)
    #[arg(long = "mode")]
    pub mode: Option<String>,

    /// Initial model ID
    #[arg(short = 'm', long = "model")]
    pub model: Option<String>,

    /// Auto-approve tool permissions (and select a "yolo" mode when the agent has one)
    #[arg(long = "yolo")]
    pub yolo: bool,

    /// Resume a specific session ID
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Continue the most recent session in the working directory
    #[arg(short = 'c', long = "continue")]
    pub continue_last: bool,

    /// UI color theme (opencode, claude, catppuccin, kanagawa, nord, light)
    #[arg(long = "theme", env = "ACP_TUI_THEME", value_parser = parse_theme)]
    pub theme: Option<Theme>,

    /// Prompt to send once the session starts
    #[arg(short = 'p', long = "prompt")]
    pub prompt: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum CliSubcommand {
    /// List the agents in acp.json
    Agents,
}

fn parse_theme(name: &str) -> std::result::Result<Theme, String> {
    Theme::find(name).ok_or_else(|| {
        let ids: Vec<&str> = Theme::all().iter().map(|t| t.id).collect();
        format!("available themes: {}", ids.join(", "))
    })
}

/// Resolves a directory given on the command line.
pub fn existing_dir(option: &str, path: &Path) -> Result<PathBuf> {
    let dir = std::fs::canonicalize(path)
        .with_context(|| format!("Invalid {option} {}", path.display()))?;
    if !dir.is_dir() {
        bail!("Invalid {option} {}: not a directory", path.display());
    }
    Ok(dir)
}

/// Quotes `arg` for a POSIX shell if necessary.
fn shell_quote(arg: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    if !arg.is_empty() && arg.chars().all(is_plain) {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// The command that continues a session. `cwd` is omitted if it is the shell's directory.
pub fn resume_command(
    agent: &str,
    session_id: &str,
    cwd: Option<&Path>,
    acp_json: Option<&Path>,
) -> String {
    let mut command = format!(
        "acp-tui --agent {} --session {}",
        shell_quote(agent),
        shell_quote(session_id)
    );
    for (option, path) in [("--cwd", cwd), ("--acp-json", acp_json)] {
        if let Some(path) = path {
            command.push_str(&format!(
                " {option} {}",
                shell_quote(&path.to_string_lossy())
            ));
        }
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_are_validated_and_aliases_accepted() {
        let theme = |name| Cli::try_parse_from(["acp-tui", "--theme", name]).map(|c| c.theme);
        assert_eq!(theme("Mocha").unwrap().unwrap().id, "catppuccin");
        let error = theme("nosuch").unwrap_err().to_string();
        assert!(
            error.contains("nosuch") && error.contains("kanagawa"),
            "{error}"
        );
        for t in Theme::all() {
            assert_eq!(theme(t.id).unwrap().unwrap().id, t.id);
        }
    }

    #[test]
    fn directories_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(existing_dir("--cwd", dir.path()).is_ok());
        for bad in [file, dir.path().join("missing")] {
            let error = existing_dir("--add-dir", &bad).unwrap_err().to_string();
            assert!(error.starts_with("Invalid --add-dir"), "{error}");
        }
    }

    #[test]
    fn the_resume_command_is_quoted_only_where_needed() {
        assert_eq!(
            resume_command("mock", "s-1", None, None),
            "acp-tui --agent mock --session s-1"
        );
        assert_eq!(
            resume_command(
                "Claude Code",
                "it's",
                Some(Path::new("/my repo")),
                Some(Path::new("acp.json"))
            ),
            r"acp-tui --agent 'Claude Code' --session 'it'\''s' --cwd '/my repo' --acp-json acp.json"
        );
    }
}
