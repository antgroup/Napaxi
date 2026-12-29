//! Tool listing, descriptor enumeration, remote tool loading, and tool calls.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;

use super::headers::{effective_headers, is_http_like_transport};
use super::helpers::{CallToolResult, ListToolsResult, McpRequest, McpResponse};
use super::oauth::refresh_server_oauth_if_needed;
use super::store::{default_user, load_state, save_state};
use super::tool_descriptor::{prefixed_tool_name, remote_tool_name, tool_json};
use super::transport::{send_mcp_request, send_mcp_sse_sequence, send_mcp_transport_sequence};
use super::types::{McpServer, McpTool, McpTransport};

/// Minimum spacing between lazy-load retry attempts for a server whose
/// `tools/list` call failed. Prevents a failing MCP server from being
/// hammered on every `list_tools` / `tool_descriptors` call while still
/// letting it recover (e.g. after the server comes back online).
const TOOLS_RETRY_BACKOFF: Duration = Duration::from_secs(60);

// Monotonic clock policy (AC-3 / monotonic 域审计, DIMA-2026110600120401874):
//
// `McpServer::last_tools_attempt_at` is persisted to disk as RFC3339 —
// `chrono::Utc::now()` is the correct clock there (cross-process). The
// `should_retry_lazy_load` elapsed decision, however, lives entirely
// in-process: it asks "have enough monotonic seconds passed since the
// last attempt on THIS server in THIS process?" That question belongs to
// `std::time::Instant`, NOT `chrono::Utc::now()`, mirroring the precedent
// in `crates/core/src/evolution/store.rs` (`monotonic_anchors`).
//
// The wall-clock timestamp stays on disk for cross-process back-off
// after a restart; the in-process anchor below is preferred when present
// (this process performed a recent attempt for the same server) and the
// wall-clock stays as the fallback when the process was just restarted
// and has no anchor recorded yet. See `monotonic_lazy_attempt_anchors`
// and the audit report in `crates/core/src/evolution/mod.rs`.

fn monotonic_lazy_attempt_anchors() -> &'static Mutex<HashMap<String, Instant>> {
    static ANCHORS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    ANCHORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record (or refresh) the in-process monotonic anchor for the lazy-load
/// attempt of the given server, keyed by `"<user_id>::<server_name>"`.
fn record_lazy_load_monotonic_anchor(server: &McpServer, at: Instant) {
    if let Ok(mut anchors) = monotonic_lazy_attempt_anchors().lock() {
        anchors.insert(lazy_anchor_key(server), at);
    }
}

/// Drop the monotonic anchor for `server` — used on the success path
/// where retries are no longer throttled (the server successfully listed
/// its tools, the next call should retry eagerly).
fn clear_lazy_load_monotonic_anchor(server: &McpServer) {
    if let Ok(mut anchors) = monotonic_lazy_attempt_anchors().lock() {
        anchors.remove(&lazy_anchor_key(server));
    }
}

fn lazy_anchor_key(server: &McpServer) -> String {
    format!("{}::{}", server.user_id, server.name)
}

pub fn list_tools(files_dir: &str, server_name: &str, user_id: &str) -> String {
    let user_id = default_user(user_id);
    let mut state = load_state(files_dir);
    ensure_active_tools_loaded_blocking(files_dir, &mut state, &user_id, server_name);
    let tools: Vec<_> = state
        .servers
        .iter()
        .filter(|server| server.user_id == user_id && server.active)
        .filter(|server| server_name.trim().is_empty() || server.name == server_name)
        .flat_map(|server| server.tools.iter().map(|tool| tool_json(server, tool)))
        .collect();
    serde_json::to_string(&tools).unwrap_or_else(|_| "[]".to_string())
}

