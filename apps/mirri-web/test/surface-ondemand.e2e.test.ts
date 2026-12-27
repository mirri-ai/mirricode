/**
 * On-demand surface strip, end to end (SDR-013 / ADR-015 ①②): the REAL rust
 * engine, driven by a scripted fake provider, produces two delegation batches;
 * the REAL `WsRpcApi` client projects the engine events into AppEvents; the
 * REAL reducer folds those into the task store; and the REAL surface router
 * (`useConversationSurfaces`) plus the dock's batch grouping
 * (`subagentDockGroups`) derive their view from that store.
 *
 * Why this shape (recorded decision): the acceptance claims are UI behaviours,
 * but every input to them is a data-layer fact — which batches exist, what
 * their keys are, whether they are settled, whether a member waits. The DOM
 * wiring (strip placement, dock row → openSurface, close → fall back, reopen)
 * is covered by `test/surface-ondemand-host.e2e.test.ts`, which mounts the real
 * pane; this file covers the DATA end of the same chain against a real engine:
 * which batches exist, that their keys are the spawning tool call ids (the
 * identity every tab is keyed by), that a dock row's task id resolves to its
 * batch key, that a batch merely existing never grows a tab, that a closed tab
 * comes back on the next open, that a real wait reaches the dock as
 * attention without reviving the tab, and — the regression this phase exists
 * for — that a whole new batch of real events arriving while a tab is closed
 * does not revive it.
 *
 * Escape hatch: set MIRRICODE_E2E_SKIP_RUST=1 to skip the whole suite for
 * environments without the prebuilt `rust/target/debug/mirri` binary.
 */

import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createServer as createNetServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { nextTick, ref } from 'vue';

import { createFakeProviderServer, type FakeProviderServer } from '@mirri-ai/e2e-harness';

import { WsRpcApi, buildRpcWsUrl } from '../src/api/daemon/ws-rpc-api';
import { createInitialState, reduceAppEvent } from '../src/api/daemon/eventReducer';
import type { AppEvent, AppTask } from '../src/api/types';
import { useConversationSurfaces } from '../src/composables/useConversationSurfaces';
import { subagentDockGroups } from '../src/lib/subagentDockGroups';
import { resolveSurfaceKey } from '../src/lib/agentSurfaces';

const execFileAsync = promisify(execFile);

const REPO_ROOT = resolve(fileURLToPath(new URL('../../../', import.meta.url)));
const RUST_BIN = join(REPO_ROOT, 'rust', 'target', 'debug', 'mirri');

const skipRust = process.env.MIRRICODE_E2E_SKIP_RUST === '1';

/** A reply long enough that the engine does not nudge the model for being too
 *  brief — each nudge would cost another provider round trip per turn. */
const LONG_REPLY =
  'The delegated work has finished. I audited the parser end to end, listed the ' +
  'call sites that still assume the old shape, and recorded the conclusions in ' +
  'the shared notes so the next member can pick them up without re-reading the ' +
  'sources. Nothing else is outstanding on my side.';

