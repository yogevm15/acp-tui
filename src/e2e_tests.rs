//! End-to-end tests against the scripted agent in `tests/fixtures/mock_agent.py`.

use crate::app::{App, SessionAction};
use crate::config::AppStateStore;
use crate::state::{ActiveModal, CompletionPopupKind, ConnectionStatus, TimelineItem};
use crate::test_support::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};

fn harness(flags: &[&str]) -> Harness {
    Harness::new(&repo_dir(), null_store(), mock_profile(flags))
}

/// Connects and opens a session, or returns `None` where Python is not installed.
async fn connected(flags: &[&str]) -> Option<Harness> {
    if !python_available() {
        return None;
    }
    let mut h = harness(flags);
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    Some(h)
}

fn ready(app: &App) -> bool {
    app.session_id.is_some() && !app.opening && app.settings_settled()
}

fn submit(app: &mut App, text: &str) {
    app.composer.set_text(text);
    app.handle_key(key(KeyCode::Enter));
}

fn sid(app: &App) -> &str {
    app.session_id.as_deref().unwrap_or("-")
}

/// One word per timeline item, for asserting on order.
fn outline(app: &App) -> Vec<String> {
    app.timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::UserMessage { text, .. } => Some(format!("user:{text}")),
            TimelineItem::AssistantMessage { text, .. } => Some(format!("agent:{text}")),
            TimelineItem::ToolCall(c) => Some(format!("tool:{}", c.status)),
            _ => None,
        })
        .collect()
}

