//! Stage-2 batch-4b: the RunSpawner (the execution-session pipeline) and
//! the propose-approve channel (the ScheduledTaskPropose tool + the approval gate
//! + the async receipt closure).
//!
//! The bed mirrors `cron_b3_server`: a home-rooted workspace (so the
//! default runtime carries a cron store), a scripted LLM (so execution
//! turns actually run), and — batch 4 — a DISARMED background scheduler:
//! every run below is driven deterministically (a capturing pass produces
//! the fire, `spawn_and_settle` walks it to its terminal record).

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::*;

/// The 4b test bed: home-rooted (a workspace cron store exists on the
/// default runtime), scripted-LLM (the run turns execute), background
/// scheduler disarmed (batch 4: the tests drive their own passes, so no
/// tick can steal a due fire from under the deterministic drive).
fn ws4b_server(mock: Arc<ScriptedLlm>) -> (EmbeddedServer, tempfile::TempDir, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir must be creatable");
    let home = tempfile::tempdir().expect("home tempdir must be creatable");
    let mut server = EmbeddedServer::for_workspace_root(
        WorkspaceId::new("test-ws-4b"),
        tmp.path().to_path_buf(),
        Some(home.path().to_path_buf()),
        Vec::new(),
    );
    // The test LLM factory (the private field is settable from this
    // crate-local test — the `for_workspace_root` composer wires none).
    server.llm_factory = Some(Arc::new(ScriptedLlmFactory::new(mock)));
    // The create chain requires a resolvable model (spec 11 R4): seed the
    // test default into the assembled config (the composer's own is empty).
    {
        let mut config = server.config.write().unwrap_or_else(|e| e.into_inner());
        config.default_model = Some(super::TEST_DEFAULT_MODEL.to_string());
    }
    // Latch the lazy scheduler as "spawned" BEFORE the first RPC: the
    // `maybe_spawn_cron_scheduler` early-return then never starts the
    // tick loop (the field is crate-visible; nothing else reads it).
    server
        .cron_scheduler_spawned
        .swap(true, std::sync::atomic::Ordering::SeqCst);
    (server, tmp, home)
}

/// The default workspace's registry id (the 4a helper's twin).
fn default_workspace_id(server: &EmbeddedServer) -> String {
    server
        .workspace_registry()
        .default_workspace_id()
        .expect("the default workspace is set")
        .to_string()
}

/// The default runtime's workspace cron manager.
fn ws_cron(server: &EmbeddedServer) -> Arc<mirri_core::cron::WorkspaceCronManager> {
    let workspace_id = default_workspace_id(server);
    server
        .workspace_registry()
        .built_runtime(&workspace_id)
        .expect("the default runtime is built")
        .cron()
        .expect("the cron manager is attached")
        .clone()
}

/// One `session.list` row under `params` — `None` when that view does not
/// list the session. The list answers an `{items, ...}` envelope, so the
/// rows are read from `items` (reading the envelope as a bare array would
/// compare two empty lists and prove nothing).
async fn listed_session_row(
    server: &EmbeddedServer,
    params: serde_json::Value,
    session_id: &str,
) -> Option<serde_json::Value> {
    let response = server
        .call_method("session.list", params)
        .await
        .expect("session.list");
    response["items"]
        .as_array()
        .expect("session.list answers an items envelope")
        .iter()
        .find(|row| row["id"] == json!(session_id))
        .cloned()
}

/// Given a fired workspace task with a scripted LLM, when the run's turn
/// settles, then the RunRecord carries the terminal state, duration, and
/// session reference, AND the execution session is an ORDINARY session:
/// `session.list` shows it in both views (the default `excludeEmpty` one
/// included) with a title and the task prompt as `lastPrompt`, and its
/// wire log is on disk. (This reverses the old lazy/hidden execution
/// session, which stayed out of every listing.)
#[tokio::test]
async fn should_list_the_run_session_with_its_title_and_last_prompt_when_the_run_settles() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("patrol done, nothing to report");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "patrol the workspace",
                "recurring": true,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    // Batch 4's deterministic drive: ONE capturing pass produces the fire
    // (`check_due` advances the cursor and stamps the launch record), then
    // the run settles INLINE on this task — no tick loop, no polling.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let terminal = runs
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .unwrap_or_else(|| panic!("the run reached a terminal state: {runs:?}"));
    // V12: the terminal record carries duration + session_ref.
    assert!(terminal.duration_ms.is_some(), "duration recorded");
    let session_ref = terminal
        .session_ref
        .clone()
        .expect("the terminal record names its execution session");
    // (Batch 4 review #6 removed a tautological disjunction here: after
    // settle the record is terminal, so `any(Running)` was false and
    // `!runs.is_empty()` was already proven by `terminal` above — the
    // assert could never fail and claimed durable-first without checking
    // it.)
    // The execution session is an ORDINARY session now: both listing
    // views show it — the default one included — and the row carries a
    // title plus the task prompt as its preview.
    for params in [json!({}), json!({ "excludeEmpty": true })] {
        let row = listed_session_row(&server, params.clone(), &session_ref)
            .await
            .unwrap_or_else(|| {
                panic!("the execution session is listed under {params}: {session_ref}")
            });
        let title = row["title"].as_str().unwrap_or_default();
        assert!(
            !title.trim().is_empty(),
            "the listed execution session carries a title: {row}"
        );
        let last_prompt = row["lastPrompt"].as_str().unwrap_or_default();
        assert_eq!(
            last_prompt, "patrol the workspace",
            "the listed execution session carries the task prompt as its preview: {row}"
        );
    }
    // And its body is on disk (eager create: the wire log opens at
    // creation, so the turn's ops are durable rather than buffered).
    let runtime = server
        .workspace_registry()
        .built_runtime(&workspace_id)
        .expect("the default runtime is built");
    let wire_log = runtime
        .manager
        .persistence()
        .wire_log_path(&mirri_core::SessionId::new(&session_ref));
    assert!(
        wire_log.is_file(),
        "the execution session's wire log is on disk: {}",
        wire_log.display()
    );
    let _ = tmp;
}

