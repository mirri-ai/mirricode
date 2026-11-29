//! Shared server state handed to every transport handler.

use crate::rpc::BuildTransportRegistryInputs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use mirri_core::{ServerConfig, SessionManager};
use mirri_mcp::connection::McpConnectionManager;
use mirri_transport::adapter::EngineAdapter;

use crate::file_index_registry::FileIndexRegistry;
use crate::rpc::{InFlightTurns, RpcError, build_transport_registry};
use crate::ws_rpc::{EVENT_LOG_CAPACITY, SessionEventChannelRegistry};

/// Capacity of the app-level MCP event broadcast (`mcp.subscribe`, M7
/// F-9) — pool status transitions are a management-plane trickle, and a
/// lagged receiver drops events (the durable record is the config layer).
const MCP_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Shared state for all transport servers (HTTP, WebSocket, IPC).
///
/// Cloning is cheap (every field is an `Arc` or a cheap `Clone`), so a clone
/// can be handed to each spawned connection handler.
///
/// After the M5-B3a thinning this is transport + auth + projection state
/// only: the engine lives behind the [`EngineAdapter`] seam (`engine`), the
/// transport registry owns the 24 serve-only handlers (`rpc_registry`), and
/// [`Self::dispatch`] is the single entry point every transport shares.
#[derive(Clone)]
pub struct ServerState {
    /// The session manager every RPC method operates on.
    pub session_manager: Arc<SessionManager>,
    /// The session-routing seam (W3, design 08 §3): every session-addressing
    /// transport-owned handler and WS subscription resolves the addressed
    /// session through here instead of holding `session_manager` — the
    /// composition root injects a registry-backed implementation so a session
    /// of a non-default workspace resolves on its own runtime. Defaults to
    /// the single-manager routing (with the engine restore hook attached).
    pub(crate) session_routing: Arc<dyn crate::rpc::SessionRouting>,
    /// Registry of the transport-owned RPC handlers shared by HTTP, WS, and
    /// IPC dispatch. Engine-domain methods are not registered here — they
    /// fall through to `Self::engine` via [`Self::dispatch`] when (and only
    /// when) [`mirri_proto::rpc`] marks them as served on the serve wire.
    pub rpc_registry: Arc<crate::rpc::RpcRegistry>,
    /// The engine behind the server: every method the transport registry
    /// does not own is dispatched to it (the registry gate in
    /// [`Self::dispatch`] keeps the serve wire surface exactly the
    /// `mirri_proto::rpc` availability facts).
    engine: Arc<dyn EngineAdapter>,
    /// Fire-mode `message.send` engine calls tracked by the dispatch wrapper
    /// (keyed `"{session_id}:{agent_id}:{turn_id}"`), so the transport's
    /// `session.status` / `session.snapshot` keep their `running`/`busy`
    /// derivation. The map is shared with the transport registry handlers
    /// and the in-flight watcher (`ws_rpc::spawn_in_flight_watcher`).
    in_flight_turns: InFlightTurns,
    /// Server version string reported by `GET /api/v1/meta`.
    pub version: String,
    /// Stable per-process server identifier reported by `GET /api/v1/meta`.
    pub server_id: String,
    /// When this server process was started (UTC).
    pub started_at: DateTime<Utc>,
    /// Watch channel; sending `true` requests a graceful shutdown of every
    /// transport server (HTTP server's `with_graceful_shutdown` signal).
    pub shutdown_tx: watch::Sender<bool>,
    /// Optional shared secret for Bearer-token authentication of the HTTP
    /// API. `Some` requires `Authorization: Bearer <token>` on every route
    /// except the public `healthz`/`meta` probes; `None` (the default) runs
    /// in open (development) mode where all routes are unauthenticated (the
    /// shutdown route still only accepts loopback peers). Never log this
    /// value.
    pub auth_token: Option<String>,
    /// Per-process count of rejected bearer credentials (missing or wrong
    /// `Authorization` on a protected route, and rejected WS upgrade
    /// attempts). Monotonic — reset only by a process restart — so a later
    /// `GET /api/v1/auth` can tell the operator how many 401s the server
    /// issued while the UI was showing "cannot connect" (`recent_auth_failures`).
    /// Shared behind an `Arc` so `Clone` keeps one counter per server.
    pub auth_failures: Arc<std::sync::atomic::AtomicU64>,
    /// Application-level heartbeat interval for the unified JSON-RPC
    /// WebSocket endpoint (`/api/v1/rpc`): the server sends a `ping`
    /// notification every interval and drops a connection that sends no
    /// frame for `3 × interval` (design §5.5). The value is advertised to
    /// clients as `heartbeatMs` in `server_hello`.
    pub heartbeat_interval: Duration,
    /// Per-session durable event logs and live fan-out backing `/api/v1/rpc`
    /// cursor replay. Shared by every connection (each channel survives the
    /// connections subscribed to it), so a client that disconnects and
    /// resubscribes with its cursor resumes where it left off.
    pub session_event_channels: Arc<SessionEventChannelRegistry>,
    /// Optional MCP connection manager. When present, the `/meta` endpoint
    /// reports `mcp: true` if at least one MCP server is connected.
    pub mcp_manager: Option<Arc<McpConnectionManager>>,
    /// Shared server configuration. B3a keeps the handle for the CLI's
    /// hot-reload watcher and `/meta`; the config mutating RPC methods
    /// (`config.get` / `config.set`) are engine-domain methods now.
    pub config: Arc<RwLock<ServerConfig>>,
    /// Where `config` was loaded from / `config.set` persists; `None` means
    /// no config file was loaded.
    pub config_path: Option<PathBuf>,
    /// Root of the files store backing `POST/GET /api/v1/files` — the same
    /// directory the engine's `message.send` entry resolution reads, so an
    /// uploaded file is immediately attachable to a prompt. `None` falls
    /// back to the ambient Mirri home's `files/` subdir at request time.
    pub files_dir: Option<PathBuf>,
    /// The Mirri home this state treats as its own (the injected override
    /// for the graceful-shutdown library backup and the files-store
    /// fallback). `None` (the default, production) resolves the ambient
    /// `MIRRICODE_HOME`/OS home at use time; tests inject a tempdir
    /// instead of mutating the process environment.
    home_dir: Option<PathBuf>,
    /// The app-level MCP pool event broadcast (M7, F-9): `event.mcp.server
    /// .status` notifications fanned out to every connection that called
    /// `mcp.subscribe`. Fed by a single forwarder task (spawned lazily on
    /// the first subscriber, [`Self::mcp_event_rx`]) that drains the
    /// engine's `subscribe_mcp_pool_events` broadcast and re-wraps each
    /// payload as a notification.
    mcp_event_tx: broadcast::Sender<mirri_transport::frame::JsonRpcNotification>,
    /// Guards the one-time spawn of the engine → broadcast forwarder (see
    /// [`Self::mcp_event_rx`]) — cheap to clone into the shared state.
    mcp_event_forwarder: Arc<std::sync::OnceLock<()>>,
    /// The shared per-root file index registry backing `file.search` (E9 /
    /// ADR-007 §11): every transport's SearchFilesHandler searches through
    /// the same registry so the LRU root budget and hot indexes are
    /// process-wide, not per-connection.
    pub file_index: FileIndexRegistry,
    /// The app-level skill-catalog change event broadcast (ADR-010 Task
    /// 6): `skill.catalogChanged` notifications fanned out to every
    /// connection that called `skill.subscribe`. Fed by a single forwarder
    /// task (spawned lazily on the first subscriber,
    /// [`Self::skill_catalog_event_rx`]) that drains the engine's
    /// `subscribe_skill_catalog_events` broadcast and re-wraps each
    /// payload as a notification — the `mcp_event_rx` precedent shape.
    skill_catalog_event_tx: broadcast::Sender<mirri_transport::frame::JsonRpcNotification>,
    /// Guards the one-time spawn of the skill-catalog engine → broadcast
    /// forwarder (see [`Self::skill_catalog_event_rx`]).
    skill_catalog_event_forwarder: Arc<std::sync::OnceLock<()>>,
    /// The server-scoped lifecycle event broadcast (SDR-127): the
    /// `event.session.created` / `event.workspace.*` notifications every
    /// connection observes — a created session is the only signal that makes
    /// a session the client never subscribed to appear in its tree, so this
    /// surface is not opt-in per connection. Fed by a single forwarder task
    /// (spawned lazily by [`Self::server_event_rx`]) that drains the engine's
    /// `subscribe_server_events` broadcast verbatim (the engine projects
    /// once).
    server_event_tx: broadcast::Sender<mirri_transport::frame::JsonRpcNotification>,
    /// Guards the one-time spawn of the engine → server-event forwarder
    /// (see [`Self::server_event_rx`]).
    server_event_forwarder: Arc<std::sync::OnceLock<()>>,
    /// Tracks every in-flight engine-call task (the spawned wrapper behind
    /// [`Self::dispatch_engine`]). The graceful-shutdown drain
    /// ([`Self::drain_engine_calls`]) waits on this tracker so in-flight
    /// RPCs complete — and their responses reach the clients — before the
    /// server returns and the runtime is dropped. Without the drain, the
    /// runtime drop aborts the tasks mid-call and every in-flight RPC
    /// fails with a dropped oneshot (the "engine call task vanished"
    /// incident, 2026-10-12).
    engine_call_tracker: Arc<TaskTracker>,
    /// Lifecycle sentinel wiring for the graceful-exit record (spec §5,
    /// ADR-001): the sentinel root (`<mirri-home>/lifecycle`) and this
    /// instance's id. `None` (tests, non-serve hosts) disables the record
    /// — shutdown then skips the snapshot entirely.
    lifecycle: Option<(PathBuf, String)>,
    /// Whether the graceful-exit record has already been written. The
    /// idempotency gate for [`Self::request_shutdown`]: concurrent
    /// shutdown signals (Ctrl+C racing the HTTP shutdown endpoint)
    /// converge here — the first caller wins the graceful-write, later
    /// callers skip it (a second write would clobber the first record
    /// with a stale snapshot) but still proceed to raise the shutdown
    /// flag. Shared behind an `Arc` so `Clone` keeps one gate per server.
    shutdown_recorded: Arc<std::sync::atomic::AtomicBool>,
    /// The shutdown library-backup's own once-guard (ADR-006 Task 12 —
    /// 裁决 2): independent of `shutdown_recorded` so a signal that loses
    /// the graceful-record race still sees the two-generation snapshot
    /// of `<home>/session-index.db` taken exactly once per process exit.
    shutdown_backup_done: Arc<std::sync::atomic::AtomicBool>,
}

