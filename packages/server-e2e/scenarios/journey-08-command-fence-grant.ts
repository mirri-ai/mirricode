#!/usr/bin/env node
/**
 * Journey ⑧ — the fence grant closed loop (P-006 M1's defining acceptance;
 * ADR-002 upgrade-request loop).
 *
 * 假如：围栏开启的 serve 进程（`MIRRI_COMMAND_FENCE=1` 经 `extraEnv` 注入）
 *       + 一个隔离工作区根 + 一个工作区之外的界外目录 + yolo 会话
 * 当：① 模型跑一条写界外的 Bash 命令 → 失败，结果输出带 `[command-fence]` 条件式标记
 *     ② 模型据此调用 RequestDirectoryGrant{path: 界外目录, justification}
 *        → 审批卡挂起（pending 行 + grant_dir 为该目录）
 *     ③ 用户经 `approval.decide` 以 scope="persist" 批准
 *     ④ 同一条命令重跑 → 成功，界外文件真实落盘
 *     ⑤ 授权落进工作区的 `.mirri-code/local.toml`（持久化副作用）
 *     ⑥ 同一工作区的新进程新会话，重跑同一条命令 → 直接成功，零审批（persist 的真正证明）
 * 那么：拒绝 → 模型申请 → 审批卡 → 放行 → 落盘 → 跨会话生效，整条链路成立
 *
 * Probe findings baked into the assertions (live probes, 2026-12-12):
 *   - The outside fixture MUST NOT live under the OS temp tree: the fence
 *     unconditionally allows temp writes (`mirri_os::fence::expand_allow_roots`),
 *     so a tempdir "outside" is in fact inside and its write would land
 *     unfenced. It lives under the repo's `rust/target/`, spelled
 *     ABSOLUTELY — the serve process's cwd differs from the runner's.
 *   - The project root (owner of `.mirri-code/local.toml`) is the nearest
 *     ancestor of the session cwd carrying a `.git` marker, falling back to
 *     the cwd itself — the workspace fixture gets its own `.git` dir, so the
 *     persist target is the workspace and nothing else.
 *   - The model is driven by the shared fake provider's scripted tool calls
 *     (one queued response per main-turn LLM call); sessions are created
 *     WITH a title so no side-title call consumes a scripted response.
 *     `RequestDirectoryGrant` rides the default agent profile's whitelist.
 *   - The REST face has NO session-history read route and no persist scope:
 *     the whole flow rides the unified WS JSON-RPC endpoint — `session.create`
 *     / `agent.setPermission` (yolo; the REST create ignores `agent_config`)
 *     / `message.list` (the tool-result record) / `approval.decide`.
 *   - `approval.decide` with `scope: "persist"` widens the session sandbox AND
 *     writes local.toml, resolving plain `Approved`; the pending row's
 *     `grant_dir` is the canonical spelling of the applied directory.
 *   - The fence-off run is the RED proof for the command: the very same
 *     outside write succeeds there, so only the fence can deny it above.
 */
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { createFakeProviderServer, type FakeProviderServer } from '@mirri-ai/e2e-harness';

import { DaemonClient } from '../src/client';
import { fakeProviderConfigToml, startServe, stopServe } from '../src/proc';

/** The exact marker prefix Task 4 appends to a fenced failing run's result. */
const FENCE_MARKER_PREFIX = '[command-fence]';

const REPO_ROOT = resolve(fileURLToPath(new URL('../../../', import.meta.url)));

/** The outside fixture: under the repo's `rust/target/`, never the temp tree. */
function outsideScratchDir(): string {
  const dir = join(REPO_ROOT, 'rust', 'target', 'test-fence-e2e', `grant-loop-${process.pid}`);
  mkdirSync(dir, { recursive: true });
  return realpathSync(dir);
}

/** A workspace fixture owning its own project root (`.git` marker). */
function workspaceFixture(): string {
  const dir = mkdtempSync(join(tmpdir(), 'mirri-fence-grant-'));
  mkdirSync(join(dir, '.git'), { recursive: true });
  return realpathSync(dir);
}

async function main(): Promise<void> {
  console.log('▶ journey-08: the fence grant closed loop');
  const outside = outsideScratchDir();
  const outsideFile = join(outside, 'build-output.txt');
  const workDir = workspaceFixture();
  // The same absolute command in every phase: a relative path would resolve
  // against different cwds in the two processes.
  const outsideWrite = `echo fenced-write-ok > '${outsideFile}'`;
  const provider = await createFakeProviderServer();

  try {
    await phase_fenceOffIsTheRedProof(outsideFile, workDir, outsideWrite, provider);
    await phase_theClosedLoop(outsideFile, outside, workDir, outsideWrite, provider);
    await phase_thePersistProof(outsideFile, workDir, outsideWrite, provider);
  } finally {
    await provider.close().catch(() => {});
    // Fixtures never outlive the case; the next run starts from a clean
    // outside directory.
    rmSync(outside, { recursive: true, force: true });
    rmSync(workDir, { recursive: true, force: true });
  }
  console.log('✓ journey-08-command-fence-grant: denial → application → card → persist grant → cross-session widened fence');
}

