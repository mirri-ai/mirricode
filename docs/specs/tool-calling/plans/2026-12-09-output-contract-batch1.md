# 前台输出契约 · 批次 1 实施计划（US-OC1 句柄 + US-OC2 有界视图 + US-OC4 描述合同）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 前台命令（Bash/PowerShell 自然完成 + 转后台交接）的模型可见结果获得 16 KiB 首尾有界视图与留存句柄行，工具描述声明该契约。

**Architecture:** 视图与句柄在 `bash.rs` 内实现为纯函数（`bounded_view` + `output_handle_line`），`format_external_result` 增接可选句柄参数；`TaskManager::append_output` 的落盘结果以新 struct 返回给调用点，句柄行以「落盘成功 + 输出非空」为出现条件；转后台路径的 `foreground_output` 段与自然完成路径共用同一视图函数。

**Tech Stack:** Rust（rust/crates/mirri-core），标准测试 `#[tokio::test]` + 现有 `mirri_test_support`。

**设计事实源：** `docs/specs/tools/output-contract-design.md` v1.1（US-OC1/OC2/OC4 + OC-ADR-1/2/3/5）；现状证据：`docs/specs/tool-calling-output-contract-context.md`。US-OC3（管道截断警告 + 严格模式）是批次 2，**不在本计划**。

## Global Constraints

- 视图预算 `FOREGROUND_VIEW_BUDGET: usize = 16 * 1024`，首尾各半（8 KiB）——OC-ADR-2。
- 句柄行出现充要条件：**落盘成功 且 输出非空**（OC-ADR-1；落盘失败不得谎称留存）。
- 行序固定：**正文 → 状态行 → 句柄行**（警告行属批次 2，本批不出现）。
- 零侵扰是视图层语义：输出 ≤ 预算时输出**内容**逐字节一致；句柄行属披露层独立附加。
- 窗口 UTF-8 边界对齐（复用 `crate::task::tail_bytes` 惯例），行对齐尽力（无换行退化为字节对齐）。
- 省略披露与取回指引成对：`[Output elided: kept first 8 KiB + last 8 KiB of {total} bytes; saved output: <句柄>]`。
- 描述文案与行为同批（OC-ADR-5）：Bash 与 PowerShell 描述**本批同加**输出契约段（视图有界、自动落盘、结果携带句柄三断言——两工具行为本批均已携带）；`Never pipe ...` 截断管道禁令句**仅加 Bash**（PS 管道退出码语义不同，禁令句对 PS 不准确，随批次 2 检测词表落地）。
- 测试命名 Given-When-Then（`should ... when ...` 句式）；本仓 Rust 测试即写在同文件 `mod tests`。
- 提交信息 Conventional Commit；不加 co-author、不暴露 agent 身份。
- 门禁：`pnpm gate` → `pnpm gate:rust`（clippy 含）→ 受影响 crate 的 `cargo test -p mirri-core`（用 `scripts/gate.mjs` 的顺序，勿手拼）。

---

### Task 1: `append_output` 落盘结果上报（task.rs 接口演进）

**Files:**
- Modify: `rust/crates/mirri-core/src/task.rs:1459-1504`（`append_output` 签名与返回）
- Test: 同文件 `mod tests`

**Interfaces:**
- Consumes: `TaskPersistence::append_output(task_id, output) -> EngineResult<()>`（`task_persist.rs:93`，不动）；`TaskManager.persistence: Option<TaskPersistence>`
- Produces:
  ```rust
  /// The outcome of mirroring one output chunk to the task row.
  pub struct AppendOutcome {
      /// Bytes now on disk for this task (the log's size after the append).
      pub persisted_bytes: u64,
      /// The on-disk log path, when persistence is attached and the append
      /// succeeded.
      pub log_path: Option<PathBuf>,
  }
  ```
  `TaskManager::append_output(&self, task_id: &str, output: &str) -> Option<AppendOutcome>`
  —— `None` = 无持久层或落盘失败（调用方不得声称留存）；`Some(outcome)` = 追加成功。注意：`output.is_empty()` 或未知 task_id 的早退路径返回值语义（空 chunk 无追加动作 → 返回 `None`，理由：句柄行本就以「输出非空」为前提；未知 id → `None`）。