pub fn tool_descriptors(
    files_dir: &str,
    user_id: &str,
) -> Vec<crate::tool_registry::ToolDescriptor> {
    let user_id = default_user(user_id);
    let mut state = load_state(files_dir);
    // Pass an empty server filter so every active server's tool list is
    // lazily fetched before we enumerate descriptors.
    ensure_active_tools_loaded_blocking(files_dir, &mut state, &user_id, "");
    state
        .servers
        .iter()
        .filter(|server| server.user_id == user_id && server.active)
        .flat_map(|server| {
            server
                .tools
                .iter()
                .map(|tool| crate::tool_registry::ToolDescriptor {
                    name: prefixed_tool_name(&server.name, &tool.name),
                    description: if tool.description.trim().is_empty() {
                        format!("MCP tool '{}' from server '{}'", tool.name, server.name)
                    } else {
                        format!("{} (MCP server: {})", tool.description, server.name)
                    },
                    parameters: tool.input_schema.clone(),
                    effect: crate::tool_registry::ToolEffect::External,
                })
        })
        // Run descriptor admission so policy hooks can hide MCP tools from
        // the agent's tool list. `admit_tool_descriptor` falls back to the
        // tool name as the capability id when no static mapping matches
        // (MCP tool names are `{server}_{name}`); policy hooks can branch
        // on either the subject prefix or the `napaxi.mcp.runtime`
        // capability id.
        .filter(|descriptor| crate::capabilities::admit_tool_descriptor(&descriptor.name).is_ok())
        .collect()
}

/// A first-time MCP server startup failure surfaced for fail-fast. The lazy
/// tool loader caches `tools_error` plus `tools_loaded = false` when a remote
/// `tools/list` call fails; a turn that starts in that state must not silently
/// proceed as if the tools were available (idea ref: OpenClaw #176154).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpStartupFailure {
    pub server: String,
    pub reason: String,
}

impl std::fmt::Display for McpStartupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MCP server '{}' startup failed: {}. Retry: mcp_server_activate({}) or check OAuth/transport.",
            self.server, self.reason, self.server
        )
    }
}

/// Returns the first active MCP server in `state` for `user_id` whose
/// `tools/list` failed (`tools_loaded = false` AND `tools_error = Some(..)`).
/// Used by callers that already have a freshly-loaded `McpState` (after the
/// lazy-load has populated `tools_error` in memory) to fail-fast rather than
/// silently proceeding with a partial tool inventory (idea ref: OpenClaw
/// #176154).
pub(super) fn startup_failure_in_state(
    state: &super::types::McpState,
    user_id: &str,
) -> Option<McpStartupFailure> {
    state
        .servers
        .iter()
        .filter(|server| server.user_id == user_id && server.active)
        .find_map(|server| {
            if !server.tools_loaded {
                server.tools_error.clone().map(|reason| McpStartupFailure {
                    server: server.name.clone(),
                    reason,
                })
            } else {
                None
            }
        })
}

/// Returns the first active MCP server for `account_id` whose `tools/list`
/// failed. Triggers the lazy tool load (which populates `tools_error` /
/// `tools_loaded` in memory) before inspecting state, so a freshly-failed
/// startup IS detected even though the cached `tools_error` is not part of
/// the on-disk JSON shape (idea ref: OpenClaw #176154).
pub fn mcp_startup_failure(files_dir: &str, account_id: &str) -> Option<McpStartupFailure> {
    let user_id = default_user(account_id);
    let mut state = load_state(files_dir);
    ensure_active_tools_loaded_blocking(files_dir, &mut state, &user_id, "");
    startup_failure_in_state(&state, &user_id)
}

