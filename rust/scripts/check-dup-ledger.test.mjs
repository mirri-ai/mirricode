/* oxlint-disable typescript/no-floating-promises -- node:test 顶层 test() 必然返回未处理的 Promise */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const SCRIPT = join(import.meta.dirname, 'check-dup-ledger.mjs');

/**
 * 用合成 Cargo.lock + deny.toml + overflow 黑盒跑门禁：不读真实仓库，
 * 命中/放行的判定全部落在脚本的规则上。overflow 恒传（默认空），
 * 免得用例读到真实仓库的溢出台账。
 */
function runGate({ lock, deny, overflow = 'skip = [\n]\n' }) {
  const dir = mkdtempSync(join(tmpdir(), 'dup-ledger-'));
  const lockPath = join(dir, 'Cargo.lock');
  const denyPath = join(dir, 'deny.toml');
  const overflowPath = join(dir, 'dup-ledger-overflow.toml');
  writeFileSync(lockPath, lock);
  writeFileSync(denyPath, deny);
  writeFileSync(overflowPath, overflow);
  const res = spawnSync(
    process.execPath,
    [SCRIPT, '--lock', lockPath, '--deny', denyPath, '--overflow', overflowPath],
    { encoding: 'utf8' },
  );
  return { status: res.status, stdout: res.stdout ?? '', stderr: res.stderr ?? '' };
}

/** 合成 lock：每项 { name, versions: [...] }。 */
function lockText(groups) {
  return groups
    .flatMap(({ name, versions }) =>
      versions.map((version) => `[[package]]\nname = "${name}"\nversion = "${version}"\n`),
    )
    .join('\n');
}

/** 合成台账：entries 形如 { name, version, reason }。 */
function denyText(entries, { tail = '' } = {}) {
  const rows = entries
    .map((e) => `    { name = "${e.name}", version = "${e.version}", reason = "${e.reason}" },`)
    .join('\n');
  return `[bans]\nmultiple-versions = "deny"\nskip = [\n${rows}\n]\n${tail}`;
}

const REVIEWED = 'upstream pin; revisit by 2027-06-30';

test('should report clean when every duplicate pair maps 1:1 onto reviewed ledger entries', () => {
  const r = runGate({
    lock: lockText([
      { name: 'alpha', versions: ['1.0.0', '2.0.0'] },
      { name: 'beta', versions: ['0.1.0'] },
    ]),
    deny: denyText([
      { name: 'alpha', version: '1', reason: REVIEWED },
      { name: 'alpha', version: '2', reason: REVIEWED },
    ]),
  });
  assert.equal(r.status, 0);
  assert.match(r.stdout, /check-dup-ledger: clean — 2 duplicate pairs, 2 ledger entries/);
});

test('should fail when a duplicate name has no ledger entry', () => {
  const r = runGate({
    lock: lockText([
      { name: 'alpha', versions: ['1.0.0', '2.0.0'] },
      { name: 'gamma', versions: ['1.0.0', '2.0.0'] },
    ]),
    deny: denyText([
      { name: 'alpha', version: '1', reason: REVIEWED },
      { name: 'alpha', version: '2', reason: REVIEWED },
    ]),
  });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /duplicate gamma 1\.0\.0 has no ledger entry/);
});

test('should fail when a ledger entry is stale after its duplicate converged', () => {
  const r = runGate({
    lock: lockText([{ name: 'alpha', versions: ['1.0.0', '2.0.0'] }]),
    deny: denyText([
      { name: 'alpha', version: '1', reason: REVIEWED },
      { name: 'alpha', version: '2', reason: REVIEWED },
      { name: 'ghost', version: '3', reason: REVIEWED },
    ]),
  });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /stale ledger entry ghost 3/);
});

test('should fail when a known duplicate gains a new major version', () => {
  const r = runGate({
    lock: lockText([{ name: 'alpha', versions: ['1.0.0', '2.0.0', '3.0.0'] }]),
    deny: denyText([
      { name: 'alpha', version: '1', reason: REVIEWED },
      { name: 'alpha', version: '2', reason: REVIEWED },
    ]),
  });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /duplicate alpha 3\.0\.0 has no ledger entry/);
});

test('should fail when a ledger entry carries no review date', () => {
  const r = runGate({
    lock: lockText([{ name: 'alpha', versions: ['1.0.0', '2.0.0'] }]),
    deny: denyText([
      { name: 'alpha', version: '1', reason: 'upstream pin' },
      { name: 'alpha', version: '2', reason: REVIEWED },
    ]),
  });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /has no review date/);
});

test('should fail when a version req covers several duplicate pairs at once', () => {
  const r = runGate({
    lock: lockText([{ name: 'alpha', versions: ['0.1.0', '0.2.0'] }]),
    deny: denyText([{ name: 'alpha', version: '0', reason: REVIEWED }]),
  });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /entry count 1 != duplicate pair count 2/);
});

test('should fail when the ledger grows past the shrink-only ceiling', () => {
  // 25 个两版本重复名 = 50 条目，必然超过 MAX_LEDGER_ENTRIES（棘轮是
  // 只减不增的，天花板只会低于这个数）；断言不写死天花板数字，避免每次
  // 降天花板都要同步改测试。
  const groups = [];
  const entries = [];
  for (let i = 0; i < 25; i += 1) {
    groups.push({ name: `crate-${i}`, versions: ['1.0.0', '2.0.0'] });
    entries.push({ name: `crate-${i}`, version: '1', reason: REVIEWED });
    entries.push({ name: `crate-${i}`, version: '2', reason: REVIEWED });
  }
  const r = runGate({ lock: lockText(groups), deny: denyText(entries) });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /ledger grew: 50 entries > ceiling \d+/);
});

/** 合成溢出台账：与 denyText 同形状的 skip 数组，不带 [bans] 节。 */
function overflowText(entries) {
  const rows = entries
    .map((e) => `  { name = "${e.name}", version = "${e.version}", reason = "${e.reason}" },`)
    .join('\n');
  return `skip = [\n${rows}\n]\n`;
}

test('should pass when a lock-only pair is covered by the overflow file', () => {
  // 重复对只在 overflow 有记录、deny 为空（cargo-deny 图外的孤儿链形态）。
  const groups = [
    { name: 'dep', versions: ['1.0.0', '2.0.0'] },
    { name: 'app', versions: ['1.0.0'] },
  ];
  const overflow = overflowText([
    { name: 'dep', version: '1', reason: REVIEWED },
    { name: 'dep', version: '2', reason: REVIEWED },
  ]);
  const r = runGate({ lock: lockText(groups), deny: denyText([]), overflow });
  assert.equal(r.status, 0, r.stderr);
});

test('should fail when the same pair is recorded in both deny and the overflow file', () => {
  // 双源重复记账 = 覆盖数不 1:1，必须炸（防止两层漂移出双重记录）。
  const groups = [
    { name: 'dep', versions: ['1.0.0', '2.0.0'] },
    { name: 'app', versions: ['1.0.0'] },
  ];
  const entries = [
    { name: 'dep', version: '1', reason: REVIEWED },
    { name: 'dep', version: '2', reason: REVIEWED },
  ];
  const r = runGate({
    lock: lockText(groups),
    deny: denyText(entries),
    overflow: overflowText(entries),
  });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /entry count 4 != duplicate pair count 2/);
});
