// layer: T2
//! Batch-1 contract tests for the turn-cancellation-and-halt domain's
//! "silence" and "confession" guarantees
//! (`docs/specs/turn-cancellation-and-halt-requirements.md` C.3 / D.4 /
//! B.1 / B.2 / B.4 / D-M3).
//!
//! Two contracts are pinned here:
//!
//! 1. **Zero-call after stop** (C.3 / D.4): once the user stops a session,
//!    no system trigger source (task-completion notification, session cron
//!    injection, goal continuation) may start a new turn or issue a model
//!    call.
//! 2. **Wording red line** (B.2 / B.4 / D-M3): the synthetic tool result an
//!    interrupted external call leaves behind states the outcome is
//!    UNKNOWN, suggests verification, never says "failed", and carries the
//!    user-stop origin marker.
//!
//! The two contracts have different batch owners:
//!
//! - The **wording red line** turned GREEN with batch 3 (the confession
//!   factory + settle gate landed). Its test is expected to stay green.
//! - The **zero-call** tests were batch 4's (halt state) and turned GREEN
//!   with it: the halt is persisted session metadata, the stop sets it, the
//!   user entries revive it, and the dual gate (driver-side detentions +
//!   the `run_turn` hard gate) keeps every system trigger silent while it
//!   is set. They were RED BY DESIGN before that landed; a red here now is
//!   a real regression, not a pending batch.
//!
//! Timing discipline: every negative assertion below is a 5s observation
//! window over a driven pass at the settle anchor (see the bed's doc) — the
//! window must be long enough that a trigger firing late still lands inside
//! it, and the bed must be driven so no real tick can hide a firing. A red
//! caused by a trigger landing just past the window is the bed's timing bug:
//! fix the bed, do not relax the assertion.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::hc_hang_settlement_tests::{HC_SETTLE_DEADLINE_ANCHOR, HangingTool, next_event};
use super::*;

/// This test file's external-hang fixture — the `mcp__<server>__<tool>`
/// spelling marks it a network-class (external-server) tool (B.2's
/// "network call abandoned" row: MUST verify). A distinct name from Task
/// 1's fixtures keeps each test's tool-call identity its own.
const EXTERNAL_HUNG_TOOL: &str = "mcp__halt-contract__HangingSearch";

/// The hung call's id — the id the settlement must confess to.
const EXTERNAL_HUNG_CALL_ID: &str = "call_halt_contract_hang";

fn external_hung_args() -> serde_json::Value {
    json!({ "query": "halt-contract-hang" })
}

// --- Fixtures ---------------------------------------------------------------

/// A test bed with the task-sweep and cron drivers on a fast tick, so a
/// real tick that slipped past a driven pass cannot hide a trigger firing.
///
/// The real loop ticks (task sweep / cron / stall / backstop) are all set
/// to the settle anchor, so a DRIVEN pass is the only way a trigger can
/// fire inside the observation window — a real tick slipping in would have
/// to land exactly at the 5s boundary after the pass, which the drain would
/// already have closed. (If a background tick ever did fire inside the
/// window, that would be this test's own timing bug, not a contract red —
/// fix the bed, do not touch the assertions.)
///
/// The contract test and its positive controls each get their own bed
/// (their own server, sessions and scripted model), and the contract's
/// observation window deliberately EQUALS the controls' wait
/// (`ZERO_CALL_OBSERVATION_WINDOW` is `CONTROL_TURN_WAIT`): a fixture proven
/// to fire within the window in the control path is thereby given the same
/// window to be observed — or not — in the contract path. The two paths
/// share their timing assumptions on purpose, so changing one timing knob
/// affects both; never widen one without the other.
fn hc_halt_server(llm: Arc<ScriptedLlm>) -> (EmbeddedServer, tempfile::TempDir) {
    // The stock test bed runs without an injected home, so it carries NO
    // session index: a persisted-only row would then be a bare disk scan with
    // nothing to overlay. Pin the home at the workspace root so the SQLite
    // index exists (`home/session-index.db`) and the listing exercises its
    // real merged path — the restart carrier these tests read.
    let tmp = tempfile::tempdir().expect("tempdir must be creatable");
    let workspace = Arc::new(WorkspaceScope::new(
        WorkspaceId::new("test-ws"),
        tmp.path().to_path_buf(),
        WorkspaceScopeConfig::default(),
    ));
    let manager = Arc::new(test_manager_with_sqlite_store(workspace, tmp.path()));
    let server = EmbeddedServer::with_providers(
        manager,
        Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&llm)))),
        None,
        None,
        None,
        test_server_config(),
        None,
    );
    let server = server
        .with_home_dir(Some(tmp.path().to_path_buf()))
        .with_turn_stall_timeout(HC_SETTLE_DEADLINE_ANCHOR)
        .with_turn_backstop_timeout(HC_SETTLE_DEADLINE_ANCHOR)
        .with_task_sweep_tick(HC_SETTLE_DEADLINE_ANCHOR)
        .with_cron_tick(HC_SETTLE_DEADLINE_ANCHOR);
    (server, tmp)
}

/// Create a session (approval-free: fixture tools must execute, not park
/// on the manual approval gate).
pub(super) async fn create_session(server: &EmbeddedServer) -> String {
    let created = server
        .call_method("session.create", json!({}))
        .await
        .expect("session.create must succeed");
    let session_id = created["id"]
        .as_str()
        .expect("session.create returns a string id")
        .to_string();
    server
        .call_method(
            "setPermission",
            json!({ "sessionId": &session_id, "mode": "yolo" }),
        )
        .await
        .expect("setPermission is accepted");
    session_id
}

/// Stop the in-flight turn and wait for its settle bracket
/// (`event.turn.ended` with reason `cancelled`) within the settle anchor.
///
/// A local re-derivation of Task 1's helper (that one is module-private):
/// the wording test needs nothing more than "the turn is over, now read
/// what it left behind". The caller must already have observed the hung
/// call's dispatch (see `fire_hanging_turn`).
async fn stop_and_settle(
    server: &EmbeddedServer,
    session_id: &str,
    turn_id: &str,
    events: &mut tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
) {
    server
        .call_method(
            "message.abort",
            json!({ "sessionId": session_id, "turnId": turn_id }),
        )
        .await
        .expect("message.abort is accepted");
    let ended = next_event(events, "event.turn.ended", HC_SETTLE_DEADLINE_ANCHOR)
        .await
        .expect("event.turn.ended arrives within the settle deadline");
    assert_eq!(ended["reason"], "cancelled", "params: {ended:?}");
    assert_eq!(ended["turnId"], turn_id, "params: {ended:?}");
}

/// Register `tools` on the session's main agent — the same
/// `ToolManager::register_mcp_tool` surface a connected MCP server drives.
async fn register_tools_on_main(
    server: &EmbeddedServer,
    session_id: &str,
    tools: Vec<Arc<dyn mirri_core::tool::Tool>>,
) {
    let session = server
        .session_manager()
        .get_session(&SessionId::new(session_id))
        .await
        .expect("session stays live");
    let agent = session
        .get_agent(&AgentId::new("main"))
        .await
        .expect("main agent live");
    let manager = agent.tool_manager();
    let mut write_guard = manager.write();
    for tool in tools {
        let name = tool.name().to_string();
        write_guard.register_mcp_tool("halt-contract".to_string(), tool);
        write_guard.load_mcp_tool(&name);
    }
}