/// Strict variant of [`tool_descriptors`] that rebuilds the unpinned tool
/// inventory and surfaces a single failing active server, distinguishing two
/// inventory states:
///
/// - Catalog replacement (`server.active = true`): a loaded server
///   (`tools_loaded = true`, `tools_error = None`) is included in the
///   rebuilt inventory; a failed server (`tools_loaded = false`,
///   `tools_error = Some(..)`) is excluded from the schedulable list and
///   reported as the returned `Option<McpStartupFailure>` so the
///   turn-prepare path can fail-fast on it (`#176154`), while healthy
///   servers' tools stay visible (idea ref: OpenClaw `#0876648c0`); a
///   pending server (`tools_loaded = false`, `tools_error = None`) is
///   neither included nor reported (lazy-load decides retry inside
///   `ensure_active_tools_loaded_blocking`).
/// - Runtime shutdown (`server.active = false`): silently excluded, never
///   merged into the failure report.
///
/// Replaces the previous `Result<Vec<_>, McpStartupFailure>` shape, which on
/// a single failing active server dropped every healthy server's descriptors
/// (`Vec::new()` at the caller) and zeroed the persisted preflight snapshot.
pub fn tool_descriptors_strict(
    files_dir: &str,
    account_id: &str,
) -> (
    Vec<crate::tool_registry::ToolDescriptor>,
    Option<McpStartupFailure>,
) {
    let user_id = default_user(account_id);
    let mut state = load_state(files_dir);
    ensure_active_tools_loaded_blocking(files_dir, &mut state, &user_id, "");
    let failure = startup_failure_in_state(&state, &user_id);
    let descriptors = state
        .servers
        .iter()
        .filter(|server| {
            server.user_id == user_id
                && server.active
                && server.tools_loaded
                && server.tools_error.is_none()
        })
        .flat_map(|server| {
            server
                .tools
                .iter()
                .map(|tool| crate::tool_registry::ToolDescriptor {
                    name: prefixed_tool_name(&server.name, &tool.name),
                    description: if tool.description.trim().is_empty() {
                        format!("MCP tool '{}' from server '{}'", tool.name, server.name)
                    } else {
                        format!("{} (MCP server: {})", tool.description, server.name)
                    },
                    parameters: tool.input_schema.clone(),
                    effect: crate::tool_registry::ToolEffect::External,
                })
        })
        .filter(|descriptor| crate::capabilities::admit_tool_descriptor(&descriptor.name).is_ok())
        .collect();
    (descriptors, failure)
}

pub async fn call_tool(
    files_dir: &str,
    tool_name: &str,
    arguments: serde_json::Value,
    user_id: &str,
) -> Result<String, String> {
    // Invocation admission must pass before any network IO. Policy hooks can
    // deny by subject (the prefixed MCP tool name) or by capability id;
    // unresolved capability ids fall back to the subject name.
    crate::capabilities::admit_tool_invocation(tool_name)?;

    // Reject names that shadow a local builtin: MCP server tools are named
    // `<server>_<tool>`, so a server/tool pair that produces a local builtin
    // name would otherwise bypass the canonical schema second pass that
    // `tools::loop::runtime::prepare_tool_invocation` enforces for builtins.
    // Idea reference: OpenClaw #190863 ambiguous capability-scoped request path.
    if crate::tool_registry::canonical_descriptor_for(tool_name).is_some() {
        return Err(format!(
            "MCP tool '{tool_name}' shadows a local builtin tool name and cannot be served by an MCP server"
        ));
    }

    let user_id = default_user(user_id);
    let mut state = load_state(files_dir);
    // Resolve the owning server by name prefix first; the lazy-load then fills
    // in the tools list so the second pass of `remote_tool_name` below has the
    // concrete tool to call. The prefix-based resolution does not depend on
    // `server.tools` being populated.
    let Some(index) = state
        .servers
        .iter()
        .enumerate()
        .filter(|(_, server)| server.user_id == user_id && server.active)
        .find(|(_, server)| remote_tool_name(&server.name, tool_name).is_some())
        .map(|(index, _)| index)
    else {
        return Err(format!("MCP tool not found: {tool_name}"));
    };

    // Lazy-load the chosen server's tools on first invocation. Re-resolve the
    // remote tool name afterwards so the cached list gates the call.
    if !state.servers[index].tools_loaded {
        ensure_server_tools_loaded(files_dir, &mut state, index).await?;
    }

    let remote_tool = remote_tool_name(&state.servers[index].name, tool_name)
        .ok_or_else(|| format!("MCP tool not found: {tool_name}"))?;

    let result = if is_http_like_transport(&state.servers[index].transport) {
        let refreshed = refresh_server_oauth_if_needed(&mut state.servers[index])
            .await
            .map_err(|error| format!("MCP OAuth refresh failed: {error}"))?;
        if refreshed && !save_state(files_dir, &state) {
            return Err("Failed to save refreshed MCP OAuth token".to_string());
        }
        let http_result = if let McpTransport::Sse { sse_path } = &state.servers[index].transport {
            let responses = send_mcp_sse_sequence(
                &state.servers[index].url,
                sse_path,
                &effective_headers(files_dir, &state.servers[index]),
                vec![
                    McpRequest::initialize(),
                    McpRequest::initialized_notification(),
                    McpRequest::call_tool(&remote_tool, arguments),
                ],
            )
            .await?;
            responses
                .into_iter()
                .last()
                .ok_or_else(|| "No result in MCP tool response".to_string())?
        } else {
            send_mcp_request(
                &state.servers[index].url,
                &state.servers[index].transport,
                &effective_headers(files_dir, &state.servers[index]),
                state.servers[index].session_id.as_deref(),
                McpRequest::call_tool(&remote_tool, arguments),
            )
            .await?
        };
        if http_result.session_id != state.servers[index].session_id {
            state.servers[index].session_id = http_result.session_id.clone();
            let _ = save_state(files_dir, &state);
        }
        http_result.response
    } else {
        let responses = send_mcp_transport_sequence(
            &state.servers[index].transport,
            vec![
                McpRequest::initialize(),
                McpRequest::initialized_notification(),
                McpRequest::call_tool(&remote_tool, arguments),
            ],
        )
        .await?;
        responses
            .into_iter()
            .last()
            .map(|response| response.response)
            .ok_or_else(|| "No result in MCP tool response".to_string())?
    };

    let result: CallToolResult = result
        .result
        .ok_or_else(|| "No result in MCP tool response".to_string())
        .and_then(|value| {
            serde_json::from_value(value).map_err(|e| format!("Invalid MCP tool result: {e}"))
        })?;
    let content = result
        .content
        .iter()
        .map(|block| {
            block
                .text
                .clone()
                .unwrap_or_else(|| serde_json::to_string(block).unwrap_or_default())
        })
        .collect::<Vec<_>>()
        .join("\n");
    if result.is_error {
        Err(content)
    } else {
        Ok(content)
    }
}

