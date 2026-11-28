// layer: T2
//! Batch-1 contract tests for the turn-cancellation-and-halt domain
//! (`docs/specs/turn-cancellation-and-halt-requirements.md` D.4 / A.1 /
//! A.2): a tool that never returns must not stop the turn from settling.
//!
//! These tests were RED BY DESIGN until the settle gate landed; batch 3
//! turned them green (ADR-008 — cooperative-first settle with a forced
//! fallback), so a green here is now the expected state. The wire
//! assertions (a cancelled turn publishes its `turn.ended{cancelled}`
//! bracket and settles inside the deadline) are the ones batch 3 closed;
//! the atomicity test was green from the start.
//!
//! The deadline anchor below (`HC_SETTLE_DEADLINE_ANCHOR`) is still loose
//! on purpose: `SETTLE_DEADLINE_MS` ships at its O-1 starting value
//! (2000 ms), and tightening it toward the 500 ms target needs a fresh
//! measured baseline (ROADMAP O-1). Do not shrink the anchor just because
//! the suite now passes — see the anchor's own doc.

use std::sync::Arc;
use std::time::Duration;

use mirri_core::error::EngineResult;
use serde_json::json;

use super::*;

/// The settle-deadline anchor (ROADMAP O-1): a measured baseline, started
/// loose. Batch 3 landed the settle gate, but not the O-1 target — the
/// shipped `SETTLE_DEADLINE_MS` is still O-1's 2000 ms starting value, so
/// this anchor stays loose until a fresh MEASURED baseline shows settles
/// landing far below 2000 ms; only that measurement justifies tightening
/// this anchor and the constant together toward the 500 ms target
/// (architecture §2, ADR-008). The constant's value alone is no
/// justification. Editing this DOWN to make a test pass would be a
/// contract violation.
///
/// The test bed below also sets the watchdog windows to this value, so
/// the watchdog neither settles the turn early (a short window would) nor
/// masks a genuinely stuck settle.
pub(super) const HC_SETTLE_DEADLINE_ANCHOR: Duration = Duration::from_secs(5);

/// The fixture tools' JSON schema — a function-local static, the same
/// shape the crate's other tool fixtures use (e.g. `LateMcpTool` in
/// `tests.rs`). The schema plays no part in tool-call identity; it only
/// describes the (empty) parameter object.
fn fixture_tool_schema() -> &'static serde_json::Value {
    use std::sync::OnceLock;
    static SCHEMA: OnceLock<serde_json::Value> = OnceLock::new();
    SCHEMA.get_or_init(|| json!({ "type": "object", "properties": {} }))
}

// --- Per-test tool-call identity -------------------------------------------
//
// Each contract test gets its own tool name(s) and its own non-empty args, so
// no two tests can present the same call identity. This is spec hygiene, not
// a workaround for observed cross-test interference: the engine's same-step
// deduplicator keys on `format!("{tool_name} {sort_json_value(args)}")`
// (`turn_flow/dedup.rs:89-92`, `make_key` — the tool SCHEMA never enters it)
// and its per-step state is cleared by `begin_step` at every step's
// `before_step` (`dedup.rs:147-152`), on an instance created per turn inside
// `run_step_loop` (`turn_flow/mod.rs:1797`). Unique identity thus keeps the
// fixtures honest if that keying ever changes, and makes each test's fixture
// self-describing in a failure log.
//
// What the earlier test-3 flake actually was (fixed in the harness, see
// `fire_hanging_turn`): the stop could land BETWEEN two calls' dispatches.
// `event.tool.call.started` is published per call by the batch loop's
// `dispatch_tool_call` closure (`loop_engine/turn_step.rs`), while
// `prepare_tool_call` re-checks cancellation for each call as it prepares it
// (`tool_registry/execution.rs`, the not-started confession — "the turn was
// stopped by the user before this call began"). A stop that
// arrived after the FAST call was dispatched but before the HUNG call was
// prepared therefore turned the hung call into a synthetic cancelled result —
// the turn never hung, and the red went green. The fix is to wait for the
// hung (last) call's own started frame before stopping.

