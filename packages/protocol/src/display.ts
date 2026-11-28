import { z } from 'zod';

export const ToolInputDisplaySchema = z.discriminatedUnion('kind', [
  z.object({
    kind: z.literal('command'),
    command: z.string(),
    cwd: z.string().optional(),
    /**
     * The engine's conservative "definitely dangerous" fact for this command
     * (ADR-012 decision 7) — a user-facing sentence, absent when the engine
     * sees no certain danger signal (absent is NOT a claim of safety).
     */
    danger: z.string().optional(),
    description: z.string().optional(),
    language: z.literal('bash').optional(),
  }),
  z.object({
    kind: z.literal('file_io'),
    operation: z.enum(['read', 'write', 'edit', 'glob', 'grep']),
    path: z.string(),
    detail: z.string().optional(),
    content: z.string().optional(),
    before: z.string().optional(),
    after: z.string().optional(),
  }),
  z.object({
    kind: z.literal('diff'),
    path: z.string(),
    before: z.string(),
    after: z.string(),
    hunks: z.number().optional(),
  }),
  z.object({
    kind: z.literal('search'),
    query: z.string(),
    scope: z.string().optional(),
  }),
  z.object({
    kind: z.literal('url_fetch'),
    url: z.string(),
    method: z.string().optional(),
  }),
  z.object({
    kind: z.literal('agent_call'),
    agent_name: z.string(),
    prompt: z.string(),
    background: z.boolean().optional(),
    model: z.string().optional(),
  }),
  z.object({
    kind: z.literal('skill_call'),
    skill_name: z.string(),
    args: z.string().optional(),
  }),
  z.object({
    kind: z.literal('todo_list'),
    // The wire carries the bare unit form (01-protocol-unification.md);
    // `items` is tolerated when a producer includes it.
    items: z.array(z.object({ title: z.string(), status: z.string() })).optional(),
  }),
  z.object({
    kind: z.literal('background_task'),
    // Bare unit form on the wire; the descriptive fields are tolerated
    // when a producer includes them.
    task_id: z.string().optional(),
    status: z.string().optional(),
    description: z.string().optional(),
    task_kind: z.string().optional(),
  }),
  z.object({
    kind: z.literal('task_stop'),
    task_id: z.string().min(1),
    task_description: z.string().optional(),
  }),
  z.object({
    kind: z.literal('plan_review'),
    plan: z.string(),
    path: z.string().optional(),
    options: z
      .array(
        z.object({
          label: z.string(),
          description: z.string().optional(),
        }),
      )
      .readonly()
      .optional(),
  }),
  z.object({
    kind: z.literal('goal_start'),
    objective: z.string(),
    // Wire naming follows the rust serde dialect (snake_case, optional
    // keys omitted — 01-protocol-unification.md).
    completion_criterion: z.string().optional(),
  }),
  z.object({
    // A scheduled-task creation the user judges (ADR-022): every parameter
    // of the task about to be created, rendered as plain language by the
    // approval card.
    kind: z.literal('scheduled_task_create'),
    cron: z.string(),
    timezone: z.string().optional(),
    workspace_id: z.string(),
    permission_mode: z.string().optional(),
    model: z.string().optional(),
    effort: z.string().optional(),
    title: z.string().optional(),
    prompt: z.string(),
    recurring: z.boolean(),
    max_fires: z.number().int().optional(),
    reason: z.string().optional(),
  }),
  z.object({
    kind: z.literal('generic'),
    // ADR-012 decision 2: the summary is the approval's own `action` text —
    // a blank one would be an approval with no content, so the schema
    // refuses it here exactly as the engine's NonEmptyString does.
    summary: z.string().min(1),
    detail: z.unknown().optional(),
  }),
]);

export const ToolResultDisplaySchema = z.discriminatedUnion('kind', [
  z.object({
    kind: z.literal('command_output'),
    exit_code: z.number(),
    stdout: z.string().optional(),
    stderr: z.string().optional(),
  }),
  z.object({
    kind: z.literal('file_content'),
    path: z.string(),
    content: z.string(),
    range: z.object({ start: z.number(), end: z.number() }).optional(),
    truncated: z.boolean().optional(),
  }),
  z.object({
    kind: z.literal('diff'),
    path: z.string(),
    before: z.string(),
    after: z.string(),
    hunks: z.number().optional(),
  }),
  z.object({
    kind: z.literal('search_results'),
    query: z.string(),
    matches: z.array(z.object({ file: z.string(), line: z.number(), text: z.string() })),
  }),
  z.object({
    kind: z.literal('url_content'),
    url: z.string(),
    status: z.number(),
    preview: z.string().optional(),
    content_type: z.string().optional(),
  }),
  z.object({
    kind: z.literal('agent_summary'),
    agent_name: z.string(),
    result: z.string().optional(),
    steps: z.number().optional(),
  }),
  z.object({
    kind: z.literal('background_task'),
    task_id: z.string(),
    status: z.string(),
    description: z.string(),
  }),
  z.object({
    kind: z.literal('todo_list'),
    items: z.array(z.object({ title: z.string(), status: z.string() })),
  }),
  z.object({ kind: z.literal('structured'), data: z.unknown() }),
  z.object({
    kind: z.literal('text'),
    text: z.string(),
    truncated: z.boolean().optional(),
  }),
  z.object({
    kind: z.literal('error'),
    message: z.string(),
    code: z.string().optional(),
  }),
  z.object({
    kind: z.literal('generic'),
    summary: z.string(),
    detail: z.unknown().optional(),
  }),
]);

export type ToolInputDisplay = z.infer<typeof ToolInputDisplaySchema>;
export type ToolResultDisplay = z.infer<typeof ToolResultDisplaySchema>;