pub(super) struct McpActivation {
    pub(super) tools: Vec<McpTool>,
    pub(super) session_id: Option<String>,
}

/// Lazily populate `tools` for every active server in `state` that has not
/// been loaded yet (`tools_loaded == false`), filtered by `user_id` and an
/// optional `server_name`. The fetch is dispatched on a dedicated OS thread
/// that runs its own short-lived current-thread Tokio runtime: the public
/// `list_tools` / `tool_descriptors` entry points are sync, but they are
/// routinely called from inside an outer Tokio runtime (the bridge runs the
/// agent turn on a worker thread). Building a runtime on the same thread and
/// calling `block_on` from within a runtime panics
/// ("Cannot start a runtime from within a runtime"), so the lazy fetch is
/// moved to a standalone thread that owns its own runtime and serializes the
/// per-server fetches. The thread persists results to disk via
/// [`save_state`]; the caller then re-reads state from disk so its in-memory
/// snapshot reflects what the thread produced.
fn ensure_active_tools_loaded_blocking(
    files_dir: &str,
    state: &mut super::types::McpState,
    user_id: &str,
    server_name: &str,
) {
    // Capture the identities (name + user_id) of the servers that still need
    // a remote `tools/list`. We move these owned strings into the worker
    // thread; the thread finds each server by identity inside a freshly
    // loaded on-disk state, so it does not borrow the caller's `state`.
    let needs_load: Vec<(String, String)> = state
        .servers
        .iter()
        .filter(|server| server.user_id == user_id && server.active)
        .filter(|server| !server.tools_loaded)
        .filter(|server| server_name.trim().is_empty() || server.name == server_name)
        .filter(|server| should_retry_lazy_load(server))
        .map(|server| (server.name.clone(), server.user_id.clone()))
        .collect();
    if needs_load.is_empty() {
        return;
    }

    let files_dir_owned = files_dir.to_string();
    let work = move || -> Vec<(String, String)> {
        // Build an isolated runtime on this dedicated thread. We do NOT use
        // `block_in_place` because that requires a multi-threaded runtime and
        // panics on a current-thread runtime (which is what `#[tokio::test]`
        // and several bridge call sites use). Owning the thread + runtime
        // keeps the lazy load off the caller's worker pool entirely.
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::warn!("failed to build lazy-load runtime: {}", error);
                // Mark each pending server with the runtime-build failure so
                // callers see a cached error instead of a silent no-op.
                let mut local = load_state(&files_dir_owned);
                for (name, user) in &needs_load {
                    if let Some(server) = local
                        .servers
                        .iter_mut()
                        .find(|s| &s.name == name && &s.user_id == user)
                    {
                        server.tools_error = Some(format!("failed to build runtime: {error}"));
                    }
                }
                let _ = save_state(&files_dir_owned, &local);
                return needs_load
                    .iter()
                    .map(|(n, u)| (n.clone(), u.clone()))
                    .collect();
            }
        };
        let failed: Vec<(String, String)> = runtime.block_on(async move {
            let mut failed = Vec::new();
            for (name, user) in &needs_load {
                // Re-load fresh state each iteration so concurrent
                // modifications (including our own previous iteration's
                // save_state) are reflected.
                let mut local = load_state(&files_dir_owned);
                let Some(index) = local
                    .servers
                    .iter()
                    .position(|s| &s.name == name && &s.user_id == user)
                else {
                    // Server vanished between scheduling and fetch; skip.
                    continue;
                };
                if let Err(error) =
                    ensure_server_tools_loaded(&files_dir_owned, &mut local, index).await
                {
                    tracing::warn!(
                        server = %name,
                        error = %error,
                        "MCP lazy tool load failed"
                    );
                    failed.push((name.clone(), user.clone()));
                }
            }
            failed
        });
        failed
    };

    let _ = std::thread::spawn(work)
        .join()
        .map_err(|panic| {
            tracing::warn!("lazy-load worker thread panicked: {:?}", panic);
        })
        .ok();

    // Re-read the on-disk state so the caller's in-memory snapshot reflects
    // whatever the worker thread persisted (loaded tools, cached errors,
    // back-off timestamps). Servers whose fetch failed keep their cached
    // `tools_error` from `record_lazy_load_failure`.
    *state = load_state(files_dir);
    // `load_state` already normalizes legacy tool records; preserve a final
    // save so the in-memory and on-disk views stay in sync (no-op if nothing
    // changed).
    let _ = save_state(files_dir, state);
}

