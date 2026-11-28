//! Concurrent execution scheduler.
//!
//! The scheduler manages concurrent execution of tool calls within a single
//! step, based on resource-access conflicts (see [`ToolAccess`]).
//!
//! Rules (matching TypeScript `tool-scheduler.ts`):
//! - Non-conflicting tasks start immediately and run concurrently
//! - Conflicting tasks queue; when an active task finishes, queued tasks are
//!   re-evaluated for eligibility
//! - Results are handed back in provider order (input order), not execution
//!   order
//!
//! A task with [`AccessKind::All`] acts as a global mutex — it serializes all
//! tasks in the batch.

use std::collections::VecDeque;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;

use futures::FutureExt;
use futures::stream::{FuturesUnordered, StreamExt};

use crate::cancel::CancelToken;
use crate::tool::{AccessKind, ExecutableToolContext, ToolAccess, ToolFuture, ToolResult};
use crate::tool_registry::cancellation::{
    CancellationClass, midflight_confession, not_started_confession,
};

// ---------------------------------------------------------------------------
// Cancellation confessions — every wording comes from the factory
// ---------------------------------------------------------------------------
//
// The scheduler never words a cancelled call itself. Each guard below calls
// `cancellation::midflight_confession` / `cancellation::not_started_confession`
// — the engine's single constructor for cancellation narratives
// (`docs/specs/turn-cancellation-and-halt-architecture.md` §4) — so the
// scheduler's race, the scheduler's not-started guards, `ContextMemory`'s
// forced settlement path, and a cooperating tool that settles itself (the MCP
// bridge) cannot drift. The kill class travels on the task
// ([`PendingToolTask::cancellation_class`]), recorded by the execution
// pipeline from the tool's registry origin.

/// A boxed future that yields `(original_index, ToolResult)`.
type IndexedFuture = Pin<Box<dyn Future<Output = (usize, ToolResult)> + Send>>;

/// A pending tool execution task awaiting scheduling.
///
/// Created by the execution pipeline after a tool call passes preflight and
/// prepare. The scheduler decides when to start each task based on
/// [`ToolAccess`] conflict detection.
pub struct PendingToolTask {
    /// The tool call ID, used to map results back to the originating call.
    pub tool_call_id: String,
    /// The tool name (for finalize hook context).
    pub tool_name: String,
    /// The (possibly hook-rewritten) arguments the call runs with (for
    /// finalize hook context).
    pub args: serde_json::Value,
    /// Resource accesses this task will perform (for conflict detection).
    pub accesses: Vec<ToolAccess>,
    /// The execution closure (phase 2 of the two-phase Tool trait).
    pub execute: Box<dyn FnOnce(ExecutableToolContext) -> ToolFuture + Send>,
    /// Execution context (turn ID, tool call ID, cancel token).
    pub ctx: ExecutableToolContext,
    /// Whether to stop scheduling later tool calls in this batch after this
    /// one completes. Used by tools that mutate global state in a way that
    /// invalidates the rest of the batch (e.g. a goal change).
    pub stop_batch_after_this: bool,
    /// The kill mode the engine recorded for this call, from its registry
    /// origin (see [`cancellation_class_for`](crate::tool_registry::cancellation_class_for)).
    /// The scheduler words a mid-flight abandonment from this class; it
    /// describes how the engine stops waiting, never what the tool is.
    pub cancellation_class: CancellationClass,
}

impl std::fmt::Debug for PendingToolTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingToolTask")
            .field("tool_call_id", &self.tool_call_id)
            .field("tool_name", &self.tool_name)
            .field("accesses", &self.accesses)
            .field("stop_batch_after_this", &self.stop_batch_after_this)
            .field("cancellation_class", &self.cancellation_class)
            .finish()
    }
}