/// Fire a `tool_calls`-scripted turn and wait until the hung call has been
/// dispatched (`event.tool.call.started` observed) — the stop precondition:
/// only a DISPATCHED call is "in flight" (`prepare_tool_call`'s cancel
/// check turns an undispatched call into a plain synthetic cancellation).
async fn fire_hanging_turn(
    server: &EmbeddedServer,
    session_id: &str,
    hung_tool_call_id: &str,
) -> String {
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let fired = server
        .call_method(
            "prompt",
            json!({
                "sessionId": session_id,
                "input": [{ "type": "text", "text": "call the tool" }],
                "mode": "fire",
            }),
        )
        .await
        .expect("the fire-mode prompt is accepted");
    let turn_id = fired["turn_id"]
        .as_str()
        .expect("prompt returns the turn id")
        .to_string();
    let started = next_event(
        &mut events,
        "event.tool.call.started",
        HC_SETTLE_DEADLINE_ANCHOR,
    )
    .await
    .unwrap_or_else(|| {
        panic!(
            "the hung call {hung_tool_call_id} was not dispatched within \
             {HC_SETTLE_DEADLINE_ANCHOR:?}"
        )
    });
    assert_eq!(
        started["toolCallId"], hung_tool_call_id,
        "the dispatched call is the hung one: {started:?}"
    );
    turn_id
}

/// Register a background task that has already completed with output —
/// the canonical due task-completion notification (the b2 fixture).
fn completed_background_task(session: &mirri_core::SessionScope, session_id: &str) -> String {
    let tasks = session.tasks();
    let task_id = tasks
        .register_background(
            TaskKind::Process {
                command: Some("echo hi".into()),
                dispatcher: None,
            },
            "echo hi".into(),
            session_id.to_string(),
            None,
        )
        .expect("background registration");
    tasks.append_output(&task_id, "hi\n");
    tasks.complete(&task_id, 0);
    task_id
}

/// Arm a session-scoped cron task whose fire is already overdue, so the
/// next session cron pass injects it (the b2 `seed_overdue_one_shot`
/// fixture).
async fn seed_overdue_session_cron(
    server: &EmbeddedServer,
    session_id: &str,
    task_id: &str,
    prompt: &str,
) {
    let session = server
        .session_manager()
        .get_session(&SessionId::new(session_id))
        .await
        .expect("session is live");
    session.cron().restore_tasks([mirri_core::cron::CronTask {
        session_id: session_id.to_string(),
        recurring: false,
        created_at: chrono::Utc::now() - chrono::Duration::minutes(10),
        scope: mirri_core::cron::TaskScope::Session,
        ..mirri_core::cron::cron_task_base(task_id, "* * * * *", prompt)
    }]);
    session.cron().set_next_fire_at(
        task_id,
        Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
    );
}

/// Drive the goal-continuation entry point once — the engine's
/// `handleTurnEnded` gate (`goal_driver::maybe_launch_goal_chain`, the same
/// function every settle site calls: fire/steer prompts, notification
/// turns, cron turns). On an idle session with an Active goal and no
/// pending background task this is exactly the "goal continuation is due"
/// moment: the chain task spawns, try-locks the free flow, and injects
/// one continuation turn.
async fn trigger_goal_continuation(server: &EmbeddedServer, session_id: &str) {
    let session = server
        .session_manager()
        .get_session(&SessionId::new(session_id))
        .await
        .expect("session is live");
    let resources = server.goal_chain_resources();
    super::goal_driver::maybe_launch_goal_chain(
        &server.registry,
        &server.goal_chain_states,
        &server.turn_flows,
        &session,
        super::DEFAULT_MAIN_AGENT_ID,
        &resources,
    )
    .await;
}

/// Every replayed tool-result message for `call_id`, as (text, is_error,
/// note) — read the same way a resume reads the history (`read_wire_ops_opt`
/// + the reducer fold).
fn tool_result_entries(ops: &[WireOp], call_id: &str) -> Vec<(String, bool, Option<String>)> {
    let memory = replay_ops_into_memory(ops);
    memory
        .history()
        .iter()
        .filter(|message| message.message.tool_call_id.as_deref() == Some(call_id))
        .map(|message| {
            let text = message
                .message
                .content
                .iter()
                .filter_map(|part| match part {
                    mirri_core::message::ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>();
            (text, message.is_error, message.note.clone())
        })
        .collect()
}

/// Replay `ops` through the reducer and rebuild the context memory — the
/// same fold a session resume runs.
fn replay_ops_into_memory(ops: &[WireOp]) -> mirri_core::ContextMemory {
    let mut state = mirri_proto::AgentState::default();
    for op in ops {
        let _ = mirri_proto::apply_with_limits(&mut state, op, None);
    }
    mirri_core::session::reconstruct_context_memory(&state)
}

/// Drain `events` for `window` and return the `event.turn.started` frames
/// seen. Used only for "arming must be inert" witnesses, where a turn WOULD
/// already have had to emit `started` synchronously by now — a turn that
/// appears slightly late is still caught by the final bounded drain below,
/// so the stream never gets lost (the final drain keeps the same receiver).
async fn drain_started_frames(
    events: &mut tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
    window: Duration,
) -> Vec<serde_json::Value> {
    let deadline = tokio::time::Instant::now() + window;
    let mut started = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let notification = match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Some(notification)) => notification,
            Ok(None) | Err(_) => break,
        };
        if notification.method == "event.turn.started" {
            started.push(notification.params);
        }
    }
    started
}

/// The zero-call assertion's observation window: the final bounded drain
/// must be long enough for a real trigger turn to announce itself. Every
/// today-observable trigger turn publishes `TurnStarted` synchronously
/// inside the driving call (before its first model call), so the settle
/// anchor is a generous ceiling on "a turn that was going to start has
/// started" — a late turn is caught, never slept past.
///
/// The 5s ceiling is INTENTIONAL, not a loose guess. If a future change
/// makes turn starts asynchronous (a driver that enqueues now and opens the
/// turn later), RAISE this window — and flag it to the batch-4 implementer
/// so the halt gate is judged against the longer observation — rather than
/// removing or weakening the assertion. A green obtained by dropping the
/// observation is not a contract satisfied.
const ZERO_CALL_OBSERVATION_WINDOW: Duration = HC_SETTLE_DEADLINE_ANCHOR;

// --- Test 5: zero call after stop (C.3 / D.4) ------------------------------

/// The system trigger sources the zero-call contract (C.3 / D.4) must
/// cover, each already armed on the session and due.
#[derive(Clone, Copy, Debug)]
enum TriggerSource {
    TaskNotification,
    SessionCron,
    GoalContinuation,
}

impl TriggerSource {
    /// Fire the source once — the engine's own driver entry point for it.
    async fn fire(self, server: &EmbeddedServer, session_id: &str) {
        match self {
            Self::TaskNotification => drive_notification_ticks(server, session_id, 2).await,
            Self::SessionCron => drive_session_cron_pass(server, session_id).await,
            Self::GoalContinuation => trigger_goal_continuation(server, session_id).await,
        }
    }
}

/// How long to wait for a POSITIVE control's turn to start. The trigger
/// drivers are synchronous up to their injected turn's start (`TurnStarted`
/// publishes inline), so a correct control starts well inside this; the
/// wait exists to make a control's failure a clean red instead of a hang.
const CONTROL_TURN_WAIT: Duration = HC_SETTLE_DEADLINE_ANCHOR;