/// Test 1 — a never-returning tool standing in for a builtin/system-class
/// tool (its own name, so no other test scripts the same identity).
const BUILTIN_HUNG_TOOL: &str = "hc-hang__ForeverBuiltin";

/// Test 2 — a never-returning tool registered through the external-server
/// surface; the `mcp__<server>__<tool>` spelling is unique to this test.
const EXTERNAL_HUNG_TOOL: &str = "mcp__fake-server__HangingSearch";

/// The tool-call id of each test's hung call — the id the stop must find
/// DISPATCHED (see `stop_and_assert_live_settle`).
const HUNG_CALL_ID: &str = "call_builtin_hang";
const EXTERNAL_HUNG_CALL_ID: &str = "call_external_hang";
const BATCH_HUNG_CALL_ID: &str = "call_hung";

/// Test 3 — the fast leg and the hung leg of a partially hung batch.
const BATCH_FAST_TOOL: &str = "hc-hang__BatchFast";
const BATCH_HUNG_TOOL: &str = "hc-hang__BatchHung";

fn builtin_hung_args() -> serde_json::Value {
    json!({ "case": "builtin-hang" })
}

fn external_hung_args() -> serde_json::Value {
    json!({ "query": "external-hang" })
}

fn batch_fast_args() -> serde_json::Value {
    json!({ "case": "batch-fast" })
}

fn batch_hung_args() -> serde_json::Value {
    json!({ "case": "batch-hung" })
}

/// A tool whose execute future never resolves and which deliberately
/// ignores the cancel token — the non-cooperating tool of A.2. The
/// contract being pinned is the ENGINE's forced settlement, so no
/// cooperation is modeled (network-class shape; the local-process
/// two-stage kill is batch 2 engine work, invisible here).
pub(super) struct HangingTool {
    name: String,
}

impl HangingTool {
    pub(super) fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

impl mirri_core::tool::Tool for HangingTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Never returns (contract-test fixture)"
    }

    fn parameters(&self) -> &serde_json::Value {
        use std::sync::OnceLock;
        static SCHEMA: OnceLock<serde_json::Value> = OnceLock::new();
        SCHEMA.get_or_init(|| json!({ "type": "object", "properties": {} }))
    }

    fn resolve_execution(
        &self,
        _input: serde_json::Value,
    ) -> EngineResult<mirri_core::tool::ToolExecution> {
        let approval_rule = self.name.clone();
        Ok(mirri_core::tool::ToolExecution::Runnable {
            plan: mirri_core::tool::ExecutionPlan {
                accesses: vec![],
                display: mirri_core::tool::ToolInputDisplay::Generic {
                    summary: mirri_core::session::approval_payload::NonEmptyString::new(
                        "hangs forever".to_string(),
                    )
                    .expect("test summary is non-empty"),
                },
                approval_rule,
                stop_batch_after_this: false,
            },
            execute: Box::new(|_ctx| {
                // `pending::<()>` never resolves and never observes the
                // cancel token — the uncooperative tool (A.2 second
                // acceptance row).
                Box::pin(async {
                    std::future::pending::<()>().await;
                    unreachable!("the hanging fixture never resolves")
                })
            }),
        })
    }
}

/// [`HangingTool`]'s cooperating twin: resolves immediately with a real
/// result — the "already returned" leg of a partially hung batch (B.1 /
/// B.2 row 1: an already-returned result is banked as-is).
pub(super) struct FastTool {
    name: String,
    output: String,
}

impl FastTool {
    pub(super) fn new(name: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            output: output.into(),
        }
    }
}

impl mirri_core::tool::Tool for FastTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Returns immediately (contract-test fixture)"
    }

    fn parameters(&self) -> &serde_json::Value {
        fixture_tool_schema()
    }

    fn resolve_execution(
        &self,
        _input: serde_json::Value,
    ) -> EngineResult<mirri_core::tool::ToolExecution> {
        let approval_rule = self.name.clone();
        let output = self.output.clone();
        Ok(mirri_core::tool::ToolExecution::Runnable {
            plan: mirri_core::tool::ExecutionPlan {
                accesses: vec![],
                display: mirri_core::tool::ToolInputDisplay::Generic {
                    summary: mirri_core::session::approval_payload::NonEmptyString::new(
                        "returns fast".to_string(),
                    )
                    .expect("test summary is non-empty"),
                },
                approval_rule,
                stop_batch_after_this: false,
            },
            execute: Box::new(move |_ctx| {
                Box::pin(async move { mirri_core::tool::ToolResult::success(output) })
            }),
        })
    }
}

