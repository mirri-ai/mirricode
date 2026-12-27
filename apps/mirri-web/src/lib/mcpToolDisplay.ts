// MCP unified façade + qualified MCP tool display (SDR-015 / F-27).

import { i18n } from '../i18n';

const t = i18n.global.t;

export type McpToolCardKind = 'discover' | 'invoke' | 'qualified' | 'select_tools';

/** Classify a tool-call name for MCP façade rendering. */
export function mcpToolCardKind(name: string): McpToolCardKind | null {
  const raw = (name ?? '').trim();
  const lower = raw.toLowerCase().replaceAll(/[\s-]+/g, '_');
  if (lower === 'getdynamictools') return 'discover';
  if (lower === 'calldynamictool') return 'invoke';
  if (lower === 'select_tools') return 'select_tools';
  if (raw.startsWith('mcp__')) return 'qualified';
  return null;
}

export function isMcpFacadeToolName(name: string): boolean {
  const kind = mcpToolCardKind(name);
  return kind === 'discover' || kind === 'invoke' || kind === 'select_tools' || kind === 'qualified';
}

function parseArgRecord(arg: string): Record<string, unknown> | null {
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

/** Local MCP tool segment after the qualified `mcp__server__` prefix. */
export function localNameFromQualified(qualified: string): string {
  const tail = qualified.split('__').at(-1);
  return tail && tail.length > 0 ? tail : qualified;
}

/** One-line row summary for façade / qualified MCP tool cards. */
export function mcpToolRowSummary(name: string, arg: string, full = false): string {
  const kind = mcpToolCardKind(name);
  const d = parseArgRecord(arg);
  const clip = (s: string, max = 160): string => {
    const x = s.trim();
    if (full) return x;
    return x.length > max ? `${x.slice(0, max - 1)}…` : x;
  };

  if (kind === 'discover') {
    const ns = d ? str(d.namespace) : undefined;
    const tn = d ? str(d.toolName) : undefined;
    const pat = d ? str(d.pattern) : undefined;
    if (ns && tn) return clip(t('tools.mcp.schemaFor', { namespace: ns, tool: tn }));
    if (ns && pat) return clip(t('tools.mcp.discoverNsPattern', { namespace: ns, pattern: pat }));
    if (ns) return clip(t('tools.mcp.discoverNs', { namespace: ns }));
    if (pat) return clip(t('tools.mcp.discoverPattern', { pattern: pat }));
    return t('tools.mcp.discoverAll');
  }

  if (kind === 'invoke') {
    const ns = d ? str(d.namespace) : undefined;
    const tn = d ? str(d.toolName) : undefined;
    if (ns && tn) return clip(t('tools.mcp.invoke', { namespace: ns, tool: tn }));
    return t('tools.mcp.invokePending');
  }

  if (kind === 'select_tools') {
    const names = d && Array.isArray(d.names) ? d.names.filter((n) => typeof n === 'string') : [];
    if (names.length === 1) return clip(t('tools.mcp.selectOne', { name: names[0] as string }));
    if (names.length > 1) return clip(t('tools.mcp.selectMany', { count: names.length }));
    return t('tools.mcp.selectPending');
  }

  if (kind === 'qualified') {
    return clip(localNameFromQualified(name));
  }

  return '';
}

/** Trailing chip for façade results (e.g. tool count, Loaded: prefix). */
export function mcpToolRowChip(name: string, output?: string[], status?: string): string {
  if (status === 'running') return '';
  const text = (output ?? []).join('\n').trim();
  if (!text) return '';

  const kind = mcpToolCardKind(name);
  if (kind === 'discover') {
    const nsCount = (text.match(/^## /gm) ?? []).length;
    if (nsCount > 0) return t('tools.mcp.chip.servers', { count: nsCount });
    if (text.includes('"inputSchema"')) return t('tools.mcp.chip.schema');
    return '';
  }
  if (kind === 'invoke' || kind === 'qualified') {
    if (text.toLowerCase().includes('not found') || text.includes('CallDynamicTool')) return '';
    const lines = text.split('\n').length;
    return lines > 1 ? t('tools.mcp.chip.lines', { count: lines }) : '';
  }
  if (kind === 'select_tools' && text.startsWith('Loaded:')) {
    const names = text.slice('Loaded:'.length).split(',').map((s) => s.trim()).filter(Boolean);
    return t('tools.mcp.chip.loaded', { count: names.length });
  }
  return '';
}