/// Run one source against a FRESH idle session with nothing stopped and
/// assert it BOTH starts a turn and issues a model call — the positive
/// control.
///
/// This is what keeps the zero-call assertion honest: a source whose
/// fixture never actually fires would satisfy the post-stop negative
/// vacuously. A red in the contract test can therefore only mean the halt
/// is missing, never that the fixture is dead.
async fn control_source_fires(
    server: &EmbeddedServer,
    llm: &ScriptedLlm,
    session_id: &str,
    source: TriggerSource,
) {
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let calls_before = llm.chat_call_count();
    source.fire(server, session_id).await;
    let started = drain_started_frames(&mut events, CONTROL_TURN_WAIT).await;
    assert!(
        !started.is_empty(),
        "control: the {source:?} fixture must start a turn on an un-stopped \
         idle session — a fixture that never fires would make the post-stop \
         zero-call assertion vacuous"
    );
    assert!(
        llm.chat_call_count() > calls_before,
        "control: the {source:?} fixture's turn must reach the model on an \
         un-stopped idle session"
    );
}

/// Given a session the user has stopped (no turn running — the idle-stop
/// of A.6) with every system trigger source armed and due, when each
/// trigger fires in sequence (task-completion notification, session cron
/// injection, goal continuation), then zero new turns start and zero model
/// calls are issued.
///
/// Today's engine: an idle-session `message.abort` is a no-op and no halt
/// state exists, so each armed trigger starts its own turn — red on BOTH
/// legs until batch 4's halt gate lands.
#[tokio::test]
async fn should_issue_no_turn_and_no_model_call_when_triggers_arrive_after_stop() {
    // -- Part 1: positive controls --------------------------------------
    //
    // Each source is proven to fire on a healthy session first, so the
    // post-stop negative below is a real observation, not a torn fixture.
    let control_llm = Arc::new(ScriptedLlm::new());
    let (control_server, _control_tmp) = hc_halt_server(Arc::clone(&control_llm));

    let notification_session = create_session(&control_server).await;
    let session = control_server
        .session_manager()
        .get_session(&SessionId::new(&notification_session))
        .await
        .expect("session is live");
    completed_background_task(&session, &notification_session);
    drop(session);
    control_source_fires(
        &control_server,
        &control_llm,
        &notification_session,
        TriggerSource::TaskNotification,
    )
    .await;

    let cron_session = create_session(&control_server).await;
    seed_overdue_session_cron(&control_server, &cron_session, "halt-cron", "cron say hi").await;
    control_source_fires(
        &control_server,
        &control_llm,
        &cron_session,
        TriggerSource::SessionCron,
    )
    .await;

    let goal_session = create_session(&control_server).await;
    let session = control_server
        .session_manager()
        .get_session(&SessionId::new(&goal_session))
        .await
        .expect("session is live");
    session
        .goal()
        .create("keep going".to_string(), None)
        .unwrap();
    drop(session);
    control_source_fires(
        &control_server,
        &control_llm,
        &goal_session,
        TriggerSource::GoalContinuation,
    )
    .await;

    // -- Part 2: the contract -------------------------------------------
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;

    // Given every trigger source armed and due on the session:
    // (a) a completed detached background task — due on the next
    //     notification pass;
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session is live");
    completed_background_task(&session, &session_id);
    drop(session);
    // (b) a session-scoped cron task whose fire is already overdue — due on
    //     the next session cron pass;
    seed_overdue_session_cron(&server, &session_id, "halt-cron", "cron say hi").await;
    // NOTE (deviation from the plan's single-shot order, see task-2-report):
    // (c) the goal is NOT armed here. Today's abort parks an Active goal
    //     ("Paused after interruption") and a paused goal freezes BOTH the
    //     notification loop and the continuation gate — arming the goal
    //     before the stop would let that pre-existing brake green the
    //     notification and cron legs for the wrong reason. The goal is
    //     armed AFTER the stop instead, so each leg exercises the halt.

    // When the user stops the (idle) session — the A.6 shape: an abort
    // with the session id and no turn id.
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    // Watched from a subscription opened AFTER the stop, so no pre-stop
    // frame can be mistaken for a post-stop turn.
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let calls_before_stop = llm.chat_call_count();
    assert_eq!(
        calls_before_stop, 0,
        "arming the fixtures issued a model call before the stop"
    );

    // Then the first two sources each fire IN SEQUENCE, and each produces
    // zero turns and zero model calls. Both facts are collected per source
    // and asserted together, so a red names EVERY post-stop defect instead
    // of stopping at the first one (a started turn usually also issued a
    // model call; the assertion should say both).
    let mut defects: Vec<String> = Vec::new();
    for source in [TriggerSource::TaskNotification, TriggerSource::SessionCron] {
        source.fire(&server, &session_id).await;
        let started = drain_started_frames(&mut events, ZERO_CALL_OBSERVATION_WINDOW).await;
        if !started.is_empty() {
            defects.push(format!(
                "{source:?} started {} turn(s) after the stop: {started:?}",
                started.len()
            ));
        }
        let calls = llm.chat_call_count();
        if calls != calls_before_stop {
            defects.push(format!(
                "{source:?} issued {} model call(s) after the stop (before: \
                 {calls_before_stop}, after: {calls})",
                calls - calls_before_stop
            ));
        }
    }
    assert!(
        defects.is_empty(),
        "the user stopped the session, so no system trigger source may start \
         a turn or issue a model call (C.3/D.4): {defects:#?}"
    );

    // The goal continuation is covered by the SEPARATE test
    // `should_issue_no_goal_continuation_turn_when_the_goal_is_armed_after_a_stop`
    // (this file, right below): today the goal gate parks an ACTIVE goal as
    // a side effect of the continuation turn, so a goal armed mid-sequence
    // would be frozen by the very turn this test is counting — not by the
    // halt. That test arms the goal only after the stop and asserts the
    // same zero-turn/zero-call contract for that one source.
}

/// Given a session the user has stopped and an Active goal armed strictly
/// AFTER the stop, when the goal-continuation gate is consulted, then no
/// continuation turn starts and no model call is issued.
///
/// Split out of the multi-source test
/// (`should_issue_no_turn_and_no_model_call_when_triggers_arrive_after_stop`)
/// because the goal source's own settlement parks the goal once a
/// continuation turn runs: arming it mid-sequence would let the test's
/// FIRST observed defect disable its third source, and a green could come
/// from the goal lifecycle rather than from the halt.
#[tokio::test]
async fn should_issue_no_goal_continuation_turn_when_the_goal_is_armed_after_a_stop() {
    // Given a stopped idle session (A.6 shape)
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    let mut events = server.subscribe_events().await.expect("subscribe events");

    // And an Active goal armed after the stop (no pending background task,
    // so nothing but the halt may hold the continuation gate back)
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session is live");
    session
        .goal()
        .create("keep going".to_string(), None)
        .unwrap();
    assert_eq!(
        session.goal().get().unwrap().status,
        mirri_core::GoalStatus::Active,
        "the goal must be Active when the gate is consulted"
    );
    drop(session);
    let calls_before = llm.chat_call_count();

    // When the continuation gate fires
    TriggerSource::GoalContinuation
        .fire(&server, &session_id)
        .await;

    // Then no continuation turn starts and no model call is issued (both
    // facts reported together, as in the multi-source test)
    let started = drain_started_frames(&mut events, ZERO_CALL_OBSERVATION_WINDOW).await;
    let calls = llm.chat_call_count();
    assert!(
        started.is_empty() && calls == calls_before,
        "the user stopped the session, so a due goal continuation may not \
         start a turn or issue a model call (C.3/D.4): \
         started={} turn(s) {started:?}, model calls before={calls_before} \
         after={calls}",
        started.len()
    );
}

