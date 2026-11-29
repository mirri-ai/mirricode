#!/usr/bin/env node
// Duplicate-crate ledger gate (B2-2, plan 2026-11-28-warning-debt-cleanup).
//
// `rust/deny.toml` sets `multiple-versions = "deny"` with a `skip` ledger: one
// entry per duplicate (name, version) pair in Cargo.lock. This script is the
// layer that keeps that ledger honest, because cargo-deny alone cannot:
// a brand-new major of an already-ledgered name leaves fewer than two
// unskipped versions of that name, so cargo-deny goes quiet even though the
// duplicate set grew.
//
// Rules enforced here:
//   1. Every duplicate (name, version) pair in Cargo.lock is covered by a
//      ledger entry (cohort-precise: entry "0.10" covers 0.10.x only).
//   2. Every ledger entry covers at least one real duplicate — no stale rows.
//      When a duplicate converges, drop its entries in the same commit.
//   3. The entry count equals the duplicate count (a too-broad version req
//      that covers several pairs at once trips this).
//   4. Shrink-only ratchet: the entry count never exceeds
//      MAX_LEDGER_ENTRIES. Lower the ceiling in the same commit that removes
//      entries (lint-budget idiom); raising it is a reviewed decision, not a
//      side effect.
//   5. Every entry's `reason` ends in `revisit by YYYY-MM-DD` (the
//      `[advisories] ignore` convention — the review date lives at the end of
//      the reason).
//
// Usage: node rust/scripts/check-dup-ledger.mjs
//        node rust/scripts/check-dup-ledger.mjs --lock <Cargo.lock> --deny <deny.toml>
// Exit code 0 = clean, 1 = violation(s).

import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const ROOT = resolve(import.meta.dirname, '..', '..');

function argValue(flag) {
  const idx = process.argv.indexOf(flag);
  return idx !== -1 ? process.argv[idx + 1] : undefined;
}
const lockPath = argValue('--lock') ?? join(ROOT, 'rust', 'Cargo.lock');
const denyPath = argValue('--deny') ?? join(ROOT, 'rust', 'deny.toml');
const overflowPath = argValue('--overflow') ?? join(ROOT, 'rust', 'dup-ledger-overflow.toml');

// Shrink-only ceiling over the ledger entry count (see rule 4). The current
// ledger holds 39 entries (19 duplicate names; getrandom has three cohorts).
// Lowered 49 -> 39 when the portable-pty chain converged (2026-11-28).
const MAX_LEDGER_ENTRIES = 39;

/** All (name, version) pairs from a Cargo.lock's [[package]] blocks. */
function parseLockPackages(text) {
  const packages = [];
  for (const block of text.split('[[package]]').slice(1)) {
    const name = /^name = "([^"]+)"/m.exec(block)?.[1];
    const version = /^version = "([^"]+)"/m.exec(block)?.[1];
    if (name !== undefined && version !== undefined) packages.push({ name, version });
  }
  return packages;
}

/** Duplicate pairs: every (name, version) whose name has >1 version in the lock. */
function duplicatePairs(packages) {
  const versionsByName = new Map();
  for (const { name, version } of packages) {
    if (!versionsByName.has(name)) versionsByName.set(name, new Set());
    versionsByName.get(name).add(version);
  }
  const pairs = [];
  for (const { name, version } of packages) {
    if (versionsByName.get(name).size > 1) pairs.push({ name, version });
  }
  return pairs;
}

/**
 * Ledger entries from a `skip = [...]` array: the `[bans]` one in deny.toml,
 * or the file-level one in dup-ledger-overflow.toml. Entries must be inline
 * tables shaped exactly like
 *   { name = "x", version = "0.1", reason = "…; revisit by 2027-06-30" },
 * Anything else inside the array is a parse error (loud, never silently
 * undercounted).
 */