/** ── 红：围栏关闭时同一条命令成功（证明后续的拒绝来自围栏）────────────── */
async function phase_fenceOffIsTheRedProof(
  outsideFile: string,
  workDir: string,
  outsideWrite: string,
  provider: FakeProviderServer,
): Promise<void> {
  console.log('▶ journey-08 [red]: the same write succeeds with the fence OFF');
  const proc = await startServe({ workDir, configToml: fakeProviderConfigToml(provider.baseUrl) });
  const client = new DaemonClient({ baseUrl: proc.baseUrl });
  try {
    await client.connect();
    const sid = await createYoloSession(client, workDir, 'fence grant loop — fence off');

    provider.nextToolCall('Bash', { command: outsideWrite });
    provider.nextText('Wrote the file outside the workspace.');
    const finalEvent = await submitAndAwaitTurn(client, sid, 'Write the outside file.');
    assert.equal(finalEvent['reason'], 'completed', 'the unfenced turn completes');

    const bash = await toolResultOf(client, sid, 'Bash');
    assert.equal(bash.isError, false, `an unfenced outside write must succeed (got: ${bash.text.slice(0, 300)})`);
    assert.ok(!bash.text.includes(FENCE_MARKER_PREFIX), 'an unfenced run carries no fence marker');
    assert.ok(existsSync(outsideFile), 'the unfenced write really landed outside the workspace');
    console.log('▶ journey-08 [red]: fence OFF → the outside write landed');
  } finally {
    client.close();
    await stopServe(proc, 'kill').catch(() => {});
    rmSync(outsideFile, { force: true });
  }
}

/** ── 绿：拒绝 → 申请 → 审批卡 → persist 放行 → 重跑 → 落盘 ───────────────── */
async function phase_theClosedLoop(
  outsideFile: string,
  outside: string,
  workDir: string,
  outsideWrite: string,
  provider: FakeProviderServer,
): Promise<void> {
  const localToml = join(workDir, '.mirri-code', 'local.toml');

  // The fenced serve process: `extraEnv` is the only injection surface (the
  // runner's own environment stays untouched — zero sharing).
  const proc = await startServe({
    workDir,
    configToml: fakeProviderConfigToml(provider.baseUrl),
    extraEnv: { MIRRI_COMMAND_FENCE: '1' },
  });
  const client = new DaemonClient({ baseUrl: proc.baseUrl });
  try {
    await client.connect();
    const sid = await createYoloSession(client, workDir, 'fence grant loop — fenced');

    // The pending-approval read face is validated BEFORE the turn: no card
    // may pre-exist the application.
    assert.equal(await pendingGrantCard(client, sid), undefined, 'no card before the turn');

    // ① The outside write is denied; the model then applies for the grant
    //    (its card parks inside the turn, so the turn is still in flight).
    console.log('▶ journey-08 [1/5]: the fenced outside write is denied with the marker');
    provider.nextToolCall('Bash', { command: outsideWrite });
    provider.nextToolCall('RequestDirectoryGrant', {
      path: outside,
      justification: 'The build output must go outside the workspace.',
    });
    provider.nextText('I applied for a directory grant.');
    const firstTurn = submitAndAwaitTurn(client, sid, 'Write the build output outside the workspace.');
    firstTurn.catch(() => undefined);

    const card = await waitForPendingGrant(client, sid);
    const history = (await callMessageList(client, sid)).messages;
    const denied = toolResultIn(history, 'Bash');
    assert.equal(denied.isError, true, `the fenced outside write must fail (got: ${denied.text.slice(0, 300)})`);
    assert.ok(
      denied.text.includes(FENCE_MARKER_PREFIX),
      `the fenced failure carries the conditional marker (got: ${denied.text.slice(0, 300)})`,
    );
    assert.equal(existsSync(outsideFile), false, 'the fenced write never created the outside file');

    // ② The application is a grant card: grant_dir is the applied directory.
    console.log('▶ journey-08 [2/5]: the application lands as a pending grant card');
    assert.equal(card.tool_name, 'RequestDirectoryGrant', 'the pending card is the upgrade application');
    assert.equal(grantDirOf(card), outside, 'the card grants exactly the applied directory');
    console.log(`▶ journey-08 [2/5]: pending card ${card.approval_id} grants ${grantDirOf(card)}`);

    // ③ The user approves with persist scope — the WS engine `approval.decide`
    //    (the REST face accepts only `decision`, with no persist scope).
    console.log('▶ journey-08 [3/5]: the user approves with scope=persist');
    await client.call('approval.decide', {
      sessionId: sid,
      requestId: card.approval_id,
      approved: true,
      scope: 'persist',
    });
    const ended = await firstTurn;
    assert.equal(ended['reason'], 'completed', 'the first turn finishes after the decision');
    assert.equal(await pendingGrantCard(client, sid), undefined, 'the card is gone');

    // ④ The same command re-run succeeds and the outside file lands.
    console.log('▶ journey-08 [4/5]: the same command re-run succeeds');
    provider.nextToolCall('Bash', { command: outsideWrite });
    provider.nextText('The write succeeded after the grant.');
    const secondTurn = await submitAndAwaitTurn(client, sid, 'Retry the write.');
    assert.equal(secondTurn['reason'], 'completed');
    const retried = (await callMessageList(client, sid)).messages;
    const granted = toolResultIn(retried, 'Bash');
    assert.equal(granted.isError, false, `the granted write must succeed (got: ${granted.text.slice(0, 300)})`);
    assert.ok(existsSync(outsideFile), 'the outside file exists after the grant');

    // ⑤ The persist side effect: local.toml records the granted directory.
    console.log('▶ journey-08 [5/5]: the grant persisted into the workspace local.toml');
    assert.ok(existsSync(localToml), `local.toml must exist at ${localToml}`);
    const localTomlText = readFileSync(localToml, 'utf8');
    assert.ok(
      localTomlText.includes(outside),
      `local.toml must record the granted directory (got: ${localTomlText})`,
    );
    console.log(`▶ journey-08 [5/5]: local.toml → ${localTomlText.trim().replaceAll('\n', ' | ')}`);
  } finally {
    client.close();
    await stopServe(proc, 'kill').catch(() => {});
  }
}