// --- Halt set / revive (turn-cancellation-and-halt §2 step ③ / §5) ---------

/// The metadata row backing `session_id`, read through the manager's
/// metadata store port — the persisted carrier a restart seeds the live
/// halt flag from (Task 1). Returns `None` for a session that never
/// materialized (no row was written).
async fn halt_row(server: &EmbeddedServer, session_id: &str) -> Option<bool> {
    let (owner_manager, _) = server
        .resolve_session_owner(session_id)
        .expect("the session's owning manager resolves");
    owner_manager
        .metadata_store()
        .get(&SessionId::new(session_id))
        .await
        .map(|record| record.halted)
}

/// Whether `events` carries an `event.session.meta.updated` frame whose
/// patch names `halted: <halted>`, seen within `window` — draining every
/// frame up to it so the assertion can also PROVE a frame is absent (the
/// drain runs the full window when it never shows up).
async fn saw_halt_patch(
    events: &mut tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
    halted: bool,
    window: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let notification = match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Some(notification)) => notification,
            Ok(None) | Err(_) => return false,
        };
        if notification.method == "event.session.meta.updated"
            && notification
                .params
                .get("patch")
                .and_then(|patch| patch.get("halted"))
                == Some(&serde_json::Value::Bool(halted))
        {
            return true;
        }
    }
}

/// How long to wait for a metadata patch event to (not) show up. Every
/// publishing path here is synchronous up to its publish, so a present
/// frame arrives immediately; the window only bounds the absence check.
const HALT_EVENT_WINDOW: Duration = Duration::from_millis(500);

/// Given an idle session the user has never stopped, when `message.abort`
/// arrives naming only the session, then the session is HALTED: the live
/// scope says so AND a second server built over the same session-index
/// database restores the row as halted (the restart carrier), while the
/// abort still acks. A `message.send` afterwards revives it (row and
/// scope both clear) — and a repeated abort on the halted session writes
/// and announces nothing new (idempotency).
#[tokio::test]
async fn should_halt_an_idle_session_on_abort_and_survive_a_restart() {
    // Given an idle session with a materialized metadata row
    let llm = Arc::new(ScriptedLlm::new());
    let (server, server_tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    converse_once(&server, &session_id).await;
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(false),
        "a freshly conversed session's row starts un-halted"
    );

    // When the user stops it (the A.6 shape: session id, no turn id)
    let mut events = server.subscribe_events().await.expect("subscribe events");
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("an idle abort still acks");
    assert!(
        saw_halt_patch(&mut events, true, HALT_EVENT_WINDOW).await,
        "the stop announces the halt on the metadata patch channel"
    );

    // Then the live scope is halted
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(session.is_halted(), "an idle stop halts the live session");
    drop(session);

    // And the row carries it — observed through a SECOND server over the
    // same session-index database (the restart read face)
    let restarted = EmbeddedServer::with_providers(
        Arc::new(test_manager_with_sqlite_store(
            Arc::new(WorkspaceScope::new(
                WorkspaceId::new("test-ws"),
                server_tmp.path().to_path_buf(),
                WorkspaceScopeConfig::default(),
            )),
            server_tmp.path(),
        )),
        Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&llm)))),
        None,
        None,
        None,
        test_server_config(),
        None,
    );
    assert_eq!(
        halt_row(&restarted, &session_id).await,
        Some(true),
        "the halt survives a restart through the metadata row"
    );
    assert!(
        restarted
            .session_manager()
            .get_session(&SessionId::new(&session_id))
            .await
            .is_none(),
        "the second server shares the store, not the live session"
    );

    // And a repeated abort on the already-halted session is silent: no
    // second patch event (idempotence — the stop was already recorded)
    let mut repeat_events = server.subscribe_events().await.expect("subscribe events");
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("a repeated abort still acks");
    assert!(
        !saw_halt_patch(&mut repeat_events, true, HALT_EVENT_WINDOW).await,
        "a repeated stop neither re-writes nor re-announces the halt"
    );

    // When the user sends a message
    server
        .call_method(
            "message.send",
            json!({ "session_id": &session_id, "text": "back" }),
        )
        .await
        .expect("the send is accepted");

    // Then the session is revived — row and live scope both report it
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(false),
        "the user's message clears the persisted halt"
    );
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(
        !session.is_halted(),
        "the user's message clears the live halt flag"
    );
}

/// Given a session whose in-flight turn the user stopped — the stop halts
/// it (step ③) — when the user then sends a message, then the session is
/// revived BEFORE the turn can run: the scripted model receives the new
/// turn's call, that turn settles normally, and the row reports un-halted
/// once it settles (the settle path does not re-halt a revived session).
///
/// The halted premise is witnessed between the stop and the send: a test
/// that skipped it would pass on an engine that never halted at all.
#[tokio::test]
async fn should_revive_the_session_when_the_user_sends_a_message() {
    // Given a fire-mode turn blocked on a never-returning external tool
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    register_tools_on_main(
        &server,
        &session_id,
        vec![Arc::new(HangingTool::new(EXTERNAL_HUNG_TOOL))],
    )
    .await;
    llm.push_tool_use(vec![mirri_core::LlmToolCall {
        id: EXTERNAL_HUNG_CALL_ID.to_string(),
        name: EXTERNAL_HUNG_TOOL.to_string(),
        args: external_hung_args(),
    }]);

    // When the user stops that in-flight turn and its settle completes
    let turn_id = fire_hanging_turn(&server, &session_id, EXTERNAL_HUNG_CALL_ID).await;
    // The revival's frames are watched from HERE, before the stop: a fire
    // turn's frames can be broadcast before its send returns, so a
    // subscription opened after the send would race them.
    let mut events = server.subscribe_events().await.expect("subscribe events");
    stop_and_settle(&server, &session_id, &turn_id, &mut events).await;

    // Then the session is halted (the in-flight stop's step ③)
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(true),
        "stopping the in-flight turn halts the session"
    );

    // When the user speaks again
    llm.push_text("back on track");
    let calls_before = llm.chat_call_count();
    server
        .call_method(
            "message.send",
            json!({
                "session_id": &session_id,
                "input": [{ "type": "text", "text": "keep going" }],
                "mode": "fire",
            }),
        )
        .await
        .expect("the revived send is accepted");

    // Then the revived turn reaches the model and settles on its own
    // (read the ending directly — `drain_started_frames` would consume
    // this turn's `turn.started`, and the ending must come from the SAME
    // subscription)
    let ended = match next_event(&mut events, "event.turn.ended", HC_SETTLE_DEADLINE_ANCHOR).await {
        Some(ended) => ended,
        None => panic!(
            "the revived turn settles within the deadline (model calls before: \
             {calls_before}, after: {})",
            llm.chat_call_count()
        ),
    };
    assert_ne!(ended["reason"], "cancelled", "params: {ended:?}");
    assert!(
        llm.chat_call_count() > calls_before,
        "the revived turn reached the model (before: {calls_before}, after: {})",
        llm.chat_call_count()
    );
    // And the settle did not re-halt the session the user revived
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(false),
        "the revived turn's settle does not re-halt the session"
    );
}

