export default {
  label: {
    read: '读取',
    bash: '运行',
    edit: '编辑',
    str_replace: 'StrReplace',
    multi_edit: 'Multi-edit',
    write: '写入',
    grep: '搜索',
    glob: '查找',
    ls: '列目录',
    web_fetch: '抓取',
    search: '搜索',
    todo: '待办',
    task: '任务',
    skill: '技能',
    swarm: 'Swarm',
    ask_user: '提问',
    mcp_discover: '发现工具',
    mcp_invoke: 'MCP 调用',
    mcp_select: '加载工具',
    mcp_remote: 'MCP',
  },
  mcp: {
    discoverAll: '全部 MCP 命名空间',
    discoverNs: '命名空间 {namespace}',
    discoverPattern: '搜索：{pattern}',
    discoverNsPattern: '{namespace} · {pattern}',
    schemaFor: '{namespace} · {tool}',
    invoke: '{namespace} › {tool}',
    invokePending: 'MCP 工具调用',
    selectOne: '加载 {name}',
    selectMany: '加载 {count} 个工具',
    selectPending: '加载 MCP 工具',
    waiting: '等待输出…',
    hintUseFacade: 'MCP 应通过「发现工具」+「MCP 调用」（namespace 与 toolName）使用，不要直接调 mcp__ 限定名。',
    chip: {
      servers: '{count} 个命名空间',
      schema: 'Schema',
      lines: '{count} 行',
      loaded: '已加载 {count} 个',
    },
  },
  swarm: {
    progress: '{done} / {total}',
    runningSub: '{count} 个进行中',
    doneSub: '完成 {completed} · 失败 {failed}',
    members: '成员',
    history: '工作记录',
    historyLoading: '读取工作记录…',
    taskLabel: '任务',
    resultLabel: '结果',
    phaseQueued: '排队',
    phaseWorking: '运行中',
    phaseSuspended: '暂停',
    phaseCompleted: '完成',
    phaseFailed: '失败',
    // 成员状态词汇分档（ADR-008 ①/③）：等待用户决策与用户取消的专属呈现。
    phaseAwaiting: '等待审批中',
    phaseBackoff: '限流退避中',
    phaseAborted: '已中止',
    /** 等待审批中——等待用户（approval/question，事件驱动）成员的活动行与
     *  成员行徽章文案（ADR-008 ①），P1 推导已删（ADR-008 ④）。 */
    awaitingApproval: '等待审批中',
    /** 等待作答中——问询等待与审批同构（SDR-008 ①）；P4 事件通道落地后
     *  由挂起原因填充，当前为保留词汇。 */
    awaitingAnswer: '等待作答中',
    /** 需要你处理——attention 聚合档的呈现文案（ADR-008 ②），兼作
     *  从成员聚焦视图直达审批卡的跳转按钮。 */
    attention: '需要你处理',
    waiting: '等待子任务加入…',
    /** 折叠态成员行时间线的思考元素标签（ADR-012 ②）：推理段只以 kind
     *  信号进入时间线，标签由组件层本地化（纯函数层不掺 i18n）。 */
    thinkingLabel: '思考中',
  },
  chip: {
    lines: '{count} 行',
    results: '{count} 结果',
    todos: '{count} 项',
  },
  /** Read 卡片（SDR-002）：按文件分组的交付状态三态 + 批次未完。
   * complete=读全；partial=还有更多（有续读方向，但那属于模型面，不展示）；
   * incomplete=未完整交付（尾部读被截，不给续读方向）；failed=批内失败文件
   * （段头不在 items[] 的文件）；batchIncomplete=批次未完（k = 参数文件数 −
   * items 数）。 */
  read: {
    complete: '读取完成',
    partial: '还有更多',
    incomplete: '未完整交付',
    failed: '读取失败',
    batchIncomplete: '批次未完（{count} 个文件未读）',
  },
  /** Edit 卡片（决策摘要 3）：多 hunk diff 的标记行映射 + 预演标注。
   * replaceAll=`all: true` hunk 的标签（无行级对比，整段全替换）；
   * dryRun=预演模式（模型先看效果再决定写不写，未写盘）。 */
  edit: {
    replaceAll: '全部替换',
    dryRun: '预演（未写盘）',
  },
  /** Write 卡片的操作种类徽标（决策摘要 4）：卡片明示这是「追加 / 覆盖」中的
   *  哪一种。append=参数 mode 为 append；overwrite=参数带 revision（非 "any"）
   *  或结果是版本冲突的文件不存在变体。盲写不带徽标：前端无法判定目标原是否
   *  存在，而中性的「写入」只是重复行标签（决策摘要 4「能判定时」）。 */
  write: {
    op: {
      append: '追加',
      overwrite: '覆盖',
    },
  },
  /** 版本冲突（决策摘要 5 / SDR-003）：`revision_mismatch:` 结果不按普通错误
   *  文本呈现，而是换成一句人话原因 + 期望 / 当前 revision 对照。
   *  reason=当前版本不符（文件在读取后被改过）；reasonMissing=写回时目标文件
   *  已不存在（无当前侧可比）；expected/current=对照行的两侧标签。
   *  不提供重试按钮：重试是模型行为，用户面只陈述事实。 */
  conflict: {
    title: '版本冲突',
    reason: '文件在你读取之后被修改过',
    reasonMissing: '目标文件已不存在',
    expected: '期望',
    current: '当前',
  },
  /** Bash 行的工作目录徽标：该 `cd` 指向的就是当前工作区，命令语义上等于
   *  直接在此目录执行，因此折叠成徽标而不隐藏——悬停可见完整路径。 */
  workspacePrefixHint: '当前工作区（命令开头省略了 cd 到此目录）',
  /** 非当前工作区的目录前缀：只保留末段路径，其余压缩为 …。 */
  otherDirPrefixHint: '切换到此目录后执行',
  /** Bash 行 worktree 徽标：cd 指向 `<工作区>/.worktrees/<name>`（本工作区的
   *  隔离检出），徽标显示检出名（通常是分支名）。 */
  worktreePrefixHint: '本工作区的 worktree（隔离检出）',
  /** Bash 行子目录徽标：cd 指向工作区内目录，徽标显示相对工作区根的路径。 */
  subdirPrefixHint: '当前工作区内的目录',
  group: {
    title: '{count} 个工具调用',
    running: '运行中',
    error: '有失败',
    done: '已完成',
  },
  ask: {
    dismissed: '已忽略',
    answer: '{count} 个回答',
    answers: '{count} 个回答',
    answered: '已回答',
    more: '（还有 {count} 个）',
  },
} as const;