fn errors(app: &App) -> Vec<&str> {
    app.timeline
        .iter()
        .filter_map(|item| match item {
            TimelineItem::SystemInfo {
                text,
                is_error: true,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn full_turn_with_permission_and_terminal() {
    if !python_available() {
        return;
    }
    let mut h = Harness::with(&repo_dir(), null_store(), mock_profile(&[]), |init| {
        init.cli_mode = Some("plan".into());
    });
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", |a| ready(a) && !a.agent_commands.is_empty())
        .await;
    let app = &mut h.app;
    assert_eq!(app.agent_display_name(), "Mock Agent 1.0");
    assert_eq!(app.current_mode_id().as_deref(), Some("plan"));
    assert_eq!(app.current_model_label().as_deref(), Some("Model One"));
    assert!(
        app.all_slash_defs()
            .iter()
            .any(|c| c.name == "review" && !c.is_builtin_ui)
    );

    // Terminals that remap ctrl+arrows to readline `\eb` / `\ef` and Home/End to ctrl+a / ctrl+e.
    let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    app.composer.set_text("alpha beta gamma");
    app.handle_key(alt('b'));
    assert_eq!(app.composer.col, 11);
    app.handle_key(alt('b'));
    assert_eq!(app.composer.col, 6);
    app.handle_key(alt('f'));
    assert_eq!(app.composer.col, 11);
    app.handle_key(ctrl('a'));
    assert_eq!(app.composer.col, 0);
    app.handle_key(alt('d'));
    assert_eq!(app.composer.text(), "beta gamma");
    app.handle_key(ctrl('e'));
    assert_eq!(app.composer.col, "beta gamma".len());
    app.composer.clear();

    // `/model <partial>` completes model values and Enter applies the choice.
    app.composer.set_text("/model tw");
    app.refresh_completion();
    let popup = app.completion.as_ref().expect("model completion popup");
    assert!(matches!(popup.kind, CompletionPopupKind::CommandArg));
    assert_eq!(popup.candidates.len(), 1);
    assert_eq!(popup.candidates[0].value, "m2");
    app.handle_key(key(KeyCode::Enter));
    assert!(app.composer.is_empty());
    assert_eq!(app.current_model_id().as_deref(), Some("m2"));

    submit(app, "hi there");
    assert!(app.busy);
    h.pump("the permission request", |a| {
        matches!(a.modal, Some(ActiveModal::Permission(_)))
    })
    .await;
    crate::tests::draw_at_all_sizes(&mut h.app);
    h.app.handle_key(key(KeyCode::Enter));
    h.pump("the end of the turn", |a| !a.busy).await;

    let app = &mut h.app;
    assert_eq!(
        outline(app),
        [
            "user:hi there",
            "tool:completed",
            "tool:completed",
            "agent:Echo: hi there | [package] | from-terminal",
        ]
    );
    assert_eq!(app.plan.len(), 2);
    assert_eq!(app.usage.context_size, 200000);
    assert_eq!(app.modified_files()[0].added, 1);

    let shown = screen(app, 120, 40).concat();
    assert!(shown.contains("Mock Agent"));
    assert!(shown.contains("from-terminal"));
    crate::tests::draw_every_view_at_all_sizes(app);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_that_arrives_with_the_response_stays_in_its_turn() {
    let Some(mut h) = connected(&[]).await else {
        return;
    };
    submit(&mut h.app, "burst 300");
    submit(&mut h.app, "burst 2");
    assert_eq!(h.app.queued.len(), 1);
    h.pump("both turns", |a| !a.busy && a.queued.is_empty())
        .await;
    let first: String = (0..300).map(|i| format!("w{i} ")).collect();
    assert_eq!(
        outline(&h.app),
        [
            "user:burst 300".to_string(),
            format!("agent:{first}"),
            "user:burst 2".into(),
            "agent:w0 w1 ".into(),
        ]
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn continue_replays_the_latest_session_before_the_initial_prompt() {
    if !python_available() {
        return;
    }
    let mut h = Harness::with(
        &repo_dir(),
        null_store(),
        mock_profile(&["--load", "--list"]),
        |init| init.initial_prompt = Some("burst 1".into()),
    );
    h.app.connect(Some(SessionAction::ContinueLast));
    h.pump("the prompt after the replay", |a| {
        a.session_has_prompt && !a.busy && !a.opening
    })
    .await;
    assert_eq!(sid(&h.app), "recent");
    let outline = outline(&h.app);
    // Chunks without a message id still form one message per turn.
    assert_eq!(
        outline[..2],
        ["user:question 0 (more)", "agent:answer 0"].map(String::from)
    );
    assert_eq!(outline.len(), 82);
    assert_eq!(
        outline[80..],
        ["user:burst 1", "agent:w0 "].map(String::from)
    );
    assert!(h.app.modified_files().is_empty());
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_does_not_inherit_the_old_one() {
    let Some(mut h) = connected(&[]).await else {
        return;
    };
    submit(&mut h.app, "slow");
    submit(&mut h.app, "follow-up");
    h.pump("the turn to start", |a| {
        outline(a).contains(&"agent:working".to_string())
    })
    .await;

    // Pressed twice: only the last one counts.
    h.app.handle_key(ctrl('n'));
    h.app.handle_key(ctrl('n'));
    h.pump("the new session", ready).await;
    assert!(!h.app.busy && h.app.queued.is_empty());
    assert_eq!(h.app.composer.text(), "follow-up");
    assert!(outline(&h.app).is_empty());

    submit(&mut h.app, "burst 1");
    h.pump("the turn in the new session", |a| !a.busy).await;
    assert_eq!(outline(&h.app), ["user:burst 1", "agent:w0 "]);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_fork_keeps_the_session() {
    let Some(mut h) = connected(&["--fork", "--fork-fails"]).await else {
        return;
    };
    h.app.fork_session();
    assert!(h.app.opening);
    h.pump("the fork to fail", |a| !a.opening).await;
    assert_eq!(sid(&h.app), "s1");
    assert_eq!(
        errors(&h.app),
        ["Could not fork the session: Internal error: fork exploded"]
    );
    submit(&mut h.app, "burst 1");
    h.pump("a turn in the old session", |a| !a.busy).await;
    assert_eq!(outline(&h.app), ["user:burst 1", "agent:w0 "]);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupting_returns_queued_messages_to_the_input() {
    let Some(mut h) = connected(&[]).await else {
        return;
    };
    submit(&mut h.app, "slow");
    submit(&mut h.app, "next");
    h.app.handle_key(key(KeyCode::Esc));
    h.pump("the interrupted turn", |a| !a.busy).await;
    assert!(h.app.queued.is_empty());
    assert_eq!(h.app.composer.text(), "next");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_errors_show_their_cause() {
    let Some(mut h) = connected(&[]).await else {
        return;
    };
    submit(&mut h.app, "fail");
    h.pump("the failed turn", |a| !a.busy).await;
    assert_eq!(
        errors(&h.app),
        ["Prompt failed: Internal error: rate limited"]
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_ends_the_turn_and_reconnect_restores_the_session() {
    let Some(mut h) = connected(&["--load"]).await else {
        return;
    };
    submit(&mut h.app, "crash");
    h.pump("the disconnect", |a| {
        a.status == ConnectionStatus::Disconnected
    })
    .await;
    assert!(!h.app.busy);
    assert_eq!(outline(&h.app), ["user:crash", "tool:cancelled"]);

    submit(&mut h.app, "burst 1");
    assert_eq!(h.app.queued.len(), 1, "waits for the reconnect");
    h.app.reconnect();
    h.pump("the queued message", |a| {
        ready(a) && !a.busy && a.queued.is_empty()
    })
    .await;
    assert_eq!(sid(&h.app), "s1");
    assert_eq!(outline(&h.app).last().unwrap(), "agent:w0 ");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_start_is_reported_once() {
    if !python_available() {
        return;
    }
    let mut h = harness(&["--exit-on-start"]);
    h.app.connect(Some(SessionAction::New));
    h.pump("the failure", |a| {
        a.status == ConnectionStatus::Disconnected
    })
    .await;
    let errors = errors(&h.app);
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].starts_with("Could not start agent \"mock\""));
    assert!(errors[0].ends_with(": it exited (exit status: 3)"));
    assert!(errors[1].contains("missing API key"));
}

#[tokio::test(flavor = "multi_thread")]
async fn login_opens_the_session_that_required_it() {
    if !python_available() {
        return;
    }
    let mut h = harness(&["--auth"]);
    h.app.connect(Some(SessionAction::New));
    h.pump("the login picker", |a| {
        matches!(a.modal, Some(ActiveModal::Picker(_)))
    })
    .await;
    assert_eq!(h.app.status, ConnectionStatus::AuthRequired);
    submit_while_logged_out(&mut h.app);
    h.app.open_auth_picker();
    h.app.handle_key(key(KeyCode::Enter));
    h.pump("the queued message", |a| {
        ready(a) && !a.busy && a.queued.is_empty()
    })
    .await;
    assert_eq!(outline(&h.app), ["user:burst 1", "agent:w0 "]);
    h.shutdown().await;
}

fn submit_while_logged_out(app: &mut App) {
    app.handle_key(key(KeyCode::Esc));
    submit(app, "burst 1");
    assert_eq!(app.queued.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_mode_is_rolled_back_and_not_remembered() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = AppStateStore::at(dir.path().to_path_buf());
    let mut h = Harness::new(&repo_dir(), store.clone(), mock_profile(&["--reject-mode"]));
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    h.app.apply_mode("plan");
    assert_eq!(h.app.current_mode_id().as_deref(), Some("plan"));
    h.pump("the rejection", |a| a.settings_settled()).await;
    assert_eq!(h.app.current_mode_id().as_deref(), Some("code"));
    assert!(store.load_prefs().last_mode_by_agent.is_empty());
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_initial_prompt_waits_for_the_requested_mode() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = AppStateStore::at(dir.path().to_path_buf());
    let mut h = Harness::with(
        &repo_dir(),
        store.clone(),
        mock_profile(&["--slow-mode"]),
        |init| {
            init.cli_mode = Some("yolo".into());
            init.auto_approve = true;
            init.initial_prompt = Some("log".into());
        },
    );
    h.app.connect(Some(SessionAction::New));
    h.pump("the first turn", |a| a.session_has_prompt && !a.busy)
        .await;
    assert_eq!(
        outline(&h.app)[1],
        "agent:initialize,session/new,session/set_mode,session/prompt"
    );
    // Options on the command line apply to this run only.
    let prefs = store.load_prefs();
    assert!(prefs.last_mode_by_agent.is_empty());
    assert_eq!(prefs.last_agent_id.as_deref(), Some("mock"));
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_approve_grants_only_once() {
    let Some(mut h) = connected(&[]).await else {
        return;
    };
    h.app.auto_approve = true;
    submit(&mut h.app, "hi");
    h.pump("the turn", |a| !a.busy).await;
    // The agent marks the tool as completed only for the "allow once" option.
    assert_eq!(outline(&h.app)[1], "tool:completed");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mode_and_model_survive_rewind_and_restart() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = || AppStateStore::at(dir.path().to_path_buf());
    let settings = |app: &App| {
        (
            app.current_mode_id().unwrap_or_default(),
            app.current_model_id().unwrap_or_default(),
        )
    };
    let plan_m2 = ("plan".to_string(), "m2".to_string());

    let mut h = Harness::new(&repo_dir(), store(), mock_profile(&[]));
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    assert_eq!(settings(&h.app), ("code".into(), "m1".into()));
    h.app.apply_mode("plan");
    h.app.apply_model("m2");
    assert_eq!(settings(&h.app), plan_m2);
    submit(&mut h.app, "burst 1");
    h.pump("a turn", |a| !a.busy).await;
    submit(&mut h.app, "/rewind");
    assert!(matches!(h.app.modal, Some(ActiveModal::Rewind(_))));
    h.app.handle_key(key(KeyCode::Enter));
    h.pump("the rewound session", ready).await;
    assert_eq!(sid(&h.app), "s2");
    assert_eq!(h.app.composer.text(), "burst 1");
    assert_eq!(settings(&h.app), plan_m2);
    h.shutdown().await;

    // Another run starts with the last choice.
    let mut h = Harness::new(&repo_dir(), store(), mock_profile(&[]));
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    assert_eq!(settings(&h.app), plan_m2);
    h.shutdown().await;

    // The command line overrides it.
    let mut h = Harness::with(&repo_dir(), store(), mock_profile(&[]), |init| {
        init.cli_mode = Some("Code".into());
        init.cli_model = Some("nope".into());
    });
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    assert_eq!(settings(&h.app), ("code".into(), "m2".into()));
    assert_eq!(
        errors(&h.app),
        ["--model nope was ignored: unknown model. Available: m1, m2"]
    );
    h.shutdown().await;
}

/// Starts a wrapped agent that never answers. Returns its `/proc/<pid>/stat`.
#[cfg(unix)]
async fn start_silent_agent(dir: &std::path::Path) -> (Harness, String) {
    let pid_file = dir.join("pid");
    let mut silent = mock_profile(&[]);
    silent.id = "silent".into();
    silent.command = "/bin/sh".into();
    silent.args = vec![
        "-c".into(),
        format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
    ];
    let mut h = Harness::with(&repo_dir(), null_store(), silent.clone(), |init| {
        init.profiles = vec![silent, mock_profile(&[])];
    });
    h.app.connect(Some(SessionAction::New));
    h.pump("the agent to start", |_| {
        std::fs::read_to_string(&pid_file).is_ok_and(|s| s.ends_with('\n'))
    })
    .await;
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    (h, format!("/proc/{}/stat", pid.trim()))
}

#[cfg(unix)]
fn is_running(stat: &str) -> bool {
    std::fs::read_to_string(stat).is_ok_and(|s| !s.contains(") Z "))
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn switching_away_stops_a_wrapped_agent_that_never_answers() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, stat) = start_silent_agent(dir.path()).await;
    h.app.switch_agent("mock");
    h.pump("the old agent to stop", |_| !is_running(&stat))
        .await;
    assert_eq!(h.app.profile.id, "mock");
    if python_available() {
        h.pump("the other agent", ready).await;
        assert!(errors(&h.app).is_empty());
    }
    h.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn quitting_stops_agents_that_are_starting_or_were_just_replaced() {
    for switch in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut h, stat) = start_silent_agent(dir.path()).await;
        assert!(is_running(&stat));
        if switch {
            h.app.switch_agent("mock");
        }
        h.shutdown().await;
        // The process got its signal, but may need a moment to end.
        let deadline = Instant::now() + Duration::from_secs(2);
        while is_running(&stat) {
            assert!(Instant::now() < deadline, "after a switch: {switch}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_sent_into_a_turn_are_not_lost_with_it() {
    let Some(mut h) = connected(&["--steering"]).await else {
        return;
    };
    // The agent answers after the interrupted turn, when it is too late to send the message.
    submit(&mut h.app, "slow");
    submit(&mut h.app, "burst 1");
    h.app.handle_key(key(KeyCode::Esc));
    h.pump("the refused message", |a| !a.busy && !a.composer.is_empty())
        .await;
    assert_eq!(h.app.composer.text(), "burst 1");
    assert_eq!(outline(&h.app), ["user:slow", "agent:working"]);

    // The answer does not arrive before the session or the connection is gone.
    h.app.composer.clear();
    submit(&mut h.app, "slow");
    submit(&mut h.app, "burst 2");
    h.app.handle_key(ctrl('n'));
    assert_eq!(h.app.composer.text(), "burst 2");
    h.pump("the new session", ready).await;
    h.app.composer.clear();
    submit(&mut h.app, "slow");
    submit(&mut h.app, "burst 3");
    h.app.client.clone().unwrap().shutdown().await;
    h.pump("the disconnect", |a| {
        a.status == ConnectionStatus::Disconnected
    })
    .await;
    assert_eq!(h.app.queued, ["burst 3".into()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setting_changed_right_before_a_fork_does_not_block_the_queue() {
    let Some(mut h) = connected(&["--fork"]).await else {
        return;
    };
    h.app.apply_mode("plan");
    h.app.fork_session();
    submit(&mut h.app, "burst 1");
    h.pump("the queued message", |a| {
        !a.opening && !a.busy && a.queued.is_empty()
    })
    .await;
    assert_eq!(sid(&h.app), "s2");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_queued_for_a_failed_fork_returns_to_the_input() {
    let Some(mut h) = connected(&["--fork", "--fork-fails"]).await else {
        return;
    };
    h.app.fork_session();
    submit(&mut h.app, "for the fork");
    assert_eq!(h.app.queued.len(), 1);
    h.pump("the fork to fail", |a| !a.opening).await;
    assert!(h.app.queued.is_empty());
    assert_eq!(h.app.composer.text(), "for the fork");
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn overlapping_setting_changes_end_with_what_the_agent_has() {
    let Some(mut h) = connected(&["--reject-mode"]).await else {
        return;
    };
    h.app.apply_mode("plan");
    h.app.apply_mode("yolo");
    assert_eq!(h.app.current_mode_id().as_deref(), Some("yolo"));
    h.pump("the rejections", |a| a.settings_settled()).await;
    assert_eq!(h.app.current_mode_id().as_deref(), Some("code"));

    // The other model has one more option.
    h.app.apply_model("m2");
    h.app.apply_mode("plan");
    h.pump("the answers", |a| a.settings_settled()).await;
    assert_eq!(h.app.current_model_id().as_deref(), Some("m2"));
    assert!(h.app.thinking_option().is_some());

    // The answers can come in quick succession, but must be handled in order.
    for _ in 0..50 {
        h.app.apply_model("m1");
        h.app.apply_model("m2");
        h.pump("the answers", |a| a.settings_settled()).await;
        assert_eq!(h.app.current_model_id().as_deref(), Some("m2"));
    }
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_keep_their_order_while_a_setting_changes() {
    if !python_available() {
        return;
    }
    let mut h = Harness::with(
        &repo_dir(),
        null_store(),
        mock_profile(&["--slow-mode"]),
        |init| init.cli_mode = Some("plan".into()),
    );
    h.app.connect(Some(SessionAction::New));
    submit(&mut h.app, "burst 1");
    h.pump("the session", |a| a.session_id.is_some()).await;
    submit(&mut h.app, "burst 2");
    h.pump("both turns", |a| !a.busy && outline(a).len() == 4)
        .await;
    assert_eq!(
        outline(&h.app),
        ["user:burst 1", "agent:w0 ", "user:burst 2", "agent:w0 w1 "]
    );
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn choosing_the_current_agent_keeps_the_session() {
    let Some(mut h) = connected(&[]).await else {
        return;
    };
    submit(&mut h.app, "burst 1");
    h.pump("a turn", |a| !a.busy).await;
    submit(&mut h.app, "/agent mock");
    assert_eq!(h.app.status, ConnectionStatus::Connected);
    assert_eq!(outline(&h.app), ["user:burst 1", "agent:w0 "]);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_list_loads_while_a_session_opens() {
    if !python_available() {
        return;
    }
    let mut h = harness(&["--list", "--load"]);
    h.app.connect(Some(SessionAction::New));
    h.pump("the connection", |a| a.client.is_some()).await;
    h.app.open_sessions_modal();
    h.app.open_session(SessionAction::New);
    h.pump(
        "the list",
        |a| matches!(&a.modal, Some(ActiveModal::Sessions(s)) if s.sessions.len() == 2),
    )
    .await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconnect_keeps_the_title() {
    if !python_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = AppStateStore::at(dir.path().to_path_buf());
    let mut h = Harness::new(&repo_dir(), store, mock_profile(&["--load"]));
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    let update = serde_json::json!({
        "sessionId": "s1",
        "update": { "sessionUpdate": "session_info_update", "title": "Named by the agent" }
    });
    h.app
        .apply_session_update(serde_json::from_value(update).unwrap());
    h.app.reconnect();
    h.pump("the session", ready).await;
    assert_eq!(h.app.session_title.as_deref(), Some("Named by the agent"));
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_default_mode_can_be_given_by_name() {
    if !python_available() {
        return;
    }
    let mut profile = mock_profile(&[]);
    let options = &mut profile.default_config_options;
    options.insert("mode".into(), "Plan".into());
    options.insert("model".into(), "model two".into());
    let mut h = Harness::new(&repo_dir(), null_store(), profile);
    h.app.connect(Some(SessionAction::New));
    h.pump("a session", ready).await;
    assert_eq!(h.app.current_mode_id().as_deref(), Some("plan"));
    assert_eq!(h.app.current_model_id().as_deref(), Some("m2"));
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_for_a_session_that_cannot_be_opened_is_not_sent_elsewhere() {
    if !python_available() {
        return;
    }
    let mut h = Harness::with(&repo_dir(), null_store(), mock_profile(&[]), |init| {
        init.initial_prompt = Some("log".into());
    });
    h.app.connect(Some(SessionAction::Load {
        session_id: "gone".into(),
        cwd: repo_dir().to_string_lossy().into_owned(),
    }));
    h.pump("the replacement session", ready).await;
    assert_eq!(
        errors(&h.app),
        ["Could not open the session: this agent cannot open earlier sessions"]
    );
    assert!(!h.app.busy && outline(&h.app).is_empty());
    assert_eq!(h.app.composer.text(), "log");
    submit(&mut h.app, "log");
    h.pump("the turn", |a| !a.busy).await;
    // The agent was never asked for what it does not support.
    assert_eq!(
        outline(&h.app)[1],
        "agent:initialize,session/new,session/prompt"
    );
    h.shutdown().await;
}
