import { describe, expect, it } from 'vitest';
import { resolveToolRenderer } from '../src/components/chat/tool-calls/toolRegistry';
import McpDynamicTool from '../src/components/chat/tool-calls/McpDynamicTool.vue';
import {
  localNameFromQualified,
  mcpToolCardKind,
  mcpToolRowChip,
  mcpToolRowSummary,
} from '../src/lib/mcpToolDisplay';
import { toolLabel, toolSummary } from '../src/lib/toolMeta';

describe('mcpToolDisplay', () => {
  it('should classify façade and qualified MCP tool names', () => {
    expect(mcpToolCardKind('GetDynamicTools')).toBe('discover');
    expect(mcpToolCardKind('CallDynamicTool')).toBe('invoke');
    expect(mcpToolCardKind('select_tools')).toBe('select_tools');
    expect(mcpToolCardKind('mcp__atlassian__jira_get_issue')).toBe('qualified');
    expect(mcpToolCardKind('Read')).toBeNull();
  });

  it('should summarize CallDynamicTool args as namespace and tool name', () => {
    const arg = JSON.stringify({ namespace: 'user-mcp-atlassian', toolName: 'jira_get_issue' });
    expect(mcpToolRowSummary('CallDynamicTool', arg)).toContain('user-mcp-atlassian');
    expect(mcpToolRowSummary('CallDynamicTool', arg)).toContain('jira_get_issue');
    expect(toolSummary('CallDynamicTool', arg)).toBe(mcpToolRowSummary('CallDynamicTool', arg));
  });

  it('should extract local name from qualified MCP keys', () => {
    expect(localNameFromQualified('mcp__git__commit')).toBe('commit');
  });

  it('should route façade tool cards to McpDynamicTool renderer', () => {
    expect(
      resolveToolRenderer({
        id: '1',
        name: 'CallDynamicTool',
        arg: '{}',
        status: 'ok',
      }),
    ).toBe(McpDynamicTool);
  });

  it('should show loaded count chip when select_tools returns Loaded prefix', () => {
    const chip = mcpToolRowChip('select_tools', ['Loaded: a, b, c'], 'ok');
    expect(chip).toContain('3');
  });

  it('should localize façade labels', () => {
    expect(toolLabel('GetDynamicTools')).not.toBe('GetDynamicTools');
    expect(toolLabel('mcp__x__y')).toBeTruthy();
  });
});