/// Decide whether the lazy-load can be retried for `server` based on the
/// back-off window ([`TOOLS_RETRY_BACKOFF`]). A server that just failed its
/// `tools/list` call is not retried within the window — the cached
/// `tools_error` keeps adapters informed without re-hitting the network.
///
/// Clock policy (AC-3, DIMA-2026110600120401874): prefers the in-process
/// monotonic anchor (`record_lazy_load_monotonic_anchor`) when this
/// process made a recent attempt for `server`; falls back to the persisted
/// wall-clock `last_tools_attempt_at` only when the anchor does not exist
/// (process restarted without an in-process attempt for this server).
fn should_retry_lazy_load(server: &McpServer) -> bool {
    // Preferred: monotonic in-process elapsed.
    if let Ok(anchors) = monotonic_lazy_attempt_anchors().lock()
        && let Some(anchor) = anchors.get(&lazy_anchor_key(server))
    {
        return anchor.elapsed() >= TOOLS_RETRY_BACKOFF;
    }
    // Fallback: wall-clock RFC3339 from disk (after a process restart the
    // monotonic anchor is gone; the persisted timestamp keeps the back-off
    // window honored so a restart cannot hammer the server).
    match &server.last_tools_attempt_at {
        None => true,
        Some(timestamp) => {
            let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) else {
                return true;
            };
            let elapsed = Utc::now().signed_duration_since(parsed.with_timezone(&Utc));
            elapsed.num_seconds() >= TOOLS_RETRY_BACKOFF.as_secs() as i64
        }
    }
}

