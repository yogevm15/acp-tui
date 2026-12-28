mod acp;
mod app;
mod cli;
mod config;
#[cfg(test)]
mod e2e_tests;
mod state;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod ui;

use crate::app::{App, AppInit, AppMsg, SessionAction};
use crate::cli::{Cli, CliSubcommand, existing_dir, resume_command};
use crate::config::{AcpConfig, AppStateStore, ResolvedAgentProfile, load_agents};
use crate::state::ExternalTerminalCommand;
use crate::ui::theme::Theme;
use anyhow::{Context, Result, bail};
use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io::{Stdout, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type Tui = Terminal<CrosstermBackend<Stdout>>;

fn enter_tui(keyboard_enhanced: bool) -> Result<()> {
    enable_raw_mode()?;
    let mut out = std::io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture
    )?;
    if keyboard_enhanced {
        let _ = execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
    }
    Ok(())
}

fn leave_tui(keyboard_enhanced: bool) {
    let mut out = std::io::stdout();
    if keyboard_enhanced {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        out,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
    let _ = execute!(out, crossterm::cursor::Show);
}

fn resolve_profile(
    config: &AcpConfig,
    wanted: Option<&str>,
    last_agent: Option<&str>,
) -> Result<ResolvedAgentProfile> {
    let agents = &config.agents;
    if let Some(id) = wanted {
        return agents
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(id))
            .cloned()
            .with_context(|| {
                let ids: Vec<&str> = agents.iter().map(|p| p.id.as_str()).collect();
                let mut message = format!(
                    "Unknown agent '{id}'. Agents in {}: {}",
                    config.path.display(),
                    ids.join(", ")
                );
                // The wanted agent may be one of the skipped ones.
                for warning in &config.warnings {
                    message.push_str(&format!("\n{warning}"));
                }
                message
            });
    }
    last_agent
        .and_then(|id| agents.iter().find(|p| p.id == id))
        .or_else(|| agents.first())
        .cloned()
        .context("acp.json has no agents")
}

fn list_agents(config: &AcpConfig) {
    println!("Agents from {}\n", config.path.display());
    println!("{:<20} {:<10} COMMAND", "NAME", "STATUS");
    for p in &config.agents {
        println!(
            "{:<20} {:<10} {}",
            p.id,
            if p.available { "ready" } else { "not found" },
            p.command_line_display()
        );
    }
    if !config.warnings.is_empty() {
        println!();
    }
    for warning in &config.warnings {
        println!("warning: {warning}");
    }
}

/// Runs an interactive command (such as a login flow) while the TUI is suspended. The command is
/// killed if the future is dropped.
async fn run_external(cmd: &ExternalTerminalCommand) -> (bool, String) {
    // With a handler installed, Ctrl+C ends only the command and not the TUI that waits for it.
    #[cfg(unix)]
    let _interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
    println!(
        "\n\x1b[1m▶ {}\x1b[0m  ({} {})\n",
        cmd.label,
        cmd.command,
        cmd.args.join(" ")
    );
    let status = tokio::process::Command::new(&cmd.command)
        .args(&cmd.args)
        .envs(&cmd.env)
        .current_dir(&cmd.cwd)
        .kill_on_drop(true)
        .status()
        .await;
    match status {
        Ok(s) if s.success() => (true, String::new()),
        Ok(s) => (false, s.to_string()),
        Err(e) => (false, e.to_string()),
    }
}

/// Messages of panics in background tasks, printed after the TUI is gone.
static TASK_PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn install_panic_hook(keyboard_enhanced: bool) {
    let main_thread = std::thread::current().id();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == main_thread {
            leave_tui(keyboard_enhanced);
            default_hook(info);
        } else if let Ok(mut panics) = TASK_PANICS.lock() {
            // The app keeps running, so do not print over it.
            panics.push(info.to_string());
        }
    }));
}