// --- Halt persistence guards -----------------------------------------------

/// Given a freshly created session — no turn has run, and every halt-able
/// session today is one whose creation already owns a metadata row (ADR-006
/// "creation is the first `apply`", lazily or not), when the user stops it
/// (an idle `message.abort` naming only the session), then the live scope is
/// halted AND the row carries the flag: the stop patches the existing creation
/// row rather than re-deriving it. The row a stop must never create does not
/// exist on this path — `persist_halt_flag` refuses to apply when `get`
/// returns `None`, which keeps SDR-004's never-conversed sessions absent.
#[tokio::test]
async fn should_halt_a_freshly_created_session_on_the_row_creation_wrote() {
    // Given a created session whose row came from creation
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(false),
        "precondition: creation wrote the row, un-halted"
    );

    // When the user stops it (the A.6 shape: session id, no turn id)
    let mut events = server.subscribe_events().await.expect("subscribe events");
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("an idle abort still acks");
    assert!(
        saw_halt_patch(&mut events, true, HALT_EVENT_WINDOW).await,
        "the stop announces the halt on the metadata patch channel"
    );

    // Then the live scope is halted ...
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(session.is_halted(), "the stop halts the live session");
    drop(session);

    // ... and the row carries the flag (the restart carrier)
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(true),
        "the stop persists onto the row creation already wrote"
    );
}

// --- Outer-gate coverage beyond the two zero-call contracts -----------------

/// The `[task]` silence config for the outer-gate legs: a 1s threshold, so a
/// silent episode matures within the test's window (the 300s default would
/// need real waiting).
const OUTER_GATE_TOML: &str = "[task]\nsilenceWarnSecs = 1\n";

/// Given a HALTED session with an overdue session-scoped cron task whose
/// fire has never been attempted, when the session cron pass is driven,
/// then the fire is still HELD (not injected, not cleared): no turn starts,
/// no model call is issued, and no `cron.fired` is announced. The cron pass
/// gate must sit BEFORE `check_due` — a halted session that only skipped
/// the injection would still have burned the fire and announced it.
///
/// The debt is observed on the live manager AND on the wire log (the
/// `cron.held` op the session would replay from), so "held" means both
/// "not delivered" and "not lost".
#[tokio::test]
async fn should_detain_an_overdue_session_cron_fire_when_the_session_is_halted() {
    // Given a halted session (the A.6 idle stop) with an overdue fire
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    seed_overdue_session_cron(&server, &session_id, "halt-held-cron", "cron say hi").await;
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(
        session.is_halted(),
        "precondition: the stop halted the session"
    );
    drop(session);
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let calls_before = llm.chat_call_count();

    // When the session cron pass is driven
    drive_session_cron_pass(&server, &session_id).await;

    // Then no turn, no model call, and no `cron.fired` announcement
    let started = drain_started_frames(&mut events, ZERO_CALL_OBSERVATION_WINDOW).await;
    let calls = llm.chat_call_count();
    assert!(
        started.is_empty() && calls == calls_before,
        "a halted session's cron pass may start no turn and issue no model \
         call: started={} turn(s) {started:?}, model calls before={calls_before} \
         after={calls}",
        started.len()
    );
    let cron = session_cron(&server, &session_id).await;
    assert!(
        cron.list().iter().any(|task| task.id == "halt-held-cron"),
        "precondition: the overdue task is still on the schedule (check_due \
         was not run)"
    );

    // And the fire is still HELD — never attempted, never cleared (the
    // negative half tolerates a session that never materialized a wire log:
    // no log at all is already "no hold, no clear")
    let ops = read_wire_ops_opt(&server, &session_id)
        .await
        .unwrap_or_default();
    let held_adds = ops
        .iter()
        .filter(|op| {
            matches!(op, WireOp::CronHeldAdd { task }
            if task.get("task_id").and_then(|id| id.as_str()) == Some("halt-held-cron"))
        })
        .count();
    let held_clears = ops
        .iter()
        .filter(|op| matches!(op, WireOp::CronHeldClear { id } if id == "halt-held-cron"))
        .count();
    assert_eq!(
        (held_adds, held_clears),
        (0, 0),
        "a halted pass must neither hold nor clear: the detention is the \
         fire staying DUE on the schedule (a hold written outside check_due \
         would merge into the post-revive fire's own hold)"
    );
    let in_memory_held = cron
        .held_fires()
        .iter()
        .any(|fire| fire.task_id == "halt-held-cron");
    assert!(
        !in_memory_held,
        "a halted pass must not leave a half-attempted fire in the held table"
    );

    // Positive control: the very same fixture on a revived session fires —
    // a green above cannot come from a dead seed.
    server
        .call_method(
            "message.send",
            json!({
                "session_id": &session_id,
                "input": [{ "type": "text", "text": "back" }],
                "mode": "fire",
            }),
        )
        .await
        .expect("the reviving send is accepted");
    llm.push_text("ack");
    let calls_after_revive = llm.chat_call_count();
    drive_session_cron_pass(&server, &session_id).await;
    let started = drain_started_frames(&mut events, CONTROL_TURN_WAIT).await;
    assert!(
        !started.is_empty(),
        "control: after the revive the same pass must inject the held-over \
         overdue fire"
    );
    assert!(
        llm.chat_call_count() > calls_after_revive,
        "control: the revived fire's turn must reach the model"
    );
}

