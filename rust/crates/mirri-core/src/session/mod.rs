//! Session lifecycle management — create, resume, fork, close, list.
//!
//! This module provides the session management layer that sits above the
//! scope hierarchy ([`WorkspaceScope`](crate::scope::workspace_scope::WorkspaceScope) → [`SessionScope`](crate::scope::session_scope::SessionScope) → [`AgentScope`](crate::scope::agent_scope::AgentScope)).
//!
//! ## Architecture
//!
//! ```text
//! SessionManager (per workspace)
//! ├── manages: create / resume / fork / close / list sessions
//! ├── owns: SessionPersistence (state.json + wire.jsonl paths)
//! ├── owns: per-session SessionArtifacts (event bus + approval/question gates)
//! └── delegates: session storage → WorkspaceScope
//!
//! AgentLifecycle (per session)
//! ├── manages: create / fork / remove / list agents
//! └── delegates: agent storage → SessionScope
//!
//! SessionPersistence
//! ├── computes: <sessions_dir>/<session_id>/state.json
//! ├── computes: <sessions_dir>/<session_id>/wire.jsonl
//! ├── computes: <sessions_dir>/<session_id>/snapshot.json
//! └── uses: mirri_persistence::AtomicDocument for crash-safe writes
//! ```
//!
//! ## Sub-modules
//!
//! - [`manager`] — [`SessionManager`] for session-level lifecycle.
//! - [`agent_lifecycle`] — [`AgentLifecycle`] for agent-level lifecycle.
//! - [`persistence`] — [`SessionPersistence`] for on-disk state.
//! - `replay` — wire-log replay (state folding + [`ContextMemory`](crate::context_memory::ContextMemory)
//!   reconstruction) used by session resume.
//! - [`events`] — [`EventBus`] broadcast event bus and [`SessionEvent`]s.
//! - [`gates`] — [`ApprovalGate`] / [`QuestionGate`] for human-in-the-loop
//!   tool-approval and question decisions.
//! - [`approval_payload`] — [`ApprovalPayload`], the single content source
//!   every approval delivery line carries (ADR-012).
//! - [`interaction`] — [`InteractionKernel`], the composition view over the
//!   two gates the `interaction.*` RPC methods speak (B4-a).
//! - [`shutdown`] — [`SessionShutdown`] graceful gate draining on close.
//! - [`error`] — [`SessionError`] and [`SessionResult`].

pub mod activity_shadow;
pub mod agent_lifecycle;
pub mod agent_status;
pub mod approval_payload;
pub mod artifacts;
pub mod consistency;
pub mod error;
pub mod event_projection;
pub use event_projection::{ServerEvent, WorkspaceSnapshot, project_server_event};
pub mod events;
pub mod fork_pipeline;
pub mod gates;
pub mod in_flight_shadow;
pub mod interaction;
pub mod journal_route;
pub mod live_relay;
pub mod manager;
pub mod metadata_port;
pub mod persistence;
pub mod question_items;
pub mod recovery_scan;
pub(crate) mod replay;
pub mod retention;
pub mod shutdown;
pub mod title;
pub mod title_llm;
pub mod turn_usage;
pub mod workdir_key;

pub use agent_lifecycle::{AgentInfo, AgentLifecycle};
pub use approval_payload::{ApprovalHint, ApprovalPayload, NonEmptyString};
pub use artifacts::SessionArtifacts;
pub use error::{SessionError, SessionResult};
pub use events::{EventBus, SessionEvent, uuid_from_id};
pub use gates::{
    AdditionalDirGrantSink, ApprovalDecision, ApprovalGate, ApprovalSnapshot, QuestionGate,
    QuestionSnapshot, ResolvedRing,
};
pub use in_flight_shadow::InFlightTurnShadow;
pub use interaction::{InteractionKernel, InteractionRespondError};
pub use manager::{
    CloseReason, ForkOptions, SessionInfo, SessionManager, SessionSource, SessionStatus,
    session_scope_config_from,
};
pub use persistence::{
    LocatedSessionDir, PersistedSessionInfo, SessionPersistence, effective_compressed,
};
pub use replay::{reconstruct_context_memory, reconstruct_context_memory_with_blobs};
pub use retention::{
    CompressOutcome, SkipReason, backfill_archived_at, compress_session, heal_compression_state,
    restore_decompress, should_compress,
};
pub use shutdown::SessionShutdown;
pub use workdir_key::{encode_work_dir_key, lexically_resolve};