/** Poll the engine's /api/v1/healthz until it answers (or time out). */
async function waitForHealthz(port: number, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  let lastError: unknown = undefined;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/api/v1/healthz`);
      if (response.ok) return;
      lastError = new Error(`healthz answered ${response.status}`);
    } catch (error) {
      lastError = error;
    }
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`rust engine healthz timed out after ${timeoutMs}ms: ${String(lastError)}`);
}

/** Grab a free TCP port (bind port 0, read the assigned port, close). */
async function getFreePort(): Promise<number> {
  const netServer = createNetServer();
  await new Promise<void>((res, rej) => {
    netServer.once('error', rej);
    netServer.listen(0, '127.0.0.1', () => res());
  });
  const address = netServer.address();
  const port = typeof address === 'object' && address !== null ? address.port : 0;
  await new Promise<void>((res) => netServer.close(() => res()));
  return port;
}

/** Seed config.toml + spawn the prebuilt rust engine (mirrors
 *  test/subagent-projector-e2e.test.ts). */
async function spawnRustServer(opts: {
  port: number;
  homeDir: string;
  workDir: string;
  fakeBaseUrl: string;
}): Promise<{ child: ChildProcess }> {
  if (!existsSync(RUST_BIN)) {
    await execFileAsync('cargo', ['build', '-p', 'mirri-cli'], {
      cwd: join(REPO_ROOT, 'rust'),
      timeout: 600_000,
      maxBuffer: 32 * 1024 * 1024,
    });
  }
  await mkdir(opts.homeDir, { recursive: true });
  const configToml = `
[providers.test]
type = "openai"
api_key = "sk-test"
base_url = "${opts.fakeBaseUrl}"

[models."test/model"]
provider = "test"
model = "gpt-test"
max_context_size = 128000
`;
  await writeFile(join(opts.homeDir, 'config.toml'), configToml, 'utf8');

  const child = spawn(
    RUST_BIN,
    [
      'serve',
      '--host',
      '127.0.0.1',
      '--port',
      String(opts.port),
      '--workspace',
      opts.workDir,
      '--log-level',
      'warn',
      '--dangerous-bypass-auth',
    ],
    {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        ...process.env,
        MIRRICODE_HOME: opts.homeDir,
        OPENAI_API_KEY: 'dummy',
        OPENAI_BASE_URL: opts.fakeBaseUrl,
      },
    },
  );
  let stderr = '';
  child.stderr?.on('data', (chunk: Buffer) => {
    stderr = (stderr + chunk.toString()).slice(-4000);
  });
  try {
    await waitForHealthz(opts.port, 30_000);
  } catch (error) {
    child.kill('SIGKILL');
    throw new Error(`rust engine failed to boot: ${stderr}\n${String(error)}`, { cause: error });
  }
  return { child };
}

/** Politely stop the rust engine via /api/v1/shutdown, falling back to SIGKILL. */
async function stopRustServer(proc: { child: ChildProcess }, base: string): Promise<void> {
  try {
    await fetch(`${base}/api/v1/shutdown`, {
      method: 'POST',
      signal: AbortSignal.timeout(5000),
    });
  } catch {
    // fall through to the kill below
  }
  await Promise.race([
    new Promise<void>((r) => proc.child.once('exit', () => r())),
    new Promise<void>((r) => setTimeout(r, 5000)),
  ]);
  if (proc.child.exitCode === null) {
    proc.child.kill('SIGKILL');
    await Promise.race([
      new Promise<void>((r) => proc.child.once('exit', () => r())),
      new Promise<void>((r) => setTimeout(r, 2000)),
    ]);
  }
}

describe.skipIf(skipRust)('on-demand surface strip: real engine batches', () => {
  let fakeProvider: FakeProviderServer | undefined;
  let rust: { child: ChildProcess } | undefined;
  let base = '';
  let homeDir = '';
  let workDir = '';

  beforeAll(async () => {
    fakeProvider = await createFakeProviderServer();
    // One batch per prompt: the scheduler skips the second Agent call in a turn
    // (`stop_batch_after_this`), so the script uses one delegation per turn.
    const delegate = (description: string, prompt: string): void => {
      fakeProvider!.nextToolCall('Agent', { prompt, description });
      // The member's own reply (projected as the member's narrative).
      fakeProvider!.nextText(LONG_REPLY);
      // The main agent's closing reply.
      fakeProvider!.nextText(LONG_REPLY);
    };
    delegate('audit the parser', 'Audit the parser and report the call sites.');
    delegate('write the report', 'Write the report from the audit notes.');
    // Absorb a "reply too brief" nudge if the engine asks for one. An unused
    // tail is harmless: the fake only consumes what the engine requests.
    for (let i = 0; i < 4; i++) fakeProvider.nextText(LONG_REPLY);

    const dir = await mkdtemp(join(tmpdir(), 'mirri-surface-ondemand-'));
    homeDir = join(dir, 'mirri-home');
    workDir = join(dir, 'workspace');
    await mkdir(workDir, { recursive: true });

    const port = await getFreePort();
    base = `http://127.0.0.1:${port}`;
    rust = await spawnRustServer({
      port,
      homeDir,
      workDir,
      fakeBaseUrl: fakeProvider.baseUrl,
    });
  }, 120_000);

  afterAll(async () => {
    if (rust !== undefined) {
      await stopRustServer(rust, base);
      rust = undefined;
    }
    if (fakeProvider !== undefined) {
      await Promise.race([
        fakeProvider.close(),
        new Promise<void>((r) => setTimeout(r, 5000)),
      ]);
      fakeProvider = undefined;
    }
    if (homeDir !== '') {
      await rm(join(homeDir, '..'), { recursive: true, force: true });
      homeDir = '';
    }
  }, 60_000);

  it('should keep the strip empty until an entry opens a batch, and reopen a closed one at once', async () => {
    // ---- Given: a session where real delegation batches run -----------------
    const api = new WsRpcApi(buildRpcWsUrl(base), base, undefined);
    await api.connectTransport();
    try {
      const session = await api.createSession({ title: 'surface-ondemand', model: 'test/model' });
      const appEvents: AppEvent[] = [];
      const conn = api.connectEvents({
        onEvent: (event) => {
          appEvents.push(event);
        },
        onResync: () => {},
        onError: () => {},
        onConnectionChange: () => {},
        onTerminalOutput: () => {},
        onTerminalExit: () => {},
      });
      const snap = await api.getSessionSnapshot(session.id);
      conn.seedSnapshot(session.id, snap);
      conn.subscribe(session.id, { seq: snap.asOfSeq, epoch: snap.epoch });

      const submit = async (text: string): Promise<void> => {
        const submitted = await api.submitPrompt(session.id, {
          content: [{ type: 'text', text }],
          model: 'test/model',
        });
        conn.bindNextPromptId(session.id, submitted.promptId);
      };

      // ---- Given: the first delegation batch really ran -------------------
      await submit('Delegate the audit to one subagent.');
      // The FIRST batch is real only once its member reached a terminal state;
      // waiting on that (rather than on the turn) keeps the second prompt from
      // racing the first batch's lifecycle frames.
      await waitForSettledMembers(api, session.id, 1, appEvents);

      // Fold the REAL event stream through the REAL reducer — the exact fold
      // the app's client performs, so the store under test is the store the
      // strip reads.
      const foldEvents = (): AppTask[] => {
        let state = createInitialState();
        let seq = 0;
        for (const event of appEvents) {
          if (event.type === 'unknown') continue;
          seq += 1;
          state = reduceAppEvent(state, event, { sessionId: session.id, seq });
        }
        return (state.tasksBySession[session.id] ?? []).filter((task) => task.sessionId === session.id);
      };
      const batchKeysOf = (tasks: AppTask[]): string[] => [
        ...new Set(
          tasks
            .filter((task) => task.kind === 'subagent')
            .map((task) => task.parentToolCallId)
            .filter((key): key is string => key !== undefined && key !== ''),
        ),
      ];

      const tasksRef = ref<AppTask[]>(foldEvents());
      const router = useConversationSurfaces(tasksRef, ref<string | undefined>(session.id));
      await nextTick();

      const firstKeys = batchKeysOf(tasksRef.value);
      expect(firstKeys).toHaveLength(1);
      const firstKey = firstKeys[0]!;

      // ---- Assertion 1: no open, no strip --------------------------------
      // Given one real batch and nothing opened, then the strip is empty…
      expect(router.tabItems.value).toEqual([]);
      expect(router.surfaces.value).toEqual([]);
      // …while the dock lists it — the data is there, only the strip is empty
      // (zero extra chrome, ADR-015 ①)
      expect(subagentDockGroups(tasksRef.value).map((group) => group.id)).toEqual([firstKey]);

      // ---- Assertion 2: dock member row → strip appears and activates -----
      // When a dock member row is clicked, the row's TASK id resolves to the
      // batch key App.vue routes (the rows are keyed by agent/task id, never by
      // the batch key — this resolution is the link the old code dropped)
      const firstGroup = subagentDockGroups(tasksRef.value)[0]!;
      const routedFirst = resolveSurfaceKey(
        firstGroup.members[0]!.id,
        tasksRef.value,
        router.hasCandidate,
      );
      expect(routedFirst).toBe(firstKey);

      router.open(routedFirst!);
      await nextTick();

      // Then the batch earns its tab and becomes the active surface
      expect(router.tabItems.value.map((item) => item.id)).toEqual(['main', firstKey]);
      expect(router.activeId.value).toBe(firstKey);

      // ---- Assertion 3 (part one): closing drops the tab ------------------
      router.close(firstKey);
      await nextTick();
      expect(router.tabItems.value).toEqual([]);
      expect(router.activeId.value).toBe('main');
      // The BATCH itself was never dropped: closing is view state, so the dock
      // still offers the entry (the precondition for reopening at all)
      expect(subagentDockGroups(tasksRef.value).some((group) => group.id === firstKey)).toBe(true);

      // ---- Assertion 4: a real second batch arrives; no auto-revival ------
      // When a second, REAL delegation runs while the first tab is closed —
      // a whole new batch of engine events lands in the store —
      await submit('Delegate the report to one subagent.');
      await waitForSettledMembers(api, session.id, 2, appEvents);
      tasksRef.value = foldEvents();
      await nextTick();

      const allKeys = batchKeysOf(tasksRef.value);
      expect(allKeys).toHaveLength(2);
      const secondKey = allKeys.find((key) => key !== firstKey)!;
      // Then neither the closed batch nor the new one grew a tab on its own:
      // data arriving is not an open (the whitelist has no revival rule)
      expect(router.tabItems.value).toEqual([]);
      expect(router.activeId.value).toBe('main');
      // …and both remain reachable entries in the dock
      expect(subagentDockGroups(tasksRef.value).map((group) => group.id).sort()).toEqual(
        [...allKeys].sort(),
      );

      // ---- Assertion 2 again, on the newer batch --------------------------
      // When the new batch's dock head is clicked
      router.open(secondKey);
      await nextTick();
      // Then it takes the strip and the focus
      expect(router.tabItems.value.map((item) => item.id)).toEqual(['main', secondKey]);
      expect(router.activeId.value).toBe(secondKey);

      // ---- Assertion 3: reopen the closed batch, immediately --------------
      // When the FIRST batch's dock row is clicked again — the exact regression
      // this phase exists for: the entry used to be swallowed by the closed set
      router.open(routedFirst!);
      await nextTick();
      // Then its tab reappears at once alongside the open one, and takes focus:
      // reopening means looking at the work. (The STRIP's order is the data's
      // batch order — candidates keep the store's stable order, so opening a
      // batch later never reshuffles the tabs; only the focus moves.)
      expect(router.tabItems.value.map((item) => item.id).sort()).toEqual(
        ['main', firstKey, secondKey].sort(),
      );
      expect(router.activeId.value).toBe(firstKey);

      // And closing it again leaves the other tab — close is per batch, never
      // an all-or-nothing wipe
      router.close(firstKey);
      await nextTick();
      expect(router.tabItems.value.map((item) => item.id)).toEqual(['main', secondKey]);
      expect(router.activeId.value).toBe('main');

      conn.unsubscribe(session.id);
    } finally {
      api.close();
    }
  }, 240_000);
});

