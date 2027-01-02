// layer: T2
//! O-7 provenance bed — the settle gate's `tool_batch_banked` latch wait.
//!
//! The test below is the batch-4 MUST item O-7: prove that once the settle
//! gate takes a fire turn over on its deadline, it WAITS for the body's
//! batch to bank before it may confess anything, and that the batch the body
//! then banks is the one the wire keeps.
//!
//! **Batch-4 measurement (corrects batch 3's note).** Batch 3 recorded that
//! deleting the wait left the whole suite green; that is no longer true.
//! Re-measured on this branch: deleting the gate's latch wait reddens
//! `should_keep_the_returned_result_when_the_forced_path_confesses_the_hung_call`
//! and `should_keep_the_bodies_real_results_when_the_gate_and_the_body_race_the_settlement`
//! (5/5 runs each, same bed), while the order witness
//! `should_land_the_batch_results_before_the_settlement_confession` stays
//! green (3/3 — it indeed does not exercise the wait). So the wait's MISSING
//! effect is already pinned; this file exists to record that the wait itself
//! still cannot be OBSERVED AS WAITING.
//!
//! ## Why the wait cannot be observed on today's engine
//!
//! Every batch path of `schedule_and_execute` — the single-call fast path,
//! the serial path and the concurrent path — races each call's body against
//! the turn's cancel token. A user stop therefore makes the batch RETURN a
//! synthesized result (a mid-flight confession for a running call, a
//! not-started one for a queued call), the body's future is dropped, and the
//! step's own settle reaches the gate as `SettledWireClosed` BEFORE the
//! gate's deadline elapses. The gate early-returns on that state, so its
//! latch wait — the code path O-7 wants to pin — is unreachable on a real
//! stop, and the "real result already banked" property holds for a reason
//! the test cannot witness.
//!
//! This was measured, not assumed: with a gated `Bash` call held in a serial
//! batch, the gate reported `SettledWireClosed` (never `Pending`) while the
//! process was still running, for every ordering tried. The wait's own
//! liveness is instead pinned indirectly by the two tests named above.
//!
//! ## What closing O-7 needs
//!
//! A forceable-close trigger that does NOT depend on the body returning — the
//! natural candidate is a driver turn (its flow carries the session-halt
//! probe, so the inner gate can close it at a step boundary), or an engine
//! change that lets a body outlive the token race. When that trigger exists,
//! the assertions below are the contract to satisfy.
//!
//! Run it explicitly with `cargo test -p mirri-embedded --lib o7 -- --ignored`
//! on a process of its own (its own binary keeps the spawned shell from
//! colliding with other suites' runtime). CI's R-layer selection excludes it
//! by test name (like the G-30 stubs): red by design until O-7's trigger
//! exists, so it runs only when invoked explicitly.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::hc_halt_zero_call_tests::create_session;
use super::hc_hang_settlement_tests::{HC_SETTLE_DEADLINE_ANCHOR, next_event};
use super::*;

/// The O-7 bed's settle deadline: short, so the gate's forced path is the one
/// under test. Test-scoped — the production constant is untouched.
const O7_SETTLE_DEADLINE: Duration = Duration::from_millis(100);

/// How long the gate must stay silent before the batch banks: several
/// multiples of the settle deadline, well inside the default body cap.
const LATCH_WAIT_WINDOW: Duration = Duration::from_millis(1250);

/// The gated `Bash` call: a local process that does not observe the turn's
/// cancel token (the shape O-7 protects).
const O7_BASH_TOOL: &str = "Bash";
const O7_BASH_CALL_ID: &str = "call_o7_gated_bash";
const O7_BASH_COMMAND: &str = "sleep 30";