/// Lazily fetch and cache the remote `tools/list` response for the server at
/// `index` in `state`. On success, records `tools_loaded = true` and clears
/// any cached `tools_error` / `last_tools_attempt_at`. On failure, records the
/// bounded error + attempt timestamp so the next call within the back-off
/// window does not retry; the server's existing tools (which may be empty or
/// slightly stale) are left untouched so adapters can still render whatever
/// they have.
async fn ensure_server_tools_loaded(
    files_dir: &str,
    state: &mut super::types::McpState,
    index: usize,
) -> Result<(), String> {
    if state.servers[index].tools_loaded {
        return Ok(());
    }
    if !should_retry_lazy_load(&state.servers[index]) {
        // Surface the previously cached error instead of retrying within the
        // back-off window; callers treat the empty tool list as best-effort.
        if let Some(error) = state.servers[index].tools_error.clone() {
            return Err(error);
        }
        return Err("MCP tool list not loaded yet".to_string());
    }

    refresh_server_oauth_if_needed(&mut state.servers[index])
        .await
        .map_err(|error| format!("MCP OAuth refresh failed: {error}"))?;

    let loaded = load_remote_tools(
        &state.servers[index].name,
        &state.servers[index].url,
        &state.servers[index].transport,
        &effective_headers(files_dir, &state.servers[index]),
        state.servers[index].session_id.as_deref(),
    )
    .await
    .map_err(|error| {
        // Record the failure so the back-off window suppresses retries.
        record_lazy_load_failure(
            files_dir,
            state,
            index,
            format!("Activation failed: {error}"),
        );
        format!("Activation failed: {error}")
    })?;

    // After the network round-trip, re-load state. Concurrent calls may have
    // rewritten state on disk; merge the fetched tools into the freshly
    // loaded version so we never lose another server's changes. The HSM
    // (header secrets / OAuth metadata) is preserved by `save_state` too.
    let mut fresh = load_state(files_dir);
    let server = &mut fresh
        .servers
        .iter_mut()
        .find(|s| s.name == state.servers[index].name && s.user_id == state.servers[index].user_id)
        .ok_or_else(|| "MCP server disappeared during lazy load".to_string())?;
    server.tools = loaded.tools;
    server.session_id = loaded.session_id;
    server.tools_loaded = true;
    server.tools_error = None;
    server.last_tools_attempt_at = Some(Utc::now().to_rfc3339());
    // The server successfully listed its tools — drop the monotonic anchor
    // so the next failure starts a fresh back-off window (this is the
    // success path that removes the throttle, not the failure path that
    // populates it).
    clear_lazy_load_monotonic_anchor(server);
    *state = fresh;
    if !save_state(files_dir, state) {
        return Err("Failed to save MCP servers".to_string());
    }
    Ok(())
}

/// Stash the lazy-load failure on `state` without retrying within the
/// back-off window. Used by `call_tool` so the next call inside the window
/// surfaces the same error rather than re-issuing the network request.
fn record_lazy_load_failure(
    files_dir: &str,
    state: &mut super::types::McpState,
    index: usize,
    error: String,
) {
    let server = &mut state.servers[index];
    server.tools_loaded = false;
    server.tools_error = Some(error);
    server.last_tools_attempt_at = Some(Utc::now().to_rfc3339());
    // Record the in-process monotonic anchor so the next
    // `should_retry_lazy_load` consults `Instant::elapsed()` rather than
    // the persisted RFC3339 timestamp (wall-clock can jump backward under
    // host time sync). The disk timestamp stays for cross-process fall-
    // back. See the module-level clock-policy comment.
    record_lazy_load_monotonic_anchor(server, Instant::now());
    let _ = save_state(files_dir, state);
}

/// Inspect an [initialize, initialized, tools/list] response batch and decide
/// whether the server advertises the `tools` capability. The initialize
/// response is the first entry in the batch.
fn sequence_advertises_tools(responses: &[super::helpers::McpHttpResponse]) -> bool {
    match responses.first() {
        Some(initialized) => super::helpers::initialize_advertises_tools(&initialized.response),
        None => true,
    }
}