/// Execute a batch of tool calls with conflict-aware scheduling.
///
/// Tasks are started concurrently unless their accesses conflict. Conflicting
/// tasks are serialized. Results are returned in the same order as the input
/// (provider order).
///
/// # Conflict resolution
///
/// - If any task has [`AccessKind::All`], the entire batch is executed serially
///   (in provider order).
/// - Otherwise, tasks are started greedily: a task starts if it doesn't
///   conflict with any currently-active task. When a task finishes, queued
///   tasks are re-evaluated.
///
/// # Cancellation
///
/// Every tool future — in all three paths (single task, serial, concurrent) —
/// is raced against `cancel`'s token: once the token fires, the scheduler
/// stops waiting for the in-flight call, hands back a synthetic cancelled
/// result for it (a [`midflight_confession`] of the task's kill class), and
/// never starts a queued call ([`not_started_confession`]). The race is
/// non-biased, so a cooperating tool that completes still wins normally; the
/// token only rescues a call that would otherwise park the whole turn. A call
/// with `stop_batch_after_this` that the token cancelled still counts as
/// completed — the two rules stack, so later pending calls stay unstarted
/// either way.
///
/// # Panics
///
/// If a spawned task panics, the panic is caught and converted into a
/// `ToolResult::error` for that task's slot. Other tasks continue normally.
///
/// # Returns
///
/// A `Vec<(tool_call_id, tool_name, ToolResult)>` in provider order. The
/// `tool_name` is carried through from [`PendingToolTask`] so the finalize
/// hook has full context.
pub async fn schedule_and_execute(
    tasks: Vec<PendingToolTask>,
    cancel: &CancelToken,
) -> Vec<(String, String, serde_json::Value, ToolResult)> {
    let n = tasks.len();
    if n == 0 {
        return Vec::new();
    }

    // Extract tool_call_ids, tool_names, and args before consuming tasks
    // (for result mapping and the finalize hook's input).
    let task_meta: Vec<(String, String, serde_json::Value)> = tasks
        .iter()
        .map(|t| (t.tool_call_id.clone(), t.tool_name.clone(), t.args.clone()))
        .collect();

    // Record which tasks requested `stop_batch_after_this`, keyed by index.
    // When such a task completes, no further tasks are started.
    let stop_after_all: Vec<bool> = tasks.iter().map(|t| t.stop_batch_after_this).collect();

    if n == 1 {
        let task = tasks.into_iter().next().expect("n == 1");
        let (call_id, name, args) = task_meta.into_iter().next().expect("n == 1");
        let result = execute_task(task, cancel).await;
        return vec![(call_id, name, args, result)];
    }

    // Check if any task has AccessKind::All (global mutex → serialize all).
    let all_conflict = tasks
        .iter()
        .any(|t| t.accesses.iter().any(|a| a.kind == AccessKind::All));

    if all_conflict {
        // Execute serially in provider order. Two rules decide whether a
        // task starts at all: the batch may have been stopped (a prior
        // `stop_batch_after_this`), or the turn may have been cancelled —
        // either way the call is not started and gets a synthetic result.
        // The two are checked separately so each skip says why it happened.
        let mut results = Vec::with_capacity(n);
        let mut batch_stopped = false;
        for (i, task) in tasks.into_iter().enumerate() {
            if batch_stopped {
                // Task was not started due to batch stop — record a synthetic
                // error result so the caller knows it was skipped.
                results.push(ToolResult::error(
                    "Tool execution skipped: a prior tool in this batch set stop_batch_after_this",
                ));
                continue;
            }
            if cancel.is_cancelled() {
                // Task was not started because the turn was cancelled — never
                // start work for a turn that already gave up on this step.
                results.push(not_started_confession());
                continue;
            }
            let stop_after = stop_after_all[i];
            let result = execute_task(task, cancel).await;
            results.push(result);
            if stop_after {
                batch_stopped = true;
            }
        }
        return results
            .into_iter()
            .zip(task_meta)
            .map(|(result, (id, name, args))| (id, name, args, result))
            .collect();
    }

    // General case: greedy concurrent scheduling with conflict detection.
    let mut results: Vec<Option<ToolResult>> = vec![None; n];

    let mut pending: VecDeque<(usize, PendingToolTask)> = tasks.into_iter().enumerate().collect();
    let mut active: FuturesUnordered<IndexedFuture> = FuturesUnordered::new();
    let mut active_accesses: Vec<(usize, Vec<ToolAccess>)> = Vec::new();
    // Whether a completed task requested stopping the rest of the batch.
    // Once set, no new tasks are started; already-running tasks complete.
    let mut batch_stopped = false;
    // Whether the turn's cancel token has been observed. From then on no
    // pending task is started: the remaining ones are drained below into
    // synthetic not-started results instead of being left to the
    // `unwrap_or_else` fallback (which would hide a scheduler bug).
    let mut cancelled = false;

    loop {
        // Observe cancellation on every iteration, before either start rule is
        // consulted: a turn that is cancelled stays cancelled, so this cannot
        // be masked by a concurrently-set `batch_stopped` (both can be true,
        // and the drain below must know that the user stopped the turn).
        if cancel.is_cancelled() {
            cancelled = true;
        }
        // Start as many pending tasks as possible (greedy), unless the batch
        // was stopped by a prior task's `stop_batch_after_this` or the turn
        // was cancelled — either rule forbids starting.
        if !batch_stopped && !cancelled {
            let mut still_pending = VecDeque::new();
            while let Some((idx, task)) = pending.pop_front() {
                let conflicts = active_accesses
                    .iter()
                    .any(|(_, a)| ToolAccess::conflicts(&task.accesses, a));

                if conflicts {
                    still_pending.push_back((idx, task));
                } else {
                    let accesses = task.accesses.clone();
                    let execute = task.execute;
                    let ctx = task.ctx;
                    let tool_call_id = task.tool_call_id;
                    let cancellation_class = task.cancellation_class;
                    // The race waits on the batch-level token this call was
                    // given — never on `ctx.cancel`, which a fixture or a
                    // later refactor may leave pointing at a different
                    // cancellation source.
                    let task_cancel = cancel.clone();

                    let fut: IndexedFuture = Box::pin(async move {
                        let tool_future = execute_with_panic_safety(execute, ctx, &tool_call_id);
                        let result =
                            race_cancellation(tool_future, &task_cancel, cancellation_class).await;
                        (idx, result)
                    });
                    active.push(fut);
                    active_accesses.push((idx, accesses));
                }
            }
            pending = still_pending;
        }

        if active.is_empty() {
            // No active tasks and no tasks can start — we're done. Any task
            // still queued can only exist because the batch stopped or the
            // turn was cancelled, and is drained below.
            break;
        }

        // Wait for the next task to complete.
        match active.next().await {
            Some((idx, result)) => {
                results[idx] = Some(result);
                active_accesses.retain(|(i, _)| *i != idx);

                // If this task requested stopping the batch, prevent any
                // remaining pending tasks from starting. Already-active tasks
                // are allowed to finish.
                if stop_after_all[idx] {
                    batch_stopped = true;
                }
            }
            None => {
                // FuturesUnordered is empty — break to avoid infinite loop.
                break;
            }
        }
    }

    // Drain whatever the loop left queued. A task still queued after the
    // loop can only be there for a reason that forbids starting it: the
    // batch was stopped (`stop_batch_after_this`) or the turn was cancelled.
    //
    // Cancellation is read fresh here, not taken from the loop's `cancelled`
    // flag: the token may have fired on the last iteration, after the loop
    // had already stopped starting for the *other* reason. When both reasons
    // hold, cancellation wins the wording — it is the user-level stop, and
    // reporting it as "a prior tool set stop_batch_after_this" would blame
    // the tool for the user's action.
    let drain_cancelled = cancelled || cancel.is_cancelled();
    for (idx, _task) in pending {
        results[idx] = Some(if drain_cancelled {
            not_started_confession()
        } else {
            ToolResult::error(
                "Tool execution skipped: a prior tool in this batch set stop_batch_after_this",
            )
        });
    }

    // Assemble results in provider order. Every slot was filled above or by
    // a completed task, so this fallback is a scheduler-invariant guard, not
    // the cancellation path.
    //
    // batch-3 must-test 2: in a cancelled batch this fallback is structurally
    // unreachable — a `None` slot can only belong to the `pending` queue, and
    // the drain above fills every queued slot (not-started confession when
    // cancelled, batch-stop error otherwise). The concurrent-cancellation
    // tests pin that no settled slot ever carries this wording; if one does,
    // it is a scheduler bug, not a cancellation outcome, and must be fixed
    // here rather than reworded.
    results
        .into_iter()
        .zip(task_meta)
        .map(|(opt_result, (id, name, args))| {
            let result = opt_result.unwrap_or_else(|| {
                ToolResult::error("Tool execution was not started (scheduler anomaly)")
            });
            (id, name, args, result)
        })
        .collect()
}