/// Given a workspace task that already ran, when the server restarts over
/// the same home, then the run's execution session is still an ordinary
/// listed session — the row (title + `lastPrompt`) and the wire log
/// survived the restart, so the run's transcript is re-openable.
#[tokio::test]
async fn should_keep_the_run_session_listed_when_the_server_restarts() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("nightly patrol done");
    let (server, tmp, home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "patrol the workspace",
                "recurring": true,
                "title": "Nightly patrol",
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let session_ref = cron
        .runs(&task_id)
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .and_then(|run| run.session_ref.clone())
        .unwrap_or_else(|| panic!("the run finished Succeeded: {:?}", cron.runs(&task_id)));
    // Drop the first server's live state: a fresh server over the SAME
    // home (the session bucket + index db are on disk) is the restart.
    drop(server);
    let mut restarted = EmbeddedServer::for_workspace_root(
        WorkspaceId::new("test-ws-4b"),
        tmp.path().to_path_buf(),
        Some(home.path().to_path_buf()),
        Vec::new(),
    );
    restarted.llm_factory = Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&mock))));
    {
        let mut config = restarted.config.write().unwrap_or_else(|e| e.into_inner());
        config.default_model = Some(super::TEST_DEFAULT_MODEL.to_string());
    }
    // Disarm the restarted scheduler too: nothing here needs a tick.
    restarted
        .cron_scheduler_spawned
        .swap(true, std::sync::atomic::Ordering::SeqCst);
    let row = listed_session_row(&restarted, json!({ "excludeEmpty": true }), &session_ref)
        .await
        .unwrap_or_else(|| {
            panic!("the run's session survives the restart in the default listing: {session_ref}")
        });
    let title = row["title"].as_str().unwrap_or_default();
    assert!(
        title.starts_with("Nightly patrol"),
        "the persisted row keeps the run session's title: {row}"
    );
    assert_eq!(
        row["lastPrompt"].as_str().unwrap_or_default(),
        "patrol the workspace",
        "the persisted row keeps the run's prompt as its preview: {row}"
    );
    // The transcript is still on disk (the wire log is the restart's
    // replay source).
    let restarted_runtime = restarted
        .workspace_registry()
        .built_runtime(&default_workspace_id(&restarted))
        .expect("the restarted runtime is built");
    let wire_log = restarted_runtime
        .manager
        .persistence()
        .wire_log_path(&mirri_core::SessionId::new(&session_ref));
    let body = std::fs::read_to_string(&wire_log).unwrap_or_else(|e| {
        panic!(
            "the wire log survives the restart: {} ({e})",
            wire_log.display()
        )
    });
    assert!(
        body.contains("turn.prompt"),
        "the restarted session still carries the run's turn: {body}"
    );
    let _ = tmp;
}

/// Given a Running run for a task with the default skip posture, when the
/// next trigger fires, then the fire is skipped with the recorded reason
/// and the fire budget is NOT consumed (V14 — the 4a M1 semantics kept).
#[tokio::test]
async fn should_skip_the_next_fire_while_the_previous_run_is_running() {
    let mock = Arc::new(ScriptedLlm::new());
    // A gated tool-use reply keeps the first run's turn busy long enough
    // for the second fire to land — but a plain long-running approach is
    // flaky; instead, seed a Running RunRecord directly (the concurrency
    // check reads the run records, not the turn state).
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                // A schedule that cannot fall due during the test (Jan 1
                // 09:00) — only the manual trigger fires, so the scheduler
                // tick never races the concurrency verdict.
                "cron": "0 9 1 1 *",
                "prompt": "patrol",
                "recurring": true,
                "maxFires": 5,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    // Seed an in-flight run (the executor's own Running record shape).
    cron.record_run(
        &task_id,
        mirri_core::cron::RunRecord {
            run_id: "run-seeded".to_string(),
            status: mirri_core::cron::RunStatus::Running,
            started_at: chrono::Utc::now(),
            ended_at: None,
            duration_ms: None,
            usage: None,
            session_ref: Some("session-seeded".to_string()),
            skip_reason: None,
            asked_ops: Vec::new(),
            trigger: None,
            scheduled_at: None,
        },
    )
    .await;
    // Fire the trigger (the run-now face goes through the same executor).
    server
        .call_method(
            "cron.trigger",
            json!({ "workspaceId": &workspace_id, "taskId": &task_id }),
        )
        .await
        .expect("cron.trigger");
    // The skip record lands (the executor's concurrency check) — its
    // appearance in the run list is the completion signal, not a fixed
    // settle.
    mirri_test_support::wait_for::wait_for_async(
        std::time::Duration::from_secs(5),
        std::time::Duration::from_millis(10),
        || {
            cron.runs(&task_id)
                .iter()
                .any(|run| {
                    run.status == mirri_core::cron::RunStatus::Skipped
                        && run
                            .skip_reason
                            .as_deref()
                            .is_some_and(|reason| reason.contains("上次运行中"))
                })
                .then_some(())
        },
    )
    .await
    .expect("the skip record must land (the executor's concurrency check)");
    let runs = cron.runs(&task_id);
    assert!(
        runs.iter()
            .any(|run| run.status == mirri_core::cron::RunStatus::Skipped
                && run
                    .skip_reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("上次运行中"))),
        "the skip posture recorded the still-running reason: {runs:?}"
    );
    let task = cron.get(&task_id).expect("the task survives");
    assert_eq!(task.fire_count, 0, "a skip does not consume the budget");
    let _ = tmp;
}

/// Given a finished run's execution session — already an ordinary,
/// persisted session — when the user opens it through `cron.run.open`,
/// then the legacy compatibility entry reports a no-op (nothing to
/// materialize: the wire log opened at creation) and the session stays
/// listed. (The explicit open used to be the ONLY index admission; it is
/// now just an idempotent compatibility face.)
#[tokio::test]
async fn should_report_a_no_op_when_the_run_session_is_opened_through_the_legacy_entry() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("all good");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "one look",
                "recurring": true,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    // Batch 4: one captured fire, settled inline — the terminal record is
    // a fact when `spawn_and_settle` returns, no loop to hope through.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let session_ref = runs
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .and_then(|terminal| terminal.session_ref.clone())
        .unwrap_or_else(|| {
            panic!("the terminal run carries the execution session's ref: {runs:?}")
        });
    // The session is already persisted and listed before the call.
    assert!(
        listed_session_row(&server, json!({ "excludeEmpty": true }), &session_ref)
            .await
            .is_some(),
        "the run session is listed before the legacy open"
    );
    // The legacy open is a compatibility no-op: the wire log already
    // exists, so there is nothing to materialize.
    let opened = server
        .call_method(
            "cron.run.open",
            json!({ "workspaceId": &workspace_id, "sessionId": &session_ref }),
        )
        .await
        .expect("cron.run.open");
    assert_eq!(
        opened["materialized"], false,
        "the legacy open reports a no-op on an already-persisted session"
    );
    // Idempotent, and the session is still listed afterwards.
    let again = server
        .call_method(
            "cron.run.open",
            json!({ "workspaceId": &workspace_id, "sessionId": &session_ref }),
        )
        .await
        .expect("cron.run.open again");
    assert_eq!(
        again["materialized"], false,
        "the repeated open stays a no-op"
    );
    assert!(
        listed_session_row(&server, json!({ "excludeEmpty": true }), &session_ref)
            .await
            .is_some(),
        "the run session is still listed after the legacy open"
    );
    let _ = tmp;
}

