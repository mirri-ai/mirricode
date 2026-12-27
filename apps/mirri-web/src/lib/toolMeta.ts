// apps/mirri-web/src/lib/toolMeta.ts
// Helpers for tool display. Labels/chips are localized via the shared i18n instance.

import { i18n } from '../i18n';
import { countReadBodyLines, splitFileIoMeta } from './fileIoMeta';
import { iconSvg, type IconName } from './icons';
import { bashPrefixText, summarizeBashCommand } from './bashDisplay';
import { isMcpFacadeToolName, mcpToolRowSummary } from './mcpToolDisplay';

const t = i18n.global.t;

// ---------------------------------------------------------------------------
// toolLabel: human-readable, localized label for a tool name
// ---------------------------------------------------------------------------

const TOOL_LABEL_KEYS: Record<string, string> = {
  read: 'tools.label.read',
  bash: 'tools.label.bash',
  edit: 'tools.label.edit',
  multi_edit: 'tools.label.edit',
  write: 'tools.label.write',
  grep: 'tools.label.grep',
  glob: 'tools.label.glob',
  ls: 'tools.label.ls',
  web_fetch: 'tools.label.web_fetch',
  search: 'tools.label.search',
  todo: 'tools.label.todo',
  task: 'tools.label.task',
  skill: 'tools.label.skill',
  agentswarm: 'tools.label.swarm',
  askuserquestion: 'tools.label.ask_user',
};

// ---------------------------------------------------------------------------
// normalizeToolName: fold the many real-world spellings of a tool name into the
// canonical lowercase kind used by the maps below. Daemon tool names arrive
// verbatim and may be CamelCase (`Read`, `MultiEdit`, `WebFetch`, `TodoWrite`)
// or aliased (`shell`, `fetch`). Without this, those names silently fall through
// to the default glyph / raw-arg summary.
// ---------------------------------------------------------------------------

const NAME_ALIASES: Record<string, string> = {
  multiedit: 'multi_edit',
  multiedits: 'multi_edit',
  shell: 'bash',
  run: 'bash',
  exec: 'bash',
  ripgrep: 'grep',
  rg: 'grep',
  find: 'glob',
  fetch: 'web_fetch',
  webfetch: 'web_fetch',
  url_fetch: 'web_fetch',
  urlfetch: 'web_fetch',
  list: 'ls',
  listdir: 'ls',
  list_dir: 'ls',
  todowrite: 'todo',
  todo_write: 'todo',
  todoread: 'todo',
  todolist: 'todo',
  todo_list: 'todo',
  agent: 'task',
  subagent: 'task',
  websearch: 'search',
  web_search: 'search',
  croncreate: 'cron_create',
  cronlist: 'cron_list',
  crondelete: 'cron_delete',
};

export function normalizeToolName(name: string): string {
  const lower = (name ?? '').trim().toLowerCase().replaceAll(/[\s-]+/g, '_');
  return NAME_ALIASES[lower] ?? lower;
}

export function toolLabel(name: string): string {
  if (isMcpFacadeToolName(name)) {
    const lower = (name ?? '').trim().toLowerCase();
    if (lower === 'getdynamictools') return t('tools.label.mcp_discover');
    if (lower === 'calldynamictool') return t('tools.label.mcp_invoke');
    if (lower === 'select_tools') return t('tools.label.mcp_select');
    if (name.startsWith('mcp__')) return t('tools.label.mcp_remote');
  }
  const key = TOOL_LABEL_KEYS[normalizeToolName(name)];
  return key ? t(key) : name;
}

// ---------------------------------------------------------------------------
// toolPayload: the hover bubble text for a tool call's argument.
// The pretty-printed JSON (2-space indent, insertion order kept) so every field
// is visible — a single-line dump is unreadable once the row ellipsizes it.
// Plain-string arguments are already readable text and are returned verbatim.
// Defensive: never throws.
// ---------------------------------------------------------------------------