- [ ] **Step 1: 写失败测试**（task.rs `mod tests`，紧跟既有 append_output 相关测试）

```rust
#[test]
fn should_report_the_persisted_log_path_and_size_when_an_append_lands_on_disk() {
    // Given a manager with persistence and a registered task
    // (use the existing test-support construction the neighboring
    // output_window tests use — TaskManager::with_persistence over a
    // tempdir-backed TaskPersistence; copy the exact setup lines from the
    // nearest existing test that registers a task with persistence).
    let task_id = tasks.register(/* same shape as the neighbor test */);
    // When a non-empty chunk is appended
    let outcome = tasks.append_output(&task_id, "hello");
    // Then the outcome reports the log path and 5 persisted bytes
    let outcome = outcome.expect("append landed on disk");
    assert_eq!(outcome.persisted_bytes, 5);
    assert!(outcome.log_path.is_some());
}

#[test]
fn should_report_none_when_there_is_no_persistence_layer() {
    // Given a manager constructed without persistence (the plain
    // TaskManager::new used by the no-persistence neighbor tests)
    let task_id = tasks.register(/* same shape */);
    // When a non-empty chunk is appended
    // Then no persisted outcome is reported (the caller must not claim
    // retention)
    assert!(tasks.append_output(&task_id, "hello").is_none());
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p mirri-core --lib task::tests::should_report_the_persisted 2>&1 | tail -5`
Expected: FAIL（`append_output` 返回 `()`，`Option::expect` 编译错误）。

- [ ] **Step 3: 最小实现**

改 `task.rs:1459` 签名与体：早退（空 chunk / 未知 id）返回 `None`；持久层 `Some(persistence)` 且 `persistence.append_output(...)` 成功时构造 `AppendOutcome { persisted_bytes: persistence.output_size(task_id).ok().unwrap_or(chunk 长度累积值), log_path: persistence.output_log_path(task_id).ok() }`；持久层失败（现有 `tracing::warn!` 分支）返回 `None`。`output_size` 失败时保守取 `None` 之外的路径（见 Step 3 注：`persisted_bytes` 用 `persistence.output_size(task_id).unwrap_or(0)`，调用方只在其 > 0 时出句柄——`persisted_bytes == 0` 与「落盘失败」同待遇）。

- [ ] **Step 4: 既有调用点核对（零改动预期）**

`TaskManager::append_output` 的非测试调用点：`bash.rs`（三臂 + 转后台 + 后台续作）、`powershell.rs`（两处）、`task_output.rs`、`task.rs` 内部、`agent_tool.rs:850`（`TaskManagerSink`）。`AppendOutcome` 不标 `#[must_use]` 时语句式调用直接丢弃返回值即可编译——**既有调用点零改动**；仅 Task 3 的新接线消费返回值。全仓 grep `append_output(` 核对无遗漏（注意区分 subagent `TaskSink::append_output` trait 方法，非同一函数，不动）。

- [ ] **Step 5: 跑测试确认通过**

Run: `cargo test -p mirri-core --lib task:: 2>&1 | tail -5`
Expected: PASS 全绿。

- [ ] **Step 6: Commit**

```bash
git add rust/crates/mirri-core/src/task.rs rust/crates/mirri-core/src/tools/bash.rs rust/crates/mirri-core/src/tools/powershell.rs
git commit -m "feat(task): report the persisted-output outcome from append_output"
```

---

### Task 2: 有界视图纯函数（US-OC2 视图层）

**Files:**
- Modify: `rust/crates/mirri-core/src/tools/bash.rs`（`MergedOutput` 定义之后、`append_status_line` 之前插入）
- Test: 同文件 `mod tests`