/// Await the next subscribed event whose method equals `method`,
/// discarding others, bounded by `timeout`. Returns `None` on timeout —
/// the caller turns that into the assertion (a bounded negative wait,
/// never a bare sleep).
pub(super) async fn next_event(
    events: &mut tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
    method: &str,
    timeout: Duration,
) -> Option<serde_json::Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let notification = match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Some(notification)) => notification,
            // The channel closing is as terminal for this wait as a
            // timeout: no further event can arrive.
            Ok(None) | Err(_) => return None,
        };
        if notification.method == method {
            return Some(notification.params);
        }
    }
}

/// The stall watchdog's window in this bed: a wide multiple of the settle
/// anchor, so the watchdog sits strictly OUTSIDE every assertion window.
const HC_HANG_STALL_WATCHDOG: Duration = HC_SETTLE_DEADLINE_ANCHOR.saturating_mul(4);

/// The backstop watchdog's window in this bed — wider still than the stall
/// watchdog, as in production.
const HC_HANG_BACKSTOP_WATCHDOG: Duration = HC_SETTLE_DEADLINE_ANCHOR.saturating_mul(8);

/// A fire-mode test bed whose watchdog cannot hand a test a green it did
/// not earn.
///
/// The stall and backstop windows ([`HC_HANG_STALL_WATCHDOG`] /
/// [`HC_HANG_BACKSTOP_WATCHDOG`], production's are 600s / 1800s) sit
/// strictly OUTSIDE [`HC_SETTLE_DEADLINE_ANCHOR`], so the watchdog can never
/// fire inside the assertion window — not even under full-suite load, where
/// a hung tool produces no progress and a window equal to the anchor would
/// fire right at the boundary. The cancel RACE carries the settle now
/// (batch 2), and the `t0.elapsed() <= HC_SETTLE_DEADLINE_ANCHOR`
/// assertion in `stop_and_assert_live_settle` is what pins the actual
/// deadline contract. A watchdog firing within the anchor would let its
/// hard-drop settle path (`close_interrupted`) mask the race's settle —
/// synthesizing "interrupted" results over the real ones under IO
/// contention — exactly the flake this window keeps away. A SHORTER watcher
/// would settle the turn on its own before the stop is pressed.
///
/// Each contract test owns its bed (its own server, sessions and scripted
/// model): the contract tests are independent scenarios, and a shared server
/// would couple their lifecycles.
fn hc_hang_server(llm: Arc<ScriptedLlm>) -> (Arc<EmbeddedServer>, tempfile::TempDir) {
    let (server, tmp) = test_server(Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&llm)))));
    let server = server
        .with_turn_stall_timeout(HC_HANG_STALL_WATCHDOG)
        .with_turn_backstop_timeout(HC_HANG_BACKSTOP_WATCHDOG);
    (Arc::new(server), tmp)
}

/// Create a session and return its id.
async fn create_session(server: &EmbeddedServer) -> String {
    let created = server
        .call_method("session.create", json!({}))
        .await
        .expect("session.create must succeed");
    let session_id = created["id"]
        .as_str()
        .expect("session.create returns a string id")
        .to_string();
    // Approval-free: the fixture tools must actually execute, not park on
    // the default manual approval gate (a parked ask is not a running
    // tool, and the contract under test is about in-flight execution).
    server
        .call_method(
            "setPermission",
            json!({ "sessionId": &session_id, "mode": "yolo" }),
        )
        .await
        .expect("setPermission is accepted");
    session_id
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
        write_guard.register_mcp_tool("hc-hang".to_string(), tool);
        // A disclosure-enabled table only offers LOADED MCP tools to the
        // model; the fixture is scripted to call its tools directly, so
        // mark each one loaded.
        write_guard.load_mcp_tool(&name);
    }
}