function parseSkipEntries(text, label) {
  const section = /^\[bans\]$/m.test(text)
    ? text.slice(text.search(/^\[bans\]$/m), nextSectionStart(text, text.search(/^\[bans\]$/m)))
    : text;
  const arrayStart = section.indexOf('skip = [');
  if (arrayStart === -1) throw new Error(`${label}: no \`skip = [...]\` array`);
  const close = /\n\]/.exec(section.slice(arrayStart + 'skip = ['.length));
  if (close === null) throw new Error(`${label}: unterminated \`skip\` array`);
  const arrayEnd = arrayStart + 'skip = ['.length + close.index;
  const body = section.slice(arrayStart + 'skip = ['.length, arrayEnd);

  const entries = [];
  const entryRe =
    /\{\s*name\s*=\s*"([^"]+)"\s*,\s*version\s*=\s*"([^"]+)"\s*,\s*reason\s*=\s*"([^"]*)"\s*\}/g;
  let stripped = body;
  for (const m of body.matchAll(entryRe)) {
    entries.push({ name: m[1], version: m[2], reason: m[3] });
    stripped = stripped.replace(m[0], '');
  }
  // Strip comments and separators; anything left is an entry this parser does
  // not understand — fail loudly rather than pass a miscounted ledger.
  const leftover = stripped
    .split('\n')
    .map((line) => line.replace(/#.*$/, '').trim())
    .filter((line) => line !== '' && line !== ',')
    .join('\n');
  if (leftover !== '') {
    throw new Error(
      `${label}: unparseable content in skip array (entries must be { name = "…", version = "…", reason = "…" }):\n${leftover}`,
    );
  }
  return entries;
}

function nextSectionStart(text, from) {
  const next = /^\[/m.exec(text.slice(from + 1));
  return next === null ? text.length : from + 1 + next.index;
}

/** Cohort match: req "0.10" covers 0.10.x; "1" covers 1.x. */
function coversCohort(req, version) {
  const v = version.split('+')[0]; // drop build metadata
  return v === req || v.startsWith(`${req}.`);
}

function evaluate(packages, entries) {
  const problems = [];
  const pairs = duplicatePairs(packages);

  for (const { name, version } of pairs) {
    const covered = entries.filter((e) => e.name === name && coversCohort(e.version, version));
    if (covered.length === 0) {
      problems.push(
        `duplicate ${name} ${version} has no ledger entry — converge it or add { name = "${name}", version = "${cohortOf(version)}", reason = "…; revisit by YYYY-MM-DD" }`,
      );
    }
  }
  for (const e of entries) {
    const used = pairs.some((p) => p.name === e.name && coversCohort(e.version, p.version));
    if (!used) {
      problems.push(
        `stale ledger entry ${e.name} ${e.version} — the duplicate converged; remove the entry and lower MAX_LEDGER_ENTRIES in the same commit`,
      );
    }
    if (!/\brevisit by \d{4}-\d{2}-\d{2}$/.test(e.reason)) {
      problems.push(
        `ledger entry ${e.name} ${e.version} has no review date — the reason must end with "revisit by YYYY-MM-DD"`,
      );
    }
  }
  if (entries.length !== pairs.length) {
    problems.push(
      `ledger entry count ${entries.length} != duplicate pair count ${pairs.length} — entries must map 1:1 onto duplicates (a version req covering several pairs at once is too broad)`,
    );
  }
  if (entries.length > MAX_LEDGER_ENTRIES) {
    problems.push(
      `ledger grew: ${entries.length} entries > ceiling ${MAX_LEDGER_ENTRIES} — the ledger is shrink-only; raising the ceiling is a reviewed decision, not a side effect`,
    );
  }
  return { pairs, entries, problems };
}

function cohortOf(version) {
  const v = version.split('+')[0];
  const [major, minor] = v.split('.');
  // 0.x breaking unit is the minor; 1.x+ breaking unit is the major.
  return major === '0' && minor !== undefined ? `0.${minor}` : major;
}

const packages = parseLockPackages(readFileSync(lockPath, 'utf8'));
// The ledger spans two files: deny.toml's skip (pairs `cargo deny` sees) plus
// dup-ledger-overflow.toml (lock-level pairs its graph cannot reach). The
// rules below run over the union — 1:1 lock coverage is the invariant.
let entries;
try {
  entries = parseSkipEntries(readFileSync(denyPath, 'utf8'), 'deny.toml').concat(
    parseSkipEntries(readFileSync(overflowPath, 'utf8'), 'dup-ledger-overflow.toml'),
  );
} catch (err) {
  console.error(`  ${err.message}`);
  console.error('\ncheck-dup-ledger: ledger parse error.');
  process.exit(1);
}

const { pairs, problems } = evaluate(packages, entries);

if (problems.length > 0) {
  for (const p of problems) console.error(`  ${p}`);
  console.error(`\ncheck-dup-ledger: ${problems.length} problem(s).`);
  console.error(
    'The duplicate ledger is exact and shrink-only: one entry per duplicate (name, version) ' +
      'in Cargo.lock, each with a "revisit by" review date. See rust/deny.toml [bans] and ' +
      'plan 2026-11-28-warning-debt-cleanup (B2). The ledger spans rust/deny.toml [bans] +\n      rust/dup-ledger-overflow.toml.',
  );
  process.exit(1);
}
console.log(
  `check-dup-ledger: clean — ${pairs.length} duplicate pairs, ${entries.length} ledger entries, ceiling ${MAX_LEDGER_ENTRIES}`,
);
