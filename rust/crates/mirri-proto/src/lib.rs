//! The wire contract shared by every crate in this workspace: session events,
//! the RPC method registry, request/response wire types, schema validation and
//! retention shapes.
//!
//! Dependency direction is one-way — `mirri-proto` depends on no engine or host
//! crate, so a type named on the wire can be referenced by producers and
//! consumers alike without forming a cycle.
pub mod events;
pub mod reducer;
pub mod retention;
pub mod rpc;
pub mod schema;
pub mod state;
pub mod wire;

pub use events::DomainEvent;
pub use reducer::{
    ReplayLimits, apply_with_limits, is_swarm_enter_reminder_text, parse_todo_items, reduce,
    reduce_with_limits,
};
pub use retention::{
    RETENTION_DELETE_TIER_DAYS, RetentionCompressNowParams, RetentionCompressNowResult,
    RetentionDeleteParams, RetentionDeleteResult, RetentionDeleteTieredFailure,
    RetentionDeleteTieredParams, RetentionDeleteTieredResult, RetentionListEntry,
    RetentionListParams, RetentionListResult, RetentionListView, RetentionPolicyResult,
    RetentionStatsResult, RetentionTierEstimate,
};
pub use schema::*;
pub use state::{
    AgentState, BudgetState, ConversationState, FirstCallUsage, GoalState, PermissionState,
    PlanModeState, SubagentRegistration, UsageState,
};
pub use wire::*;