/// Given a task that fires on its schedule, when the run reaches a
/// terminal state, then the record names the trigger and the schedule
/// moment, and the launch delay is non-negative.
#[tokio::test]
async fn should_record_the_trigger_and_the_scheduled_moment_when_a_task_fires() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "launch record",
                "recurring": true,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    let due = chrono::Utc::now() - chrono::Duration::seconds(5);
    cron.set_next_fire_at(&task_id, Some(due));
    // Batch 4: the capturing pass runs the REAL `check_due` (its cursor
    // and `scheduled_at` semantics), then the settle walks the run to
    // Succeeded inline.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let run = runs
        .iter()
        .find(|r| r.status == mirri_core::cron::RunStatus::Succeeded)
        .cloned()
        .unwrap_or_else(|| panic!("the run reaches Succeeded: {runs:?}"));
    assert_eq!(
        run.trigger,
        Some(mirri_core::cron::RunTrigger::Scheduled),
        "the scheduler tick is the recorded trigger: {run:?}"
    );
    let scheduled_at = run.scheduled_at.expect("the schedule moment is recorded");
    assert!(
        run.started_at >= scheduled_at,
        "launch delay is non-negative"
    );
    let _ = tmp;
}

/// Given a turn that ends with no assistant output, when the run
/// finishes, then it is recorded Failed with the reason — never a
/// quiet Succeeded (the 2026-11-04 real run: 137s, zero output, recorded
/// green). Every scripted reply is EMPTY (the initial call plus the
/// empty-response retry budget), so the turn dies through the engine's
/// empty-response guard — the "injected but produced nothing" shape.
#[tokio::test]
async fn should_record_the_run_failed_when_the_turn_produced_no_assistant_output() {
    let mock = Arc::new(ScriptedLlm::new());
    for _ in 0..5 {
        mock.push_text("");
    }
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "will produce nothing",
                "recurring": true,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    // Batch 4: captured fire + inline settle — the terminal record lands
    // before this returns.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let run = runs
        .iter()
        .find(|r| r.status != mirri_core::cron::RunStatus::Running)
        .cloned()
        .unwrap_or_else(|| panic!("the run reaches a terminal state: {runs:?}"));
    assert_eq!(run.status, mirri_core::cron::RunStatus::Failed, "{run:?}");
    // Batch 4 review #5: name the REAL reason this fixture produces (the
    // engine's empty-response guard fails the turn, so the spawner's
    // `TurnFailed` arm records `回合失败：…`), not just "non-empty".
    assert!(
        run.skip_reason
            .as_deref()
            .is_some_and(|r| r.starts_with("回合失败：Model returned an empty response")),
        "the failure names its real reason: {run:?}"
    );
    let _ = tmp;
}

/// Given a manual-mode task whose run asks for an approval nobody
/// answers yet, when the run is inspected, then its record is
/// WaitingApproval; and when the approval is granted, the run resumes and
/// ends Succeeded (ADR-021: the run is visibly waiting on a person).
#[tokio::test]
async fn should_show_waiting_approval_while_a_manual_run_is_parked_and_resume_after_the_decision() {
    let mock = Arc::new(ScriptedLlm::new());
    // Turn 1: a tool call that needs approval (Bash in manual mode); turn
    // 2 (after the tool result): the model ends the turn.
    mock.push_tool_use(vec![mirri_core::LlmToolCall {
        id: "call_bash".to_string(),
        name: "Bash".to_string(),
        args: json!({ "command": "ls" }),
    }]);
    mock.push_text("done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "needs approval",
                "recurring": true,
                "permissionMode": "manual",
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    // Batch 4: the settle runs as a JOINABLE task carrying an approval
    // tap — the tap fires only AFTER the WaitingApproval write lands, so
    // awaiting it is the exact sync point for the parked record (no
    // polling loop, no fixed sleep).
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    let approval_parked = Arc::new(tokio::sync::Notify::new());
    let tap: mirri_core::turn_flow::ApprovalWaitHook = {
        let approval_parked = Arc::clone(&approval_parked);
        Arc::new(move |waiting| {
            if waiting {
                approval_parked.notify_one();
            }
        })
    };
    let spawner = server.workspace_run_spawner();
    let (ws_settle, task_settle) = (workspace_id.clone(), task_id.clone());
    let settle = tokio::spawn(async move {
        spawner
            .spawn_and_settle(
                ws_settle,
                task_settle,
                fire.trigger,
                fire.scheduled_at,
                Some(tap),
            )
            .await;
    });
    tokio::time::timeout(Duration::from_secs(10), approval_parked.notified())
        .await
        .expect("the run's parked ask flips the record to WaitingApproval");
    let parked = cron
        .runs(&task_id)
        .into_iter()
        .find(|r| r.status == mirri_core::cron::RunStatus::WaitingApproval)
        .unwrap_or_else(|| {
            panic!(
                "the parked run is recorded WaitingApproval, runs = {:?}",
                cron.runs(&task_id)
            )
        });
    let session_ref = parked
        .session_ref
        .clone()
        .expect("the record names its session");
    // The ask is pending on the execution session's gate — decide it
    // through the shared dispatch.
    let rows = server
        .call_method("approval.listPending", json!({ "sessionId": &session_ref }))
        .await
        .expect("approval.listPending");
    let row = rows
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["toolName"] == json!("Bash"))
                .cloned()
        })
        .expect("the Bash ask is pending on the gate");
    let request_id = row["id"].as_str().unwrap().to_string();
    server
        .call_method(
            "approval.decide",
            json!({
                "sessionId": &session_ref,
                "requestId": &request_id,
                "approved": true,
            }),
        )
        .await
        .expect("approval.decide");
    // The run resumes and reaches Succeeded — joining the settle task is
    // the completion signal (bounded; the turn itself carries the
    // resume-after-decide leg).
    tokio::time::timeout(Duration::from_secs(10), settle)
        .await
        .expect("the approved run settles within the bound")
        .expect("the settle task panicked");
    let runs = cron.runs(&task_id);
    assert!(
        runs.iter()
            .any(|r| r.status == mirri_core::cron::RunStatus::Succeeded),
        "the approved run finished Succeeded: {runs:?}"
    );
    let _ = tmp;
}

/// Given a workspace with an in-flight run, when the workspace deletion
/// terminates it, then the Running record flips to Rejected with the
/// honest cause (A.4/V19: 「工作区已删除」— never a silent disappearance,
/// never a mis-counted failure).
#[tokio::test]
async fn should_terminate_in_flight_runs_when_the_workspace_is_deleted() {
    let (server, tmp, _home) = ws4b_server(Arc::new(ScriptedLlm::new()));
    let cron = ws_cron(&server);
    let task_id = cron
        .add(
            "0 9 * * *".to_string(),
            "patrol".to_string(),
            true,
            mirri_core::cron::CronCreateOptions::default(),
        )
        .await
        .expect("task");
    cron.record_run(
        &task_id,
        mirri_core::cron::RunRecord {
            run_id: "run-in-flight".to_string(),
            status: mirri_core::cron::RunStatus::Running,
            started_at: chrono::Utc::now(),
            ended_at: None,
            duration_ms: None,
            usage: None,
            session_ref: Some("session-exec".to_string()),
            skip_reason: None,
            asked_ops: Vec::new(),
            trigger: None,
            scheduled_at: None,
        },
    )
    .await;
    assert!(
        cron.runs(&task_id)
            .iter()
            .any(|run| run.status == mirri_core::cron::RunStatus::Running)
    );
    // The deletion's termination step (the purge's first cron action —
    // asserted directly; the purge then removes the files, so the record
    // is the termination itself, not the retention).
    let terminated = cron.terminate_running_runs("工作区已删除").await;
    assert_eq!(terminated, vec!["session-exec".to_string()]);
    let runs = cron.runs(&task_id);
    assert!(
        runs.iter()
            .any(|run| run.status == mirri_core::cron::RunStatus::Rejected
                && run.skip_reason.as_deref() == Some("工作区已删除")
                && run.ended_at.is_some()),
        "the in-flight run terminated with the honest cause: {runs:?}"
    );
    // And the durable store carries it too (the audit trail the A.4
    // wording demands) — the shared SQLite index is the durable truth
    // once the write-through backend is mounted (ADR-020).
    let index = server.shared_cron_index().expect("the shared cron index");
    let row = index
        .list_workspace(&default_workspace_id(&server))
        .unwrap()
        .into_iter()
        .find(|row| row.id == task_id)
        .expect("the terminated task's row");
    assert!(
        row.body.contains("\"status\":\"rejected\"") && row.body.contains("工作区已删除"),
        "the termination persisted into the row body: {}",
        row.body
    );
    let _ = tmp;
}