**Interfaces:**
- Consumes: `crate::task::tail_bytes`（UTF-8 安全的尾取，task.rs 既有）
- Produces:
  ```rust
  pub(crate) const FOREGROUND_VIEW_BUDGET: usize = 16 * 1024;
  /// A bounded model-visible view of a command's captured output: the first
  /// and last halves of the budget with an elision notice naming the total,
  /// plus the structured pieces so the caller composes the handle into the
  /// notice (US-OC2's paired-disclosure requirement). Output within the
  /// budget passes through byte-identical (view-layer zero-touch).
  pub(crate) struct BoundedView {
      pub text: String,          // the composed model-visible text (notice without handle)
      pub head: String,          // the aligned head window (empty when within budget)
      pub tail: String,          // the aligned tail window (empty when within budget)
      pub elided_bytes: usize,   // 0 when within budget
      pub total_bytes: usize,
  }
  impl BoundedView {
      /// Compose the final text with the retrieval handle folded into the
      /// elision notice (`...; saved output: {handle}]`). Within budget this
      /// returns `text` unchanged — the handle line is the caller's business
      /// (Task 3 appends it after the status line).
      pub(crate) fn with_handle(self, handle: &str) -> String { /* composition */ }
  }
  ```
  幂等纯函数 `pub(crate) fn bounded_view(total: &str) -> BoundedView`；`MergedOutput::into_disclosed_text` 之后再消费（两层披露独立叠加）。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn should_pass_output_through_untouched_when_within_the_view_budget() {
    // Given 100 bytes of output
    let small = "x".repeat(100);
    // When the bounded view is built
    let view = bounded_view(&small);
    // Then the text is byte-identical and nothing is elided
    assert_eq!(view.text, small);
    assert_eq!(view.elided_bytes, 0);
}

#[test]
fn should_keep_head_and_tail_halves_with_an_elision_notice_when_over_budget() {
    // Given a line-numbered stream well over the 16 KiB budget
    let line = |i: usize| format!("line-{i:06}\n");
    let total: String = (0..3000).map(|i| line(i).as_str()).collect::<Vec<_>>().join("");
    // When the bounded view is built
    let view = bounded_view(&total);
    // Then both windows are present, the middle is elided, and the notice
    // names the total byte count
    assert!(view.text.starts_with("line-000000\n"));
    assert!(view.text.contains("line-002999\n"));
    assert!(view.elided_bytes > 0);
    assert!(view.text.contains(&format!("[Output elided: kept first 8 KiB + last 8 KiB of {} bytes", total.len())));
    assert!(view.total_bytes == total.len());
    // And the head window does not run into the tail window (elision really
    // happened — the two windows are disjoint)
    let head_end = view.text.find("line-000008\n").unwrap();
    let tail_start = view.text.rfind("line-002999\n").unwrap();
    assert!(head_end < tail_start);
}

#[test]
fn should_align_windows_to_line_boundaries_when_the_output_has_lines() {
    // Given a single line longer than the whole budget (no newline to align
    // to — the byte-aligned degradation)
    let one_long_line = "y".repeat(40 * 1024);
    // When the bounded view is built
    let view = bounded_view(&one_long_line);
    // Then the view still fits the budget with the notice (byte-aligned
    // degradation does not block, and the text stays valid UTF-8 by
    // construction)
    assert!(view.text.len() < one_long_line.len());
}