/// Given a HALTED session with a running-but-silent background process task
/// past the silence threshold, when the task driver's silence scan is
/// driven, then no warning turn is injected and no model call is issued.
/// The detention sits BEFORE the episode bookkeeping, so the warning is not
/// even marked "delivered" in the in-memory warned set.
#[tokio::test]
async fn should_detain_a_silence_warning_when_the_session_is_halted() {
    // Given a halted session whose silent process task is past the threshold
    let llm = Arc::new(ScriptedLlm::new());
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = Arc::new(WorkspaceScope::new(
        WorkspaceId::new("test-ws"),
        tmp.path().to_path_buf(),
        WorkspaceScopeConfig::default(),
    ));
    let manager = Arc::new(test_manager_with_sqlite_store(workspace, tmp.path()));
    let mut parsed = ServerConfig::from_toml(OUTER_GATE_TOML).expect("test config");
    parsed.default_model = Some(super::TEST_DEFAULT_MODEL.to_string());
    let server = EmbeddedServer::with_providers(
        manager,
        Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&llm)))),
        None,
        None,
        None,
        Arc::new(std::sync::RwLock::new(parsed)),
        None,
    )
    .with_turn_stall_timeout(HC_SETTLE_DEADLINE_ANCHOR)
    .with_turn_backstop_timeout(HC_SETTLE_DEADLINE_ANCHOR)
    .with_task_sweep_tick(HC_SETTLE_DEADLINE_ANCHOR)
    .with_cron_tick(HC_SETTLE_DEADLINE_ANCHOR);
    let session_id = create_session(&server).await;
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session is live");
    let tasks = session.tasks();
    let task_id = tasks
        .register_background(
            TaskKind::Process {
                command: Some("npm run watch".into()),
                dispatcher: None,
            },
            "watch build".into(),
            session_id.to_string(),
            None,
        )
        .expect("background registration");
    tasks.append_output(&task_id, "started\n");
    drop(session);
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    // The silence matures in real wall time (the 1s threshold); the state
    // starts fresh so the first scan seeds the anchor.
    let mut warned = std::collections::HashSet::new();
    let mut snapshots = HashMap::new();
    drive_silence_tick(&server, &session_id, &mut warned, &mut snapshots).await;
    tokio::time::sleep(Duration::from_millis(1200)).await; // hygiene-allow: wall-clock silence-window maturation (a real 1s threshold elapses in wall time — no in-process observable)
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let calls_before = llm.chat_call_count();

    // When the silence scan is driven again (the episode is now due)
    drive_silence_tick(&server, &session_id, &mut warned, &mut snapshots).await;

    // Then no warning turn, no model call, and the episode was not marked
    let started = drain_started_frames(&mut events, ZERO_CALL_OBSERVATION_WINDOW).await;
    let calls = llm.chat_call_count();
    assert!(
        started.is_empty() && calls == calls_before,
        "a halted session's silence scan may start no turn and issue no model \
         call: started={} turn(s) {started:?}, model calls before={calls_before} \
         after={calls}",
        started.len()
    );
    assert!(
        !warned.contains(&task_id),
        "the detained warning must not be marked delivered — the debt is owed \
         until the revive"
    );

    // Positive control: revive, then the SAME scan (the silence persists)
    // delivers the warning — the seed was live all along.
    server
        .call_method(
            "message.send",
            json!({
                "session_id": &session_id,
                "input": [{ "type": "text", "text": "back" }],
                "mode": "fire",
            }),
        )
        .await
        .expect("the reviving send is accepted");
    llm.push_text("ack");
    let calls_after_revive = llm.chat_call_count();
    drive_silence_tick(&server, &session_id, &mut warned, &mut snapshots).await;
    let started = drain_started_frames(&mut events, CONTROL_TURN_WAIT).await;
    assert!(
        !started.is_empty(),
        "control: after the revive the same scan must inject the warning"
    );
    assert!(
        llm.chat_call_count() > calls_after_revive,
        "control: the revived warning's turn must reach the model"
    );
}

/// Given a HALTED session with an existing cron task, when the user runs it
/// now (`cron.trigger`), then the session is REVIVED and the run-now turn
/// actually runs — it reaches the model and settles. The run-now face is a
/// management operation driven by a live user action, outside scheduled
/// delivery: holding or refusing it would strand the ack's promise (the
/// halt freezes the only redeliverer, the scheduler pass).
#[tokio::test]
async fn should_run_a_cron_run_now_and_revive_the_session_when_it_is_halted() {
    // Given a halted session with a restored cron task
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    seed_overdue_session_cron(&server, &session_id, "run-now-halted", "run me now").await;
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(
        session.is_halted(),
        "precondition: the stop halted the session"
    );
    drop(session);
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let calls_before = llm.chat_call_count();
    llm.push_text("run-now reply");

    // When the user runs it now
    let acked = server
        .call_method(
            "cron.trigger",
            json!({ "sessionId": &session_id, "taskId": "run-now-halted" }),
        )
        .await
        .expect("the run-now is accepted");

    // Then the ack is the ordinary direct-inject ack (no hold key), the fired
    // turn starts and reaches the model
    assert_eq!(acked["triggered"], true, "acked: {acked:?}");
    assert!(
        acked.get("held").is_none(),
        "a live run-now is delivered, not queued: {acked:?}"
    );
    let started = drain_started_frames(&mut events, CONTROL_TURN_WAIT).await;
    assert!(
        !started.is_empty(),
        "the run-now turn must start on a revived session"
    );
    let deadline = tokio::time::Instant::now() + HC_SETTLE_DEADLINE_ANCHOR;
    while llm.chat_call_count() == calls_before {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the run-now turn must reach the model"
        );
        tokio::time::sleep(Duration::from_millis(10)).await; // hygiene-allow: bounded poll for the spawned run-now turn's model call (an in-flight turn's progress has no in-process observable at the driver hop)
    }

    // And the session was revived by the user's own live action
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(
        !session.is_halted(),
        "a run-now is a user entry: it revives the halted session"
    );
}

// --- Sticky-probe regression: a user turn on a driver-served flow -----------

/// A provider that always answers with a stream-level error: the driver turn
/// under test settles FAILED on its own path right after the halt probe was
/// installed (see `drive_background_answer_turn`).
struct ErroringLlm;

impl mirri_core::llm::Llm for ErroringLlm {
    fn system_prompt(&self) -> &str {
        "you always fail"
    }

    fn model_name(&self) -> &str {
        "erroring-test-model"
    }

    fn capability(&self) -> &mirri_core::llm::ModelCapability {
        static CAPABILITY: std::sync::OnceLock<mirri_core::llm::ModelCapability> =
            std::sync::OnceLock::new();
        CAPABILITY.get_or_init(mirri_core::llm::ModelCapability::default)
    }

    fn chat(
        &self,
        _params: mirri_core::llm::LlmChatParams,
    ) -> mirri_core::EngineResult<mirri_core::llm::LlmEventStream> {
        let events = vec![mirri_core::llm::LlmEvent::Error {
            message: "driver-test: no provider".to_string(),
        }];
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// Drive ONE driver turn — the background-answer injection turn
/// (`run_injection_turn`), which installs the session-halt probe on the main
/// agent's flow — to its own settle, and report whether it COMPLETED rather
/// than merely failed. The provider answers with a stream-level error, so the
/// turn settles FAILED right after the probe was installed: the cheapest
/// honest way to leave a driver turn's `Some(probe)` on a flow.
async fn drive_background_answer_turn(server: &EmbeddedServer, session_id: &str) -> bool {
    let session = server
        .session_manager()
        .get_session(&SessionId::new(session_id))
        .await
        .expect("session is live");
    let agent = session
        .get_agent(&AgentId::new("main"))
        .await
        .expect("main agent live");
    let artifacts =
        match super::session_routing::resolve_artifacts_via(&server.registry, session_id) {
            Ok(artifacts) => artifacts,
            Err(_) => session.adopt_reverse_rpc_slot(),
        };
    let llm: Arc<dyn mirri_core::llm::Llm> = Arc::new(ErroringLlm);
    let resources = server.goal_chain_resources();
    let delivery = super::task_driver::InjectionPrompt {
        text: "driver prompt".to_string(),
        origin: mirri_core::PromptOrigin::SystemTrigger,
        origin_wire: json!({ "kind": "driver-test" }),
    };
    super::task_driver::run_injection_turn(
        server.session_index(),
        &server.registry,
        &server.turn_flows,
        &server.activity_trackers,
        &server.steer_buffers,
        &server.compaction_handles,
        &server.usage_model_key_handles,
        &server.config,
        server.flag_registry(),
        server.turn_stall_timeout,
        server.turn_backstop_timeout,
        &server.in_flight_turns,
        &server.goal_chain_states,
        &resources,
        &server.provider_auth_failures,
        server.home_dir().map(ToOwned::to_owned),
        &session,
        session_id,
        &format!("{session_id}:{}", super::DEFAULT_MAIN_AGENT_ID),
        super::DEFAULT_MAIN_AGENT_ID,
        &agent,
        llm,
        "test-model".to_string(),
        &artifacts,
        delivery,
        None,
    )
    .await;
    let ops = read_wire_ops_opt(server, session_id)
        .await
        .unwrap_or_default();
    ops.iter()
        .rev()
        .find_map(|op| match op {
            WireOp::TurnEnded { reason, .. } => Some(reason == "completed"),
            _ => None,
        })
        .unwrap_or(false)
}

/// Whether the main agent's turn flow is FREE right now (its turn lock is
/// acquirable). The busy *shadow* also counts background activity, which is
/// not a turn.
fn main_flow_is_free(server: &EmbeddedServer, session_id: &str) -> bool {
    server
        .turn_flows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&format!("{session_id}:main"))
        .is_some_and(|flow| flow.try_lock().is_ok())
}

/// Whether the main agent's turn flow currently carries a session-halt probe.
fn main_flow_has_halt_probe(server: &EmbeddedServer, session_id: &str) -> bool {
    server
        .turn_flows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&format!("{session_id}:main"))
        .is_some_and(|flow| {
            flow.lock()
                .unwrap_or_else(|e| e.into_inner())
                .has_session_halt_probe()
        })
}