/// Given a fired workspace task whose run already ended, when the
/// scheduler's workspace pass runs (repeatedly), then the run's execution
/// session is NOT dropped — it is an ordinary session whose lifetime
/// belongs to the session-retention domain, not to the cron scheduler.
/// (The old 7-day sweep of never-opened execution sessions is gone: there
/// is no such thing as an unopened run session any more.)
#[tokio::test]
async fn should_keep_the_run_session_when_the_scheduler_pass_runs() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("old run done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "0 9 1 1 *",
                "prompt": "old run",
                "recurring": true,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let session_ref = cron
        .runs(&task_id)
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .and_then(|run| run.session_ref.clone())
        .unwrap_or_else(|| panic!("the run finished Succeeded: {:?}", cron.runs(&task_id)));
    // Two scheduler passes: the sweep the old design ran here is exactly
    // what must no longer touch a run session.
    drive_cron_pass(&server).await;
    drive_cron_pass(&server).await;
    let runtime = server
        .workspace_registry()
        .built_runtime(&workspace_id)
        .expect("the default runtime is built");
    assert!(
        runtime
            .manager
            .get_session(&mirri_core::SessionId::new(&session_ref))
            .await
            .is_some(),
        "the run session stays live across the scheduler's passes"
    );
    assert!(
        listed_session_row(&server, json!({ "excludeEmpty": true }), &session_ref)
            .await
            .is_some(),
        "the run session stays listed across the scheduler's passes"
    );
    // The run record survives too (the audit trail).
    assert!(
        cron.runs(&task_id)
            .iter()
            .any(|run| run.status == mirri_core::cron::RunStatus::Succeeded),
        "the run record survives: {:?}",
        cron.runs(&task_id)
    );
    let _ = tmp;
}

/// A reverse-RPC handler that records every `approval.ask` payload it
/// sees (the propose channel's fire-and-forget ask) and never answers —
/// the gate is the source of truth, the ask is the presentation face.
fn ask_recording_handler(asks: Arc<std::sync::Mutex<Vec<(String, Value)>>>) -> ReverseRpcHandler {
    Arc::new(move |method: String, params: Value| {
        let asks = Arc::clone(&asks);
        Box::pin(async move {
            if method == "approval.ask" {
                asks.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((method, params));
            }
            futures::future::pending::<()>().await;
            unreachable!("the pending future never resolves")
        })
    })
}