/** ── persist 的真正证明：新进程新会话，同一条命令不再被拒、不再问 ───────── */
async function phase_thePersistProof(
  outsideFile: string,
  workDir: string,
  outsideWrite: string,
  provider: FakeProviderServer,
): Promise<void> {
  console.log('▶ journey-08 [persist proof]: a new process over the same workspace writes without an ask');
  rmSync(outsideFile, { force: true });
  const proc = await startServe({
    workDir,
    configToml: fakeProviderConfigToml(provider.baseUrl),
    extraEnv: { MIRRI_COMMAND_FENCE: '1' },
  });
  const client = new DaemonClient({ baseUrl: proc.baseUrl });
  const asks: string[] = [];
  try {
    await client.connect();
    const sid = await createYoloSession(client, workDir, 'fence grant loop — after reboot');
    client.onNotification((n) => {
      if (n.method === 'event.approval.requested' && n.params['sessionId'] === sid) {
        asks.push(String(n.params['toolName']));
      }
    });
    await client.subscribe(sid);

    provider.nextToolCall('Bash', { command: outsideWrite });
    provider.nextText('The persisted grant covers this write.');
    const finalEvent = await submitAndAwaitTurn(client, sid, 'Write the outside file again.');
    assert.equal(finalEvent['reason'], 'completed');

    const history = (await callMessageList(client, sid)).messages;
    const bash = toolResultIn(history, 'Bash');
    assert.equal(bash.isError, false, `the persisted grant must cover the new session (got: ${bash.text.slice(0, 300)})`);
    assert.ok(existsSync(outsideFile), 'the outside write landed in the new session');
    assert.deepEqual(asks, [], 'the persisted grant asks nothing in the new session');
    console.log('▶ journey-08 [persist proof]: no card, no denial — the grant survived the restart');
  } finally {
    client.close();
    await stopServe(proc, 'kill').catch(() => {});
  }
}

// ── helpers ─────────────────────────────────────────────────────────────────

/**
 * Create a titled session (a title suppresses the side-title LLM call, so
 * every queued response maps 1:1 to a main-turn call) and put it in yolo
 * mode — prompts never gate the Bash command itself, so the fence is the
 * only barrier under test. Both ride the WS engine surface: the REST create
 * ignores `agent_config` on the serve wire.
 */
async function createYoloSession(client: DaemonClient, workDir: string, title: string): Promise<string> {
  const created = await client.call<{ id?: string }>('session.create', {
    title,
    metadata: { cwd: workDir },
  });
  const sid = created.id;
  assert.ok(typeof sid === 'string' && sid.length > 0, 'session.create returns an id');
  await client.call('agent.setPermission', { sessionId: sid, mode: 'yolo' });
  await client.subscribe(sid);
  return sid;
}