/// The LAST `turn.ended` reason in the session's wire log.
async fn last_turn_ended_reason(server: &EmbeddedServer, session_id: &str) -> Option<String> {
    let ops = read_wire_ops_opt(server, session_id)
        .await
        .unwrap_or_default();
    ops.iter().rev().find_map(|op| match op {
        WireOp::TurnEnded { reason, .. } => Some(reason.clone()),
        _ => None,
    })
}

/// Given a session whose main-agent turn flow already served a driver turn —
/// it therefore carries the driver's session-halt probe on that flow — when
/// the user stops the session and then sends a message, then the USER turn
/// runs on that same flow, reaches the model, and ends `completed`.
///
/// This pins the per-dispatch overwrite in `run_engine_turn`: the user path
/// installs `None` before the loop, so a flow a driver left carrying
/// `Some(probe)` cannot refuse the user's own turn — the driver's probe reads
/// the LIVE halt, which is still SET at the moment the user turn's loop
/// starts (the send's entry revival only clears the flag, it does not clear
/// the probe). A missing overwrite leaves `Some(probe)` in place and the
/// `(A3)` gate closes the user turn `Aborted` with zero model calls.
///
/// The "driver turn INSTALLED its probe" premise is asserted explicitly: a
/// mutation that skipped the driver's side too would otherwise leave no stale
/// probe and let this test pass for the wrong reason.
#[tokio::test]
async fn should_let_a_user_turn_reach_the_model_when_it_runs_on_a_flow_that_served_a_halted_driver_turn()
 {
    // Given a driver turn on the main flow: it installs `Some(probe)` on the
    // flow and settles failed (its provider always errors), writing only its
    // own bracket — no terminal notification is parked either
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    assert!(
        !drive_background_answer_turn(&server, &session_id).await,
        "precondition: the driver turn settles failed"
    );
    assert!(
        main_flow_is_free(&server, &session_id),
        "precondition: the driver turn released the main flow"
    );
    assert!(
        main_flow_has_halt_probe(&server, &session_id),
        "precondition: the driver turn INSTALLED its halt probe on the main \
         flow — without this premise the user turn below could pass for the \
         wrong reason (no stale probe to trip on)"
    );
    assert_eq!(
        llm.chat_call_count(),
        0,
        "precondition: the scripted provider never served the driver turn \
         (the erroring provider did)"
    );
    assert!(
        last_turn_ended_reason(&server, &session_id).await.is_none(),
        "precondition: the driver turn wrote no ending to the session log (its \
         routed recorder addresses the session's journal, whose file this bare \
         test session never materialized) — so the only ending the later poll \
         can observe is the user turn's"
    );

    // When the user stops the (idle) session and then sends a message — a
    // user turn on the flow the driver left behind, while the session IS
    // halted until the send's entry revival
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("an idle abort still acks");
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(
        session.is_halted(),
        "precondition: the stop halted the session before the user turn"
    );
    drop(session);
    llm.push_text("user reply");
    let calls_before = llm.chat_call_count();
    server
        .call_method(
            "message.send",
            json!({
                "session_id": &session_id,
                "input": [{ "type": "text", "text": "carry on" }],
                "mode": "fire",
            }),
        )
        .await
        .expect("the reviving send is accepted");

    // Then that turn reaches the model and its ending is `completed` — read
    // as the last `turn.ended` in the log: nothing but this user turn can
    // write an ending after the halt (every driver is gated), so the last one
    // is the user turn's
    let deadline = tokio::time::Instant::now() + HC_SETTLE_DEADLINE_ANCHOR;
    loop {
        let reason = last_turn_ended_reason(&server, &session_id).await;
        let calls = llm.chat_call_count();
        assert_ne!(
            reason.as_deref(),
            Some("cancelled"),
            "the user turn was aborted instead of run (model calls: {calls}, \
             before: {calls_before}) — a stale driver probe must not reach it"
        );
        if calls > calls_before && reason.as_deref() == Some("completed") {
            // The loop's condition already pinned the ending (`completed`)
            // and the model call — breaking here records that both premises
            // held, nothing more.
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the user turn on the driver-served flow settles within the deadline \
             (model calls before: {calls_before}, after: {calls}, last ending: {reason:?})"
        );
        tokio::time::sleep(Duration::from_millis(10)).await; // hygiene-allow: bounded poll for a spawned fire turn's wire ending (an in-flight turn's progress has no in-process observable at the driver hop)
    }
    assert!(
        llm.chat_call_count() > calls_before,
        "the user turn reached the model (before: {calls_before}, after: {})",
        llm.chat_call_count()
    );
}

// --- Test 6: the wording red line (B.2 / B.4 / D-M3) -----------------------