/// Execute a single task by calling its execute closure with the context,
/// racing the turn's cancel token against the tool future.
///
/// A cancellation observed on entry short-circuits to
/// [`not_started_confession`] without polling the tool future at all —
/// the call never begins. This mirrors the loop-top guards at the serial and
/// concurrent call sites, and closes the last window in which an
/// already-cancelled turn could still trigger a tool's first poll.
///
/// The tool's `execute` future is wrapped with [`catch_unwind`] so that a
/// panic inside the tool is converted into a [`ToolResult::error`] rather than
/// propagating through the scheduler and aborting the entire turn. This
/// fulfills the panic-safety contract documented on [`schedule_and_execute`].
///
/// [`catch_unwind`]: futures::FutureExt::catch_unwind
async fn execute_task(task: PendingToolTask, cancel: &CancelToken) -> ToolResult {
    if cancel.is_cancelled() {
        return not_started_confession();
    }
    let PendingToolTask {
        execute,
        ctx,
        tool_call_id,
        cancellation_class,
        ..
    } = task;
    let tool_future = execute_with_panic_safety(execute, ctx, &tool_call_id);
    race_cancellation(tool_future, cancel, cancellation_class).await
}

/// Race [`execute_with_panic_safety`] against the turn's cancel token.
///
/// Once the token fires this stops waiting for the tool and resolves to a
/// synthetic cancelled result (the task's [`midflight_confession`]), so the
/// tool call's engine-recorded class decides the wording and a tool
/// that never returns cannot hold the turn hostage. Dropping the tool future
/// here is the whole cancellation: tools do not observe it, so a tool that
/// needs to release external state must do so inside its own future (the MCP
/// bridge races its request internally — the scheduler's drop cannot send a
/// `notifications/cancelled` nor reclaim its in-flight count).
///
/// # The race spec (read before relying on this)
///
/// The `select!` is non-biased: both branches are polled, in random order,
/// and **when both are ready in the same poll the winner is random**. So:
///
/// - A tool that finishes *before* the token fires wins normally, as it
///   would without the race.
/// - A tool that finishes *in the same instant* the token fires is NOT
///   guaranteed to have its result kept — the cancel branch may be polled
///   first and the completed result discarded. That is accepted: the turn is
///   being cancelled, and the caller has already stopped waiting for it.
/// - Cancelling a live tool may still have polled its future at least once
///   (the race resolves settlement timing, **not zero side effects**). A
///   tool that must not begin work at all relies on the entry guard in
///   [`execute_task`] and the loop-top guards, not on this race.
///
/// Cleaning up the race is automatic — the tool future and the
/// `cancelled()` watcher are dropped with it.
async fn race_cancellation(
    tool_future: impl Future<Output = ToolResult>,
    cancel: &CancelToken,
    cancellation_class: CancellationClass,
) -> ToolResult {
    // `token()` clones the `CancellationToken`, so hoisting it out of the
    // `select!` gives the cancel branch a value that outlives the macro's
    // desugaring.
    let token = cancel.token();
    tokio::select! {
        result = tool_future => result,
        _ = token.cancelled() => midflight_confession(cancellation_class),
    }
}

