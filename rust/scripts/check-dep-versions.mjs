#!/usr/bin/env node
// Dependency-declaration gate.
//
// Why this exists instead of leaving it to `cargo-deny`'s wildcard ban:
// the rust workspace is an internal tree. Its crates are never published to
// crates.io, so their interdependencies are pure `path` deps — and a path dep
// carries no version requirement by design. cargo-deny cannot tell that
// apart from a sloppily written external dep: it flagged 91 internal edges
// while the genuinely dangerous case (an external dep with `version = "*"`)
// hid in the same warning stream.
//
// So the rules encoded here are:
//   1. Every workspace member sets `publish = false` — the manifest states the
//      truth (internal, never published). A path dep to a member is then
//      self-describing, which is what makes rule 2 safe.
//   2. Every non-path dependency carries a concrete version requirement. A bare
//      `name = "*"` (or an inline table with `version = "*"`) lets any future
//      major in silently, which is exactly what the advisory gate cannot
//      catch.
//
// `rust/deny.toml` sets `wildcards = "allow"` and points here: this gate is
// strictly stronger for external deps and intentionally silent for internal
// ones.
//
// Usage: node rust/scripts/check-dep-versions.mjs
//        node rust/scripts/check-dep-versions.mjs --root <repo> --metadata <json>
// Exit code 0 = clean, 1 = violation(s).

import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const rootArgIdx = process.argv.indexOf('--root');
const rootArg =
  rootArgIdx !== -1 && process.argv[rootArgIdx + 1] !== undefined
    ? process.argv[rootArgIdx + 1]
    : undefined;
const ROOT = rootArg ? resolve(rootArg) : resolve(import.meta.dirname, '..', '..');

// Test hook: feed a prepared `cargo metadata` document instead of spawning
// cargo, so this script's own tests need no Rust toolchain.
const metadataArgIdx = process.argv.indexOf('--metadata');
const metadataArg =
  metadataArgIdx !== -1 && process.argv[metadataArgIdx + 1] !== undefined
    ? process.argv[metadataArgIdx + 1]
    : undefined;

function loadMetadata() {
  if (metadataArg !== undefined) {
    return JSON.parse(readFileSync(metadataArg, 'utf8'));
  }
  // `--no-deps` keeps this fast and offline: rule evaluation only needs each
  // workspace member's own dependency declarations, not the resolved graph.
  const out = execFileSync(
    'cargo',
    ['metadata', '--format-version', '1', '--no-deps', '--manifest-path', join(ROOT, 'rust', 'Cargo.toml')],
    { cwd: ROOT, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 },
  );
  return JSON.parse(out);
}

/** Repo-relative path for diagnostics; falls back to the absolute path. */
function relPath(p) {
  if (typeof p !== 'string') return '<unknown manifest>';
  const prefix = ROOT.endsWith('/') ? ROOT : ROOT + '/';
  return p.startsWith(prefix) ? p.slice(prefix.length) : p;
}

function evaluate(meta) {
  const members = new Set(meta.workspace_members ?? []);
  const memberNames = new Set(
    (meta.packages ?? []).filter((p) => members.has(p.id)).map((p) => p.name),
  );
  const violations = [];

  for (const p of meta.packages ?? []) {
    if (!members.has(p.id)) continue;
    const manifest = relPath(p.manifest_path);

    // Rule 1: internal crates are not publishable.
    // `publish: null` means "publishable anywhere"; `publish: []` means false.
    if (!(Array.isArray(p.publish) && p.publish.length === 0)) {
      violations.push(
        `${manifest}: crate '${p.name}' is publishable — internal crates must set \`publish = false\``,
      );
    }

    // Rule 2: external deps must pin a version.
    for (const d of p.dependencies ?? []) {
      const label = `${manifest}: dependency '${d.name}'`;
      if (d.path) {
        // A path dep must point into this workspace; anything else would be a
        // vendored copy outside the advisory/source gates.
        if (!memberNames.has(d.name)) {
          violations.push(`${label} is a path dependency outside the workspace`);
        }
        continue;
      }
      if (d.req === undefined || d.req.trim() === '' || d.req.trim() === '*') {
        violations.push(`${label} has a wildcard version requirement (${d.req ?? 'missing'})`);
      }
    }
  }
  return violations;
}

const violations = evaluate(loadMetadata());

if (violations.length > 0) {
  for (const v of violations) console.error(`  ${v}`);
  console.error(`\ncheck-dep-versions: ${violations.length} violation(s).`);
  console.error(
    'Internal crates must set `publish = false`; external deps must pin a concrete version ' +
      '(no `"*"`). See rust/crates/*/Cargo.toml and plan 2026-11-28-warning-debt-cleanup (B1).',
  );
  process.exit(1);
}
console.log('check-dep-versions: clean');