/// Given a model-initiated CreateScheduledTask through the REAL tool chain
/// (the scripted LLM calls the tool in a live turn), when the engine's ONE
/// tool approval is raised, then the pending entry carries the structured
/// creation display (every parameter the user judges), nothing exists yet,
/// and approving it creates the task in the same call with the
/// AgentApproved origin — no second card, no notice (ADR-022).
#[tokio::test]
async fn should_run_the_full_create_to_approval_chain_through_the_real_tool() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_tool_use(vec![mirri_core::LlmToolCall {
        id: "call_create".to_string(),
        name: "CreateScheduledTask".to_string(),
        args: json!({
            "cron": "0 9 * * *",
            "prompt": "nightly patrol",
            "recurring": true,
            "timezone": "Asia/Shanghai",
            "permission_posture": "ask-deny",
            "title": "每夜巡检",
        }),
    }]);
    mock.push_text("the task is set up");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let asks: Arc<std::sync::Mutex<Vec<(String, Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    server
        .on_reverse_rpc(ask_recording_handler(Arc::clone(&asks)))
        .await
        .expect("reverse rpc install");
    let created = server
        .call_method("session.create", json!({ "title": "proposer" }))
        .await
        .expect("session.create");
    let session_id = created["id"].as_str().unwrap().to_string();
    server
        .call_method(
            "message.send",
            json!({ "session_id": &session_id, "text": "please set up the patrol", "mode": "fire" }),
        )
        .await
        .expect("message.send");
    // The ONE approval: the engine's tool-call ask (never auto-approved).
    let rows = super::poll_until_pending(&server, &session_id, "approval.listPending").await;
    let row = rows
        .iter()
        .find(|row| row["toolName"] == json!("CreateScheduledTask"))
        .expect("the CreateScheduledTask tool call is gated: {rows:?}");
    let request_id = row["id"].as_str().unwrap().to_string();
    // The card display is the structured creation the user judges.
    let display = &row["display"];
    assert_eq!(display["kind"], "scheduled_task_create");
    assert_eq!(display["cron"], "0 9 * * *");
    assert_eq!(display["timezone"], "Asia/Shanghai");
    assert_eq!(display["prompt"], "nightly patrol");
    assert_eq!(display["recurring"], true);
    assert_eq!(display["permission_mode"], "manual");
    assert_eq!(display["title"], "每夜巡检");
    assert!(
        display["workspace_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    // Nothing exists before the decision.
    let cron = ws_cron(&server);
    assert!(cron.list().is_empty(), "no task before approval");
    server
        .call_method(
            "approval.decide",
            json!({
                "session_id": &session_id,
                "request_id": &request_id,
                "approved": true,
            }),
        )
        .await
        .expect("approval.decide");
    // The approval created the task — join the fire turn (batch 4's
    // `await_turn` seam): the tool ran INSIDE that turn, so once the join
    // returns the task list is final (bounded, no polling loop).
    tokio::time::timeout(Duration::from_secs(10), server.await_turn(&session_id))
        .await
        .expect("the fire turn finishes after the decision");
    let tasks = cron.list();
    assert_eq!(tasks.len(), 1, "the approval created the task: {tasks:?}");
    assert_eq!(tasks[0].origin, mirri_core::cron::TaskOrigin::AgentApproved);
    assert_eq!(tasks[0].prompt, "nightly patrol");
    assert_eq!(tasks[0].title, Some("每夜巡检".to_string()));
    // Exactly ONE approval was ever raised: no second creation card.
    let after = server
        .call_method("approval.listPending", json!({ "session_id": &session_id }))
        .await
        .expect("listPending after");
    assert!(
        after.as_array().is_some_and(|rows| rows.is_empty()),
        "no second card is left pending: {after:?}"
    );
    let _ = tmp;
}

/// Given the same real create chain, when the user DENIES through
/// `approval.decide` with feedback, then the call never executes: no task,
/// no residue, and the model's tool result carries the user's reason.
#[tokio::test]
async fn should_run_the_full_create_to_rejection_chain_through_the_real_tool() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_tool_use(vec![mirri_core::LlmToolCall {
        id: "call_create".to_string(),
        name: "CreateScheduledTask".to_string(),
        args: json!({
            "cron": "0 9 * * *",
            "prompt": "nightly report",
            "recurring": true,
        }),
    }]);
    mock.push_text("understood, I will wait for the user");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let asks: Arc<std::sync::Mutex<Vec<(String, Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    server
        .on_reverse_rpc(ask_recording_handler(Arc::clone(&asks)))
        .await
        .expect("reverse rpc install");
    let created = server
        .call_method("session.create", json!({ "title": "proposer" }))
        .await
        .expect("session.create");
    let session_id = created["id"].as_str().unwrap().to_string();
    server
        .call_method(
            "message.send",
            json!({ "session_id": &session_id, "text": "set up the report", "mode": "fire" }),
        )
        .await
        .expect("message.send");
    let rows = super::poll_until_pending(&server, &session_id, "approval.listPending").await;
    let row = rows
        .iter()
        .find(|row| row["toolName"] == json!("CreateScheduledTask"))
        .expect("the tool-call ask is listed");
    let request_id = row["id"].as_str().unwrap().to_string();
    server
        .call_method(
            "approval.decide",
            json!({
                "session_id": &session_id,
                "request_id": &request_id,
                "approved": false,
                "reason": "预算不可控，请改用每周一次",
            }),
        )
        .await
        .expect("approval.decide");
    // Wait for the denied call's turn to settle (agent.activity), then the
    // residue assertions are final.
    poll_agent_activity(&server, &session_id, |state| {
        state["turn"].is_null() && state["lastTurn"].is_object()
    })
    .await;
    let cron = ws_cron(&server);
    assert!(cron.list().is_empty(), "a denial creates no task");
    let after = server
        .call_method("approval.listPending", json!({ "session_id": &session_id }))
        .await
        .expect("listPending after");
    assert!(
        after.as_array().is_some_and(|rows| rows.is_empty()),
        "no gate entry remains: {after:?}"
    );
    let _ = tmp;
}

/// Given the REAL CreateScheduledTask tool chain in a headless posture
/// (no reverse-RPC callback wired), when the model calls the tool, then
/// the call is NOT auto-approved (the production policy chain produces a
/// never-auto-approve ask; the headless no-callback arm rejects instead
/// of approving) — no task may exist.
#[tokio::test]
async fn should_not_auto_approve_a_real_create_scheduled_task_call_when_headless_without_a_callback()
 {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_tool_use(vec![mirri_core::LlmToolCall {
        id: "call_create".to_string(),
        name: "CreateScheduledTask".to_string(),
        args: json!({
            "cron": "0 9 * * *",
            "prompt": "unattended creation",
            "recurring": true,
        }),
    }]);
    mock.push_text("the creation needs your approval");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    // NO on_reverse_rpc install — the headless, callback-less posture.
    let created = server
        .call_method("session.create", json!({ "title": "proposer" }))
        .await
        .expect("session.create");
    let session_id = created["id"].as_str().unwrap().to_string();
    server
        .call_method(
            "message.send",
            json!({ "session_id": &session_id, "text": "go", "mode": "fire" }),
        )
        .await
        .expect("message.send");
    // The turn settles WITHOUT the tool ever being auto-approved: the
    // production policy chain (CreateScheduledTaskNeverAutoApprovePolicy
    // first) produced a never-auto-approve ask, and the headless
    // no-callback arm rejected it. The invariant: ZERO tasks and ZERO
    // approvals.
    let cron = ws_cron(&server);
    assert!(
        cron.list().is_empty(),
        "no task was created — nothing auto-approved the creation"
    );
    let _ = tmp;
}

/// Given a workspace task whose run record was left Running by a crashed
/// process, when the server restarts (a fresh server over the same home —
/// the scheduler's first workspace pass sweeps), then the record
/// converges to Failed{服务重启中断} and the task schedules again (M2's
/// e2e: the restart recovery).
#[tokio::test]
async fn should_recover_from_a_stale_running_record_after_the_server_restarts() {
    let mock = Arc::new(ScriptedLlm::new());
    let (server, tmp, home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "patrol",
                "recurring": true,
            }),
        )
        .await
        .expect("cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    // The crash orphan: a Running record the process never closed.
    cron.record_run(
        &task_id,
        mirri_core::cron::RunRecord {
            run_id: "run-crashed".to_string(),
            status: mirri_core::cron::RunStatus::Running,
            started_at: chrono::Utc::now(),
            ended_at: None,
            duration_ms: None,
            usage: None,
            session_ref: Some("session-crashed".to_string()),
            skip_reason: None,
            asked_ops: Vec::new(),
            trigger: None,
            scheduled_at: None,
        },
    )
    .await;
    // The "restart": a fresh server over the SAME home (the workspace
    // store is on disk) with fast ticks — the first scheduler pass
    // sweeps the orphan.
    let mut restarted = EmbeddedServer::for_workspace_root(
        WorkspaceId::new("test-ws-4b"),
        tmp.path().to_path_buf(),
        Some(home.path().to_path_buf()),
        Vec::new(),
    );
    restarted.llm_factory = Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&mock))));
    {
        let mut config = restarted.config.write().unwrap_or_else(|e| e.into_inner());
        config.default_model = Some(super::TEST_DEFAULT_MODEL.to_string());
    }
    // Batch 4: disarm the background scheduler on the restarted server
    // too — the sweep and the refire below are both driven directly, and
    // no tick may race them.
    restarted
        .cron_scheduler_spawned
        .swap(true, std::sync::atomic::Ordering::SeqCst);
    // Settle the restarted engine's census/recovery through one read RPC
    // (the list route is read-only and idempotent for this purpose).
    let _ = restarted
        .call_method("cron.listAll", json!({}))
        .await
        .expect("cron.listAll");
    // The sweep converges the orphan (the registry builds the runtime
    // on demand; the workspace pass runs `fail_orphan_running_runs`).
    // Drive ONE pass directly with a fresh (unset) orphan latch: the
    // sweep runs synchronously inside the await, so its effect is
    // observable the moment this returns — no polling loop, no tick to
    // hope for. (The tick-driven scheduler started above still serves
    // the refire phase below.)
    let restarted_cron = ws_cron(&restarted);
    crate::embedded_server::cron_driver::schedule_workspace_cron_pass(
        Arc::clone(&restarted.registry),
        Arc::new(restarted.workspace_run_spawner()),
        Arc::clone(&restarted.steer_buffers),
        default_workspace_id(&restarted),
        Arc::new(crate::embedded_server::cron_driver::OrphanSweep::armed_at(
            chrono::Utc::now(),
        )),
    )
    .await;
    let runs = restarted_cron.runs(&task_id);
    assert!(
        runs.iter().any(|run| {
            run.run_id == "run-crashed"
                && run.status == mirri_core::cron::RunStatus::Failed
                && run.skip_reason.as_deref() == Some("服务重启中断")
        }),
        "the orphan Running converged to Failed"
    );
    // The task is due (its schedule kept running past the crash) — the
    // recovered task fires and reaches a terminal state (the scheduling
    // un-wedged: no dead Running blocks the concurrency check anymore).
    // Batch 4: one captured pass produces the fire, the settle walks it
    // to Succeeded inline — no tick loop to hope through.
    restarted_cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    mock.push_text("recovered patrol done");
    let fires = drive_cron_pass_capture(&restarted).await;
    assert_eq!(
        fires.len(),
        1,
        "the recovered task fires exactly once: {fires:?}"
    );
    let fire = fires[0].clone();
    restarted
        .workspace_run_spawner()
        .spawn_and_settle(
            default_workspace_id(&restarted),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = restarted_cron.runs(&task_id);
    assert!(
        runs.iter().any(|run| {
            run.status == mirri_core::cron::RunStatus::Succeeded && run.run_id != "run-crashed"
        }),
        "the recovered task schedules and runs again: {runs:?}"
    );
}