pub(super) async fn load_remote_tools(
    server_name: &str,
    url: &str,
    transport: &McpTransport,
    headers: &HashMap<String, String>,
    initial_session_id: Option<&str>,
) -> Result<McpActivation, String> {
    if let McpTransport::Sse { sse_path } = transport {
        let responses = send_mcp_sse_sequence(
            url,
            sse_path,
            headers,
            vec![
                McpRequest::initialize(),
                McpRequest::initialized_notification(),
                McpRequest::list_tools(),
            ],
        )
        .await?;
        if !sequence_advertises_tools(&responses) {
            return Ok(McpActivation {
                tools: Vec::new(),
                session_id: None,
            });
        }
        let listed = responses
            .into_iter()
            .last()
            .ok_or_else(|| "No result in MCP tools/list response".to_string())?;
        return tools_activation_from_response(server_name, listed.response, None);
    }

    if !matches!(transport, McpTransport::Http) {
        let responses = send_mcp_transport_sequence(
            transport,
            vec![
                McpRequest::initialize(),
                McpRequest::initialized_notification(),
                McpRequest::list_tools(),
            ],
        )
        .await?;
        if !sequence_advertises_tools(&responses) {
            return Ok(McpActivation {
                tools: Vec::new(),
                session_id: None,
            });
        }
        let listed = responses
            .into_iter()
            .last()
            .ok_or_else(|| "No result in MCP tools/list response".to_string())?;
        return tools_activation_from_response(server_name, listed.response, None);
    }

    let initialized = send_mcp_request(
        url,
        transport,
        headers,
        initial_session_id,
        McpRequest::initialize(),
    )
    .await?;
    let mut session_id = initialized.session_id;
    let advertises_tools = super::helpers::initialize_advertises_tools(&initialized.response);
    let _ = send_mcp_request(
        url,
        transport,
        headers,
        session_id.as_deref(),
        McpRequest::initialized_notification(),
    )
    .await;
    if !advertises_tools {
        return Ok(McpActivation {
            tools: Vec::new(),
            session_id,
        });
    }
    let listed = send_mcp_request(
        url,
        transport,
        headers,
        session_id.as_deref(),
        McpRequest::list_tools(),
    )
    .await?;
    if listed.session_id.is_some() {
        session_id = listed.session_id.clone();
    }
    tools_activation_from_response(server_name, listed.response, session_id)
}

fn tools_activation_from_response(
    server_name: &str,
    response: McpResponse,
    session_id: Option<String>,
) -> Result<McpActivation, String> {
    if let Some(error) = response.error {
        return Err(format!(
            "MCP error: {} (code {})",
            error.message, error.code
        ));
    }
    let result: ListToolsResult = response
        .result
        .ok_or_else(|| "No result in MCP tools/list response".to_string())
        .and_then(|value| {
            serde_json::from_value(value).map_err(|e| format!("Invalid MCP tools/list result: {e}"))
        })?;
    let tools = result
        .tools
        .into_iter()
        .map(|tool| McpTool {
            name: tool.name,
            description: tool.description,
            input_schema: tool.input_schema,
            requires_approval: tool
                .annotations
                .as_ref()
                .map(|annotations| annotations.destructive_hint)
                .unwrap_or(false),
        })
        .inspect(|tool| {
            tracing::debug!(server = server_name, tool = tool.name, "Loaded MCP tool");
        })
        .collect();
    Ok(McpActivation { tools, session_id })
}

#[cfg(test)]
mod monotonic_anchor_tests {
    //! Regression tests for the monotonic-anchor decision in
    //! `should_retry_lazy_load` (DIMA #2026111000120512225 §2.B, mapping
    //! OpenClaw #196093).
    //!
    //! `should_retry_lazy_load` decides whether the lazy-load retry
    //! back-off (`TOOLS_RETRY_BACKOFF`, 60s) has elapsed. When an
    //! in-process monotonic anchor exists, the decision is purely
    //! `anchor.elapsed() >= TOOLS_RETRY_BACKOFF` — it must NOT consult the
    //! wall clock, so a backward (NTP) or forward wall-clock jump cannot
    //! stretch or shorten the back-off. These tests pin that invariant:
    //! the anchor path returns `false` while the anchor is young and
    //! `true` once it ages past the back-off, regardless of the persisted
    //! wall-clock `last_tools_attempt_at`.

    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use super::super::types::{McpServer, McpTransport};
    use super::{
        TOOLS_RETRY_BACKOFF, clear_lazy_load_monotonic_anchor, record_lazy_load_monotonic_anchor,
        should_retry_lazy_load,
    };

