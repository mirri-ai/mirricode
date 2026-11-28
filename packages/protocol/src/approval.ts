import { z } from 'zod';

import { ToolInputDisplaySchema } from './display';
import { isoDateTimeSchema } from './time';

export const approvalDecisionSchema = z.enum(['approved', 'rejected', 'cancelled']);
export type ApprovalDecision = z.infer<typeof approvalDecisionSchema>;

export const approvalScopeSchema = z.enum(['session']);
export type ApprovalScope = z.infer<typeof approvalScopeSchema>;

export const approvalRequestSchema = z.object({
  approval_id: z.string().min(1),
  session_id: z.string().min(1),
  turn_id: z.number().int().nonnegative().optional(),
  tool_call_id: z.string().min(1),
  tool_name: z.string().min(1),
  action: z.string(),
  // Canonical wire dialect only (ADR-011): legacy v1 aliases stay
  // tolerated in the web presentation mapper, never in the contract.
  tool_input_display: ToolInputDisplaySchema,
  created_at: isoDateTimeSchema,
  // The engine derives no expiry, so an honest read face sends null
  // (never a fabricated timestamp). Accepting both "absent" and "null"
  // here keeps the schema matching what the wire actually carries
  // (ADR-012 review: the mandatory form could not parse the read face).
  expires_at: isoDateTimeSchema.nullish(),
});
export type ApprovalRequest = z.infer<typeof approvalRequestSchema>;

/**
 * The two-variant user-facing hint (SDR-009 decision 4): a fact the
 * parameters alone cannot reveal. Internal policy identifiers are not
 * constructible here — they only flow to telemetry.
 */
export const approvalHintSchema = z.object({
  kind: z.enum(['resolved_fact', 'protected_area']),
  text: z.string().min(1),
});
export type ApprovalHint = z.infer<typeof approvalHintSchema>;

// ADR-012: the broadcast event payload — self-sufficient content. The
// wire keys are the payload's serde names (display, not
// tool_input_display — the REST snapshot row keeps that legacy alias).
export const approvalEventPayloadSchema = z.object({
  requestId: z.string().min(1),
  agentId: z.string().min(1).optional(),
  toolName: z.string().min(1),
  action: z.string().min(1),
  display: ToolInputDisplaySchema,
  hint: approvalHintSchema.optional(),
  approval_rule: z.string().optional(),
  grant_dir: z.string().optional(),
  agent_id: z.string().optional(),
  turn_id: z.number().int().nonnegative().optional(),
  tool_call_id: z.string().min(1).optional(),
});
export type ApprovalEventPayload = z.infer<typeof approvalEventPayloadSchema>;

export const approvalResponseSchema = z.object({
  decision: approvalDecisionSchema,
  scope: approvalScopeSchema.optional(),
  feedback: z.string().optional(),
  selected_label: z.string().optional(),
});
export type ApprovalResponse = z.infer<typeof approvalResponseSchema>;
