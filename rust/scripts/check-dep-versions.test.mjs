/* oxlint-disable typescript/no-floating-promises -- node:test 顶层 test() 必然返回未处理的 Promise */
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const SCRIPT = join(import.meta.dirname, 'check-dep-versions.mjs');

/**
 * 用合成 metadata 黑盒跑门禁：不需要 Rust 工具链，也不读真实仓库，
 * 命中/放行的判定全部落在脚本的 evaluate() 上。
 */
function runGate(meta) {
  const dir = mkdtempSync(join(tmpdir(), 'dep-versions-'));
  const metaPath = join(dir, 'metadata.json');
  writeFileSync(metaPath, JSON.stringify(meta));
  const res = spawnSync(process.execPath, [SCRIPT, '--root', dir, '--metadata', metaPath], {
    encoding: 'utf8',
  });
  return { status: res.status, stdout: res.stdout ?? '', stderr: res.stderr ?? '' };
}

/** 一个 workspace 成员；`publish: []` 表示 publish = false。 */
function member({ id, name, publish = [], deps = [] }) {
  return {
    id,
    name,
    publish,
    manifest_path: `crates/${name}/Cargo.toml`,
    dependencies: deps,
  };
}

function pathDep(name) {
  return { name, req: '*', path: `crates/${name}`, kind: null, source: null };
}

function registryDep(name, req) {
  return {
    name,
    req,
    kind: null,
    source: 'registry+https://github.com/rust-lang/crates.io-index',
  };
}

test('should report clean when all members are unpublished and external deps pin versions', () => {
  const meta = {
    workspace_members: ['a', 'b'],
    packages: [
      member({ id: 'a', name: 'a', deps: [pathDep('b'), registryDep('serde', '^1')] }),
      member({ id: 'b', name: 'b', deps: [registryDep('tokio', '^1')] }),
    ],
  };
  const r = runGate(meta);
  assert.equal(r.status, 0);
  assert.match(r.stdout, /check-dep-versions: clean/);
});

test('should fail when a workspace member is still publishable', () => {
  const meta = {
    workspace_members: ['a'],
    packages: [member({ id: 'a', name: 'a', publish: null })],
  };
  const r = runGate(meta);
  assert.equal(r.status, 1);
  assert.match(r.stderr, /publishable/);
});

test('should fail when an external dependency has a wildcard requirement', () => {
  const meta = {
    workspace_members: ['a'],
    packages: [member({ id: 'a', name: 'a', deps: [registryDep('serde', '*')] })],
  };
  const r = runGate(meta);
  assert.equal(r.status, 1);
  assert.match(r.stderr, /wildcard version requirement/);
});

test('should fail when a path dependency points outside the workspace', () => {
  const meta = {
    workspace_members: ['a'],
    packages: [
      member({ id: 'a', name: 'a', deps: [{ ...pathDep('vendored'), path: '../vendored' }] }),
    ],
  };
  const r = runGate(meta);
  assert.equal(r.status, 1);
  assert.match(r.stderr, /path dependency outside the workspace/);
});