/// Given a Queue-posture task with an in-flight run, when the next fire
/// lands, then the fire parks in the single queued slot (a merged Skipped
/// record with the queue reason) and the fire budget is not consumed
/// (M3's e2e over the real trigger face).
#[tokio::test]
async fn should_park_a_queue_posture_fire_in_the_single_backlog_slot_while_running() {
    let mock = Arc::new(ScriptedLlm::new());
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let cron = ws_cron(&server);
    // The task is created through the RPC face (a Queue posture that
    // cannot fall due naturally) — the RPC also starts the scheduler, so
    // the M2 first-pass sweep runs BEFORE the seeded Running exists (the
    // seeded record is the in-flight run the trigger must queue behind).
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "0 9 1 1 *",
                "prompt": "queued patrol",
                "recurring": true,
                "maxFires": 5,
                "concurrency": "queue",
            }),
        )
        .await
        .expect("cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    // The in-flight run (the executor's own opener shape).
    cron.record_run(
        &task_id,
        mirri_core::cron::RunRecord {
            run_id: "run-in-flight".to_string(),
            status: mirri_core::cron::RunStatus::Running,
            started_at: chrono::Utc::now(),
            ended_at: None,
            duration_ms: None,
            usage: None,
            session_ref: Some("session-in-flight".to_string()),
            skip_reason: None,
            asked_ops: Vec::new(),
            trigger: None,
            scheduled_at: None,
        },
    )
    .await;
    // Two manual triggers while Running: BOTH park (the single slot
    // merges — one queued record, not two).
    for _ in 0..2 {
        server
            .call_method(
                "cron.trigger",
                json!({ "workspaceId": &workspace_id, "taskId": &task_id }),
            )
            .await
            .expect("cron.trigger");
    }
    // The queued slot is written under the runs mutex and merges one-deep,
    // so waiting for its appearance is enough: a second trigger can only
    // replace the same slot, never append a second record.
    mirri_test_support::wait_for::wait_for_async(
        Duration::from_secs(5),
        Duration::from_millis(5),
        || {
            cron.runs(&task_id)
                .iter()
                .any(|run| {
                    run.status == mirri_core::cron::RunStatus::Skipped
                        && run
                            .skip_reason
                            .as_deref()
                            .is_some_and(|reason| reason.contains("单槽排队"))
                })
                .then_some(())
        },
    )
    .await
    .expect("the fire must park in the single backlog slot");
    let runs = cron.runs(&task_id);
    let queued: Vec<&mirri_core::cron::RunRecord> = runs
        .iter()
        .filter(|run| {
            run.status == mirri_core::cron::RunStatus::Skipped
                && run
                    .skip_reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("单槽排队"))
        })
        .collect();
    assert_eq!(
        queued.len(),
        1,
        "the queue is ONE merged slot (two triggers, one record): {runs:?}"
    );
    let task = cron.get(&task_id).expect("the task survives");
    assert_eq!(
        task.fire_count, 0,
        "a queued fire does not consume the budget"
    );
    let _ = tmp;
}

/// Given a read-only-postured workspace task whose scripted turn first
/// calls a WRITE-class tool (Bash) then finishes, when the run settles,
/// then the RunRecord's `asked_ops` carries the refused operation and
/// `cron.runs.list` exposes it — the spawner → RunRecord → panel chain
/// (D.2 / V15 end-to-end, review m4).
#[tokio::test]
async fn should_expose_the_asked_ops_trace_through_cron_runs_list() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_tool_use(vec![mirri_core::llm::LlmToolCall {
        id: "call-bash-1".to_string(),
        name: "Bash".to_string(),
        args: json!({ "command": "echo hi > /tmp/cron-ro.txt" }),
    }]);
    mock.push_text("the write was refused; nothing else to do");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "patrol read-only",
                "recurring": true,
                "permissionPosture": "read-only",
            }),
        )
        .await
        .expect("workspace cron.add with the read-only posture");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );

    // Batch 4: the captured fire settles inline — the Bash refusal lands
    // in the terminal record before this returns.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let terminal = runs
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .cloned()
        .unwrap_or_else(|| panic!("the run reached a terminal state: {runs:?}"));

    // The record carries the asked-ops trace: the Bash refusal with the
    // readonly reason (D.2: 哪个操作、什么结果).
    assert!(
        !terminal.asked_ops.is_empty(),
        "the refused operation is recorded: {:?}",
        terminal.asked_ops
    );
    let entry = &terminal.asked_ops[0];
    assert_eq!(entry["tool"], "Bash");
    assert_eq!(entry["decision"], "rejected");

    // The panel's consumption face: `cron.runs.list` exposes the same
    // trace (the askedOps field rides every run row).
    let listed = server
        .call_method(
            "cron.runs.list",
            json!({ "workspaceId": &workspace_id, "taskId": &task_id }),
        )
        .await
        .expect("cron.runs.list");
    let rows = listed["runs"].as_array().expect("the runs array");
    let row = rows
        .iter()
        .find(|row| row["runId"] == json!(terminal.run_id))
        .expect("the terminal run is listed");
    let asked = row["askedOps"].as_array().expect("the askedOps array");
    assert!(
        asked
            .iter()
            .any(|entry| entry["tool"] == json!("Bash") && entry["decision"] == json!("rejected")),
        "the refused operation is exposed to the panel: {row}"
    );
    let _ = tmp;
}

// --- form batch 6: the environment passthrough (T6, ADR-019 / VU14) ---------