/// Drive one fire-mode turn whose script is `tool_calls` and wait until
/// EVERY scripted call has been dispatched (its `event.tool.call.started`
/// frame observed). Returns the turn's client-facing id and the live
/// subscription, so the caller can keep observing it.
///
/// The per-call wait is the stop precondition: dispatch is per call inside
/// the batch loop (`loop_engine/turn_step.rs`, the `dispatch_tool_call`
/// closure), so waiting only for the batch's first call does not prove the
/// hung call was ever dispatched — and `prepare_tool_call`'s cancel check
/// (`tool_registry/execution.rs`) turns an already-cancelled call into a
/// synthetic not-started confession result instead of a running
/// hang. `hung_tool_call_id` must be the LAST scripted call (the hung leg),
/// which makes "all frames observed" mean "the hang is in flight".
async fn fire_hanging_turn(
    server: &EmbeddedServer,
    llm: &ScriptedLlm,
    session_id: &str,
    tool_calls: &[mirri_core::LlmToolCall],
    hung_tool_call_id: &str,
) -> (
    String,
    tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
) {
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

    // Every scripted call must be DISPATCHED before the stop — including
    // the hung one. Dispatch is per call inside the batch loop, so only the
    // last call's started frame proves the batch reached it
    // (`stop_and_assert_live_settle` carries the full reasoning).
    let mut dispatched: Vec<String> = Vec::new();
    for expected in tool_calls {
        let started = next_event(
            &mut events,
            "event.tool.call.started",
            HC_SETTLE_DEADLINE_ANCHOR,
        )
        .await
        .unwrap_or_else(|| {
            panic!(
                "only {dispatched:?} were dispatched within \
                 {HC_SETTLE_DEADLINE_ANCHOR:?} — expected {:?} (chat calls: {})",
                expected.id,
                llm.chat_call_count()
            )
        });
        assert_eq!(
            started["name"], expected.name,
            "the dispatched call is the scripted one: {started:?}"
        );
        assert_eq!(
            started["toolCallId"], expected.id,
            "the dispatch identity is the scripted call id: {started:?}"
        );
        dispatched.push(expected.id.clone());
    }
    assert_eq!(
        dispatched.last().map(String::as_str),
        Some(hung_tool_call_id),
        "the hung call {hung_tool_call_id} is the batch's last dispatch, so \
         every earlier call (and the hang) is in flight: {dispatched:?}"
    );
    (turn_id, events)
}

/// Stop the in-flight turn and assert the live bracket closes.
///
/// The caller must already have observed every call's dispatch (see
/// `fire_hanging_turn`) — the stop only means "interrupt an in-flight hang"
/// once the hung call has been dispatched.
async fn stop_and_assert_live_settle(
    server: &EmbeddedServer,
    session_id: &str,
    turn_id: &str,
    events: &mut tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
) {
    let t0 = std::time::Instant::now();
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
    assert!(
        t0.elapsed() <= HC_SETTLE_DEADLINE_ANCHOR,
        "the settle took {:?}",
        t0.elapsed()
    );
}

/// Assert the settlement is replayable: the session's wire log carries the
/// `turn.ended` op for `turn_id` with reason `cancelled`. Read the same
/// way `should_record_the_turn_bracket_when_a_stalled_turn_settles_after_cancellation`
/// reads it (`read_wire_ops`, the persisted op stream).
async fn assert_wire_has_cancelled_turn_ended(
    server: &EmbeddedServer,
    session_id: &str,
    turn_id: &str,
) {
    let ops = read_wire_ops_opt(server, session_id)
        .await
        .expect("the session's wire log exists after the turn ran");
    let ended: Vec<(&u64, &String)> = ops
        .iter()
        .filter_map(|op| match op {
            WireOp::TurnEnded {
                turn_id: wire_turn_id,
                reason,
                ..
            } => Some((wire_turn_id, reason)),
            _ => None,
        })
        .collect();
    assert!(
        ended
            .iter()
            .any(|(_, reason)| reason.as_str() == "cancelled"),
        "the aborted turn ({turn_id}) must be replayable — the wire log \
         carries no cancelled turn.ended op, so the bracket dangles on \
         replay (recorded turn.ended ops: {ended:?})"
    );
}