fn emit_osc52(b64: &str) {
    let mut out = std::io::stdout();
    if std::env::var_os("TMUX").is_some() {
        let _ = write!(out, "\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\");
        let _ = write!(out, "\x1b]52;c;{b64}\x07");
    } else if std::env::var_os("STY").is_some()
        || std::env::var("TERM").is_ok_and(|t| t.starts_with("screen"))
    {
        let _ = write!(out, "\x1bP\x1b]52;c;{b64}\x07\x1b\\");
    } else if std::env::var("TERM").is_ok_and(|t| t.starts_with("foot")) {
        let _ = write!(out, "\x1b]52;c;{b64}\x1b\\");
    } else {
        let _ = write!(out, "\x1b]52;c;{b64}\x07");
    }
    let _ = out.flush();
}

/// Shortest time between two frames, so that a fast stream does not redraw for every token.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Resolves when the terminal goes away or the process is asked to stop.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut hup), Ok(mut term)) = (
            signal(SignalKind::hangup()),
            signal(SignalKind::terminate()),
        ) {
            tokio::select! {
                _ = hup.recv() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    std::future::pending::<()>().await
}

async fn run_app(
    terminal: &mut Tui,
    app: &mut App,
    keyboard_enhanced: bool,
    mut acp_rx: mpsc::UnboundedReceiver<acp::client::AgentEvent>,
    mut msg_rx: mpsc::UnboundedReceiver<AppMsg>,
) -> Result<()> {
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_frame = Instant::now();
    let mut shutdown = std::pin::pin!(shutdown_signal());
    let mut interrupt = Box::pin(tokio::signal::ctrl_c());

    while !app.should_quit {
        if app.dirty && Instant::now() >= next_frame {
            terminal.draw(|f| ui::render::draw(f, app))?;
            app.dirty = false;
            next_frame = Instant::now() + FRAME_INTERVAL;
        }
        if let Some(b64) = app.pending_osc52.take() {
            emit_osc52(&b64);
        }
        if let Some(ext) = app.pending_external.take() {
            drop(events);
            leave_tui(keyboard_enhanced);
            let (ok, detail) = tokio::select! {
                result = run_external(&ext) => result,
                _ = &mut shutdown => break,
            };
            enter_tui(keyboard_enhanced)?;
            terminal.clear()?;
            events = EventStream::new();
            // A Ctrl+C was meant for the command.
            interrupt.set(tokio::signal::ctrl_c());
            app.on_external_auth_done(ok, detail);
            continue;
        }

        tokio::select! {
            Some(ev) = acp_rx.recv() => {
                app.handle_agent_event(ev);
                // Take in bursts of streamed chunks before the next frame.
                for _ in 0..512 {
                    match acp_rx.try_recv() {
                        Ok(ev) => app.handle_agent_event(ev),
                        Err(_) => break,
                    }
                }
            }
            Some(msg) = msg_rx.recv() => {
                // Events the agent sent before a response must be applied before that response.
                while let Ok(ev) = acp_rx.try_recv() {
                    app.handle_agent_event(ev);
                }
                app.handle_msg(msg);
            }
            maybe = events.next() => match maybe {
                Some(Ok(Event::Key(k))) => app.handle_key(k),
                Some(Ok(Event::Paste(s))) => app.handle_paste(s),
                Some(Ok(Event::Mouse(m))) => app.handle_mouse(m),
                Some(Ok(Event::Resize(_, _))) => app.dirty = true,
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e).context("Reading terminal input failed"),
                None => bail!("The terminal input was closed"),
            },
            _ = tick.tick() => app.tick(),
            _ = tokio::time::sleep_until(next_frame.into()), if app.dirty => {}
            _ = &mut shutdown => break,
            // Raw mode turns the key into an event, so this comes from another process.
            _ = &mut interrupt => break,
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run());
    // Dropping the runtime would wait for file operations that may never end, like reading a pipe.
    runtime.shutdown_background();
    result
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let config = load_agents(cli.acp_json.as_deref())?;
    if let Some(CliSubcommand::Agents) = &cli.subcommand {
        list_agents(&config);
        return Ok(());
    }

    let launch_dir = std::env::current_dir()?;
    let cwd = match &cli.cwd {
        Some(path) => existing_dir("--cwd", path)?,
        None => launch_dir.clone(),
    };
    let add_dirs = cli
        .add_dirs
        .iter()
        .map(|path| {
            Ok(existing_dir("--add-dir", path)?
                .to_string_lossy()
                .into_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    let store = AppStateStore::new();
    let prefs = store.load_prefs();
    let profile = resolve_profile(
        &config,
        cli.agent.as_deref(),
        prefs.last_agent_id.as_deref(),
    )?;
    let theme = cli
        .theme
        .clone()
        .unwrap_or_else(|| Theme::by_name(prefs.theme.as_deref().unwrap_or_default()));
    let cli_mode = cli
        .mode
        .clone()
        .or_else(|| cli.yolo.then(|| "yolo".to_string()));
    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        bail!("acp-tui needs an interactive terminal");
    }

    let (acp_tx, acp_rx) = mpsc::unbounded_channel();
    let (msg_tx, msg_rx) = mpsc::unbounded_channel();
    let initial_action = if let Some(id) = &cli.session {
        SessionAction::Load {
            session_id: id.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
        }
    } else if cli.continue_last {
        SessionAction::ContinueLast
    } else {
        SessionAction::New
    };

    let mut app = App::new(AppInit {
        acp_json_path: config.path,
        store,
        prefs,
        theme,
        profiles: config.agents,
        profile,
        cwd,
        add_dirs,
        cli_mode,
        cli_model: cli.model.clone(),
        initial_prompt: cli.prompt.clone(),
        auto_approve: cli.yolo,
        warnings: config.warnings,
        acp_tx,
        msg_tx,
    });
    app.connect(Some(initial_action));

    let keyboard_enhanced = supports_keyboard_enhancement().unwrap_or(false);
    install_panic_hook(keyboard_enhanced);

    let result = async {
        enter_tui(keyboard_enhanced)?;
        let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
        run_app(&mut terminal, &mut app, keyboard_enhanced, acp_rx, msg_rx).await
    }
    .await;
    leave_tui(keyboard_enhanced);

    let _ = tokio::time::timeout(Duration::from_secs(4), app.shutdown()).await;
    if let Ok(panics) = TASK_PANICS.lock() {
        for p in panics.iter() {
            let _ = writeln!(std::io::stderr(), "background task panicked: {p}");
        }
    }
    result?;
    if let Some(sid) = &app.session_id
        && app.session_has_prompt
        && app.caps().can_open_sessions()
    {
        let command = resume_command(
            &app.profile.id,
            sid,
            (app.cwd != launch_dir).then_some(app.cwd.as_path()),
            cli.acp_json.as_deref(),
        );
        // The terminal may be gone (SIGHUP), and `println!` would panic then.
        let _ = writeln!(std::io::stdout(), "Session {sid}\nResume with: {command}");
    }
    Ok(())
}