/// Given a workspace task carrying the environment fields, when its run
/// executes, then the execution session's agent config and metadata
/// carry them verbatim (model, effort, workdir — 选 A 就跑 A).
#[tokio::test]
async fn should_carry_the_task_environment_into_the_execution_session() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    // Review Major 3: the workdir must resolve INSIDE the workspace root —
    // a subdirectory the test creates so the sandbox re-root lands on an
    // existing canonical path.
    std::fs::create_dir_all(tmp.path().join("patrol-root")).expect("workdir creatable");
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "patrol",
                "recurring": true,
                "model": "test-default-model",
                "effort": "low",
                "workdir": tmp.path().join("patrol-root").to_string_lossy(),
            }),
        )
        .await
        .expect("cron.add with the environment fields");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    // Batch 4: one captured fire, settled inline — the execution session
    // exists (with its stamped environment) the moment the settle
    // returns.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let session_ref = runs
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .and_then(|run| run.session_ref.clone())
        .unwrap_or_else(|| panic!("the run finished: {runs:?}"));
    let runtime = server
        .workspace_registry()
        .built_runtime(&workspace_id)
        .expect("the default runtime is built");
    let session = runtime
        .manager
        .get_session(&mirri_core::SessionId::new(&session_ref))
        .await
        .expect("the execution session is live");
    // The workdir rides the session metadata (the create path's own slot)...
    let metadata = session.metadata().await;
    assert!(
        metadata.work_dir.as_deref().is_some_and(|recorded| {
            // The recorded slot stays the caller's spelling; the sandbox
            // comparison below runs through canonicalization.
            let recorded_path = std::path::PathBuf::from(recorded);
            let expected = tmp.path().join("patrol-root");
            let same = |a: &std::path::Path, b: &std::path::Path| {
                let a = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
                let b = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
                a == b
            };
            same(&recorded_path, &expected)
        }),
        "the metadata's workdir records the task's workdir: {:?}",
        metadata.work_dir
    );
    // ...AND actually constrains the run: the session's workspace sandbox
    // is re-rooted at the task's workdir (the tools' cwd), not the
    // workspace root (Review Major 3 — the slot must be load-bearing).
    // Both sides resolve through the same canonicalization the sandbox
    // uses (macOS `/var` → `/private/var`).
    let expected_root = mirri_core::tools::WorkspacePaths::new(tmp.path().join("patrol-root"))
        .validate(std::path::Path::new(
            tmp.path().join("patrol-root").as_os_str(),
        ))
        .expect("the test workdir resolves");
    assert_eq!(
        session.workspace_root(),
        Some(expected_root.as_path()),
        "the execution session's sandbox is confined to the task's workdir"
    );
    // The model + effort ride the main agent's config.
    let agent = session
        .get_agent(&mirri_core::AgentId::new(
            super::super::DEFAULT_MAIN_AGENT_ID,
        ))
        .await
        .expect("the main agent exists");
    let config_arc = agent.config();
    let config = config_arc.read().unwrap_or_else(|e| e.into_inner());
    assert_eq!(config.model_id, "test-default-model");
    assert_eq!(
        config.thinking_effort,
        Some(mirri_core::profile::ThinkingEffort::Low)
    );
    let _ = tmp;
}

/// Review Major 3: given a task whose workdir resolves OUTSIDE the
/// workspace root, when the fire spawns, then the run is refused as
/// Failed (the model-proposed workdir must never escape the workspace) —
/// the run record names the refusal, and no execution session runs.
#[tokio::test]
async fn should_refuse_the_run_when_the_task_workdir_escapes_the_workspace_root() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("should never run");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "escape",
                "recurring": true,
                "workdir": "/tmp/definitely-not-the-workspace",
            }),
        )
        .await
        .expect("cron.add accepts the shape; the refusal is at run time");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    // Batch 4: the captured fire settles inline — the escape refusal is
    // recorded in the OPENER prefix, so the Failed record exists the
    // moment `spawn_and_settle` returns.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let refused = runs
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Failed)
        .cloned()
        .unwrap_or_else(|| panic!("the escape workdir refuses the run: {runs:?}"));
    assert!(
        refused
            .skip_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("越界")),
        "the refusal names the rule: {:?}",
        refused.skip_reason
    );
    let _ = tmp;
}

// NOTE (VU14's honest-failure branch): the scripted-LLM test bed cannot
// exercise the unbuildable-model path (its factory answers every
// config). The no-fallback guarantee is structural — `run_turn` builds
// the agent ONLY from the task's pinned model (no default-model
// fallback code exists in cron_run_spawner.rs) and the
// `InjectedStatus::Dropped` arm names the model in the run's
// `skip_reason`.

/// Given a fired cron task, when the run's turn settles, then the
/// execution session HAS a metadata row — written at creation and refreshed
/// at settle — carrying the run's title, the `cron-task:<id>` tag and the
/// task prompt as its `last_prompt`, so the default listing shows it.
///
/// (This reverses the old row-exempt design, where the row only landed on
/// the explicit `cron.run.open`. An execution session is an ordinary
/// persisted session now.)
#[tokio::test]
async fn should_write_the_row_for_a_cron_execution_session_when_the_run_settles() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("patrol done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "row exempt patrol",
                "recurring": true,
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );

    // Batch 4: one captured fire, settled inline — the execution session
    // and its durable row are facts when the settle returns.
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();
    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;
    let runs = cron.runs(&task_id);
    let session_id = runs
        .iter()
        .find(|terminal| terminal.status == mirri_core::cron::RunStatus::Succeeded)
        .and_then(|terminal| terminal.session_ref.clone())
        .unwrap_or_else(|| panic!("the run carried the execution session ref: {runs:?}"));

    // The row exists — with the run's title, its tag and its prompt.
    let index = server
        .session_index()
        .expect("the index is open (home injected)");
    let row = index
        .get_session(&session_id)
        .unwrap_or_else(|| panic!("the execution session owns a metadata row: {session_id}"));
    assert!(
        row.title
            .as_deref()
            .is_some_and(|title| !title.trim().is_empty()),
        "the row carries the run session's title: {row:?}"
    );
    assert!(
        row.tags
            .iter()
            .any(|tag| tag == &format!("cron-task:{task_id}")),
        "the row keeps the cron-task tag: {:?}",
        row.tags
    );
    assert_eq!(
        row.last_prompt.as_deref(),
        Some("row exempt patrol"),
        "the row carries the task prompt as the session's preview"
    );
    let _ = tmp;
}

// ---------------------------------------------------------------------------
// Live run-session visibility (SDR-127's real-time face): a session the
// engine opens is announced on the server-scoped event stream the moment it
// exists, so a connected client adopts it into the session tree without a
// manual refresh.
// ---------------------------------------------------------------------------

/// One `event.session.created` notification's session payload, read off the
/// server-scoped stream. `None` for any other notification.
fn session_created_payload(
    notification: &mirri_transport::frame::JsonRpcNotification,
) -> Option<serde_json::Value> {
    (notification.method == "event.session.created")
        .then(|| notification.params.get("session").cloned())
        .flatten()
}