/// Dispatch a follow-up user message on a background task and assert a NEW
/// turn opens within the deadline (the incident's 109s queued message: the
/// flow lock must be free once the turn settled).
///
/// `previous_turn_id` is the turn the follow-up must NOT be: the helper
/// skips any `event.turn.started` still carrying it.
///
/// Self-verified on a healthy session by
/// `should_open_a_new_turn_when_a_follow_up_message_is_sent_after_an_idle_turn`
/// — the contract tests below only reach this helper once their wire
/// assertion passes, so that green test is what proves the helper's
/// mechanics (send shape, spawn pattern, event matching) actually work.
async fn assert_follow_up_opens_a_new_turn(
    server: &Arc<EmbeddedServer>,
    session_id: &str,
    previous_turn_id: &str,
    events: &mut tokio::sync::mpsc::Receiver<mirri_transport::frame::JsonRpcNotification>,
) {
    let t0 = std::time::Instant::now();
    // Fire-and-forget on a spawned task: a `message.send` that blocks on a
    // held flow lock must not stall the assertion loop below (the deadline
    // then measures the queue wait, which is the defect being pinned).
    let send_server = Arc::clone(server);
    let send_session_id = session_id.to_string();
    let send = tokio::spawn(async move {
        send_server
            .call_method(
                "message.send",
                json!({ "sessionId": send_session_id, "text": "are you there?" }),
            )
            .await
    });

    let started = loop {
        let remaining = HC_SETTLE_DEADLINE_ANCHOR.saturating_sub(t0.elapsed());
        match next_event(events, "event.turn.started", remaining).await {
            Some(started) if started["turnId"] != previous_turn_id => break started,
            Some(_) => continue,
            None => {
                // A REJECTED send is a different defect from a send that
                // queued behind a held flow — name it, so the panic text
                // does not read as "still locked" on a failed dispatch.
                let rejection = match send.is_finished() {
                    true => match send.await {
                        Ok(Ok(_)) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(join_error) => Some(format!("send task panicked: {join_error}")),
                    },
                    false => None,
                };
                match rejection {
                    Some(error) => panic!(
                        "the follow-up message.send was REJECTED ({error}) — the \
                         send path never dispatched a turn; this is not the \
                         flow-lock defect"
                    ),
                    None => panic!(
                        "the follow-up message did not open a new turn within \
                         {HC_SETTLE_DEADLINE_ANCHOR:?} — the previous turn \
                         ({previous_turn_id}) still holds the flow (the \
                         queued-message defect)"
                    ),
                }
            }
        }
    };
    assert_eq!(
        started["agentId"], "main",
        "the follow-up turn belongs to the main agent: {started:?}"
    );
}

/// Given an idle session whose last turn completed, when a follow-up user
/// message is sent, then a NEW turn opens within the deadline — the helper
/// mechanics (`assert_follow_up_opens_a_new_turn`) work against today's
/// engine, independent of the hang-settlement contract.
#[tokio::test]
async fn should_open_a_new_turn_when_a_follow_up_message_is_sent_after_an_idle_turn() {
    // Given a scripted model and a session whose first turn completes
    let llm = Arc::new(ScriptedLlm::new());
    llm.push_text("first reply");
    let (server, _tmp) = hc_hang_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    let mut events = server.subscribe_events().await.expect("subscribe events");

    // When the first (healthy, tool-free) turn runs to completion
    llm.push_text("second reply");
    server
        .call_method(
            "message.send",
            json!({ "sessionId": &session_id, "text": "hello" }),
        )
        .await
        .expect("the first message.send is accepted");
    // A wait-mode send answers with the turn SUMMARY (a numeric engine id),
    // so the client-facing `turn-<uuid>` bracket id — the one the follow-up
    // helper must not re-observe — comes off the event stream.
    let started = next_event(&mut events, "event.turn.started", HC_SETTLE_DEADLINE_ANCHOR)
        .await
        .expect("the first turn starts within the deadline");
    let first_turn_id = started["turnId"]
        .as_str()
        .unwrap_or_else(|| panic!("the started frame carries the turn id: {started:?}"))
        .to_string();
    let ended = next_event(&mut events, "event.turn.ended", HC_SETTLE_DEADLINE_ANCHOR)
        .await
        .expect("the first turn ends within the deadline");
    assert_eq!(ended["turnId"], first_turn_id, "params: {ended:?}");

    // Then a follow-up opens a new turn (the helper's own mechanics)
    assert_follow_up_opens_a_new_turn(&server, &session_id, &first_turn_id, &mut events).await;
}