// ---------------------------------------------------------------------------
// The waiting signal, end to end (US2.9 / ADR-015 ③): a REAL member parks on
// an approval in manual mode, the engine publishes its status, the projector
// maps it to the `awaiting` badge, and the DOCK says "needs you" while the
// closed tab stays closed.
//
// Why a second engine: the first suite's script settles both batches, and a
// settled session cannot be made to wait again without either approving or
// cancelling an outstanding ask. This suite keeps its own server so the wait
// is produced by the engine, not synthesised in a fixture.
// ---------------------------------------------------------------------------
describe.skipIf(skipRust)('on-demand surface strip: a real member parks on approval', () => {
  let fakeProvider: FakeProviderServer | undefined;
  let rust: { child: ChildProcess } | undefined;
  let base = '';
  let homeDir = '';
  let workDir = '';

  beforeAll(async () => {
    fakeProvider = await createFakeProviderServer();
    const dir = await mkdtemp(join(tmpdir(), 'mirri-surface-awaiting-'));
    homeDir = join(dir, 'mirri-home');
    workDir = join(dir, 'workspace');
    await mkdir(workDir, { recursive: true });

    // Turn 1: the main agent delegates, and the MEMBER itself calls Write on a
    // path inside the workspace. Manual mode is the default, so the call parks
    // on the user's decision — the engine publishes `agent.status.updated`
    // (`phase: awaiting_approval`) for the member (see the probe in the task
    // report: the frame's agentId is the member's, and an `approval.requested`
    // frame names the same ask). `path` is the Write tool's argument name; the
    // older `file_path` spelling makes the tool fall out as `Invalid args`
    // before any approval gate is reached.
    fakeProvider.nextToolCall('Agent', {
      prompt: 'Write the audit notes into the workspace.',
      description: 'write the audit notes',
    });
    fakeProvider.nextToolCall(
      'Write',
      { path: join(workDir, 'audit-notes.md'), content: 'audit notes' },
      'Here is what I found so far.',
    );
    // Absorb any follow-up the engine asks for after the member's turn; these
    // are only consumed if the ask is resolved, which this suite never does.
    for (let i = 0; i < 4; i++) fakeProvider.nextText(LONG_REPLY);

    const port = await getFreePort();
    base = `http://127.0.0.1:${port}`;
    rust = await spawnRustServer({ port, homeDir, workDir, fakeBaseUrl: fakeProvider.baseUrl });
  }, 120_000);

  afterAll(async () => {
    if (rust !== undefined) {
      await stopRustServer(rust, base);
      rust = undefined;
    }
    if (fakeProvider !== undefined) {
      await Promise.race([
        fakeProvider.close(),
        new Promise<void>((r) => setTimeout(r, 5000)),
      ]);
      fakeProvider = undefined;
    }
    if (homeDir !== '') {
      await rm(join(homeDir, '..'), { recursive: true, force: true });
      homeDir = '';
    }
  }, 60_000);

  it('should light the dock as attention and keep the closed tab closed when a real member parks', async () => {
    const api = new WsRpcApi(buildRpcWsUrl(base), base, undefined);
    await api.connectTransport();
    try {
      const session = await api.createSession({ title: 'surface-awaiting', model: 'test/model' });
      const appEvents: AppEvent[] = [];
      const conn = api.connectEvents({
        onEvent: (event) => {
          appEvents.push(event);
        },
        onResync: () => {},
        onError: () => {},
        onConnectionChange: () => {},
        onTerminalOutput: () => {},
        onTerminalExit: () => {},
      });
      const snap = await api.getSessionSnapshot(session.id);
      conn.seedSnapshot(session.id, snap);
      conn.subscribe(session.id, { seq: snap.asOfSeq, epoch: snap.epoch });

      const submitted = await api.submitPrompt(session.id, {
        content: [{ type: 'text', text: 'Delegate the notes write to one subagent.' }],
        model: 'test/model',
      });
      conn.bindNextPromptId(session.id, submitted.promptId);

      // ---- When: the member really parks on the approval ----
      // The wait is the ENGINE's: its pending-approval roster fills, and the
      // projector emits the member's `awaiting` badge onto the task row.
      const parked = await waitForAwaitingMember(api, session.id, appEvents);

      // Fold the real stream: the store now holds a waiting member.
      const foldEvents = (): AppTask[] => {
        let state = createInitialState();
        let seq = 0;
        for (const event of appEvents) {
          if (event.type === 'unknown') continue;
          seq += 1;
          state = reduceAppEvent(state, event, { sessionId: session.id, seq });
        }
        return (state.tasksBySession[session.id] ?? []).filter(
          (task) => task.sessionId === session.id,
        );
      };
      const tasksRef = ref<AppTask[]>(foldEvents());
      const router = useConversationSurfaces(tasksRef, ref<string | undefined>(session.id));
      await nextTick();

      const batchKey = parked.batchKey;

      // ---- Then: the dock reads the batch as attention --------------------
      // This is the signal the pill badge consumes (`hasAttentionBatch`), so a
      // waiting batch can never be folded away unnoticed in the dock.
      const groups = subagentDockGroups(tasksRef.value);
      const group = groups.find((g) => g.id === batchKey);
      expect(group, `the dock must list batch ${batchKey}`).toBeDefined();
      expect(group!.phase).toBe('attention');
      // The MEMBER row carries the wait too (it is what the row's own copy
      // renders) — batch attention is the aggregate, not a substitute.
      expect(group!.members.some((member) => member.phase === 'awaiting')).toBe(true);

      // ---- And: the closed tab stays closed ------------------------------
      // The wait has already surfaced (waitForAwaitingMember above); the tab
      // was opened and closed after it. The wait must NOT revive it: not
      // opening is the whitelist's whole point (ADR-015 ① — the badge is the
      // signal, not a pop-back).
      router.open(batchKey);
      await nextTick();
      expect(router.tabItems.value.map((item) => item.id)).toEqual(['main', batchKey]);
      router.close(batchKey);
      await nextTick();
      expect(router.tabItems.value).toEqual([]);

      // Re-fold in case a late status frame landed while we were asserting.
      tasksRef.value = foldEvents();
      await nextTick();
      expect(router.tabItems.value).toEqual([]);
      expect(router.activeId.value).toBe('main');
      // The batch is still a live candidate, so the entry remains: one click
      // brings the waiting work back.
      expect(router.hasCandidate(batchKey)).toBe(true);

      // ---- And: the entry still opens it --------------------------------
      router.open(batchKey);
      await nextTick();
      expect(router.tabItems.value.map((item) => item.id)).toEqual(['main', batchKey]);
      expect(router.activeId.value).toBe(batchKey);

      conn.unsubscribe(session.id);
    } finally {
      api.close();
    }
  }, 240_000);
});