    /// Per-test sequence counter that yields unique server names so the
    /// process-global anchor map (`monotonic_lazy_attempt_anchors`) does
    /// not leak between tests in the same binary.
    static NAME_SEQ: AtomicU64 = AtomicU64::new(0);

    fn server(name: &str, last_tools_attempt_at: Option<String>) -> McpServer {
        McpServer {
            name: name.to_string(),
            url: "https://example.com/mcp".to_string(),
            transport: McpTransport::Http,
            headers: HashMap::new(),
            user_id: "monotonic-test-user".to_string(),
            active: true,
            tools: Vec::new(),
            tools_loaded: false,
            tools_error: None,
            last_tools_attempt_at,
            session_id: None,
            activation_error: None,
            oauth: None,
            oauth_pending: None,
            oauth_tokens: None,
        }
    }

    fn unique_server(tag: &str, last_tools_attempt_at: Option<String>) -> McpServer {
        let seq = NAME_SEQ.fetch_add(1, Ordering::SeqCst);
        let name = format!("monotonic-test-{tag}-{seq}");
        server(&name, last_tools_attempt_at)
    }

    #[test]
    fn fresh_monotonic_anchor_blocks_retry_regardless_of_wall_clock() {
        // A freshly-recorded anchor (elapsed ~0) must block the retry
        // even when the persisted wall-clock `last_tools_attempt_at` is
        // far in the past — proving the anchor path wins over wall clock
        // and is independent of it. Construct the persisted timestamp an
        // hour in the past; a wall-clock-only decision would have allowed
        // the retry, but the fresh anchor must override it.
        let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let server = unique_server("fresh", Some(past));
        record_lazy_load_monotonic_anchor(&server, Instant::now());
        assert!(
            !should_retry_lazy_load(&server),
            "fresh anchor must block retry regardless of the persisted wall clock"
        );
        clear_lazy_load_monotonic_anchor(&server);
    }

    #[test]
    fn aged_monotonic_anchor_allows_retry_regardless_of_wall_clock() {
        // An anchor aged past `TOOLS_RETRY_BACKOFF` must allow retry even
        // when the persisted wall-clock timestamp is far in the future
        // (a wall-clock-only path would have said "not yet"). Proves the
        // elapsed decision is monotonic, not wall-clock-driven.
        let Some(aged) = Instant::now().checked_sub(TOOLS_RETRY_BACKOFF + Duration::from_secs(5))
        else {
            eprintln!(
                "[skip] aged_monotonic_anchor_allows_retry_regardless_of_wall_clock: \
                 monotonic clock too young to fabricate an aged anchor"
            );
            return;
        };
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let server = unique_server("aged", Some(future));
        record_lazy_load_monotonic_anchor(&server, aged);
        assert!(
            should_retry_lazy_load(&server),
            "aged anchor must allow retry even with a future-dated wall clock"
        );
        clear_lazy_load_monotonic_anchor(&server);
    }

    #[test]
    fn no_anchor_falls_back_to_wall_clock() {
        // Without an anchor, the wall-clock fallback governs: a
        // future-dated `last_tools_attempt_at` blocks retry, an absent
        // timestamp allows it. Records the fallback behavior so the
        // anchor-preferred path above stays meaningful.
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let future_server = unique_server("future", Some(future));
        assert!(
            !should_retry_lazy_load(&future_server),
            "no anchor + future wall-clock timestamp should block retry"
        );
        let none_server = unique_server("none", None);
        assert!(
            should_retry_lazy_load(&none_server),
            "no anchor + no timestamp should allow retry"
        );
    }
}