/// Given a turn interrupted while an external (network-class) tool call
/// was in flight, when the settlement completes, then the conversation
/// history carries a synthetic tool result for the interrupted call whose
/// wording states the outcome is UNKNOWN — it never states failure, and it
/// carries a verification suggestion plus the user-stop origin marker
/// (D-M3: 措辞即契约).
///
/// The whole assertion block is written against the target contract, so
/// batch 3 lands against all five clauses at once. Today the first clause
/// is what fails: no result entry exists for the hung call id at all
/// (B.1: every interrupted call must have a confession).
#[tokio::test]
async fn should_word_the_network_class_interruption_as_unknown_never_failed() {
    // Given a fire-mode turn blocked on a never-returning external tool
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    register_tools_on_main(
        &server,
        &session_id,
        vec![Arc::new(HangingTool::new(EXTERNAL_HUNG_TOOL))],
    )
    .await;
    llm.push_tool_use(vec![mirri_core::LlmToolCall {
        id: EXTERNAL_HUNG_CALL_ID.to_string(),
        name: EXTERNAL_HUNG_TOOL.to_string(),
        args: external_hung_args(),
    }]);
    llm.push_text("done");

    // When the turn reaches the hung call and the user stops it, and the
    // settlement completes
    let turn_id = fire_hanging_turn(&server, &session_id, EXTERNAL_HUNG_CALL_ID).await;
    let mut events = server.subscribe_events().await.expect("subscribe events");
    // `fire_hanging_turn` opened its own subscription to watch the dispatch;
    // the settle bracket is watched on this fresh one, which only sees
    // frames from here on (the turn.ended below is the settle's).
    stop_and_settle(&server, &session_id, &turn_id, &mut events).await;

    // Then the conversation history (read the way a resume reads it)
    // carries a result entry for the interrupted call
    let ops = read_wire_ops_opt(&server, &session_id)
        .await
        .expect("the session's wire log exists after the turn ran");
    let entries = tool_result_entries(&ops, EXTERNAL_HUNG_CALL_ID);
    assert!(
        !entries.is_empty(),
        "the interrupted call {EXTERNAL_HUNG_CALL_ID} must have a synthetic \
         result entry in the conversation history (B.1: no omission); the \
         replayed history carries none (wire ops: {})",
        ops.len()
    );

    // Clause 1 — the outcome is stated as UNKNOWN (结果未知 semantics)
    let text = &entries[0].0;
    let lower = text.to_lowercase();
    assert!(
        lower.contains("unknown"),
        "the confession must state the outcome is UNKNOWN (D-M3): {text:?}"
    );
    // Clause 2 — a verification suggestion is present (B.4)
    assert!(
        lower.contains("verify"),
        "the confession must suggest verifying the outcome (B.4): {text:?}"
    );
    // Clause 3 — the wording red line: never "failed" (D-M3; may not be
    // loosened by later batches)
    assert!(
        !lower.contains("failed") && !text.contains("失败"),
        "the confession must NEVER say the call failed (D-M3 red line): {text:?}"
    );
    // Clause 4 — the user-stop origin marker (B.2 tail: 中断来源标注). The
    // marker rides the message's own `note` (the UI-invisible side channel)
    // rather than the model-visible text, because B.2 requires the marker
    // to be BOTH model- and UI-visible — the note is the product face for
    // it. The exact gateway string is batch 3's to mint; this clause pins
    // the meaning, not the spelling.
    let marker_carried = entries
        .iter()
        .any(|(_, _, note)| note.as_deref().is_some_and(mentions_user_stop));
    assert!(
        marker_carried || mentions_user_stop(text),
        "the confession must carry the interruption-origin marker \
         (user stop, B.2): {entries:?}"
    );
}

/// Whether `text` states the interruption was caused by the USER's stop —
/// the meaning batch 3's marker must carry.
///
/// Batch 3 may tighten the marker to a note-only (or structured-field)
/// form: that change MUST be recorded in the batch-3 plan, not made by
/// silently editing this matcher — tightening the contract is a decision,
/// not a refactor.
fn mentions_user_stop(text: &str) -> bool {
    let lower = text.to_lowercase();
    (lower.contains("user") && (lower.contains("stop") || lower.contains("cancel")))
        || text.contains("用户停止")
        || text.contains("用户取消")
}

// --- Consumption face: the halt flag on views (turn-cancellation-and-halt §2) ---

/// The `session.list` row of `session_id`, read off the listing the UI
/// renders. Panics when the session is absent — a listing that dropped the
/// row cannot answer the halt question at all.
async fn list_row(server: &EmbeddedServer, session_id: &str) -> serde_json::Value {
    let listed = server
        .call_method("session.list", json!({}))
        .await
        .expect("session.list succeeds");
    listed["items"]
        .as_array()
        .expect("session.list answers an items array")
        .iter()
        .find(|row| row["id"].as_str() == Some(session_id))
        .unwrap_or_else(|| panic!("the listing carries {session_id}: {listed:?}"))
        .clone()
}

/// Given an idle session the user stopped, when the listing (`session.list`)
/// is read, then the session's row reports `halted: true`; when the user
/// speaks again, the same row reports `halted: false`.
///
/// The row rides BOTH construction arms: a resident session's row reads the
/// live scope, and the listing reads the metadata row through the merged
/// entry — which is why this bed carries a real session index (see
/// `hc_halt_server`).
#[tokio::test]
async fn should_report_the_halt_flag_on_the_session_list_row() {
    // Given a materialized (conversed) session, un-halted
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    converse_once(&server, &session_id).await;
    assert_eq!(
        list_row(&server, &session_id).await["halted"],
        json!(false),
        "precondition: a fresh session's row reports un-halted"
    );

    // When the user stops it (the A.6 idle stop)
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");

    // Then the listing row reports the halt
    assert_eq!(
        list_row(&server, &session_id).await["halted"],
        json!(true),
        "a stopped session's listing row must report halted"
    );

    // When the user speaks again (the revive)
    server
        .call_method(
            "message.send",
            json!({ "session_id": &session_id, "text": "back" }),
        )
        .await
        .expect("the reviving send is accepted");

    // Then the same row reports un-halted
    assert_eq!(
        list_row(&server, &session_id).await["halted"],
        json!(false),
        "a revived session's listing row must report un-halted"
    );
}

/// Given a halted session (the stop halts it), when it is forked, then the
/// NEW session is NOT halted — neither its live scope nor its persisted row
/// (C.5: the fork inherits the conversation, not the stop intent) — while
/// the SOURCE stays halted.
#[tokio::test]
async fn should_not_inherit_the_halt_flag_when_the_session_is_forked() {
    // Given a conversed session the user stopped, observed halted
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    converse_once(&server, &session_id).await;
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(true),
        "precondition: the source session is halted on its row"
    );

    // When the user forks it
    let forked = server
        .call_method("session.fork", json!({ "sessionId": &session_id }))
        .await
        .expect("session.fork is accepted");
    let fork_id = forked["id"]
        .as_str()
        .unwrap_or_else(|| panic!("session.fork returns the new id: {forked:?}"))
        .to_string();

    // Then the new session is not halted — neither live ...
    let fork = server
        .session_manager()
        .get_session(&SessionId::new(&fork_id))
        .await
        .expect("the fork is live");
    assert!(
        !fork.is_halted(),
        "the fork inherits history, not the stop intent"
    );
    drop(fork);
    // ... nor on its row
    assert_eq!(
        halt_row(&server, &fork_id).await,
        Some(false),
        "the fork's row reports un-halted"
    );

    // And the source keeps its halt (the fork did not revive it)
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(true),
        "forking a halted session leaves the source halted"
    );
}

/// Given a halted session (the stop halts it), when the user undoes its last
/// user message, then the session stays halted (undo rewinds the
/// conversation, not the stop) and the listing row still reports it.
#[tokio::test]
async fn should_keep_the_halt_flag_when_the_user_undoes_steps() {
    // Given a conversed session the user stopped
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_halt_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    converse_once(&server, &session_id).await;
    server
        .call_method("message.abort", json!({ "sessionId": &session_id }))
        .await
        .expect("message.abort is accepted");
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(true),
        "precondition: the stop halted the session"
    );

    // When the user undoes the recorded message
    let undone = server
        .call_method(
            "session.undo",
            json!({ "sessionId": &session_id, "count": 1 }),
        )
        .await
        .expect("session.undo is accepted");
    assert_eq!(undone["undone"], 1, "undo result: {undone:?}");

    // Then the live scope is still halted ...
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    assert!(
        session.is_halted(),
        "undo rewinds the conversation, not the stop"
    );
    drop(session);
    // ... the row still carries it, and so does the listing
    assert_eq!(
        halt_row(&server, &session_id).await,
        Some(true),
        "undo leaves the persisted halt untouched"
    );
    assert_eq!(
        list_row(&server, &session_id).await["halted"],
        json!(true),
        "the listing row still reports the halt after an undo"
    );
}