/// Given a fire turn whose gated `Bash` call is held with its batch still
/// unbanked, when the settlement is FORCED while the body is held, then no
/// `event.turn.ended` arrives before the release: the gate waits for the
/// body's `tool_batch_banked` latch, and only the release (which lets the
/// body bank) lets the turn close over the banked batch.
#[tokio::test]
#[ignore = "O-7: unreachable on today's engine — every batch path races the body against the cancel token, so the gate never takes over (see the module doc)"]
async fn should_wait_for_the_banked_latch_before_forcing_the_settlement() {
    // Given a session whose first step issues one gated Bash call
    let llm = Arc::new(ScriptedLlm::new());
    let (server, _tmp) = test_server(Some(Arc::new(ScriptedLlmFactory::new(Arc::clone(&llm)))));
    let server = Arc::new(server.with_settle_deadline(O7_SETTLE_DEADLINE));
    let session_id = create_session(&server).await;
    let tool_calls = vec![mirri_core::LlmToolCall {
        id: O7_BASH_CALL_ID.to_string(),
        name: O7_BASH_TOOL.to_string(),
        args: json!({ "command": O7_BASH_COMMAND, "timeout": 600 }),
    }];
    let release = llm.push_gated_tool_use(tool_calls.clone());
    llm.push_text("done");
    let mut events = server.subscribe_events().await.expect("subscribe events");
    let fired = server
        .call_method(
            "prompt",
            json!({
                "sessionId": &session_id,
                "input": [{ "type": "text", "text": "run the gated bash" }],
                "mode": "fire",
            }),
        )
        .await
        .expect("the fire-mode prompt is accepted");
    let turn_id = fired["turn_id"]
        .as_str()
        .expect("prompt returns the turn id")
        .to_string();

    // And it is registered in flight before anything stops it
    let armed_deadline = tokio::time::Instant::now() + HC_SETTLE_DEADLINE_ANCHOR;
    loop {
        let armed = {
            let turns = server
                .in_flight_turns
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            turns
                .keys()
                .any(|key| key.starts_with(&format!("{session_id}:")))
        };
        if armed {
            break;
        }
        assert!(
            tokio::time::Instant::now() < armed_deadline,
            "precondition: the fired turn must be registered in flight"
        );
        tokio::time::sleep(Duration::from_millis(1)).await; // hygiene-allow: bounded poll for the fire dispatch's own admission (an asynchronous registration with no notification)
    }

    // When the gated reply is released, the step dispatches Bash and parks
    // inside its body (a running process)
    release.send(()).expect("the gated reply is still waiting");
    let session = server
        .session_manager()
        .get_session(&SessionId::new(&session_id))
        .await
        .expect("session stays live");
    let memory = {
        let agent = resolve_session_agent(&session, Some("main"))
            .await
            .expect("the main agent is live");
        agent.context_memory()
    };
    let started = next_event(
        &mut events,
        "event.tool.call.started",
        HC_SETTLE_DEADLINE_ANCHOR,
    )
    .await
    .expect("the Bash call is dispatched once the reply is released");
    assert_eq!(
        started["toolCallId"], O7_BASH_CALL_ID,
        "started: {started:?}"
    );
    let open_deadline = tokio::time::Instant::now() + HC_SETTLE_DEADLINE_ANCHOR;
    while !memory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .has_open_tool_exchange()
    {
        assert!(
            tokio::time::Instant::now() < open_deadline,
            "precondition: the Bash call must open a tool exchange (it is dispatched)"
        );
        tokio::time::sleep(Duration::from_millis(1)).await; // hygiene-allow: bounded poll for the tool exchange to open (an in-flight tool has no notification for its own dispatch)
    }
    drop(session);

    // And the settlement is FORCED while the body is held
    let forced = force_the_settlement_while_held(&server, &session_id, &turn_id).await;
    assert!(
        forced,
        "precondition: the settlement must be forced while the body is held — \
         on today's engine it is not (the batch settles itself first), which \
         is exactly why this item is open"
    );

    // Then no `turn.ended` arrives while the gate waits for the latch ...
    let early = next_event(&mut events, "event.turn.ended", LATCH_WAIT_WINDOW).await;
    assert!(
        early.is_none(),
        "the forced path must wait for the banked latch, not settle at its \
         deadline: turn.ended arrived early ({early:?})"
    );
    assert!(
        !memory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tool_batch_is_banked(),
        "the gate is waiting because the batch has NOT banked yet"
    );

    // When the body finishes and banks, the turn closes cancelled over it
    // (the real results are the body's, never re-worded).
    let ended = next_event(&mut events, "event.turn.ended", HC_SETTLE_DEADLINE_ANCHOR)
        .await
        .expect("event.turn.ended arrives once the batch is banked");
    assert_eq!(ended["reason"], "cancelled", "params: {ended:?}");
}

/// Drive the settlement's forced path while the tool body is still held.
///
/// Today this cannot be done from the RPC surface (a user stop makes the
/// batch settle itself, see the module doc), so the bed reports `false`
/// rather than pretending. A future engine change (or the driver-turn
/// trigger named in the module doc) replaces this function.
async fn force_the_settlement_while_held(
    server: &EmbeddedServer,
    session_id: &str,
    turn_id: &str,
) -> bool {
    server
        .call_method(
            "message.abort",
            json!({ "sessionId": session_id, "turnId": turn_id }),
        )
        .await
        .expect("message.abort is accepted");
    false
}