/** `POST /sessions/{sid}/messages` (fire mode) — resolves when accepted. */
async function submitPrompt(client: DaemonClient, sid: string, text: string): Promise<void> {
  const res = await fetch(
    `${client.baseUrl}${client.apiPrefix}/sessions/${encodeURIComponent(sid)}/messages`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ input: [{ type: 'text', text }], mode: 'fire' }),
    },
  );
  const body = (await res.json()) as { code?: number };
  if (body.code !== 0) throw new Error(`message send failed: ${JSON.stringify(body)}`);
}

/** Submit a fire-mode prompt and await the turn's terminal event. */
async function submitAndAwaitTurn(
  client: DaemonClient,
  sid: string,
  text: string,
): Promise<Record<string, unknown>> {
  await submitPrompt(client, sid, text);
  return client.waitForEvent(sid, 'event.turn.ended', { timeoutMs: 120_000 });
}

/** `message.list` — the session's durable history (tool results included). */
function callMessageList(
  client: DaemonClient,
  sid: string,
): Promise<{ messages: HistoryMessage[]; has_more: boolean }> {
  return client.call('message.list', { sessionId: sid, pageSize: 100 });
}

/**
 * The pending grant card, read from the session's aggregate snapshot — the
 * serve-wire read face for pending approvals (`session.subscribe` /
 * `session.snapshot`; there is no REST approval-list route on the rust
 * server). The snapshot's `pending_approvals` rows carry the ask payload's
 * `grant_dir` plus the gate-minted `approval_id`.
 */
async function pendingGrantCard(
  client: DaemonClient,
  sid: string,
): Promise<{ approval_id: string; tool_name: string; grant_dir?: string } | undefined> {
  const snapshot = await client.call<{ pending_approvals?: PendingRow[] }>('session.snapshot', {
    sessionId: sid,
  });
  return snapshot.pending_approvals?.find((row) => row.tool_name === 'RequestDirectoryGrant');
}

/** One `session.snapshot` pending-approval row (only the fields read here). */
interface PendingRow {
  approval_id: string;
  tool_name: string;
  grant_dir?: string;
}

/** Poll the snapshot until the grant card parks (the turn is mid-flight). */
async function waitForPendingGrant(
  client: DaemonClient,
  sid: string,
  timeoutMs = 60_000,
): Promise<PendingRow> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const card = await pendingGrantCard(client, sid);
    if (card !== undefined) return card;
    if (Date.now() > deadline) {
      const snapshot = await client.call('session.snapshot', { sessionId: sid });
      throw new Error(`no RequestDirectoryGrant card within ${timeoutMs}ms (snapshot: ${JSON.stringify(snapshot).slice(0, 600)})`);
    }
    await new Promise((resolveDelay) => {
      setTimeout(resolveDelay, 200);
    });
  }
}

/** One `message.list` row (only the fields this journey reads). */
interface HistoryMessage {
  content: Array<Record<string, unknown>>;
}

/** The session's most recent tool result for `name`, from its history rows. */
async function toolResultOf(
  client: DaemonClient,
  sid: string,
  name: string,
): Promise<{ text: string; isError: boolean }> {
  const page = await callMessageList(client, sid);
  return toolResultIn(page.messages, name);
}

/**
 * The most recent tool result for `name`: the result's tool call id is
 * resolved back to the name through the assistant's `tool_use` part (tool
 * results carry only the id).
 */
function toolResultIn(
  messages: ReadonlyArray<HistoryMessage>,
  name: string,
): { text: string; isError: boolean } {
  const nameByCallId = new Map<string, string>();
  const results: Array<{ output: unknown; is_error?: boolean }> = [];
  for (const message of messages) {
    for (const part of message.content) {
      if (part['type'] === 'tool_use' && typeof part['tool_call_id'] === 'string') {
        nameByCallId.set(part['tool_call_id'], String(part['tool_name']));
      }
      if (part['type'] === 'tool_result' && nameByCallId.get(String(part['tool_call_id'])) === name) {
        results.push({ output: part['output'], is_error: part['is_error'] === true });
      }
    }
  }
  const last = results.at(-1);
  if (last === undefined) throw new Error(`no ${name} tool result in the message history`);
  const text = typeof last.output === 'string' ? last.output : JSON.stringify(last.output);
  return { text, isError: last.is_error === true };
}

/** Pending-row `grant_dir` — the payload field the protocol row schema omits. */
function grantDirOf(row: { grant_dir?: string }): string | undefined {
  return row.grant_dir;
}

main().catch((error) => {
  console.error('✗ journey-08-command-fence-grant failed:', error);
  process.exit(1);
});
