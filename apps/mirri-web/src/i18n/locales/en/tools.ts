export default {
  label: {
    read: 'Read',
    bash: 'Run',
    edit: 'Edit',
    str_replace: 'StrReplace',
    multi_edit: 'Multi-edit',
    write: 'Write',
    grep: 'Search',
    glob: 'Find',
    ls: 'List',
    web_fetch: 'Fetch',
    search: 'Search',
    todo: 'Todo',
    task: 'Task',
    skill: 'Skill',
    swarm: 'Swarm',
    ask_user: 'Question',
    mcp_discover: 'Discover tools',
    mcp_invoke: 'MCP call',
    mcp_select: 'Load tools',
    mcp_remote: 'MCP',
  },
  mcp: {
    discoverAll: 'All MCP namespaces',
    discoverNs: 'Namespace {namespace}',
    discoverPattern: 'Search: {pattern}',
    discoverNsPattern: '{namespace} · {pattern}',
    schemaFor: '{namespace} · {tool}',
    invoke: '{namespace} › {tool}',
    invokePending: 'MCP tool call',
    selectOne: 'Load {name}',
    selectMany: 'Load {count} tools',
    selectPending: 'Load MCP tools',
    waiting: 'Waiting for output…',
    hintUseFacade:
      'MCP tools are invoked via Discover tools + MCP call (namespace and tool name), not qualified mcp__ names.',
    chip: {
      servers: '{count} namespace | {count} namespaces',
      schema: 'Schema',
      lines: '{count} lines',
      loaded: '{count} loaded',
    },
  },
  swarm: {
    progress: '{done} / {total}',
    runningSub: '{count} in progress',
    doneSub: '{completed} completed · {failed} failed',
    members: 'Members',
    history: 'Work log',
    historyLoading: 'Loading work log…',
    taskLabel: 'Task',
    resultLabel: 'Result',
    phaseQueued: 'Queued',
    phaseWorking: 'Working',
    phaseSuspended: 'Suspended',
    phaseCompleted: 'Completed',
    phaseFailed: 'Failed',
    // 成员状态词汇分档（ADR-008 ①/③）：等待用户决策与用户取消的专属呈现。
    phaseAwaiting: 'Awaiting approval',
    phaseBackoff: 'Backing off',
    phaseAborted: 'Aborted',
    /** 等待审批中——等待用户（approval/question，事件驱动）成员的活动行与
     *  成员行徽章文案（ADR-008 ①），P1 推导已删（ADR-008 ④）。 */
    awaitingApproval: 'Awaiting approval',
    /** 等待作答中——问询等待与审批同构（SDR-008 ①）；P4 事件通道落地后
     *  由挂起原因填充，当前为保留词汇。 */
    awaitingAnswer: 'Awaiting your answer',
    /** 需要你处理——attention 聚合档的呈现文案（ADR-008 ②），兼作
     *  从成员聚焦视图直达审批卡的跳转按钮。 */
    attention: 'Needs your attention',
    waiting: 'Waiting for subagents…',
    /** 折叠态成员行时间线的思考元素标签（ADR-012 ②）：推理段只以 kind
     *  信号进入时间线，标签由组件层本地化（纯函数层不掺 i18n）。 */
    thinkingLabel: 'Thinking',
  },
  chip: {
    // vue-i18n plural: the pipe picks the branch by `count`, so a one-line read
    // or write does not read "1 lines".
    lines: '{count} line | {count} lines',
    results: '{count} results',
    todos: '{count} items',
  },
  /** Read card (SDR-002): three-state per-file delivery status plus the
   * batch-level incomplete badge. partial = more to read (the continuation
   * direction is model-facing and stays hidden); incomplete = partially
   * delivered (tail read was cut); failed = a file that failed inside the
   * batch (section header missing from items[]); batchIncomplete = k =
   * parameter file count − items count. */
  read: {
    complete: 'read complete',
    partial: 'more to read',
    incomplete: 'partially delivered',
    failed: 'read failed',
    batchIncomplete: 'batch incomplete ({count} unread)',
  },
  /** Edit card (决策摘要 3): multi-hunk diff marker-row mapping + the dry-run
   * stamp. replaceAll = the `all: true` hunk label (no line-level diff, the
   * whole passage is replaced); dryRun = preview mode (validated, not
   * written). */
  edit: {
    replaceAll: 'Replace all',
    dryRun: 'Dry run (not written)',
  },
  /** Write card operation-kind badge (决策摘要 4): the card states which of
   *  append / overwrite the call was. append = the argument's `mode` is
   *  append; overwrite = the argument carries a revision (other than "any")
   *  or the result is the missing-file conflict variant. A blind write wears no
   *  badge: the front end cannot tell whether the target existed, and a
   *  neutral 「Write」 would only repeat the row label (决策摘要 4「能判定时」). */
  write: {
    op: {
      append: 'Append',
      overwrite: 'Overwrite',
    },
  },
  /** Revision conflict (决策摘要 5 / SDR-003): a `revision_mismatch:` result is
   *  not shown as a raw English error — it becomes a reason sentence plus an
   *  expected/current comparison. reason = the current-revision variant (the
   *  file changed after it was read); reasonMissing = the write target no
   *  longer exists (no current side); expected/current label the two sides.
   *  No retry button: retrying is the model's move, the card only states the
   *  fact. */
  conflict: {
    title: 'Revision conflict',
    reason: 'The file changed after it was read',
    reasonMissing: 'The target file no longer exists',
    expected: 'expected',
    current: 'current',
  },
  /** Bash row directory badge: the leading `cd` targets the current workspace,
   *  so the command is equivalent to running here — collapsed to a badge rather
   *  than hidden. Hovering shows the full path. */
  workspacePrefixHint: 'Current workspace (the leading cd to this directory is omitted)',
  /** Directory prefix for a workspace other than the current one: only the last
   *  path segment is kept, the rest is compressed to `…`. */
  otherDirPrefixHint: 'Runs after changing into this directory',
  /** Bash row worktree badge: the cd targets `<workspace>/.worktrees/<name>`,
   *  an isolated checkout of this workspace; the badge shows its name. */
  worktreePrefixHint: 'Worktree of this workspace (isolated checkout)',
  /** Bash row subdir badge: the cd targets a directory inside the workspace;
   *  the badge shows the path relative to the workspace root. */
  subdirPrefixHint: 'Directory inside the current workspace',
  group: {
    title: '{count} tool call | {count} tool calls',
    running: 'running',
    error: 'failed',
    done: 'done',
  },
  ask: {
    dismissed: 'Dismissed',
    answer: '{count} answer',
    answers: '{count} answers',
    answered: 'Answered',
    more: '(+{count} more)',
  },
} as const;