export function toolPayload(arg: string): string {
  const s = (arg ?? '').trim();
  if (!s || s === '{}' || s === '[]') return '';
  if (!/^[[{]/.test(s)) return s;
  try {
    return JSON.stringify(JSON.parse(s), null, 2);
  } catch {
    return s;
  }
}

// ---------------------------------------------------------------------------
// toolGlyph: a small inline SVG string for a tool name, rendered from the
// shared icon registry (lib/icons.ts) at sm (14px). Returns '' for unknown
// tools (no glyph). Suitable for v-html in a 14×14 container.
// ---------------------------------------------------------------------------

const TOOL_GLYPH: Record<string, IconName> = {
  read: 'file-text',
  bash: 'terminal',
  edit: 'pencil',
  multi_edit: 'pencil',
  write: 'file-plus',
  grep: 'search',
  search: 'search',
  glob: 'glob',
  ls: 'folder',
  web_fetch: 'globe',
  todo: 'check-list',
  task: 'sparkles',
  agentswarm: 'git-pull-request',
  askuserquestion: 'help-circle',
  cron_create: 'calendar-schedule',
  cron_list: 'calendar-todo',
  cron_delete: 'calendar-event',
};

export function toolGlyph(name: string): string {
  const key = normalizeToolName(name);
  let icon = TOOL_GLYPH[key];
  if (!icon && (name ?? '').trim().toLowerCase().includes('skill')) icon = 'skill';
  icon ??= 'tool';
  return iconSvg(icon, 'sm');
}

// ---------------------------------------------------------------------------
// toolChip: short stat string derived from tool output / arguments
// Defensive: never throws.
// ---------------------------------------------------------------------------

export interface ToolChipInput {
  name: string;
  arg: string;
  output?: string[];
  timing?: string;
  status?: string;
}

// ---------------------------------------------------------------------------
// toolSummary: a concise, per-tool-kind header string derived from the tool's
// arguments (`arg` holds the JSON-stringified tool input, or a plain string).
// Read → first file's path + line range (+ remaining file count for a batch),
// Write/Edit → path, Bash → command (truncated),
// Grep/Search → pattern, Glob/LS → path/pattern, Fetch → host/url,
// Skill → skill name (+ args in the expanded body).
// Falls back to the raw arg for unknown tools. Defensive: never throws.
// ---------------------------------------------------------------------------

// Tool summaries stay on one row and are ellipsized by the row's own CSS, so
// this is only an upper bound on how much text is handed to the DOM. 160 keeps
// a recognisable command (verb + subcommand + args + a tail detail) instead of
// cutting mid-path at 80.
const SUMMARY_MAX = 160;

function clip(s: string, max = SUMMARY_MAX): string {
  const trimmed = s.trim();
  return trimmed.length > max ? trimmed.slice(0, max - 1) + '…' : trimmed;
}

/** True when the tool argument carries nothing worth showing — an empty object
    `{}`, empty array `[]`, empty/`null` string, or a parsed record with no keys.
    Used to drop the noisy `{}` from the collapsed header (the expanded body
    still renders it). */
function isEmptyArg(arg: string, d: Record<string, unknown> | null): boolean {
  const s = arg.trim();
  if (s === '' || s === '{}' || s === '[]' || s === 'null') return true;
  if (d && Object.keys(d).length === 0) return true;
  return false;
}

/** Parse the JSON-stringified `arg` into a record, or null for plain strings. */
function parseArg(arg: string): Record<string, unknown> | null {
  const s = arg.trim();
  if (!s.startsWith('{')) return null;
  try {
    const v = JSON.parse(s);
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

function str(v: unknown): string | undefined {
  return typeof v === 'string' && v.length > 0 ? v : undefined;
}

function num(v: unknown): number | undefined {
  return typeof v === 'number' && Number.isFinite(v) ? v : undefined;
}

/** Narrow an unknown value (e.g. one `reads[]` entry) to a plain record. */
function record(v: unknown): Record<string, unknown> | undefined {
  return typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : undefined;
}

/** Reduce a URL to "host[/first-segment]" for a compact fetch summary. */
function urlHost(url: string): string {
  try {
    const u = new URL(url);
    const seg = u.pathname.split('/').find(Boolean);
    return seg ? `${u.host}/${seg}` : u.host;
  } catch {
    return url.replace(/^https?:\/\//, '');
  }
}

/** Take a tool input's file path, regardless of which key the tool used. */
function filePath(d: Record<string, unknown>): string | undefined {
  return str(d.path) ?? str(d.file_path) ?? str(d.filePath) ?? str(d.filename);
}

/**
 * @param full when true, skip the `…` length clip and return the complete
 *   summary — used by the expanded tool-card body (it has room to wrap). The
 *   collapsed header passes the default (clipped) form.
 */
export function toolSummary(name: string, arg: string, full = false): string {
  if (isMcpFacadeToolName(name)) {
    return mcpToolRowSummary(name, arg, full);
  }
  // Local clip that becomes a no-op (trim only) in `full` mode.
  const c = (s: string, max = SUMMARY_MAX): string => (full ? s.trim() : clip(s, max));
  try {
    const d = parseArg(arg);
    // Empty argument (e.g. `{}`): keep it OUT of the collapsed header title, but
    // still show it in the expanded body (full mode) so the detail isn't lost.
    if (!full && isEmptyArg(arg, d)) return '';
    // Plain-string arg (already a human string).
    const fallback = () => c(arg.replace(/^·\s*/, ''));
    if (!d) return fallback();

    switch (normalizeToolName(name)) {
      case 'read': {
        // Canonical batch argument: `{ reads: [{ path, from_line?, max_lines? }] }`
        // (a single-file read is a one-element array). Only parameters are read
        // here — the authoritative delivered range lives in the result footer and
        // belongs to the Read card, not to this parameter-only summary.
        const reads = Array.isArray(d.reads) ? d.reads : undefined;
        const entry = record(reads?.[0]);
        const firstPath = entry ? str(entry.path) : undefined;
        if (reads && firstPath && entry) {
          const start = num(entry.from_line);
          const count = num(entry.max_lines);
          // A range is stated only when the entry asks for one with a usable
          // value: `from_line` defaults to 1 and `max_lines` to the engine's
          // per-call cap, so an entry carrying neither is a whole-file read —
          // showing the implied defaults would invent a range the file may not
          // even have. Non-positive values are rejected by the engine (1-based,
          // `max_lines` ≥ 1), so they degrade to "unspecified" rather than
          // rendering a nonsense range.
          const from = start !== undefined && start >= 1 ? start : undefined;
          const len = count !== undefined && count >= 1 ? count : undefined;
          // A negative `from_line` is a tail window: its first delivered line is
          // only knowable after the read, so no range can be stated at all.
          const tailWindow = start !== undefined && start < 0;
          let range = '';
          if (!tailWindow && (from !== undefined || len !== undefined)) {
            const first = from ?? 1;
            // `max_lines` is a count, not an end line, so the end is derived
            // (`from + count - 1`). Without it the range is open-ended.
            range = `:${first}-${len !== undefined ? first + len - 1 : ''}`;
          }
          // Clip `path:range` first and append the remaining-file count after,
          // so a long path can never eat the `· +N` segment (spec 决策摘要 2).
          const head = c(`${firstPath}${range}`);
          return reads.length > 1 ? `${head} · +${reads.length - 1}` : head;
        }
        // Legacy single-file keys: old sessions and pre-canonical transcripts.
        const path = filePath(d);
        if (!path) return fallback();
        const start = num(d.offset) ?? num(d.line_start) ?? num(d.start_line);
        const len = num(d.limit) ?? num(d.length);
        const end = num(d.line_end) ?? num(d.end_line) ?? (start !== undefined && len !== undefined ? start + len : undefined);
        if (start !== undefined && end !== undefined) return c(`${path}:${start}-${end}`);
        if (start !== undefined) return c(`${path}:${start}`);
        return c(path);
      }
      case 'write': {
        // Path only: whether the call creates, overwrites or appends cannot be
        // told from the parameters alone (a blind overwrite and a create are
        // the same input), so the operation kind is the card's badge — a
        // component that can also read the result — never this
        // parameter-only summary (spec 决策摘要 4 / 6).
        const path = filePath(d);
        return path ? c(path) : fallback();
      }
      case 'edit':
      case 'multi_edit': {
        const path = filePath(d);
        return path ? c(path) : fallback();
      }
      case 'bash': {
        const cmd = str(d.command) ?? str(d.cmd) ?? str(d.script);
        if (!cmd) return fallback();
        // Bash gets display-only normalization (a leading `cd` compressed, then a
        // head+tail clip) instead of the plain `c` clip: a verbatim
        // `cd <long path> && …` eats the whole row and every row looks alike.
        // `full` returns the command untouched for the expanded body.
        //
        // This text form has no workspace to compare against, so an absolute
        // `cd` compresses to `…/dir/ &&` rather than being dropped — only the
        // tool row knows the session's working directory and can badge it.
        const shown = summarizeBashCommand(cmd, undefined, { full, max: SUMMARY_MAX });
        if (!shown.prefix) return shown.text || c(cmd);
        const head = bashPrefixText(shown.prefix);
        return shown.text ? `${head}${shown.text}` : head.replace(/\s*&&\s*$/, '');
      }
      case 'grep':
      case 'search': {
        const pattern = str(d.pattern) ?? str(d.query) ?? str(d.regex);
        const path = str(d.path) ?? str(d.glob) ?? str(d.include);
        if (pattern && path) return c(`${pattern}  in ${path}`);
        return pattern ? c(pattern) : fallback();
      }
      case 'glob': {
        const pattern = str(d.pattern) ?? str(d.glob) ?? str(d.query);
        const path = str(d.path) ?? str(d.cwd);
        if (pattern && path) return c(`${pattern}  in ${path}`);
        return pattern ? c(pattern) : (str(d.path) ? c(str(d.path)!) : fallback());
      }
      case 'ls': {
        const dir = str(d.path) ?? str(d.dir) ?? str(d.directory) ?? str(d.cwd);
        return dir ? c(dir) : fallback();
      }
      case 'web_fetch': {
        const url = str(d.url) ?? str(d.uri);
        return url ? c(urlHost(url)) : fallback();
      }
      case 'todo':
      case 'task': {
        const label =
          str(d.description) ?? str(d.title) ?? str(d.prompt) ?? str(d.name) ?? str(d.subagent_type);
        if (label) return c(label);
        const items = Array.isArray(d.todos) ? d.todos : Array.isArray(d.items) ? d.items : undefined;
        if (items) return c(t('tools.chip.todos', { count: items.length }));
        return fallback();
      }
      case 'skill': {
        const skill = str(d.skill) ?? str(d.name);
        if (!skill) return fallback();
        // Collapsed header: the row label already shows "Skill", so render the
        // bare skill name — long args can never clip it away. The expanded
        // body keeps the localized label prefix so it reads standalone.
        if (!full) return c(skill);
        const args = str(d.args);
        return args
          ? c(`${t('tools.label.skill')}: ${skill} ${args}`)
          : c(`${t('tools.label.skill')}: ${skill}`);
      }
      default:
        return fallback();
    }
  } catch {
    return arg;
  }
}

export function toolChip(tool: ToolChipInput): string {
  try {
    switch (normalizeToolName(tool.name)) {
      case 'bash': {
        // Prefer timing if present
        if (tool.timing) return tool.timing;
        return '';
      }
      case 'read': {
        // Count delivered lines, not output lines: the result text ends with the
        // engine's machine-readable footer (`<<<read_meta>>>` … `<<<end>>>`) and
        // also carries presentation lines (`--- path ---` section headers,
        // inline errors), so the raw line count overstates what the user got.
        // Strip the footer, then count only numbered non-empty body lines.
        //
        // The footer is parsed only on a terminal result (SDR-001「时机」): a
        // running call is still streaming and has nothing settled to count.
        if (tool.status === 'running') return '';
        const text = (tool.output ?? []).join('\n');
        if (!text) return '';
        const count = countReadBodyLines(splitFileIoMeta(text).body);
        return count > 0 ? t('tools.chip.lines', { count }) : '';
      }
      // edit / multi_edit are absent on purpose: the registry routes both to
      // EditTool, which computes its own edit chip from the constructed diff
      // (multi_edit gets no diff and therefore no chip — same as before).
      case 'write': {
        // Parameter-side count, like the summary (spec 决策摘要 4 / builtin-tools
        // §1.2): the content being written is the fact worth showing, and the
        // result text is prose (`Wrote 15 bytes …`) plus a machine footer — it
        // never carried a line count to scavenge. A running call has nothing
        // settled yet, so the chip stays empty (same rule as Read).
        if (tool.status === 'running') return '';
        // A failed write wrote nothing, so a line count would read as "written
        // N lines" on a red card — same rule as Edit's error branch.
        if (tool.status === 'error') return '';
        const d = parseArg(tool.arg);
        const content = d ? str(d.content) : undefined;
        if (content === undefined) return '';
        // A single trailing newline terminates the last line rather than
        // starting another one — the rule diffLines applies to an edit's text.
        const lines = content.split('\n');
        if (lines.at(-1) === '') lines.pop();
        return lines.length > 0 ? t('tools.chip.lines', { count: lines.length }) : '';
      }
      case 'grep':
      case 'search': {
        if (tool.output && tool.output.length > 0) {
          return t('tools.chip.results', { count: tool.output.length });
        }
        return '';
      }
      default:
        return '';
    }
  } catch {
    return '';
  }
}