/** Wait until a member of the session parks on an approval: the projector
 *  must have emitted the member's `awaiting` badge. The engine's own roster
 *  (session snapshot's pendingApprovals) is only read for failure
 *  diagnostics when the deadline passes. Returns the member's id and its
 *  batch key. */
async function waitForAwaitingMember(
  api: WsRpcApi,
  sessionId: string,
  appEvents: AppEvent[],
): Promise<{ memberId: string; batchKey: string }> {
  const deadline = Date.now() + 120_000;
  let lastState = 'no events yet';
  while (Date.now() < deadline) {
    const awaiting = appEvents.find(
      (event): event is Extract<AppEvent, { type: 'taskCreated' }> =>
        event.type === 'taskCreated' &&
        event.task.kind === 'subagent' &&
        event.task.subagentPhase === 'awaiting' &&
        event.task.parentToolCallId !== undefined,
    );
    if (awaiting !== undefined) {
      return {
        memberId: awaiting.task.id,
        batchKey: awaiting.task.parentToolCallId!,
      };
    }
    const snap = await api.getSessionSnapshot(sessionId);
    const pending = snap.pendingApprovals ?? [];
    lastState = `pendingApprovals=${pending.length} eventTypes=${JSON.stringify(
      [...new Set(appEvents.map((event) => event.type))],
    )}`;
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`the member never parked on an approval: ${lastState}`);
}

/** Wait until `want` subagent rows have left `running`, and the projector has
 *  published a `taskCompleted` for each of them (the event-side mirror of the
 *  same fact, so the store fold below sees the settled rows). */
async function waitForSettledMembers(
  api: WsRpcApi,
  sessionId: string,
  want: number,
  appEvents: AppEvent[],
): Promise<void> {
  const deadline = Date.now() + 120_000;
  while (Date.now() < deadline) {
    const rows = await api.listTasks(sessionId);
    const settled = rows.filter((row) => row.kind === 'subagent' && row.status !== 'running');
    const completedEvents = appEvents.filter((event) => event.type === 'taskCompleted');
    if (settled.length >= want && completedEvents.length >= want) return;
    await new Promise((r) => setTimeout(r, 250));
  }
  const rows = await api.listTasks(sessionId);
  throw new Error(
    `timed out waiting for ${want} settled members; rows=${JSON.stringify(
      rows.map((row) => ({ id: row.id, kind: row.kind, status: row.status })),
    )} eventTypes=${JSON.stringify([...new Set(appEvents.map((event) => event.type))])}`,
  );
}