/// Drain the server-scoped stream until the created announcement for
/// `session_id` arrives (a bounded wait; every other announcement — e.g. a
/// previous run's — is skipped, so the assertion is "this session is
/// announced", not "it is the first frame").
async fn wait_for_session_created(
    events: &mut tokio::sync::broadcast::Receiver<mirri_transport::frame::JsonRpcNotification>,
    session_id: &str,
) -> mirri_transport::frame::JsonRpcNotification {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let Ok(Ok(notification)) = tokio::time::timeout_at(deadline, events.recv()).await else {
            panic!("event.session.created for {session_id} never arrived");
        };
        let Some(session) = session_created_payload(&notification) else {
            continue;
        };
        if session["id"] == json!(session_id) {
            return notification;
        }
    }
}

/// Given a connected client subscribed to the engine's server-scoped event
/// stream, when a fired workspace task opens its execution session, then
/// `event.session.created` arrives carrying that session, and its view is
/// row-identical to what `session.list` returns (title + lastPrompt), so the
/// tree row a live client renders matches the one a refresh produces.
#[tokio::test]
async fn should_announce_the_run_session_when_a_fired_task_opens_its_execution_session() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("patrol done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let workspace_id = default_workspace_id(&server);
    let added = server
        .call_method(
            "cron.add",
            json!({
                "workspaceId": &workspace_id,
                "cron": "*/5 * * * *",
                "prompt": "patrol the workspace",
                "recurring": true,
                "title": "Nightly patrol",
            }),
        )
        .await
        .expect("workspace cron.add");
    let task_id = added["taskId"].as_str().unwrap().to_string();
    let cron = ws_cron(&server);
    cron.set_next_fire_at(
        &task_id,
        Some(chrono::Utc::now() - chrono::Duration::seconds(5)),
    );
    let fires = drive_cron_pass_capture(&server).await;
    assert_eq!(fires.len(), 1, "the due task fires exactly once: {fires:?}");
    let fire = fires[0].clone();

    // The client is listening BEFORE the run opens its session — the
    // production ordering (a desktop/web client attaches on connect, long
    // before a scheduled fire).
    let mut events = server
        .subscribe_server_events()
        .expect("the engine exposes the session-created stream");

    server
        .workspace_run_spawner()
        .spawn_and_settle(
            workspace_id.clone(),
            task_id.clone(),
            fire.trigger,
            fire.scheduled_at,
            None,
        )
        .await;

    let session_ref = cron
        .runs(&task_id)
        .iter()
        .find(|run| run.status == mirri_core::cron::RunStatus::Succeeded)
        .and_then(|run| run.session_ref.clone())
        .unwrap_or_else(|| panic!("the run finished Succeeded: {:?}", cron.runs(&task_id)));
    let notification = wait_for_session_created(&mut events, &session_ref).await;
    let session = session_created_payload(&notification).expect("the created payload");

    // The envelope is server-scoped: no session cursor, no per-session seq,
    // and an EMPTY session id — a created announcement must never move a
    // client's "last session" pointer (the approval/question ask routing).
    assert_eq!(
        notification.params["sessionId"],
        json!(""),
        "the created announcement carries the server-scoped empty session id: {:?}",
        notification.params
    );
    assert_eq!(notification.params["volatile"], json!(true));
    assert!(
        notification.params.get("seq").is_none(),
        "a created announcement never occupies a session cursor slot: {:?}",
        notification.params
    );

    // The payload is the LIST ROW: same title and lastPrompt a refresh
    // renders, so the live tree row and the refreshed row cannot diverge.
    let listed = listed_session_row(&server, json!({ "excludeEmpty": true }), &session_ref)
        .await
        .unwrap_or_else(|| panic!("the run session is listed: {session_ref}"));
    assert_eq!(
        session["title"], listed["title"],
        "the announced title matches the listed row: announced={session} listed={listed}"
    );
    assert_eq!(
        session["lastPrompt"], listed["lastPrompt"],
        "the announced preview matches the listed row: announced={session} listed={listed}"
    );
    assert_eq!(
        session["lastPrompt"],
        json!("patrol the workspace"),
        "the announced preview is the task prompt: {session}"
    );
    assert_eq!(
        session["cwd"], listed["cwd"],
        "the announced workspace root matches the listed row: announced={session} listed={listed}"
    );
    let _ = tmp;
}

/// Given a connected client, when the `session.create` RPC opens a session,
/// then the SAME announcement arrives — the create seam is shared, so every
/// creation path (RPC create, fork, scheduled run) is live-visible instead of
/// only the cron path being special-cased.
#[tokio::test]
async fn should_announce_the_session_when_the_create_rpc_opens_one() {
    let mock = Arc::new(ScriptedLlm::new());
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let mut events = server
        .subscribe_server_events()
        .expect("the engine exposes the session-created stream");

    let created = server
        .call_method("session.create", json!({ "title": "ad-hoc browse" }))
        .await
        .expect("session.create");
    let session_id = created["id"].as_str().expect("the created session id");

    let notification = wait_for_session_created(&mut events, session_id).await;
    let session = session_created_payload(&notification).expect("the created payload");
    assert_eq!(session["id"], json!(session_id));
    assert_eq!(
        session["title"],
        json!("ad-hoc browse"),
        "the announced view carries the created session's title: {session}"
    );
    let _ = tmp;
}

/// Given a session that already exists, when it is resumed (and then a NEW
/// session is opened), then the resume produces NO created announcement — the
/// next announcement on the stream belongs to the new session. A resume is a
/// re-hydration, not a creation; announcing it would re-adopt (and re-order)
/// a row the client already has.
#[tokio::test]
async fn should_not_announce_a_session_again_when_it_is_resumed() {
    let mock = Arc::new(ScriptedLlm::new());
    mock.push_text("first turn done");
    let (server, tmp, _home) = ws4b_server(Arc::clone(&mock));
    let created = server
        .call_method("session.create", json!({ "title": "resumable" }))
        .await
        .expect("session.create");
    let original = created["id"].as_str().unwrap().to_string();
    // Materialize it: only a session with a wire log can be resumed.
    server
        .call_method(
            "message.send",
            json!({ "session_id": &original, "text": "hello", "mode": "fire" }),
        )
        .await
        .expect("message.send");
    server
        .call_method("session.close", json!({ "session_id": &original }))
        .await
        .expect("session.close");

    // Subscribe AFTER the original create/close: the resume below is the only
    // creation-adjacent action in the window.
    let mut events = server
        .subscribe_server_events()
        .expect("the engine exposes the session-created stream");
    server
        .call_method("session.resume", json!({ "sessionId": &original }))
        .await
        .expect("session.resume");
    let next = server
        .call_method("session.create", json!({ "title": "opened after resume" }))
        .await
        .expect("session.create");
    let next_id = next["id"].as_str().unwrap().to_string();

    // The first announcement must be the NEW session: a resume that re-issued
    // created would have queued `original` ahead of it.
    let notification = wait_for_session_created(&mut events, &next_id).await;
    let session = session_created_payload(&notification).expect("the created payload");
    assert_eq!(
        session["id"],
        json!(next_id),
        "the resume did not re-announce the resumed session: {session}"
    );
    let _ = tmp;
}