impl ServerState {
    /// Create a new server state bound to the given engine, session manager,
    /// version, and optional bearer auth token.
    ///
    /// The transport registry is populated with the 24 transport-owned
    /// handlers (see [`build_transport_registry`]); every other serve-wire
    /// method is dispatched to `engine` by [`Self::dispatch`].
    pub fn with_engine(
        engine: Arc<dyn EngineAdapter>,
        session_manager: Arc<SessionManager>,
        version: String,
        auth_token: Option<String>,
    ) -> Self {
        let started_at = Utc::now();
        let server_id = Uuid::new_v4().to_string();
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let session_event_channels = Arc::new(SessionEventChannelRegistry::new(EVENT_LOG_CAPACITY));
        let in_flight_turns = Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        let config = Arc::new(RwLock::new(ServerConfig::default()));
        let file_index = FileIndexRegistry::new();
        // Restore-on-demand hook: a transport-owned `session.get` /
        // `session.snapshot` addressing a persisted-only session (a server
        // restart left it on disk) resumes it through the engine adapter —
        // the full embedded assembly instead of a bare wire replay.
        let engine_for_restore = Arc::clone(&engine);
        let restore_hook: crate::rpc::EngineRestoreHook = Arc::new(move |session_id| {
            let engine = Arc::clone(&engine_for_restore);
            Box::pin(async move {
                engine
                    .call_method(
                        "session.restore",
                        serde_json::json!({ "sessionId": session_id }),
                    )
                    .await
                    .map(|_| ())
            })
        });
        // The single-manager routing carries the hook — the default wiring
        // the composition root's `with_session_routing` replaces (W3).
        let session_routing: Arc<dyn crate::rpc::SessionRouting> =
            Arc::new(crate::rpc::SingleManagerRouting::with_restore_hook(
                Arc::clone(&session_manager),
                Some(restore_hook),
            ));
        let rpc_registry = Arc::new(build_transport_registry(BuildTransportRegistryInputs {
        engine: Arc::clone(&engine),
        session_manager: Arc::clone(&session_manager),
        server_id: server_id.clone(),
        session_event_channels: Arc::clone(&session_event_channels),
        in_flight_turns: Arc::clone(&in_flight_turns),
        routing: Arc::clone(&session_routing),
        config: Arc::clone(&config),
        file_index: file_index.clone(),
    }));
        Self {
            session_manager,
            session_routing,
            rpc_registry,
            engine,
            in_flight_turns,
            version,
            server_id,
            started_at,
            shutdown_tx,
            auth_token,
            auth_failures: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            heartbeat_interval: Duration::from_secs(15),
            session_event_channels,
            mcp_manager: None,
            config,
            config_path: None,
            files_dir: None,
            home_dir: None,
            file_index,
            mcp_event_tx: broadcast::channel(MCP_EVENT_CHANNEL_CAPACITY).0,
            mcp_event_forwarder: Arc::new(std::sync::OnceLock::new()),
            skill_catalog_event_tx: broadcast::channel(MCP_EVENT_CHANNEL_CAPACITY).0,
            skill_catalog_event_forwarder: Arc::new(std::sync::OnceLock::new()),
            server_event_tx: broadcast::channel(MCP_EVENT_CHANNEL_CAPACITY).0,
            server_event_forwarder: Arc::new(std::sync::OnceLock::new()),
            engine_call_tracker: Arc::new(TaskTracker::new()),
            lifecycle: None,
            shutdown_recorded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            shutdown_backup_done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Route every session-addressing transport-owned handler and WS
    /// subscription through an explicit [`SessionRouting`](crate::rpc::SessionRouting)
    /// implementation (the composition root's registry-backed routing, W3):
    /// a session of a non-default workspace resolves on its own runtime
    /// (active table → index → bucket probe → not-found — never a silent
    /// default). Rebuilds the transport registry so its handlers share the
    /// new routing.
    pub fn with_session_routing(mut self, routing: Arc<dyn crate::rpc::SessionRouting>) -> Self {
        self.rpc_registry = Arc::new(build_transport_registry(BuildTransportRegistryInputs {
        engine: Arc::clone(&self.engine),
        session_manager: Arc::clone(&self.session_manager),
        server_id: self.server_id.clone(),
        session_event_channels: Arc::clone(&self.session_event_channels),
        in_flight_turns: Arc::clone(&self.in_flight_turns),
        routing: Arc::clone(&routing),
        config: Arc::clone(&self.config),
        file_index: self.file_index.clone(),
    }));
        self.session_routing = routing;
        self
    }

    /// A fresh receiver on the app-level MCP pool event broadcast, and the
    /// lazy start of the engine → broadcast forwarder (M7, F-9): the first
    /// `mcp.subscribe` spawns the single task that drains the engine's
    /// `subscribe_mcp_pool_events` broadcast and re-wraps every payload as
    /// an `event.mcp.server.status` notification on this channel. Engines
    /// without an app-level MCP surface answer `MethodNotFound` — the
    /// forwarder logs and exits, and subscribers simply never observe an
    /// event (the honest shape for a non-MCP engine).
    ///
    /// **Process-lifetime assumption (a ledger fact, not an accident):** the
    /// forwarder is spawned once per [`ServerState`] (guarded by the
    /// [`OnceLock`](std::sync::OnceLock) in [`Self::mcp_event_forwarder`])
    /// and has **no shutdown path by design** — the serve binary runs it
    /// until the process exits, exactly like the state's other background
    /// fans (the session event log tasks). The task holds one receiver on
    /// the engine's broadcast and a sender clone for as long as the state
    /// lives. Hosts that swap engines behind a long-lived [`ServerState`]
    /// must be aware of this: the forwarder keeps draining the engine it
    /// was started against, and a replaced engine's pool events will not
    /// reach this channel (build a fresh state per engine instead).
    pub(crate) fn mcp_event_rx(
        &self,
    ) -> broadcast::Receiver<mirri_transport::frame::JsonRpcNotification> {
        if self.mcp_event_forwarder.set(()).is_ok() {
            let engine = Arc::clone(&self.engine);
            let tx = self.mcp_event_tx.clone();
            tokio::spawn(async move {
                let mut rx = match engine.subscribe_mcp_pool_events() {
                    Ok(rx) => rx,
                    Err(error) => {
                        tracing::debug!(
                            %error,
                            "engine has no app-level MCP pool events; mcp.subscribe stays silent"
                        );
                        return;
                    }
                };
                loop {
                    match rx.recv().await {
                        Ok(payload) => {
                            let notification = mirri_transport::frame::JsonRpcNotification::new(
                                "event.mcp.server.status",
                                (*payload).clone(),
                            );
                            // A send failure means "no subscribers" — the
                            // forwarder keeps draining either way, so a
                            // late subscriber never misses the engine's
                            // channel position.
                            let _ = tx.send(notification);
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                skipped,
                                "MCP pool event forwarder lagged; dropped events"
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }
        self.mcp_event_tx.subscribe()
    }

    /// A fresh receiver on the app-level skill-catalog change broadcast,
    /// and the lazy start of its engine → broadcast forwarder (ADR-010
    /// Task 6, the [`Self::mcp_event_rx`] precedent shape): the first
    /// `skill.subscribe` spawns the single task that drains the engine's
    /// `subscribe_skill_catalog_events` broadcast and re-wraps every
    /// payload as a `skill.catalogChanged` notification on this channel.
    /// Engines without a skill-catalog surface answer `MethodNotFound` —
    /// the forwarder logs and exits, and subscribers simply never observe
    /// an event (the honest shape for a non-watching engine).
    ///
    /// **Process-lifetime assumption** (same ledger fact as
    /// [`Self::mcp_event_rx`]): the forwarder is spawned once per
    /// [`ServerState`] and has no shutdown path by design — the serve
    /// binary runs it until the process exits.
    pub(crate) fn skill_catalog_event_rx(
        &self,
    ) -> broadcast::Receiver<mirri_transport::frame::JsonRpcNotification> {
        if self.skill_catalog_event_forwarder.set(()).is_ok() {
            let engine = Arc::clone(&self.engine);
            let tx = self.skill_catalog_event_tx.clone();
            tokio::spawn(async move {
                let mut rx = match engine.subscribe_skill_catalog_events() {
                    Ok(rx) => rx,
                    Err(error) => {
                        tracing::debug!(
                            %error,
                            "engine has no app-level skill catalog events; skill.subscribe stays silent"
                        );
                        return;
                    }
                };
                loop {
                    match rx.recv().await {
                        Ok(payload) => {
                            let notification =
                                mirri_transport::frame::JsonRpcNotification::new(
                                    "skill.catalogChanged",
                                    payload,
                                );
                            // A send failure means "no subscribers" — the
                            // forwarder keeps draining either way.
                            let _ = tx.send(notification);
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                skipped,
                                "skill catalog event forwarder lagged; dropped events"
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }
        self.skill_catalog_event_tx.subscribe()
    }

    /// A fresh receiver on the server-scoped lifecycle broadcast, and the lazy
    /// start of its engine → broadcast forwarder (SDR-127; the
    /// [`Self::mcp_event_rx`] precedent shape): the first connection subscribes
    /// and spawns the single task that drains the engine's
    /// `subscribe_server_events` broadcast onto this channel. The engine
    /// already projects each event, so the forwarder relays the notification
    /// verbatim — one projection, N connections.
    ///
    /// Engines without the surface (a remote adapter, a test stub) answer
    /// `MethodNotFound` — the forwarder logs and exits, and connections
    /// simply never observe a created announcement (the honest shape: their
    /// client keeps its refresh-based behaviour).
    ///
    /// **Process-lifetime assumption** (the same ledger fact as
    /// [`Self::mcp_event_rx`]): the forwarder is spawned once per
    /// [`ServerState`] and has no shutdown path by design — the serve binary
    /// runs it until the process exits.
    pub(crate) fn server_event_rx(
        &self,
    ) -> broadcast::Receiver<mirri_transport::frame::JsonRpcNotification> {
        if self.server_event_forwarder.set(()).is_ok() {
            let engine = Arc::clone(&self.engine);
            let tx = self.server_event_tx.clone();
            tokio::spawn(async move {
                let mut rx = match engine.subscribe_server_events() {
                    Ok(rx) => rx,
                    Err(error) => {
                        tracing::debug!(
                            %error,
                            "engine has no server-scoped event surface; session-created announcements stay silent"
                        );
                        return;
                    }
                };
                loop {
                    match rx.recv().await {
                        Ok(notification) => {
                            // A send failure means "no live subscriber" — the
                            // forwarder keeps draining, so a late subscriber
                            // never misses the engine's channel position.
                            let _ = tx.send(notification);
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                skipped,
                                "server event forwarder lagged; dropped announcements"
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }
        self.server_event_tx.subscribe()
    }

    /// Configure the application-level heartbeat interval for the unified
    /// JSON-RPC WebSocket endpoint (`/api/v1/rpc`); the default is 15
    /// seconds.
    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    /// Attach the MCP connection manager so `/meta` can report the `mcp`
    /// capability accurately.
    pub fn with_mcp_manager(mut self, manager: Arc<McpConnectionManager>) -> Self {
        self.mcp_manager = Some(manager);
        self
    }

    /// Attach the shared server config and its persisted path.
    ///
    /// Since the M5-B3a thinning the transport registry holds no config
    /// handlers (`config.get`/`config.set` are engine-domain methods), so
    /// the state simply stores the shared values — the CLI's hot-reload
    /// watcher and the engine observe them directly. The registry is
    /// rebuilt with the new Arc so config-reading handlers
    /// (`session.status`'s model-window read) observe the attached
    /// snapshot too — the same rebuild `with_session_routing` performs.
    pub fn with_config(
        mut self,
        config: Arc<RwLock<ServerConfig>>,
        config_path: Option<PathBuf>,
    ) -> Self {
        self.config = config;
        self.config_path = config_path;
        self.rpc_registry = Arc::new(build_transport_registry(BuildTransportRegistryInputs {
        engine: Arc::clone(&self.engine),
        session_manager: Arc::clone(&self.session_manager),
        server_id: self.server_id.clone(),
        session_event_channels: Arc::clone(&self.session_event_channels),
        in_flight_turns: Arc::clone(&self.in_flight_turns),
        routing: Arc::clone(&self.session_routing),
        config: Arc::clone(&self.config),
        file_index: self.file_index.clone(),
    }));
        self
    }

    /// Attach the files-store root the `/api/v1/files` routes use. Without
    /// it the routes resolve the ambient Mirri home's `files/` subdir at
    /// request time (the same directory the engine's entry resolution uses
    /// when it was built without an injected root — `mirri serve` passes
    /// both explicitly so the two always agree).
    pub fn with_files_dir(mut self, files_dir: PathBuf) -> Self {
        self.files_dir = Some(files_dir);
        self
    }

    /// Override the Mirri home this state resolves its own paths from (the
    /// shutdown library backup's `<home>/session-index.db`, the files
    /// store's `files/` subdir). Production leaves it unset and resolves
    /// the ambient home at use time; tests inject a tempdir here instead
    /// of mutating the process environment.
    pub fn with_home_dir(mut self, home_dir: PathBuf) -> Self {
        self.home_dir = Some(home_dir);
        self
    }

    /// The files-store root of this server (the injected override, or the
    /// Mirri home's `files/` subdir — injected or ambient).
    pub(crate) fn file_store(&self) -> mirri_persistence::FileStore {
        let root = self.files_dir.clone().unwrap_or_else(|| {
            self.home_dir
                .clone()
                .or_else(|| mirri_core::config::mirri_home_dir().ok())
                .map(|home| home.join("files"))
                .unwrap_or_else(|| PathBuf::from(".mirri-code-files"))
        });
        mirri_persistence::FileStore::new(root)
    }

    /// Configure the lifecycle sentinel for the graceful-exit record: the
    /// sentinel root (`<mirri-home>/lifecycle`) and this instance's id
    /// (port + start-moment, by the sentinel's convention). After this,
    /// [`Self::request_shutdown`] writes `graceful.json` before raising
    /// the shutdown flag. Not called at all (the default) in tests and
    /// non-serve hosts — shutdown then skips the record.
    pub fn set_lifecycle_root(&mut self, root: PathBuf, instance: String) {
        self.lifecycle = Some((root, instance));
    }

    /// Request a graceful shutdown of all transport servers.
    ///
    /// When the lifecycle sentinel is configured, first snapshots the
    /// engine's running sessions (dropping the ones waiting on a user
    /// decision — D-M6: waiting-on-user is not an interruption) and writes
    /// the graceful-exit record; a write failure logs a warning and never
    /// blocks the shutdown (F.4). Then interrupts the engine's in-flight
    /// turns (the snapshot above is taken BEFORE the cancel, so the record
    /// still lists the interrupted sessions for the next boot's recovery
    /// list), then raises the shutdown flag — `send_replace` so the flag
    /// is recorded even when no receiver is currently subscribed (e.g.
    /// tests running `http::serve` directly).
    ///
    /// The graceful-write is idempotent: concurrent shutdown signals
    /// (Ctrl+C racing the HTTP endpoint) let only the first caller write
    /// the record; later callers skip the write but still raise the flag.
    pub async fn request_shutdown(&self) {
        // One snapshot feeds both halves of the shutdown: the graceful
        // record's running-session list AND the engine-side interruption.
        // The record is written FIRST — a cancelled turn is removed from
        // the in-flight registry synchronously (the snapshot below would
        // otherwise miss it and the recovery list would drop the session).
        let snapshot: Vec<_> = self.engine.snapshot_running_sessions().await;
        if let Some((root, instance)) = &self.lifecycle {
            if self
                .shutdown_recorded
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                // A concurrent signal already wrote the record — do not
                // clobber it with a second snapshot.
            } else {
                let exited_at = chrono::Utc::now().timestamp_millis().max(0) as u64;
                let running = snapshot
                    .iter()
                    .filter(|session| !session.pending_interaction)
                    .map(
                        |session| mirri_persistence::lifecycle::RunningSessionEntry {
                            session_id: session.session_id.clone(),
                            workspace_key: session.workspace_key.clone(),
                            title: session.title.clone(),
                            interrupted_at: session.last_activity_ms,
                        },
                    )
                    .collect();
                let record = mirri_persistence::lifecycle::GracefulRecord {
                    instance: instance.clone(),
                    exited_at,
                    running_sessions: running,
                };
                if let Err(error) =
                    mirri_persistence::lifecycle::write_graceful(root, &record).await
                {
                    tracing::warn!(
                        %error,
                        instance = %instance,
                        "failed to write the graceful-exit record; continuing shutdown"
                    );
                }
            }
        }
        // The engine-side interruption, running AFTER the record is on disk
        // and BEFORE the flag rises: the record's snapshot saw the turns
        // still running, while the cancel lands before the drain starts —
        // a cancelled turn settles inside the drain window instead of
        // burning all of it. Sessions waiting on a user decision (D-M6)
        // are excluded — their turns are not "in flight" from the engine's
        // perspective. Best-effort: an engine without a turn registry
        // reports none and nothing is cancelled, exactly as before this
        // seam existed.
        let to_cancel: Vec<String> = snapshot
            .iter()
            .filter(|session| !session.pending_interaction)
            .map(|session| session.session_id.clone())
            .collect();
        if !to_cancel.is_empty() {
            tracing::info!(
                sessions = ?to_cancel,
                "cancelling running turns for graceful shutdown"
            );
            self.engine.cancel_running_turns(&to_cancel).await;
        }
        // ADR-006 (裁决 2, Task 12): the graceful exit takes the rolling
        // two-generation snapshot of the session library — the same
        // discipline the pre-migration backup runs, so a clean shutdown
        // always leaves a recovery point for the next boot's pyramid.
        // Best-effort (the F.4 posture): a failed backup logs and never
        // blocks the shutdown.
        if !self
            .shutdown_backup_done
            .swap(true, std::sync::atomic::Ordering::SeqCst)
            && let Some(home) = self
                .home_dir
                .clone()
                .or_else(|| mirri_core::config::mirri_home_dir().ok())
            && home.join("session-index.db").exists()
            && let Err(error) =
                mirri_session_index::backup::backup_library(&home.join("session-index.db"))
        {
            tracing::warn!(
                %error,
                "failed to snapshot the session library at shutdown; continuing"
            );
        }
        let _ = self.shutdown_tx.send_replace(true);
    }

    /// Get a receiver for the shutdown signal.
    pub fn shutdown_rx(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Drain every in-flight engine call before the server returns — the
    /// graceful-shutdown backstop. Closes the tracker (no new tracked
    /// tasks; already-spawned ones keep running) and waits for them to
    /// finish, bounded by `timeout` so a wedged engine call cannot hang
    /// the shutdown forever. Connections and their writers are still
    /// alive at this point, so the drained calls' responses reach their
    /// clients instead of dying as "task vanished" errors.
    pub async fn drain_engine_calls(&self, timeout: Duration) {
        self.engine_call_tracker.close();
        let wait = self.engine_call_tracker.wait();
        if tokio::time::timeout(timeout, wait).await.is_err() {
            tracing::warn!(
                ?timeout,
                "graceful shutdown timed out waiting for in-flight engine calls; aborting them"
            );
        }
    }

    /// Dispatch one RPC call — the single entry point all three transports
    /// share (WS `dispatch_registry`, HTTP `rpc_call`, IPC `handle_request`).
    ///
    /// Semantics (M5-B3a):
    ///
    /// 1. **Transport registry first** — methods with a local handler
    ///    (`session.get`, `file.*`, `btw.start`, …) run here.
    /// 2. **Engine fall-through only when the registry gate passes** — the
    ///    method must be a [`mirri_proto::rpc`] row whose availability
    ///    `serves_server()`. This keeps the serve wire surface exactly the
    ///    fact table's server-current rows: embedded-only methods
    ///    (`session.getHistory`, `config.diagnostics`, …) and unknown names
    ///    answer `-32601`.
    /// 3. **In-flight tracking** — a fire-mode `message.send` engine call is
    ///    registered in the shared in-flight map (keyed
    ///    `"{session_id}:{agent_id}:{turn_id}"`) and reaped by a watcher on
    ///    the session's terminal turn event, so `session.status` /
    ///    `session.snapshot` keep their `running`/`busy` derivation.
    pub async fn dispatch(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let params = if params.is_null() { json!({}) } else { params };

        if let Some(handler) = self.rpc_registry.get(method) {
            return handler.handle(params).await;
        }

        // The registry gate: the serve wire surface is a recorded fact, not
        // a routing rule — no method appears on the serve wire that the fact
        // table does not mark `serves_server`.
        let Some(entry) = mirri_proto::rpc::get(method) else {
            return Err(RpcError::MethodNotFound(method.to_string()));
        };
        if !entry.availability.serves_server() {
            return Err(RpcError::MethodNotFound(method.to_string()));
        }

        self.dispatch_engine(method, params).await
    }

    /// Run an engine call on the seam, mapping the adapter's errors back
    /// onto the RPC error surface and tracking fire-mode turns in the shared
    /// in-flight map.
    async fn dispatch_engine(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        // Fire-mode message.send: [`Self::prepare_fire_watch`] subscribes the
        // session's terminal turn event channel BEFORE the engine call
        // starts and hands the live receiver to the in-flight watcher, so
        // the watcher cannot miss the turn's terminal event (even for an
        // instant turn whose terminal event is published synchronously from
        // inside the engine call).
        let fire_watch = if method == "message.send"
            && params.get("mode").and_then(Value::as_str) == Some("fire")
        {
            self.prepare_fire_watch(&params).await
        } else {
            None
        };

        let (tx, rx) = tokio::sync::oneshot::channel();
        let engine = Arc::clone(&self.engine);
        let method = method.to_string();
        let call_params = params.clone();
        // Track the engine call so the graceful-shutdown drain can wait for
        // it (a TaskTracker-spawned task keeps running after the tracker is
        // closed — only `wait` blocks until every tracked task finishes).
        let handle = self
            .engine_call_tracker
            .spawn(async move {
                let outcome = engine.call_method(&method, call_params).await;
                let _ = tx.send(outcome);
            });

        let outcome = rx.await.map_err(|_| {
            // The oneshot sender is dropped without sending exactly when the
            // engine-call task was cancelled mid-call — a runtime shutdown
            // abort, or a panic inside the engine handler. Report that
            // honestly instead of a bare "vanished" internal error: the
            // client can tell a terminating server from a broken one.
            RpcError::internal(
                "engine call terminated without a response (the task was \
                 cancelled or panicked — the server may be shutting down)",
            )
        })?;

        match outcome {
            Ok(value) => {
                // The engine call ended; for a fire-mode send the entry it
                // tracked is the turn that continues in the engine. Derive
                // the `{session}:{agent}:{turn}` key from the engine's own
                // result (the same key format the in-flight map has always
                // used) and let the watcher reap it at the turn's end.
                if let Some(watch) = fire_watch
                    && let (Some(agent_id), Some(turn_id)) = (
                        value.get("agent_id").and_then(Value::as_str),
                        value.get("turn_id").and_then(Value::as_str),
                    )
                {
                    let key = format!("{}:{}:{}", watch.session_id, agent_id, turn_id);
                    self.in_flight_turns
                        .lock()
                        .await
                        .insert(key.clone(), handle);
                    crate::ws_rpc::spawn_in_flight_watcher(
                        watch.live,
                        turn_id.to_string(),
                        key,
                        Arc::clone(&self.in_flight_turns),
                    );
                }
                Ok(value)
            }
            Err(engine_error) => Err(RpcError::from(engine_error)),
        }
    }

    /// Subscribe to the addressed session's event channel for the in-flight
    /// watcher BEFORE the engine call starts, so the watcher's live receiver
    /// is already positioned when the terminal event is published (an
    /// instant fire-mode turn can publish it synchronously from inside
    /// `call_method`). Returns `None` when the session does not exist (the
    /// engine call will fail with not-found anyway) or the message is not a
    /// fire-mode send.
    async fn prepare_fire_watch(&self, params: &Value) -> Option<FireWatch> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .or_else(|| params.get("session_id").and_then(Value::as_str))?;
        // Route through the seam (W3): the addressed session's artifacts come
        // from its owning workspace's manager, and a persisted-only session
        // (a restart left it on disk) is resumed on demand before the watcher
        // subscribes — the fire-mode send's events reach the live receiver.
        let mut artifacts = self.session_routing.session_artifacts(session_id);
        if artifacts.is_none() && !self.session_routing.is_closed(session_id) {
            self.session_routing.restore_session(session_id).await;
            artifacts = self.session_routing.session_artifacts(session_id);
        }
        let artifacts = artifacts?;
        let channel = self.session_event_channels.get_or_create(
            session_id,
            Arc::clone(&artifacts.event_bus),
            self.server_id.clone().into(),
        );
        // The live subscribe happens here — before the engine call — and
        // the receiver travels with the watch into the watcher. `None`
        // cursor: the watcher only cares about events that arrive from now
        // on, and the pre-engine-call position is exactly what makes the
        // instant-turn guarantee hold.
        let (_, _, live) = channel.subscribe(None);
        Some(FireWatch {
            session_id: session_id.to_string(),
            live,
        })
    }
}

/// The pre-subscribed channel handle a fire-mode `message.send` engine call
/// is tracked against: the session id for the in-flight key plus the live
/// receiver already positioned (subscribed in [`ServerState::prepare_fire_watch`],
/// before the engine call) so the in-flight watcher observes the turn's
/// terminal event no matter how fast the turn completes.
struct FireWatch {
    session_id: String,
    live: broadcast::Receiver<Arc<crate::ws_rpc::SessionEventRecord>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirri_core::SessionEvent;
    use mirri_core::SessionId;
    use mirri_transport::adapter::EngineError;
    use mirri_transport::adapter::ReverseRpcHandler;
    use mirri_transport::adapter::RunningSessionSnapshot;
    use mirri_transport::frame::JsonRpcNotification;
    use serde_json::json;
    use tokio::sync::mpsc;

    /// A stub engine that answers `session.create` with a fixed payload and
    /// treats every other method as unknown — enough to exercise the
    /// dispatch gate without booting a real engine.
    struct StubEngine;

    #[async_trait::async_trait]
    impl EngineAdapter for StubEngine {
        async fn call_method(&self, method: &str, _params: Value) -> Result<Value, EngineError> {
            match method {
                "session.create" => Ok(json!({ "id": "session-stub", "title": "stub" })),
                "message.send" => Ok(json!({
                    "ok": true,
                    "session_id": "session-stub",
                    "agent_id": "main",
                    "turn_id": "turn-stub",
                })),
                other => Err(EngineError::MethodNotFound(other.to_string())),
            }
        }

        async fn subscribe_events(
            &self,
        ) -> Result<mpsc::Receiver<JsonRpcNotification>, EngineError> {
            let (_tx, rx) = mpsc::channel(8);
            Ok(rx)
        }

        async fn on_reverse_rpc(&self, _handler: ReverseRpcHandler) -> Result<(), EngineError> {
            Ok(())
        }

        async fn dispose(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }

    fn test_state(engine: Arc<dyn EngineAdapter>) -> ServerState {
        let tmp = tempfile::tempdir().expect("tempdir must be creatable");
        let workspace = Arc::new(mirri_core::WorkspaceScope::new(
            mirri_core::WorkspaceId::new("state-test"),
            tmp.path().to_path_buf(),
            mirri_core::WorkspaceScopeConfig::default(),
        ));
        let manager = Arc::new(SessionManager::new(workspace));
        ServerState::with_engine(engine, manager, "test-version".to_string(), None)
    }

    #[test]
    fn should_carry_engine_version_and_auth_token_when_state_is_built_with_engine() {
        // Given a stub engine and a session manager on a throwaway workspace
        let tmp = tempfile::tempdir().expect("tempdir must be creatable");
        let workspace = Arc::new(mirri_core::WorkspaceScope::new(
            mirri_core::WorkspaceId::new("state-test"),
            tmp.path().to_path_buf(),
            mirri_core::WorkspaceScopeConfig::default(),
        ));
        let manager = Arc::new(SessionManager::new(workspace));
        let engine: Arc<dyn EngineAdapter> = Arc::new(StubEngine);

        // When the state is constructed with the engine and a token
        let state = ServerState::with_engine(
            engine,
            manager,
            "0.1.0-state".to_string(),
            Some("secret-token".to_string()),
        );

        // Then the identity, auth token and version ride on the state
        assert_eq!(state.auth_token.as_deref(), Some("secret-token"));
        assert_eq!(state.version, "0.1.0-state");
        assert!(!state.server_id.is_empty(), "server id is minted");
    }

    #[tokio::test]
    async fn should_dispatch_transport_registry_first_then_engine_fall_through_and_gate() {
        // Given a state whose engine answers session.create and nothing else
        let state = test_state(Arc::new(StubEngine));

        // When a transport-owned method is called, the registry answers —
        // a session.get on a missing session is a registry NotFound, never
        // an engine MethodNotFound.
        let error = state
            .dispatch("session.get", json!({ "sessionId": "no-such-session" }))
            .await
            .expect_err("session.get is transport-owned");
        assert!(matches!(error, RpcError::NotFound(_)));

        // When a serve-wire engine method is called, the engine answers
        let result = state
            .dispatch("session.create", json!({ "title": "engine-session" }))
            .await
            .expect("engine fall-through succeeds");
        assert_eq!(result["id"], json!("session-stub"));

        // When an embedded-only method is called, the registry gate blocks it
        let error = state
            .dispatch("cron.list", json!({}))
            .await
            .expect_err("embedded-only method is gated off the serve wire");
        assert!(matches!(error, RpcError::MethodNotFound(ref m) if m == "cron.list"));

        // When a never-registered method is called, it is method-not-found
        let error = state
            .dispatch("no.such.method", json!({}))
            .await
            .expect_err("unknown method is method-not-found");
        assert!(matches!(error, RpcError::MethodNotFound(ref m) if m == "no.such.method"));
    }

    /// A stub engine that answers `message.send` "instantly": the turn's
    /// terminal event is published on the session's event bus synchronously
    /// from inside `call_method` — before the fire-mode response returns.
    /// That is exactly the worst case for the in-flight watcher's
    /// subscription ordering: with the live subscribe happening after the
    /// engine call, the terminal event would already be gone (a broadcast
    /// with no receivers drops) and the watcher would wait forever.
    struct InstantTurnEngine {
        manager: Arc<SessionManager>,
    }

    #[async_trait::async_trait]
    impl EngineAdapter for InstantTurnEngine {
        async fn call_method(&self, method: &str, params: Value) -> Result<Value, EngineError> {
            if method == "message.send" {
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .or_else(|| params.get("session_id").and_then(Value::as_str))
                    .expect("message.send carries a session id")
                    .to_string();
                let artifacts = self
                    .manager
                    .session_artifacts(&SessionId::new(session_id.clone()))
                    .expect("the addressed session exists");
                artifacts.event_bus.publish(SessionEvent::TurnStarted {
                    agent_id: "main".to_string(),
                    session_id: session_id.clone(),
                    turn_id: "turn-instant".to_string(),
                });
                artifacts.event_bus.publish(SessionEvent::TurnCompleted {
                    agent_id: "main".to_string(),
                    session_id: session_id.clone(),
                    turn_id: "turn-instant".to_string(),
                    stop_reason: "end_turn".to_string(),
                    wire_turn_id: 0,
                    duration_ms: None,
                    ended_at_ms: None,
                });
                return Ok(json!({
                    "ok": true,
                    "session_id": session_id,
                    "agent_id": "main",
                    "turn_id": "turn-instant",
                }));
            }
            Err(EngineError::MethodNotFound(method.to_string()))
        }

        async fn subscribe_events(
            &self,
        ) -> Result<mpsc::Receiver<JsonRpcNotification>, EngineError> {
            let (_tx, rx) = mpsc::channel(8);
            Ok(rx)
        }

        async fn on_reverse_rpc(&self, _handler: ReverseRpcHandler) -> Result<(), EngineError> {
            Ok(())
        }

        async fn dispose(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn should_reap_instant_fire_mode_turn_when_terminal_event_publishes_during_engine_call() {
        // Given a state whose engine completes a fire-mode turn synchronously
        // from inside call_method (the terminal event is on the bus before
        // the fire-mode response returns) and a live session to address
        let tmp = tempfile::tempdir().expect("tempdir must be creatable");
        let workspace = Arc::new(mirri_core::WorkspaceScope::new(
            mirri_core::WorkspaceId::new("state-instant"),
            tmp.path().to_path_buf(),
            mirri_core::WorkspaceScopeConfig::default(),
        ));
        let manager = Arc::new(SessionManager::new(workspace));
        let now = chrono::Utc::now();
        manager
            .create_session_with_id(
                SessionId::new("instant"),
                mirri_core::SessionMetadata {
                    title: "instant turn".to_string(),
                    created_at: now,
                    updated_at: now,
                    tags: Default::default(),
                    archived: false,
                    is_custom_title: false,
                    work_dir: None,
                    last_prompt: None,
                    forked_from: None,
                    cache_root_id: None,
                    custom: None,
                    last_used_at: None,
                    halted: false,
                },
                mirri_core::SessionScopeConfig::default(),
            )
            .await
            .expect("create session");
        let engine: Arc<dyn EngineAdapter> = Arc::new(InstantTurnEngine {
            manager: Arc::clone(&manager),
        });
        let state =
            ServerState::with_engine(Arc::clone(&engine), manager, "0.1.0-test".to_string(), None);

        // When a fire-mode message.send is dispatched
        let result = state
            .dispatch(
                "message.send",
                json!({ "sessionId": "instant", "mode": "fire", "text": "hi" }),
            )
            .await
            .expect("fire-mode send succeeds");
        assert_eq!(result["turn_id"], "turn-instant");

        // Then the in-flight entry the dispatch wrapper registered is reaped:
        // the pre-engine-call subscribe in prepare_fire_watch observed the
        // terminal event call_method published, so the watcher ends instead
        // of leaving a stale running entry behind.
        mirri_test_support::wait_for::wait_for_async_result(
            Duration::from_secs(5),
            Duration::from_millis(20),
            || async {
                state
                    .in_flight_turns
                    .lock()
                    .await
                    .is_empty()
                    .then_some(())
            },
        )
        .await
        .expect(
            "in-flight entry was never reaped: the watcher missed the instant turn's terminal event",
        );
    }

    /// A stub engine whose `session.create` takes 300ms — slow enough to be
    /// in flight when a shutdown drain starts (virtual under the paused
    /// clock of the drain test below).
    struct SlowEngine;

    #[async_trait::async_trait]
    impl EngineAdapter for SlowEngine {
        async fn call_method(&self, method: &str, _params: Value) -> Result<Value, EngineError> {
            if method == "session.create" {
                tokio::time::sleep(Duration::from_millis(300)).await; // hygiene-allow: D: paused clock 虚拟 fixture 工时
                return Ok(json!({ "id": "session-slow" }));
            }
            Err(EngineError::MethodNotFound(method.to_string()))
        }

        async fn subscribe_events(
            &self,
        ) -> Result<mpsc::Receiver<JsonRpcNotification>, EngineError> {
            let (_tx, rx) = mpsc::channel(8);
            Ok(rx)
        }

        async fn on_reverse_rpc(&self, _handler: ReverseRpcHandler) -> Result<(), EngineError> {
            Ok(())
        }

        async fn dispose(&self) -> Result<(), EngineError> {
            Ok(())
        }
    }
    /// Given an engine call in flight, When the shutdown drain runs, Then the
    /// in-flight call completes and returns its result — the drain must let
    /// tracked engine calls finish instead of abandoning them to a runtime
    /// drop (the "engine call task vanished" incident, 2026-10-12).
    #[tokio::test(start_paused = true)]
    async fn should_complete_in_flight_engine_calls_when_shutdown_drain_runs() {
        // Given a state whose engine answers slowly
        let state = test_state(Arc::new(SlowEngine));

        // When an engine call is dispatched (still in flight) and the shutdown
        // drain runs concurrently — closing the tracker first, exactly like
        // `serve`'s post-shutdown path
        let dispatch = tokio::spawn({
            let state = state.clone();
            async move { state.dispatch("session.create", json!({})).await }
        });
        // The engine call must actually start (register on the tracker)
        // before the tracker closes (the close only blocks NEW tracked
        // tasks) — the in-flight registration is the signal, not a fixed
        // yield.
        mirri_test_support::wait_for::wait_for_async(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(10),
            || (!state.engine_call_tracker.is_empty()).then_some(()),
        )
        .await
        .expect("the engine call must register on the tracker before the drain closes it");
        state.drain_engine_calls(Duration::from_secs(5)).await;

        // Then the in-flight call completes with its real result, not an
        // internal "task vanished" error
        let result = dispatch.await.expect("dispatch task joins");
        let value = result.expect("the drained engine call completes successfully");
        assert_eq!(value["id"], json!("session-slow"));
    }

    /// Given an engine call that never completes, When the shutdown drain runs
    /// with a short timeout, Then the drain returns at the timeout instead of
    /// hanging the shutdown forever.
    #[tokio::test]
    async fn should_return_at_the_timeout_when_a_drained_engine_call_never_completes() {
        // Given a state whose engine hangs forever
        struct HangingEngine;
        #[async_trait::async_trait]
        impl EngineAdapter for HangingEngine {
            async fn call_method(
                &self,
                method: &str,
                _params: Value,
            ) -> Result<Value, EngineError> {
                if method == "session.create" {
                    std::future::pending::<()>().await;
                }
                Err(EngineError::MethodNotFound(method.to_string()))
            }
            async fn subscribe_events(
                &self,
            ) -> Result<mpsc::Receiver<JsonRpcNotification>, EngineError> {
                let (_tx, rx) = mpsc::channel(8);
                Ok(rx)
            }
            async fn on_reverse_rpc(&self, _handler: ReverseRpcHandler) -> Result<(), EngineError> {
                Ok(())
            }
            async fn dispose(&self) -> Result<(), EngineError> {
                Ok(())
            }
        }
        let state = test_state(Arc::new(HangingEngine));

        // When the engine call is in flight and the drain runs with a short
        // timeout
        let dispatch = tokio::spawn({
            let state = state.clone();
            async move { state.dispatch("session.create", json!({})).await }
        });
        // The call must be in flight (registered on the tracker) before the
        // drain — the in-flight registration is the signal, not a fixed
        // yield.
        mirri_test_support::wait_for::wait_for_async(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(10),
            || (!state.engine_call_tracker.is_empty()).then_some(()),
        )
        .await
        .expect("the engine must be in flight before the drain runs");
        let started = std::time::Instant::now();
        state.drain_engine_calls(Duration::from_millis(200)).await;

        // Then the drain returns around the timeout rather than hanging
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the drain must be bounded by its timeout"
        );
        dispatch.abort();
    }

    /// Given a lifecycle root and instance configured on the state, When a
    /// graceful shutdown is requested, Then a graceful-exit record exists under
    /// `<root>/<instance>/graceful.json` with the instance id and (for a stub
    /// engine with no running sessions) an empty running-session list.
    #[tokio::test]
    async fn should_write_graceful_record_when_shutdown_requested() {
        use mirri_persistence::lifecycle;

        // Given a stub engine and a state with the lifecycle root injected
        let mut state = test_state(Arc::new(StubEngine));
        let home = tempfile::tempdir().expect("tempdir must be creatable");
        let root = lifecycle::lifecycle_root(home.path());
        state.set_lifecycle_root(root.clone(), "55827-1770000000".to_string());

        // When a graceful shutdown is requested
        state.request_shutdown().await;

        // Then the graceful-exit record exists for this instance with no
        // running sessions (the stub engine reports none)
        let record = lifecycle::read_graceful(&root, "55827-1770000000")
            .await
            .expect("graceful record written");
        assert_eq!(record.instance, "55827-1770000000");
        assert!(record.running_sessions.is_empty());
        assert!(record.exited_at > 0, "the exit moment is stamped");

        // And the shutdown flag itself was raised
        assert!(*state.shutdown_rx().borrow());
    }

    /// Given a state with no lifecycle root (tests, non-serve hosts), When a
    /// graceful shutdown is requested, Then nothing is written and the call
    /// does not panic — the lifecycle record is an optional decoration of the
    /// shutdown, never a precondition.
    #[tokio::test]
    async fn should_not_write_graceful_when_root_unset() {
        // Given a default state (no lifecycle root)
        let state = test_state(Arc::new(StubEngine));

        // When a graceful shutdown is requested
        state.request_shutdown().await;

        // Then the shutdown flag is raised and no lifecycle side effect occurs
        assert!(*state.shutdown_rx().borrow());
    }

    /// A stub engine with one running session whose snapshot empties once
    /// the turns are cancelled — the real engine's registry behaves the
    /// same (a cancelled turn is synchronously removed from the in-flight
    /// registry). This is what pins the record-then-cancel ordering: a
    /// shutdown that cancelled first would write an EMPTY graceful record.
    struct CancellingEngine {
        state: Arc<std::sync::Mutex<CancellingEngineLog>>,
    }

    #[derive(Default)]
    struct CancellingEngineLog {
        cancelled: bool,
    }

    #[async_trait::async_trait]
    impl EngineAdapter for CancellingEngine {
        async fn call_method(&self, _method: &str, _params: Value) -> Result<Value, EngineError> {
            Err(EngineError::MethodNotFound(_method.to_string()))
        }

        async fn subscribe_events(
            &self,
        ) -> Result<mpsc::Receiver<JsonRpcNotification>, EngineError> {
            let (_tx, rx) = mpsc::channel(8);
            Ok(rx)
        }

        async fn on_reverse_rpc(&self, _handler: ReverseRpcHandler) -> Result<(), EngineError> {
            Ok(())
        }

        async fn dispose(&self) -> Result<(), EngineError> {
            Ok(())
        }

        async fn snapshot_running_sessions(&self) -> Vec<RunningSessionSnapshot> {
            if self.state.lock().unwrap().cancelled {
                return Vec::new();
            }
            vec![RunningSessionSnapshot {
                session_id: "session-running".to_string(),
                workspace_key: "ws".to_string(),
                title: "running".to_string(),
                last_activity_ms: 1,
                pending_interaction: false,
            }]
        }

        async fn cancel_running_turns(&self, session_ids: &[String]) {
            self.state.lock().unwrap().cancelled = true;
            assert_eq!(session_ids, &["session-running".to_string()]);
        }
    }

    /// Given a running session's turn in flight, When a graceful shutdown is
    /// requested, Then the graceful record is written with the session
    /// BEFORE the engine cancels the turn — the record must reflect the
    /// pre-interruption state, or the recovery list would drop the session.
    #[tokio::test]
    async fn should_cancel_running_turns_after_graceful_record_on_shutdown() {
        use mirri_persistence::lifecycle;

        // Given a state whose engine has one running session and a lifecycle
        // root injected
        let engine_log = Arc::new(std::sync::Mutex::new(CancellingEngineLog::default()));
        let mut state = test_state(Arc::new(CancellingEngine {
            state: Arc::clone(&engine_log),
        }));
        let home = tempfile::tempdir().expect("tempdir must be creatable");
        let root = lifecycle::lifecycle_root(home.path());
        state.set_lifecycle_root(root.clone(), "55827-1770000001".to_string());

        // When a graceful shutdown is requested
        state.request_shutdown().await;

        // Then the graceful record carries the running session
        let record = lifecycle::read_graceful(&root, "55827-1770000001")
            .await
            .expect("graceful record written");
        assert_eq!(
            record
                .running_sessions
                .iter()
                .map(|s| s.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["session-running"]
        );

        // And the engine cancelled the session's turn — with a snapshot
        // that empties after the cancel, this assertion only holds when
        // the record was written from the pre-cancel snapshot
        assert!(engine_log.lock().unwrap().cancelled);

        // And the shutdown flag was raised
        assert!(*state.shutdown_rx().borrow());
    }

    /// Given an engine with no running sessions, When a graceful shutdown is
    /// requested, Then the cancel call is a no-op (the default trait method
    /// observes nothing) and the shutdown flag is still raised — the
    /// interruption is best-effort and never blocks the shutdown itself.
    #[tokio::test]
    async fn should_raise_shutdown_flag_when_engine_has_no_running_turns_to_cancel() {
        // Given a stub engine with no running sessions and no lifecycle root
        let state = test_state(Arc::new(StubEngine));

        // When a graceful shutdown is requested
        state.request_shutdown().await;

        // Then the shutdown flag is raised — the no-running-turns path is
        // a no-op cancel, not an error
        assert!(*state.shutdown_rx().borrow());
    }
    /// Given a home carrying a session library, When the graceful
    /// shutdown runs twice (a concurrent signal racing the HTTP endpoint),
    /// Then the two-generation backup snapshot is taken exactly once and
    /// the newest generation exists on disk (ADR-006 裁决 2 / Task 12).
    #[tokio::test(flavor = "multi_thread")]
    async fn should_snapshot_the_library_once_across_concurrent_shutdown_signals() {
        let home = tempfile::tempdir().expect("home tempdir");
        let db_path = home.path().join("session-index.db");
        let index = mirri_session_index::SessionIndex::open(&db_path).unwrap();
        let now = chrono::Utc::now();
        index
            .bulk_upsert_sessions(&[mirri_session_index::SessionRow {
                id: "session_shutdown".to_string(),
                workspace_id: "wd_shutdown".to_string(),
                cwd: None,
                title: Some("shutdown backup".to_string()),
                created_at: now,
                updated_at: now,
                archived: false,
                tags: Vec::new(),
                custom: None,
                last_prompt: None,
                state_mtime: None,
                archived_at: None,
                compressed: false,
                compressed_at: None,
                last_used_at: None,
                pre_compressed_size: None,
                pinned: false,
                pinned_at: None,
                pin_color: None,
                halted: false,
            }])
            .unwrap();
        drop(index);

        struct ShutdownEngine;
        #[async_trait::async_trait]
        impl mirri_transport::adapter::EngineAdapter for ShutdownEngine {
            async fn call_method(
                &self,
                _method: &str,
                _params: serde_json::Value,
            ) -> Result<serde_json::Value, EngineError> {
                Ok(serde_json::json!({}))
            }
            async fn snapshot_running_sessions(
                &self,
            ) -> Vec<RunningSessionSnapshot> {
                Vec::new()
            }
            async fn cancel_running_turns(&self, _session_ids: &[String]) {}
            async fn subscribe_events(
                &self,
            ) -> Result<mpsc::Receiver<JsonRpcNotification>, EngineError> {
                let (_tx, rx) = mpsc::channel(8);
                Ok(rx)
            }
            async fn on_reverse_rpc(&self, _handler: ReverseRpcHandler) -> Result<(), EngineError> {
                Ok(())
            }
            async fn dispose(&self) -> Result<(), EngineError> {
                Ok(())
            }
        }
        // Given the home injected into the state (the shutdown backup
        // snapshots this state's home, so no process env is involved)
        let state = test_state(std::sync::Arc::new(ShutdownEngine))
            .with_home_dir(home.path().to_path_buf());
        state.request_shutdown().await;
        state.request_shutdown().await;

        let newest = home.path().join("session-index.db.bak");
        assert!(
            newest.exists(),
            "the shutdown snapshot's newest generation exists"
        );
    }
}