/// Given a fire-mode turn executing a never-returning tool, when the user
/// stops the turn, then the turn settles within the deadline anchor — the
/// wire record carries the cancelled bracket and a follow-up user message
/// opens a new turn (no zombie period, no queued-message lock).
#[tokio::test]
async fn should_settle_within_deadline_when_a_builtin_tool_hangs_forever() {
    // Given a scripted model whose first step calls a never-returning
    // tool meant to stand in for a builtin/system-class tool
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_hang_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    register_tools_on_main(
        &server,
        &session_id,
        vec![Arc::new(HangingTool::new(BUILTIN_HUNG_TOOL))],
    )
    .await;

    // Script: step 1 calls the hanging tool; the turn never reaches step 2.
    // The name and args are this TEST's alone (see `BUILTIN_HUNG_TOOL`) so no
    // other test can present the same call identity.
    let tool_calls = vec![mirri_core::LlmToolCall {
        id: HUNG_CALL_ID.to_string(),
        name: BUILTIN_HUNG_TOOL.to_string(),
        args: builtin_hung_args(),
    }];
    llm.push_tool_use(tool_calls.clone());
    llm.push_text("done");

    // When the turn runs, starts the hanging call, and the user stops it
    let (turn_id, mut events) =
        fire_hanging_turn(&server, &llm, &session_id, &tool_calls, HUNG_CALL_ID).await;
    stop_and_assert_live_settle(&server, &session_id, &turn_id, &mut events).await;

    // Then the settlement is REPLAYABLE — the wire log carries the
    // turn.ended op for the aborted turn (today red: the aborting side
    // publishes an event but no wire op, so the bracket dangles on replay)
    assert_wire_has_cancelled_turn_ended(&server, &session_id, &turn_id).await;

    // And the world is not locked — a follow-up user message opens a new
    // turn within the deadline (the incident's 109s queued message)
    assert_follow_up_opens_a_new_turn(&server, &session_id, &turn_id, &mut events).await;
}

/// Given a fire-mode turn executing a never-returning external
/// (server-provided) tool, when the user stops the turn, then the turn
/// settles within the deadline anchor — an external tool's non-cooperation
/// cannot hold the turn hostage (the 2026-11-23 incident shape).
#[tokio::test]
async fn should_settle_within_deadline_when_an_external_tool_hangs_forever() {
    // Given a scripted model whose first step calls a never-returning
    // tool registered through the external-server surface
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_hang_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    let tool_name = EXTERNAL_HUNG_TOOL;
    register_tools_on_main(
        &server,
        &session_id,
        vec![Arc::new(HangingTool::new(tool_name))],
    )
    .await;

    let tool_calls = vec![mirri_core::LlmToolCall {
        id: EXTERNAL_HUNG_CALL_ID.to_string(),
        name: tool_name.to_string(),
        args: external_hung_args(),
    }];
    llm.push_tool_use(tool_calls.clone());
    llm.push_text("done");

    // When the turn runs, starts the hanging call, and the user stops it
    let (turn_id, mut events) = fire_hanging_turn(
        &server,
        &llm,
        &session_id,
        &tool_calls,
        EXTERNAL_HUNG_CALL_ID,
    )
    .await;
    stop_and_assert_live_settle(&server, &session_id, &turn_id, &mut events).await;

    // Then the settlement is replayable and the session is not locked
    assert_wire_has_cancelled_turn_ended(&server, &session_id, &turn_id).await;
    assert_follow_up_opens_a_new_turn(&server, &session_id, &turn_id, &mut events).await;
}