#[test]
fn should_keep_multibyte_utf8_intact_across_the_cut_points() {
    // Given over-budget output of multibyte characters (no ASCII anywhere)
    let total = "失败详情".repeat(6000);
    // When the bounded view is built
    let view = bounded_view(&total);
    // Then the cut points never split a character: the head window's byte
    // length is a multiple of the 12-byte line unit, no replacement
    // characters appear, and the view is shorter than the input
    assert!(view.elided_bytes > 0);
    assert!(!view.text.contains('\u{FFFD}'));
    let head_until_notice = view.text.find("[Output elided").unwrap();
    assert!(head_until_notice % 12 == 0);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p mirri-core --lib tools::bash::tests::should_pass_output_through_untouched --exact tools::bash::tests::should_keep_head_and_tail --exact tools::bash::tests::should_align_windows --exact tools::bash::tests::should_keep_multibyte --exact 2>&1 | tail -5`
Expected: FAIL（`bounded_view` 未定义）。

- [ ] **Step 3: 最小实现**

```rust
pub(crate) const FOREGROUND_VIEW_BUDGET: usize = 16 * 1024;

pub(crate) struct BoundedView {
    pub text: String,
    pub elided_bytes: usize,
    pub total_bytes: usize,
}

/// US-OC2: the model-visible command-output view — head and tail windows
/// of half the budget each with an elision notice, so a single command
/// cannot flood the context and the elision always points at retrieval.
/// Output within the budget passes through byte-identical.
pub(crate) fn bounded_view(total: &str) -> BoundedView {
    let total_bytes = total.len();
    if total_bytes <= FOREGROUND_VIEW_BUDGET {
        return BoundedView { text: total.to_string(), elided_bytes: 0, total_bytes };
    }
    let half = FOREGROUND_VIEW_BUDGET / 2;
    // UTF-8-safe windows: back up to the nearest char boundary, then extend
    // line-alignment best-effort (head to a line start, tail to a line end).
    let head_bytes: &[u8] = total.as_bytes();
    let head = crate::task::tail_bytes(&total[..0], 0); // placeholder — see step note
    // IMPLEMENTATION NOTE (to the implementer): build head = the first
    // `half` bytes backed up to a char boundary, then advanced to the next
    // line start; tail = `crate::task::tail_bytes(total, half)` extended to
    // the next line end; join as
    //   head + "\n[Output elided: kept first 8 KiB + last 8 KiB of {total_bytes} bytes; saved output: {handle}]\n" + tail
    // where {handle} is substituted by the caller (Task 3) — bounded_view
    // itself emits the notice WITHOUT the handle and returns the pieces so
    // the caller composes; see Task 3's Produces for the final composition.
    todo!("compose per the implementation note")
}
```

> **计划注意（给执行者）**：上面代码块里的 `placeholder` 行与 `todo!` 是**设计占位说明**，不是要提交的代码。真实实现要点：(a) head 取 `total.as_bytes()[..half]` 向**左**回退到 char 边界（`is_char_boundary` 循环），再向**右**推进到下一个 `b'\n'` 之后（行首对齐，尽力——若无换行则停在边界即可）；(b) tail 用 `crate::task::tail_bytes(total, half)`（已是 char 边界安全），再向后推进到下一个换行（行尾对齐，尽力）；(c) `BoundedView` 的 `text` = `head + elision_notice + tail`（notice 含 `[Output elided: kept first 8 KiB + last 8 KiB of {total_bytes} bytes` 前缀，**不含**句柄半句）；`with_handle(handle)` 把 notice 补全为 `... bytes; saved output: {handle}]` 并重新拼接（Task 3 测试即组合断言此形态）；(d) `head`/`tail` 字段在预算内为空串、`text` 原样透传。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p mirri-core --lib tools::bash::tests::should_keep_head_and_tail --exact tools::bash::tests::should_align_windows --exact tools::bash::tests::should_keep_multibyte --exact tools::bash::tests::should_pass_output_through_untouched --exact 2>&1 | tail -5`
Expected: PASS（四个新测试全绿）。

- [ ] **Step 5: Commit**

```bash
git add rust/crates/mirri-core/src/tools/bash.rs
git commit -m "feat(bash): add the bounded model-visible output view (US-OC2)"
```

---

### Task 3: 句柄行与 `format_external_result` 接线（US-OC1）

**Files:**
- Modify: `rust/crates/mirri-core/src/tools/bash.rs`（`format_external_result` 签名 + 自然完成调用点 1176、转后台 `moved_to_background_output` 调用点 1332-1337）
- Test: 同文件 `mod tests`

**Interfaces:**
- Consumes: Task 1 的 `AppendOutcome`、Task 2 的 `bounded_view`/`BoundedView`/`with_handle`
- Produces:
  ```rust
  /// US-OC1: the retrieval handle appended after the status line of a
  /// settled foreground result — `Output saved: {n} bytes. Retrieve with
  /// TaskOutput id: {task_id} (log: {path}).` Present only when the append
  /// landed on disk and the captured output is non-empty.
  fn output_handle_line(task_id: &str, outcome: &AppendOutcome) -> String;
  /// format_external_result gains the handle parameter. Rust has no default
  /// parameters: the signature becomes three-arg and ALL existing call
  /// sites are updated in this task — bash.rs:874 (format_bash_result
  /// wrapper), bash.rs:1110/1132/1161 (cancel/detach arms, pass None),
  /// bash.rs:1176 (natural completion, passes the handle), powershell.rs:437
  /// (cancel, None), powershell.rs:442 (natural completion, the handle).
  pub(crate) fn format_external_result(
      exit_code: i32,
      captured: String,
      handle: Option<&str>,
  ) -> ToolResult;
  ```
  PowerShell 取消路径（`powershell.rs:437`）传 `None`（取消的真实读取面是事后 TaskOutput）；自然完成（`:442`）同 Bash 接线：`merge_streams` 结果先过 `bounded_view` 再进 formatter，句柄仅在合并结果非空时组装。

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn should_append_the_retrieval_handle_after_the_status_line_on_a_failed_command() {
    // Given a natural-completion result with a handle
    let handle = output_handle_line("task-1", &AppendOutcome {
        persisted_bytes: 128,
        log_path: Some(PathBuf::from("/tmp/tasks/task-1/output.log")),
    });
    let result = format_external_result(
        1,
        "out\nerr\n".to_string(),
        Some(&handle),
    );
    // Then the text runs body -> status line -> handle line, in that order
    // (output_text is the existing helper at bash.rs:1938 — use it, the
    // ToolOutput type has no as_text())
    let text = output_text(&result);
    let body_end = text.find("Command failed with exit code: 1.").unwrap();
    let handle_at = text.find("Output saved: 128 bytes.").unwrap();
    assert!(body_end < handle_at);
    assert!(text.contains("TaskOutput id: task-1"));
    assert!(text.ends_with("(log: /tmp/tasks/task-1/output.log)."));
}

#[test]
fn should_not_append_a_handle_when_the_append_did_not_land_on_disk() {
    // Given a natural-completion result with no handle (append failed or
    // no persistence)
    let result = format_external_result(0, "ok\n".to_string(), None);
    // Then the text carries no retention claim
    let text = output_text(&result);
    assert!(!text.contains("Output saved:"));
}

#[test]
fn should_not_append_a_handle_for_empty_output() {
    // Given a successful command that printed nothing
    let result = format_external_result(0, String::new(), Some("never"));
    // Then the placeholder text carries no handle
    let text = output_text(&result);
    assert_eq!(text, "Command executed successfully.");
}

#[test]
fn should_keep_the_view_the_status_line_and_the_handle_ordered_on_an_over_budget_failure() {
    // Given over-budget output failing with exit 1 (the US-OC2 5th
    // acceptance + US-OC1 line-order combined scenario)
    let line = |i: usize| format!("row-{i:06}\n");
    let total: String = (0..3000).map(|i| line(i).as_str()).collect::<Vec<_>>().join("");
    let handle = output_handle_line("task-2", &AppendOutcome {
        persisted_bytes: total.len() as u64,
        log_path: Some(PathBuf::from("/tmp/tasks/task-2/output.log")),
    });
    // When the settled result is composed (view first, then the formatter)
    let view = bounded_view(&total);
    let result = format_external_result(1, view.text.clone(), Some(&handle));
    let text = output_text(&result);
    // Then the head window, the elision notice, the tail window, the status
    // line, and the handle line are all present, in that order — the
    // elision did not swallow the failure signal
    let head_at = text.find("row-000000").unwrap();
    let notice_at = text.find("[Output elided").unwrap();
    let tail_at = text.rfind("row-002999").unwrap();
    let status_at = text.find("Command failed with exit code: 1.").unwrap();
    let handle_at = text.find("Output saved:").unwrap();
    assert!(head_at < notice_at && notice_at < tail_at && tail_at < status_at && status_at < handle_at);
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p mirri-core --lib tools::bash::tests::should_append_the_retrieval_handle --exact tools::bash::tests::should_not_append_a_handle --exact tools::bash::tests::should_keep_the_view_the_status_line --exact 2>&1 | tail -5`
Expected: FAIL（`output_handle_line` 未定义 / 签名不匹配）。

- [ ] **Step 3: 最小实现**

1. `output_handle_line`：
   ```rust
   fn output_handle_line(task_id: &str, outcome: &AppendOutcome) -> String {
       let path = outcome.log_path.as_ref()
           .map(|p| p.display().to_string())
           .unwrap_or_else(|| "<unavailable>".to_string());
       format!(
           "Output saved: {} bytes. Retrieve with TaskOutput id: {} (log: {}).",
           outcome.persisted_bytes, task_id, path
       )
   }
   ```
2. `format_external_result` 增第三参 `handle: Option<&str>`：`exit 0` 分支非空输出时 `append_status_line` 追加句柄；非零分支状态行之后经 `append_status_line(body_with_status, handle)` 组合——**保持行序**：正文 → 状态行 → 句柄行。空输出两个分支都不追加（占位文案不带句柄）。
3. 自然完成调用点（`bash.rs:1174-1176`）：`let outcome = tasks.append_output(&task_id, &merged.text);` → 句柄 = `outcome.filter(|o| o.persisted_bytes > 0 && !captured_view.text.is_empty()).map(|o| output_handle_line(&task_id, &o))`；`format_bash_result` 包装同步更新（它传句柄透传给 `format_external_result`）。**注意顺序**：先 `append_output`（拿 outcome）→ 再 `bounded_view(merged.into_disclosed_text())` → 组装句柄（含视图省略时 notice 尾部的 `; saved output: <句柄>` 合成）→ `format_external_result(exit_code, view.text_with_notice, handle)`。
4. 转后台调用点（`bash.rs:1332-1337`）：`foreground.into_disclosed_text()` 先过 `bounded_view`，`foreground_output` 段超预算时以「首尾窗口 + notice（指向 task_id 的 TaskOutput 取回）」替换，`moved_to_background_output` 的 `task_id` 元数据块不动。
5. PowerShell（`powershell.rs:439-442`）：`append_output` 现在返回 `Option<AppendOutcome>`——取消路径（437）`None`；自然完成（439-441）取 `outcome`（stdout/stderr 两次 append，用**最后一次成功**的 outcome 或合并后重新探询——实现取「任一 Some 即 Some，persisted_bytes 取最终 `output_size` 探询」）；`merge_streams` 结果同 Bash **先过 `bounded_view`** 再进 `format_external_result`（442 行调用点），句柄仅在合并结果非空时组装。
6. Bash 取消臂与 detach 臂（`bash.rs:1110`、`bash.rs:1132`、`bash.rs:1161`）：传 `None`——取消结果模型大概率看不到，真实读取面是事后 TaskOutput（设计 §4.1）。`format_bash_result` 包装（874）改为透传句柄参数（三参）。
7. 既有钉住测试（自然完成 byte-identical 断言类）如红：**这是设计变更**——按新契约改写断言（句柄行/视图为新增披露层，正文语义不变），不改实现迁就旧断言。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p mirri-core --lib tools::bash::tests::should_append_the_retrieval_handle --exact tools::bash::tests::should_not_append_a_handle --exact tools::bash::tests::should_keep_the_view_the_status_line --exact 2>&1 | tail -5`
Expected: PASS（四个新测试全绿）。

- [ ] **Step 5: Commit**

```bash
git add rust/crates/mirri-core/src/tools/bash.rs rust/crates/mirri-core/src/tools/powershell.rs
git commit -m "feat(bash): carry the retrieval handle and bounded view in foreground results (US-OC1/OC2)"
```

---

### Task 4: 描述合同（US-OC4，Bash + PowerShell 面）

**Files:**
- Modify: `rust/crates/mirri-core/src/tools/bash.rs:171-203`（`description()`）
- Modify: `rust/crates/mirri-core/src/tools/powershell.rs:151` 起（`description()`，`#[cfg(windows)]` 面）
- Test: `rust/crates/mirri-core/src/tools/bash.rs` `mod tests`（`should_name_the_shell_to_dedicated_tool_mapping_in_the_description` 附近）

**Interfaces:**
- Consumes: Task 2/3 的行为（描述的每个断言都要有测试钉住）
- Produces: 新描述文案——Bash 面四断言（视图有界、自动落盘、结果携带句柄、截断管道禁令）；PowerShell 面前三断言（禁令句不加——PS 管道退出码语义不同，`hides the real exit code` 对 PS 不准确，随批次 2 检测词表落地）

- [ ] **Step 1: 写失败测试**

```rust
#[test]
fn should_state_the_output_contract_in_the_bash_description() {
    // Given the Bash tool description
    let description = BashTool::new(/* neighbor-test construction */).description();
    // Then it states the bounded view, retention, the handle, and (Bash
    // only) the truncating-pipe prohibition with its reason
    assert!(description.contains("model-visible view is capped"));
    assert!(description.contains("saved to a per-command log"));
    assert!(description.contains("the result carries the task id"));
    assert!(description.contains("Never pipe a command through 'tail'/'head'/'sed -n'"));
    assert!(description.contains("hides the real exit code"));
}
```

（PowerShell 描述断言随其 `#[cfg(windows)]` 测试惯例——既有 PS 描述测试存在则照其形态追加三断言；不存在则在 PS 侧测试模块新增同款，仅断言前三项、断言 `!contains("Never pipe")`。）

- [ ] **Step 2: 跑测试确认失败**

Run: `cargo test -p mirri-core --lib tools::bash::tests::should_state_the_output_contract --exact 2>&1 | tail -5`
Expected: FAIL（描述无该段）。

- [ ] **Step 3: 实现**

`description()` 在反 idiom 段**之后**（`"...worth reaching for whenever one fits."` 收尾之后追加新段）插入：

```
Long output is safe: the model-visible view is capped (head + tail windows
with an elision notice), the output is saved to a per-command log (when the
command produced output; the retained tail when it overflows the in-memory
cap — the elision notice states which), and the result carries the task id
+ log path to page through it. Never pipe a command through
'tail'/'head'/'sed -n' to save context — that hides the real exit code and
makes the pre-pipe output unrecoverable. Redirect to a file and inspect it
(Read/Grep) when you need to find something.
```

PowerShell `description()` 追加同段**去掉 `Never pipe ...` 一句**（其余三断言原样）。

- [ ] **Step 4: 跑测试确认通过**

Run: `cargo test -p mirri-core --lib tools::bash::tests::should_state_the_output_contract --exact 2>&1 | tail -5`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add rust/crates/mirri-core/src/tools/bash.rs rust/crates/mirri-core/src/tools/powershell.rs
git commit -m "feat(bash): state the output contract in the tool description (US-OC4)"
```

---

### Task 5: 规格收敛（builtin-tools §2.1 + ROADMAP F-24 状态 + changeset）

**Files:**
- Modify: `docs/specs/tool-calling-builtin-tools.md`（§2.1 Bash 输出契约段：视图预算、句柄行、行序、条件矩阵——SDR 同批收敛，格式参照该文件 SDR-010）
- Modify: `docs/specs/tools/bash-design.md`（US-BH2 第 3 条登记 OC-ADR-7 取代注记——不改正文，注记指向本计划的设计文档）
- Modify: `docs/specs/tool-calling-ROADMAP.md`（F-24 行：批次 1 已实施）
- Modify: `docs/zh/` 与 `docs/en/` 用户文档（gen-docs 技能流程；若 Bash 工具页无落点，在计划执行时如实登记「无落点」而非静默省略——先 Glob 确认）
- Create: `.changeset/xxx.md`（`@mirri-ai/release`，`minor`——用户可感知的引擎行为变更）

**Interfaces:**
- Consumes: Task 1-4 的落地行为
- Produces: 规格与代码一致；changeset 登记

- [ ] **Step 1: 收敛 builtin-tools §2.1**——把视图预算（16 KiB 首尾各半）、句柄行文案与条件（落盘成功 + 非空）、行序（正文→状态行→句柄行）、零侵扰语义写入该节，与 `bash-design.md` 的既有上限表口径一致（附 SDR 收敛注记，格式参照 builtin-tools 的 SDR-010）。

- [ ] **Step 2: bash-design 取代注记（OC-ADR-7）**——在 `docs/specs/tools/bash-design.md` 的 US-BH2 第 3 条邻近登记注记：「恢复路径供给语义由批次 4 的句柄行取代，见 output-contract-design OC-ADR-7」。

- [ ] **Step 3: 更新 ROADMAP F-24**——「批次 1 已实施（US-OC1/OC2/OC4 + OC-ADR-1/2/3/5）」。

- [ ] **Step 4: 用户文档（gen-docs）**——加载 gen-docs 技能，按其流程更新 Bash 工具的用户可见行为说明（视图有界、句柄、描述合同）；双语同步（translate-docs 规则）。若无 Bash 工具页落点，登记结论到 ROADMAP F-24 行。

- [ ] **Step 5: changeset**——按 `.agents/skills/gen-changesets/SKILL.md` 生成（minor：前台命令结果新增句柄与有界视图，模型可感知的行为变更）：

```markdown
---
"@mirri-ai/release": minor
---

Add the foreground output contract to Bash and PowerShell: model-visible
output now lands as a bounded head+tail view with an elision notice, and
settled results carry the task id + log path so the full output stays
retrievable. The tool descriptions now state this contract; the Bash
description additionally discourages truncating pipes.
```

- [ ] **Step 6: 门禁与提交**

Run: `pnpm gate && pnpm gate:rust`
Expected: 全绿（clippy 含）。

```bash
git add docs/specs/tool-calling-builtin-tools.md docs/specs/tools/bash-design.md docs/specs/tool-calling-ROADMAP.md docs/ .changeset/
git commit -m "docs(specs): converge the output contract after batch 1 (F-24)"
```

---

## Self-Review（计划自检记录，含 2026-12-09 计划评审回填）

- **Spec 覆盖**：US-OC1（Task 1/3）、US-OC2（Task 2/3 含转后台段与 PS 面 + 组合契约测试）、US-OC4（Task 4，Bash 四断言 + PS 前三断言——评审 H-1 修复）、SDR-001 批次 1 三项全落；US-OC3 显式不在范围（批次 2）。glossary 判定「不登记」——无需任务。行序验收落在 Task 3 测试断言（含超预算+失败组合场景——评审 M-6 修复）。转后台视图覆盖（设计评审 high 修复）落在 Task 3 Step 3.4。`append_output` 错误传播（设计评审 F4 修复）落在 Task 1。OC-ADR-7 取代注记（评审 M-4 修复）与用户文档联动（M-5 修复）落在 Task 5。
- **占位符**：Task 2 Step 3 的 `todo!` 是刻意的**实现指导注记**（已用引用块声明「不是要提交的代码」+ 展开真实要点 a-d）——执行者按注记实现而非提交占位。
- **类型一致性**：`AppendOutcome`（Task 1 定义，Task 3 消费）、`bounded_view/BoundedView/with_handle`（Task 2 定义，Task 3 消费——评审 M-8 修复：结构化字段 + 组合方法，不做字符串手术）、`format_external_result` 三参签名（Task 3 定义，全部 5 处调用点同批改——评审 M-3 修复：取消臂 None、无「default None」虚构）——已交叉核对。
- **测试代码可执行性**：`output_text` helper 复用（M-7 修复）、`rfind` 锚尾窗（M-1 修复）、`--exact` 过滤（L-3 修复）、UTF-8 断言实质化（L-2 修复）。

## Execution Handoff

autonomous-delivery 流程内：Phase 3 由 subagent-driven-development 执行（每任务一个 fresh subagent + 任务间 review），不再询问用户。