/// Wrap a tool's execute future with panic-safety.
///
/// If the tool future panics, [`catch_unwind`] captures the panic payload and
/// we convert it into a [`ToolResult::error`] so the caller (scheduler) is
/// unaffected. The panic message is extracted from the `Box<dyn Any + Send>`
/// payload if possible; otherwise a generic message is used.
///
/// [`catch_unwind`]: futures::FutureExt::catch_unwind
async fn execute_with_panic_safety(
    execute: Box<dyn FnOnce(ExecutableToolContext) -> ToolFuture + Send>,
    ctx: ExecutableToolContext,
    tool_call_id: &str,
) -> ToolResult {
    let future = execute(ctx);
    match AssertUnwindSafe(future).catch_unwind().await {
        Ok(result) => result,
        Err(panic_payload) => {
            let message = panic_payload
                .downcast_ref::<&'static str>()
                .copied()
                .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("(no panic message)");
            let message = match crate::panic_capture::take_last_panic_location() {
                Some(location) => format!("{message} (panic at {location})"),
                None => message.to_string(),
            };
            ToolResult::error(format!("Tool '{}' panicked: {}", tool_call_id, message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{ExecutionPlan, ToolExecution, ToolInputDisplay};
    use crate::tool_registry::{CANCELLED_BY_USER_STOP_NOTE, CancellationClass};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A helper to create a pending task with given accesses and a result string.
    fn make_task(
        tool_call_id: &str,
        accesses: Vec<ToolAccess>,
        result_text: &str,
    ) -> PendingToolTask {
        let result_text = result_text.to_string();
        let ctx = ExecutableToolContext {
            approval_metadata: None,
            wait_registry: None,
            turn_id: "test-turn".to_string(),
            tool_call_id: tool_call_id.to_string(),
            cancel: CancelToken::new(),
            progress: crate::tool::ToolProgressHandle::default(),
            turn_origin: Default::default(),
        };
        PendingToolTask {
            tool_call_id: tool_call_id.to_string(),
            tool_name: "TestTool".to_string(),
            args: serde_json::json!({}),
            accesses,
            execute: Box::new(move |_ctx| {
                Box::pin(async move { ToolResult::success(result_text) })
            }),
            ctx,
            stop_batch_after_this: false,
            cancellation_class: CancellationClass::Generic,
        }
    }

    /// A gate the test opens explicitly: an executed task increments the
    /// concurrency counter, then parks until the test releases it — task
    /// overlap becomes a fact the test observes before releasing, not a
    /// bet on how long a fixed delay keeps tasks inside the window.
    struct ExecutionGate {
        permits: tokio::sync::Semaphore,
    }

    impl ExecutionGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                permits: tokio::sync::Semaphore::new(0),
            })
        }

        /// Let `n` parked tasks leave the execute body.
        fn release(&self, n: usize) {
            self.permits.add_permits(n);
        }
    }

    /// A helper to create a task that parks on the test's gate, to test
    /// concurrency. The counter/max bookkeeping is unchanged from the old
    /// delay-based helper: entry increments, exit decrements, `max` records
    /// the high-water mark.
    fn make_delayed_task(
        tool_call_id: &str,
        accesses: Vec<ToolAccess>,
        gate: Arc<ExecutionGate>,
        counter: Arc<AtomicUsize>,
        max_concurrent: Arc<AtomicUsize>,
    ) -> PendingToolTask {
        let ctx = ExecutableToolContext {
            approval_metadata: None,
            wait_registry: None,
            turn_id: "test-turn".to_string(),
            tool_call_id: tool_call_id.to_string(),
            cancel: CancelToken::new(),
            progress: crate::tool::ToolProgressHandle::default(),
            turn_origin: Default::default(),
        };
        let result_text = tool_call_id.to_string();
        PendingToolTask {
            tool_call_id: tool_call_id.to_string(),
            tool_name: "DelayedTool".to_string(),
            args: serde_json::json!({}),
            accesses,
            execute: Box::new(move |_ctx| {
                Box::pin(async move {
                    let current = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    max_concurrent.fetch_max(current, Ordering::SeqCst);

                    let _permit = gate.permits.acquire().await.expect("the gate opens");

                    counter.fetch_sub(1, Ordering::SeqCst);
                    ToolResult::success(result_text)
                })
            }),
            ctx,
            stop_batch_after_this: false,
            cancellation_class: CancellationClass::Generic,
        }
    }

    fn read_access(path: &str) -> ToolAccess {
        ToolAccess {
            kind: AccessKind::File,
            path: Some(path.to_string()),
            operation: crate::tool::AccessOperation::Read,
        }
    }

    fn write_access(path: &str) -> ToolAccess {
        ToolAccess {
            kind: AccessKind::File,
            path: Some(path.to_string()),
            operation: crate::tool::AccessOperation::Write,
        }
    }

    fn all_access() -> ToolAccess {
        ToolAccess {
            kind: AccessKind::All,
            path: None,
            operation: crate::tool::AccessOperation::ReadWrite,
        }
    }

    #[tokio::test]
    async fn should_return_no_results_when_batch_is_empty() {
        let cancel = CancelToken::new();
        let results = schedule_and_execute(Vec::new(), &cancel).await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn should_return_task_result_when_batch_has_single_task() {
        let cancel = CancelToken::new();
        let tasks = vec![make_task("call-1", vec![], "result-1")];
        let results = schedule_and_execute(tasks, &cancel).await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "call-1");
        match &results[0].3.output {
            crate::tool::ToolOutput::Text(s) => assert_eq!(s, "result-1"),
            _ => panic!("expected text output"),
        }
    }

    #[tokio::test]
    async fn should_execute_tasks_concurrently_when_accesses_do_not_conflict() {
        let cancel = CancelToken::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let gate = ExecutionGate::new();

        let tasks = vec![
            make_delayed_task(
                "read-1",
                vec![read_access("/a/b")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "read-2",
                vec![read_access("/a/b")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "read-3",
                vec![read_access("/a/b")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
        ];

        let (results, ()) = tokio::join!(schedule_and_execute(tasks, &cancel), async {
            // All three conflict-free tasks must be admitted together
            // before any of them is allowed to finish — the overlap is
            // observed, then released, not raced against a delay.
            mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 3).then_some(()),
            )
            .await
            .expect("all three conflict-free tasks run concurrently");
            gate.release(3);
        });

        // Results in provider order
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].0, "read-1");
        assert_eq!(results[1].0, "read-2");
        assert_eq!(results[2].0, "read-3");

        // All three ran concurrently (max_concurrent >= 2)
        let max = max_concurrent.load(Ordering::SeqCst);
        assert!(
            max >= 2,
            "expected at least 2 concurrent tasks, got {}",
            max
        );
    }

    #[tokio::test]
    async fn should_serialize_tasks_when_writes_conflict_on_same_path() {
        let cancel = CancelToken::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let gate = ExecutionGate::new();

        let tasks = vec![
            make_delayed_task(
                "write-1",
                vec![write_access("/same/path")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "write-2",
                vec![write_access("/same/path")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
        ];

        let (results, ()) = tokio::join!(schedule_and_execute(tasks, &cancel), async {
            // The first writer parks inside execute; while it holds the
            // lane, the conflicting second writer must never enter —
            // the bounded window is the negative proof, then release.
            mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 1).then_some(()),
            )
            .await
            .expect("the first writer enters execute");
            let overlapped = mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_millis(200),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 2).then_some(()),
            )
            .await;
            assert!(
                overlapped.is_err(),
                "conflicting writes must serialize (no second entry while the first parks)"
            );
            gate.release(2);
        });

        // Results in provider order
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "write-1");
        assert_eq!(results[1].0, "write-2");

        // Tasks were serialized (max_concurrent == 1)
        let max = max_concurrent.load(Ordering::SeqCst);
        assert_eq!(
            max, 1,
            "expected serialized execution (max_concurrent=1), got {}",
            max
        );
    }

    #[tokio::test]
    async fn should_run_concurrently_when_writes_target_disjoint_paths() {
        let cancel = CancelToken::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let gate = ExecutionGate::new();

        let tasks = vec![
            make_delayed_task(
                "write-a",
                vec![write_access("/path/a")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "write-b",
                vec![write_access("/path/b")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
        ];

        let (results, ()) = tokio::join!(schedule_and_execute(tasks, &cancel), async {
            // Disjoint writes must be admitted together before release
            mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 2).then_some(()),
            )
            .await
            .expect("disjoint writes run concurrently");
            gate.release(2);
        });

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "write-a");
        assert_eq!(results[1].0, "write-b");

        let max = max_concurrent.load(Ordering::SeqCst);
        assert!(
            max >= 2,
            "expected concurrent execution, got max_concurrent={}",
            max
        );
    }

    #[tokio::test]
    async fn should_serialize_everything_when_task_has_all_access() {
        let cancel = CancelToken::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let gate = ExecutionGate::new();

        let tasks = vec![
            make_delayed_task(
                "all-1",
                vec![all_access()],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "read-1",
                vec![read_access("/some/path")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "read-2",
                vec![read_access("/other/path")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
        ];

        let (results, ()) = tokio::join!(schedule_and_execute(tasks, &cancel), async {
            // The global-mutex task parks first; while it holds the
            // lane, no other task may enter — bounded negative proof,
            // then release the whole batch.
            mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 1).then_some(()),
            )
            .await
            .expect("the all-access task enters execute");
            let overlapped = mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_millis(200),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 2).then_some(()),
            )
            .await;
            assert!(
                overlapped.is_err(),
                "the all-access mutex serializes the whole batch"
            );
            gate.release(3);
        });

        assert_eq!(results.len(), 3);
        // Results in provider order
        assert_eq!(results[0].0, "all-1");
        assert_eq!(results[1].0, "read-1");
        assert_eq!(results[2].0, "read-2");

        // Everything serialized
        let max = max_concurrent.load(Ordering::SeqCst);
        assert_eq!(
            max, 1,
            "expected full serialization, got max_concurrent={}",
            max
        );
    }

    #[tokio::test]
    async fn should_partially_serialize_when_some_tasks_conflict() {
        let cancel = CancelToken::new();
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let gate = ExecutionGate::new();

        // Task 0: write to /a — conflicts with task 1 (write to /a)
        // Task 1: write to /a — conflicts with task 0
        // Task 2: read from /b — no conflict with either
        let tasks = vec![
            make_delayed_task(
                "write-a-1",
                vec![write_access("/a")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "write-a-2",
                vec![write_access("/a")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
            make_delayed_task(
                "read-b",
                vec![read_access("/b")],
                Arc::clone(&gate),
                Arc::clone(&counter),
                Arc::clone(&max_concurrent),
            ),
        ];

        let (results, ()) = tokio::join!(schedule_and_execute(tasks, &cancel), async {
            // The writer and the disjoint reader must be admitted
            // together (partial overlap)…
            mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_secs(5),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 2).then_some(()),
            )
            .await
            .expect("the disjoint reader runs beside the first writer");
            // …while the conflicting second write never enters (bounded
            // negative proof), then the whole batch is released.
            let all_three = mirri_test_support::wait_for::wait_for_async(
                std::time::Duration::from_millis(200),
                std::time::Duration::from_millis(10),
                || (counter.load(Ordering::SeqCst) >= 3).then_some(()),
            )
            .await;
            assert!(
                all_three.is_err(),
                "the conflicting second write must wait for the first"
            );
            gate.release(3);
        });

        assert_eq!(results.len(), 3);
        assert_eq!(results[0].0, "write-a-1");
        assert_eq!(results[1].0, "write-a-2");
        assert_eq!(results[2].0, "read-b");

        // At least 2 concurrent at some point (task 0+2 or task 1+2)
        let max = max_concurrent.load(Ordering::SeqCst);
        assert!(
            max >= 2,
            "expected partial concurrency, got max_concurrent={}",
            max
        );
        // But not all 3 at once (two writes conflict)
        assert!(
            max < 3,
            "expected at most 2 concurrent, got max_concurrent={}",
            max
        );
    }

    /// A helper to create a task that panics during execution.
    fn make_panicking_task(tool_call_id: &str) -> PendingToolTask {
        let ctx = ExecutableToolContext {
            approval_metadata: None,
            wait_registry: None,
            turn_id: "test-turn".to_string(),
            tool_call_id: tool_call_id.to_string(),
            cancel: CancelToken::new(),
            progress: crate::tool::ToolProgressHandle::default(),
            turn_origin: Default::default(),
        };
        PendingToolTask {
            tool_call_id: tool_call_id.to_string(),
            tool_name: "PanickingTool".to_string(),
            args: serde_json::json!({}),
            accesses: vec![],
            execute: Box::new(move |_ctx| {
                Box::pin(async move {
                    panic!("intentional test panic from PanickingTool");
                })
            }),
            ctx,
            stop_batch_after_this: false,
            cancellation_class: CancellationClass::Generic,
        }
    }

    /// A helper to create a task that records how many times it was entered
    /// and returns immediately — the "was this ever started?" probe for a
    /// queued call that must not start after cancellation.
    fn make_counting_task(
        tool_call_id: &str,
        entered: Arc<AtomicUsize>,
        result_text: &str,
    ) -> PendingToolTask {
        let result_text = result_text.to_string();
        let ctx = ExecutableToolContext {
            approval_metadata: None,
            wait_registry: None,
            turn_id: "test-turn".to_string(),
            tool_call_id: tool_call_id.to_string(),
            cancel: CancelToken::new(),
            progress: crate::tool::ToolProgressHandle::default(),
            turn_origin: Default::default(),
        };
        PendingToolTask {
            tool_call_id: tool_call_id.to_string(),
            tool_name: "CountingTool".to_string(),
            args: serde_json::json!({}),
            accesses: vec![write_access("/hang")],
            execute: Box::new(move |_ctx| {
                let entered = Arc::clone(&entered);
                Box::pin(async move {
                    entered.fetch_add(1, Ordering::SeqCst);
                    ToolResult::success(result_text)
                })
            }),
            ctx,
            stop_batch_after_this: false,
            cancellation_class: CancellationClass::Generic,
        }
    }

    /// Assert the result carries the mid-flight confession for `class` — the
    /// factory's exact text, which IS the contract (D-M3): the settlement
    /// path must not word a cancelled call on its own.
    fn assert_cancelled_midflight(result: &ToolResult, class: CancellationClass) {
        assert!(result.is_error, "a cancelled call must be an error result");
        assert_eq!(
            result.note.as_deref(),
            Some(CANCELLED_BY_USER_STOP_NOTE),
            "a synthetic confession carries the interruption-source note"
        );
        let expected = midflight_confession(class);
        match &expected.output {
            crate::tool::ToolOutput::Text(t) => assert_text(result, t),
            _ => panic!("the factory words confessions as text"),
        }
    }

    /// Assert the result carries the factory's not-started confession.
    fn assert_cancelled_not_started(result: &ToolResult) {
        assert!(result.is_error, "a cancelled call must be an error result");
        assert_eq!(result.note.as_deref(), Some(CANCELLED_BY_USER_STOP_NOTE));
        let expected = not_started_confession();
        match &expected.output {
            crate::tool::ToolOutput::Text(t) => assert_text(result, t),
            _ => panic!("the factory words confessions as text"),
        }
    }

    /// A hanging task whose engine-recorded kill mode is `class` — the
    /// fixture shape for "the scheduler words the confession by class".
    fn make_hanging_task_of_class(
        tool_call_id: &str,
        class: CancellationClass,
    ) -> (PendingToolTask, Arc<tokio::sync::Notify>) {
        let (mut task, dispatched) = make_hanging_task(tool_call_id);
        task.cancellation_class = class;
        (task, dispatched)
    }

    #[tokio::test]
    async fn should_word_the_confession_by_the_tasks_kill_class_when_it_is_abandoned_mid_flight() {
        // Given three hung calls, one per kill class, each in its own batch
        for class in [
            CancellationClass::Network,
            CancellationClass::LocalProcess,
            CancellationClass::Generic,
        ] {
            let cancel = CancelToken::new();
            let (task, dispatched) = make_hanging_task_of_class("hang", class);
            let batch = tokio::spawn({
                let cancel = cancel.clone();
                async move { schedule_and_execute(vec![task], &cancel).await }
            });
            cancel_after_dispatch(&cancel, dispatched);

            // When the turn's stop abandons the call mid-flight
            let results = tokio::time::timeout(std::time::Duration::from_secs(5), batch)
                .await
                .expect("the cancelled batch returns promptly")
                .expect("the scheduler task does not panic");

            // Then the confession is the factory's wording FOR THAT CLASS —
            // the class the execution pipeline recorded, not a neutral string
            assert_cancelled_midflight(&results[0].3, class);
        }
    }

    fn assert_text(result: &ToolResult, expected: &str) {
        match &result.output {
            crate::tool::ToolOutput::Text(s) => assert_eq!(s, expected),
            other => panic!("expected text output {expected:?}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn should_return_error_result_when_single_task_panics() {
        let cancel = CancelToken::new();
        let tasks = vec![make_panicking_task("panic-1")];
        let results = schedule_and_execute(tasks, &cancel).await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "panic-1");
        assert!(
            results[0].3.is_error,
            "panicking task should produce an error result, not propagate the panic"
        );
        if let crate::tool::ToolOutput::Text(s) = &results[0].3.output {
            assert!(
                s.contains("panicked"),
                "error message should mention the panic, got: {}",
                s
            );
        } else {
            panic!("expected text output for panic error");
        }
    }

    #[tokio::test]
    async fn should_not_affect_other_tasks_when_one_task_panics() {
        let cancel = CancelToken::new();
        let tasks = vec![
            make_task("call-1", vec![], "result-1"),
            make_panicking_task("panic-1"),
            make_task("call-2", vec![], "result-2"),
        ];
        let results = schedule_and_execute(tasks, &cancel).await;

        assert_eq!(results.len(), 3);
        // All results present in provider order.
        assert_eq!(results[0].0, "call-1");
        assert_eq!(results[1].0, "panic-1");
        assert_eq!(results[2].0, "call-2");

        // Non-panicking tasks succeed normally.
        match &results[0].3.output {
            crate::tool::ToolOutput::Text(s) => assert_eq!(s, "result-1"),
            _ => panic!("expected text output for call-1"),
        }
        match &results[2].3.output {
            crate::tool::ToolOutput::Text(s) => assert_eq!(s, "result-2"),
            _ => panic!("expected text output for call-2"),
        }

        // Panicking task produces an error result.
        assert!(
            results[1].3.is_error,
            "panicking task should produce an error result"
        );
    }

    #[tokio::test]
    async fn should_catch_panic_when_task_runs_in_all_access_batch() {
        let cancel = CancelToken::new();
        let tasks = vec![
            make_panicking_task("panic-all"),
            make_task("call-1", vec![all_access()], "result-1"),
        ];
        let results = schedule_and_execute(tasks, &cancel).await;

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "panic-all");
        assert_eq!(results[1].0, "call-1");
        assert!(results[0].3.is_error, "panicking task should error");
        assert!(
            !results[1].3.is_error,
            "non-panicking task should succeed despite sibling panic"
        );
    }

    /// A task that never returns, plus the handle every cancellation test
    /// uses to know it has actually been **dispatched**: the returned
    /// `Notify` is notified from inside the task's `execute` closure, i.e. at
    /// the exact moment the scheduler admits it (not a guessed delay).
    ///
    /// The execute closure returns a `pending()` future, so once dispatched
    /// the task parks forever — the stand-in for a tool that would otherwise
    /// hold the whole turn hostage.
    fn make_hanging_task(tool_call_id: &str) -> (PendingToolTask, Arc<tokio::sync::Notify>) {
        let dispatched = Arc::new(tokio::sync::Notify::new());
        let signal = Arc::clone(&dispatched);
        let ctx = ExecutableToolContext {
            approval_metadata: None,
            wait_registry: None,
            turn_id: "test-turn".to_string(),
            tool_call_id: tool_call_id.to_string(),
            cancel: CancelToken::new(),
            progress: crate::tool::ToolProgressHandle::default(),
            turn_origin: Default::default(),
        };
        let task = PendingToolTask {
            tool_call_id: tool_call_id.to_string(),
            tool_name: "HangingTool".to_string(),
            args: serde_json::json!({}),
            accesses: vec![write_access("/hang")],
            execute: Box::new(move |_ctx| {
                signal.notify_one();
                Box::pin(std::future::pending::<ToolResult>())
            }),
            ctx,
            stop_batch_after_this: false,
            cancellation_class: CancellationClass::Generic,
        };
        (task, dispatched)
    }

    /// Cancel `cancel` from a separate task the way a real turn does — the
    /// user's stop arrives from outside the code awaiting the tool batch.
    ///
    /// The sibling task waits for the batch to **dispatch** the hung call
    /// (`dispatched`, notified from that task's `execute` closure) and only
    /// then cancels: the cancellation is condition-driven, never a guessed
    /// delay. It is detached (fire-and-forget) so the driving task is the
    /// one waiting on the batch; the 5s bound is the backstop that fails the
    /// test loudly if the dispatch never happens.
    fn cancel_after_dispatch(cancel: &CancelToken, dispatched: Arc<tokio::sync::Notify>) {
        tokio::spawn({
            let cancel = cancel.clone();
            async move {
                tokio::time::timeout(std::time::Duration::from_secs(5), dispatched.notified())
                    .await
                    .expect("the hung task is dispatched before the backstop");
                cancel.cancel();
            }
        });
    }

    #[tokio::test]
    async fn should_return_cancelled_result_when_a_single_task_is_in_flight_at_cancellation() {
        // Given one task that never returns, and a token a sibling task
        // cancels while the batch is parked on it
        let cancel = CancelToken::new();
        let (task, dispatched) = make_hanging_task("hang-1");
        let batch = tokio::spawn({
            let cancel = cancel.clone();
            async move { schedule_and_execute(vec![task], &cancel).await }
        });
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch runs
        let results = tokio::time::timeout(std::time::Duration::from_secs(5), batch)
            .await
            .expect("the cancelled batch returns promptly")
            .expect("the scheduler task does not panic");

        // Then the single call carries the mid-flight cancelled result
        // instead of holding the turn until the hang resolves
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "hang-1");
        assert_cancelled_midflight(&results[0].3, CancellationClass::Generic);
    }

    #[tokio::test]
    async fn should_race_the_batch_token_when_the_task_context_carries_a_different_source() {
        // Given a concurrent (n >= 2) batch — the only shape that reaches the
        // greedy path — whose hung task carries its OWN context token, a
        // separate never-firing source (a fixture shape, and a future
        // refactor's, in which `ctx.cancel` is NOT the batch token)
        let cancel = CancelToken::new();
        let (mut hung, dispatched) = make_hanging_task("hang-1");
        hung.ctx.cancel = CancelToken::new();
        let tasks = vec![
            make_task("fast-1", vec![read_access("/fast")], "fast-result"),
            hung,
        ];
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch runs and the token passed to the scheduler fires
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schedule_and_execute(tasks, &cancel),
        )
        .await
        .expect("the batch is cancelled by the token it was given");

        // Then the hung call is cancelled — the race waits on the batch-level
        // source, not on the task's own context token
        assert_eq!(results.len(), 2);
        assert_text(&results[0].3, "fast-result");
        assert_cancelled_midflight(&results[1].3, CancellationClass::Generic);
    }

    #[tokio::test]
    async fn should_return_promptly_with_cancelled_results_when_the_cancel_token_fires_mid_batch() {
        // Given a batch of a fast task and a never-returning task that do not
        // conflict (both run concurrently)
        let cancel = CancelToken::new();
        let (hung, dispatched) = make_hanging_task("hang-1");
        let tasks = vec![
            make_task("fast-1", vec![read_access("/fast")], "fast-result"),
            hung,
        ];
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch runs and the token fires with the hung call in
        // flight
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schedule_and_execute(tasks, &cancel),
        )
        .await
        .expect("the cancelled batch returns promptly");

        // Then the hung call carries the mid-flight cancelled result, the
        // fast sibling keeps its real one
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "fast-1");
        assert_eq!(results[1].0, "hang-1");
        assert_text(&results[0].3, "fast-result");
        assert_cancelled_midflight(&results[1].3, CancellationClass::Generic);
    }

    #[tokio::test]
    async fn should_not_start_queued_tasks_after_the_cancel_token_fires() {
        // Given two conflicting writers (so the second COULD queue behind the
        // first) and the first never returns
        let cancel = CancelToken::new();
        let queued_entered = Arc::new(AtomicUsize::new(0));
        let (hung, dispatched) = make_hanging_task("hang-write");
        let tasks = vec![
            hung,
            make_counting_task("queued-write", Arc::clone(&queued_entered), "queued-result"),
        ];
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch runs and the token fires with the first writer in
        // flight
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schedule_and_execute(tasks, &cancel),
        )
        .await
        .expect("the cancelled batch returns promptly");

        // Then the in-flight call is cancelled mid-flight and the queued call
        // is reported as never started. It never entered execute, and not
        // because the scheduler queued it behind a held write lock: the stop
        // was already visible when the runner prepared that call, so
        // `prepare_tool_call`'s cancellation guard settled it as the
        // not-started confession before any admission decision — which is why
        // the counter below reads exactly 1 (only the first writer ran).
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "hang-write");
        assert_eq!(results[1].0, "queued-write");
        assert_cancelled_midflight(&results[0].3, CancellationClass::Generic);
        assert_cancelled_not_started(&results[1].3);
        assert_eq!(
            queued_entered.load(Ordering::SeqCst),
            0,
            "the queued task must never enter execute after cancellation"
        );
    }

    #[tokio::test]
    async fn should_keep_the_real_result_when_a_task_completes_before_cancellation() {
        // Given a batch whose tasks all complete, and a token that is not
        // cancelled at all (the cooperating path)
        let cancel = CancelToken::new();
        let tasks = vec![
            make_task("call-1", vec![], "result-1"),
            make_task("call-2", vec![read_access("/c")], "result-2"),
        ];

        // When the batch runs to completion
        let results = schedule_and_execute(tasks, &cancel).await;

        // Then every call keeps its real result — the race never pre-empts a
        // tool that finishes normally
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "call-1");
        assert_eq!(results[1].0, "call-2");
        assert_text(&results[0].3, "result-1");
        assert_text(&results[1].3, "result-2");
    }

    #[tokio::test]
    async fn should_not_start_any_task_when_a_concurrent_batch_starts_already_cancelled() {
        // Given a non-conflicting batch and a token cancelled before the
        // batch is scheduled
        let cancel = CancelToken::new();
        cancel.cancel();
        let tasks = vec![
            make_task("call-1", vec![read_access("/a")], "result-1"),
            make_task("call-2", vec![read_access("/b")], "result-2"),
        ];

        // When the batch runs
        let results = schedule_and_execute(tasks, &cancel).await;

        // Then no task is started: every call carries the not-started result
        assert_eq!(results.len(), 2);
        assert_cancelled_not_started(&results[0].3);
        assert_cancelled_not_started(&results[1].3);
    }

    #[tokio::test]
    async fn should_not_start_cancelled_pending_tasks_in_a_serial_batch() {
        // Given a serial batch (AccessKind::All) whose first task never
        // returns
        let cancel = CancelToken::new();
        let (hung, dispatched) = make_hanging_task("all-hang");
        let tasks = vec![hung, make_task("all-2", vec![all_access()], "result-2")];

        let batch = tokio::spawn({
            let cancel = cancel.clone();
            async move { schedule_and_execute(tasks, &cancel).await }
        });
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch runs and the token fires with the first serial task
        // in flight
        let results = tokio::time::timeout(std::time::Duration::from_secs(5), batch)
            .await
            .expect("the cancelled serial batch returns promptly")
            .expect("the scheduler task does not panic");

        // Then the in-flight call is cancelled and the queued serial call is
        // reported as never started
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "all-hang");
        assert_eq!(results[1].0, "all-2");
        assert_cancelled_midflight(&results[0].3, CancellationClass::Generic);
        assert_cancelled_not_started(&results[1].3);
    }

    #[tokio::test]
    async fn should_attribute_a_queued_call_to_the_user_stop_when_the_batch_also_stopped() {
        // Given a concurrent batch whose FIRST task carries
        // `stop_batch_after_this` and hangs until cancelled, and whose second
        // task is queued behind it by a write conflict — so by the time the
        // batch settles, BOTH reasons apply: the batch was stopped, and the
        // turn was cancelled
        let cancel = CancelToken::new();
        let (mut hung, dispatched) = make_hanging_task("hang-write");
        hung.stop_batch_after_this = true;
        let queued_entered = Arc::new(AtomicUsize::new(0));
        let tasks = vec![
            hung,
            make_counting_task("queued-write", Arc::clone(&queued_entered), "queued-result"),
        ];
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch runs and the user's stop cancels the hung first task
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schedule_and_execute(tasks, &cancel),
        )
        .await
        .expect("the cancelled batch returns promptly");

        // Then the in-flight call is cancelled mid-flight…
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "hang-write");
        assert_eq!(results[1].0, "queued-write");
        assert_cancelled_midflight(&results[0].3, CancellationClass::Generic);
        // …and the queued call is attributed to the USER STOP, not to the
        // tool-level `stop_batch_after_this` rule: the stop is what actually
        // prevented it from starting, and reporting a tool semantic here
        // would hide the user's action
        assert_cancelled_not_started(&results[1].3);
        assert_eq!(
            queued_entered.load(Ordering::SeqCst),
            0,
            "the queued task must never enter execute"
        );
    }

    /// The scheduler-invariant fallback's wording. batch-3 must-test 2: a
    /// cancelled batch must never settle a slot through this fallback.
    const SCHEDULER_ANOMALY_WORDING: &str = "scheduler anomaly";

    /// Assert no settled slot was worded by the scheduler-invariant fallback —
    /// every slot must be a real result, a confession, or the batch-stop skip.
    fn assert_no_scheduler_anomaly_slot(
        results: &[(String, String, serde_json::Value, ToolResult)],
    ) {
        for (id, _, _, result) in results {
            if let crate::tool::ToolOutput::Text(text) = &result.output {
                assert!(
                    !text.contains(SCHEDULER_ANOMALY_WORDING),
                    "batch-3 must-test 2: slot {id} settled through the scheduler anomaly \
                     fallback ({text:?}) — a cancelled batch must never reach it"
                );
            }
        }
    }

    #[tokio::test]
    async fn should_never_leave_a_scheduler_anomaly_slot_when_a_concurrent_batch_is_cancelled() {
        // Given a concurrent batch — one hung writer, a queued conflicting
        // writer, and a disjoint read admitted alongside — whose token fires
        // with the first task in flight, so two slots (queued + drained) end
        // up settled without ever running
        let cancel = CancelToken::new();
        let (hung, dispatched) = make_hanging_task("hang-write");
        let queued_entered = Arc::new(AtomicUsize::new(0));
        let reader_entered = Arc::new(AtomicUsize::new(0));
        let tasks = vec![
            hung,
            make_counting_task("queued-write", Arc::clone(&queued_entered), "queued-result"),
            {
                let mut reader =
                    make_counting_task("side-read", Arc::clone(&reader_entered), "reader-result");
                reader.accesses = vec![read_access("/side")];
                reader
            },
        ];
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch settles under the user's stop
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schedule_and_execute(tasks, &cancel),
        )
        .await
        .expect("the cancelled batch returns promptly");

        // Then every slot is settled for a real reason — the hung call by the
        // mid-flight confession, the queued writer as not started — and NONE
        // of them through the scheduler-invariant anomaly fallback (batch-3
        // must-test 2: `None` slots ⊆ pending, and the drain fills them all)
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].0, "hang-write");
        assert_eq!(results[1].0, "queued-write");
        assert_eq!(results[2].0, "side-read");
        assert_no_scheduler_anomaly_slot(&results);
        assert_cancelled_midflight(&results[0].3, CancellationClass::Generic);
        assert_cancelled_not_started(&results[1].3);
        assert_eq!(
            queued_entered.load(Ordering::SeqCst),
            0,
            "the conflicting writer never starts after cancellation"
        );
        assert_eq!(
            reader_entered.load(Ordering::SeqCst),
            1,
            "the disjoint reader was admitted before the stop and keeps its real result"
        );
        assert_text(&results[2].3, "reader-result");
    }

    #[tokio::test]
    async fn should_never_leave_a_scheduler_anomaly_slot_when_a_serial_batch_is_cancelled() {
        // Given a serial batch (AccessKind::All) cancelled while its first
        // task is in flight — the other path whose queued slots settle without
        // running
        let cancel = CancelToken::new();
        let (mut hung, dispatched) = make_hanging_task("all-hang");
        hung.accesses = vec![all_access()];
        let second_entered = Arc::new(AtomicUsize::new(0));
        let tasks = vec![
            hung,
            make_counting_task("all-2", Arc::clone(&second_entered), "result-2"),
        ];
        cancel_after_dispatch(&cancel, dispatched);

        // When the batch settles under the user's stop
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schedule_and_execute(tasks, &cancel),
        )
        .await
        .expect("the cancelled serial batch returns promptly");

        // Then neither slot came from the anomaly fallback
        assert_eq!(results.len(), 2);
        assert_no_scheduler_anomaly_slot(&results);
        assert_cancelled_midflight(&results[0].3, CancellationClass::Generic);
        assert_cancelled_not_started(&results[1].3);
        assert_eq!(second_entered.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn should_not_poll_a_tool_at_all_when_the_turn_is_already_cancelled() {
        // Given a single-task batch and a token cancelled before the call
        let cancel = CancelToken::new();
        cancel.cancel();
        let entered = Arc::new(AtomicUsize::new(0));
        let task = make_counting_task("call-1", Arc::clone(&entered), "result-1");

        // When the batch runs
        let results = schedule_and_execute(vec![task], &cancel).await;

        // Then the call is reported not-started and its execute closure never
        // ran — a cancelled turn does not begin new work, not even one poll
        assert_eq!(results.len(), 1);
        assert_cancelled_not_started(&results[0].3);
        assert_eq!(
            entered.load(Ordering::SeqCst),
            0,
            "a pre-cancelled call must not be executed"
        );
    }

    // Suppress unused import warnings for test-only types.
    #[allow(dead_code)]
    fn _suppress_unused() {
        let _ = ExecutionPlan {
            accesses: vec![],
            display: ToolInputDisplay::Generic {
                summary: crate::session::approval_payload::NonEmptyString::new("placeholder")
                    .expect("literal summary is non-empty"),
            },
            approval_rule: String::new(),
            stop_batch_after_this: false,
        };
        let _ = ToolExecution::Error(crate::tool::ToolErrorResult {
            message: String::new(),
        });
    }
}