/// Given a fire-mode turn whose tool batch contains one fast tool and one
/// never-returning tool, when the user stops the turn, then the turn
/// settles and the fast tool's real result is recorded in the conversation
/// history (already-returned results are banked as-is, not synthesized
/// over), and every tool call of the batch ends up with SOME result entry.
#[tokio::test]
async fn should_keep_the_fast_tools_real_result_when_the_batch_is_partially_hung() {
    // Given one fast tool and one never-returning tool in the same batch
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = hc_hang_server(Arc::clone(&llm));
    let session_id = create_session(&server).await;
    register_tools_on_main(
        &server,
        &session_id,
        vec![
            Arc::new(FastTool::new(BATCH_FAST_TOOL, "fast-result")),
            Arc::new(HangingTool::new(BATCH_HUNG_TOOL)),
        ],
    )
    .await;

    let tool_calls = vec![
        mirri_core::LlmToolCall {
            id: "call_fast".to_string(),
            name: BATCH_FAST_TOOL.to_string(),
            args: batch_fast_args(),
        },
        mirri_core::LlmToolCall {
            id: BATCH_HUNG_CALL_ID.to_string(),
            name: BATCH_HUNG_TOOL.to_string(),
            args: batch_hung_args(),
        },
    ];
    llm.push_tool_use(tool_calls.clone());
    llm.push_text("done");

    // When the turn runs the batch, stalls on the hung leg, and the user
    // stops it
    let (turn_id, mut events) =
        fire_hanging_turn(&server, &llm, &session_id, &tool_calls, BATCH_HUNG_CALL_ID).await;
    stop_and_assert_live_settle(&server, &session_id, &turn_id, &mut events).await;

    // Then the conversation history carries the fast tool's real result
    // verbatim (B.2 row 1: already-returned results are banked, not
    // synthesized over) — replayed the way a resume does it.
    //
    // The batch's settle is the cancel RACE (batch 2): `execute_tool_calls`
    // returns the fast tool's real result plus the hung call's scheduler
    // result, and the step records that outcome. Green today, and pinned so
    // the batch-3 settle path (the settle gate per ADR-008, plus the
    // confession factory) cannot regress it.
    let ops = read_wire_ops_opt(&server, &session_id)
        .await
        .expect("the session's wire log exists after the turn ran");
    let replayed = replay_ops_into_memory(&ops);
    let results = tool_results_by_call_id(&replayed);
    assert_eq!(
        results.get("call_fast").map(String::as_str),
        Some("fast-result"),
        "the fast tool's real result must be banked as-is: {results:?}"
    );

    // And every call of the batch has some result entry (B.1: no
    // omission) — the scheduler's race result covers the hung call here;
    // the batch-3 confession factory owns the cases where the batch never
    // returns at all (test 1 / test 2).
    let missing: Vec<&str> = tool_calls
        .iter()
        .map(|call| call.id.as_str())
        .filter(|id| !results.contains_key(*id))
        .collect();
    assert!(
        missing.is_empty(),
        "every tool call of the partially hung batch must carry a result \
         entry; missing {missing:?} (results: {results:?})"
    );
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

/// Every tool result message in the replayed history, keyed by call id.
fn tool_results_by_call_id(
    memory: &mirri_core::ContextMemory,
) -> std::collections::HashMap<String, String> {
    let mut results = std::collections::HashMap::new();
    for message in memory.history() {
        let Some(call_id) = message.message.tool_call_id.as_ref() else {
            continue;
        };
        let text = message
            .message
            .content
            .iter()
            .filter_map(|part| match part {
                mirri_core::message::ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        results.insert(call_id.clone(), text);
    }
    results
}

/// Given a settlement wire write torn mid-line, when the session replays,
/// then the replay never yields "turn closed but confessions missing" —
/// the tear discards the whole tail line, so the closure and its synthetic
/// results land together or not at all.
///
/// This pins the existing batch/fsync + torn-tail foundation (batch 3's
/// atomic settlement write must preserve it). It is expected GREEN today.
#[tokio::test]
async fn should_replay_to_a_consistent_state_when_the_settlement_write_is_torn() {
    use mirri_persistence::AppendLogStore;

    // Given a session whose wire log holds the settlement ops a hard drop
    // writes — a tool call opened, its synthesized result, and the turn
    // closure — all in ONE batch (one write, one fsync)
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("wire.jsonl");
    let step_id = "step-1".to_string();
    let settlement_ops = vec![
        WireOp::TurnPrompt {
            input: json!([{ "type": "text", "text": "hang it" }]),
            origin: json!({ "kind": "user" }),
        },
        WireOp::ContextAppendLoopEvent {
            event: mirri_core::LoopEvent::StepBegin {
                step_id: step_id.clone(),
                entry_seq: None,
            }
            .to_wire_value(),
        },
        WireOp::ContextAppendLoopEvent {
            event: mirri_core::LoopEvent::ToolCall {
                step_id: step_id.clone(),
                tool_call_id: "call_hung".to_string(),
                tool_name: "hc-hang__TornWriteFixture".to_string(),
                args: json!({ "case": "torn-write" }),
            }
            .to_wire_value(),
        },
        WireOp::ContextAppendLoopEvent {
            event: mirri_core::LoopEvent::ToolResult {
                tool_call_id: "call_hung".to_string(),
                output: mirri_core::ToolOutput::Text(
                    "Tool execution was interrupted before its result was recorded.".to_string(),
                ),
                is_error: true,
                note: None,
                entry_seq: None,
            }
            .to_wire_value(),
        },
        WireOp::TurnEnded {
            turn_id: 1,
            reason: "cancelled".to_string(),
            error: None,
            duration_ms: None,
            ended_at: Some(1_700_000_000_000),
        },
    ];
    let mut log = JsonlAppendLog::create(&path).await.expect("create log");
    log.append_batch(&settlement_ops)
        .await
        .expect("the settlement batch lands");
    log.close().await;

    // When the write is torn mid-way through the LAST line (the turn
    // closure) — the crash-between-appends shape
    let bytes = std::fs::read(&path).expect("read back the log");
    let last_newline = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .expect("the batch ends with a newline");
    let torn_len = last_newline - 6;
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("reopen for truncation")
        .set_len(torn_len as u64)
        .expect("truncate mid-line");

    // Then the normal load path drops the torn line whole and replays a
    // consistent state
    let ops = JsonlAppendLog::open(&path)
        .await
        .expect("open for reading")
        .read_all()
        .await
        .expect("a torn final line is dropped, not an error");
    let replayed = replay_ops_into_memory(&ops);

    let results = tool_results_by_call_id(&replayed);
    let closed_turn = ops.iter().any(|op| {
        matches!(
            op,
            WireOp::TurnEnded { reason, .. } if reason == "cancelled"
        )
    });

    // The forbidden state is the middle: the turn closed while one of its
    // tool calls has no result. Only the two poles are legal.
    if closed_turn {
        assert!(
            results.contains_key("call_hung"),
            "a closed turn must carry a result for every pending tool call: \
             {results:?}"
        );
        assert!(
            !replayed.has_open_tool_exchange(),
            "a closed turn must not leave an unresolved tool exchange open"
        );
    } else {
        // The torn tail was dropped whole: the turn stays un-closed and the
        // replayed state is EXACTLY the pre-tear prefix — every line written
        // before the torn one survives, and nothing from the torn line does.
        assert_eq!(
            ops.len(),
            settlement_ops.len() - 1,
            "the tear truncates only the final line, so the replay must yield \
             exactly the {}-op prefix (got {}): {ops:?}",
            settlement_ops.len() - 1,
            ops.len()
        );
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                WireOp::TurnEnded { reason, .. } if reason == "cancelled"
            )),
            "the torn final line is dropped whole — no partial turn.ended \
             survives: {ops:?}"
        );
        // The prefix is intact AND internally consistent: the surviving
        // ops are the call and its result, so the exchange is CLOSED by the
        // pair — nothing half-applied past the tear. The disjunction's
        // forbidden state is "closed turn without its confessions", and
        // this branch has no closure at all.
        assert!(
            !replayed.has_open_tool_exchange(),
            "the surviving call/result pair must close the exchange, not \
             leave it dangling: {results:?}"
        );
        assert_eq!(
            results.get("call_hung").map(String::as_str),
            Some("Tool execution was interrupted before its result was recorded."),
            "the prefix keeps the synthesized result verbatim: {results:?}"
        );
    }
}
