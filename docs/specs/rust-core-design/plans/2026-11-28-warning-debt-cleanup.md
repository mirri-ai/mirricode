# 告警债务收敛计划（2026-11-28）

目标：把 rust workspace 的四层「告警面」从「默认不拦」变成「机器可拦、可度量、只减不增」，并清掉其中三层的存量。判据不是把日志刷干净，而是让每一层都有一个**根因级**的处理，而不是 `allow` / `skip` 记账了事。

基线快照：2026-11-28，rustc 1.100.0，cargo-deny 0.22.0，rust workspace 3.5.0。

## 1. 基线（实测）

| 面 | 存量 | 现状 | 门禁是否拦 |
|---|---|---|---|
| rustc + clippy | 0 | `--all-targets --all-features` 全 workspace 重跑，0 warning | 拦（`-D warnings`） |
| rustdoc | 约 290（mirri-core 176 / mirri-embedded 47 / mirri-server 21，其余 16 个 crate 合计 46） | 从未进过门禁，只有手工 `cargo doc` 才可见 | 不拦 |
| cargo-deny duplicate | 28 个 crate（deny 默认图报 20，差额来自 dev/build 边） | `multiple-versions = "warn"` | 不拦 |
| cargo-deny wildcard | 91 条，分布在 14 个 crate | `wildcards = "warn"` | 不拦 |
| rustfmt | 134 个文件 / 809 处 diff | 无 fmt 阶段、无 rustfmt.toml | 不拦 |
| `#[allow(...)]` | 156 处（`await_holding_lock` 44、`too_many_arguments` 50、`dead_code` 40） | 逐点压制 | — |

复现命令：

```bash
cd rust
cargo clippy --workspace --all-targets --all-features
RUSTDOCFLAGS="-W rustdoc::all" cargo doc --workspace --no-deps --all-features
cargo deny check
cargo fmt --all --check
```

## 2. 根因分层

### 2.1 wildcard：manifest 形状与事实不符

内部 crate 之间全部使用纯 `path` 依赖（不写 `version`），而 cargo-deny 把「没有版本约束」判为 wildcard。对照实验结论：给 path 依赖补 `version` 可消除告警；给目标 crate 加 `publish = false` 不能消除。

因此根因不是「漏写版本号」，而是这批 crate 从不发布，却按可发布 crate 的形状书写。20 个 crate 中只有 `mirri-test-support` 声明了 `publish = false`。

### 2.2 duplicate：三类，只有一类可治

| 簇 | 旧代来源 | 性质 | 处置 |
|---|---|---|---|
| sha2 / digest / crypto-common / block-buffer / cpufeatures | workspace 直接写 `sha2 = "0.10"`，而 rust-embed-utils、lzma-rust2 已在 0.11 | 自身落后一代 | 升 0.11 |
| toml / toml_edit / toml_datetime / winnow | mirri-core、mirri-server 各自写 `toml = "0.8"`，proc-macro-crate 已用 toml_edit 0.25 | 自身落后 + 声明分散 | 升 0.9 并收进 workspace（执行时改升 1.2，见 §6 决策记录） |
| base64 0.22 / 0.23 | 三个 crate 各自写 `0.22`，0.23 已由 reqwest / hyper-util 引入 | 自身落后 | 升 0.23（axum 侧等上游） |
| nix 0.28 / 0.29 / 0.31 | mirri-os 直接写 0.29；0.28 来自 portable-pty；0.31 来自 zip | 自身落后 | 升 0.31 |
| getrandom 0.2 / 0.3 / 0.4 | mirri-mcp 写 0.2、mirri-server 写 0.3（兄弟 crate 自身不一致）；0.4 来自 uuid / tempfile / zip | 自身落后 | 统一 0.3 |
| thiserror 1 / thiserror-impl 1 / bitflags 1 / cfg_aliases 0.1 / nix 0.28 | 全部由 `portable-pty 0.9` 单条链带入 | 单一依赖拖 5 个旧代 | ✅ 已收敛（2026-11-28）：PtyProvider 落地、portable-pty 整链摘除 |
| windows-sys 0.52 / 0.61、core-foundation 0.9 / 0.10、hashbrown 0.16 / 0.17、miniz_oxide 0.8 / 0.9、shlex 1 / 2、syn 2 / 3、rand 0.9 / 0.10、bit-set、quick-error | ring / system-configuration / libflate / png / bindgen / cc / 生态换代进行中 | 上游滞后 | 无法消除，只能台账 + 单调收敛 |

结构性观察：base64 / toml / getrandom 三条之所以漂移，是因为它们**不在 `[workspace.dependencies]`**，被各 crate 各写一遍。

### 2.3 rustdoc：三类机械问题

- unresolved link（124 条）：doc 中 `[`Foo`]` 指向不在该模块作用域、或私有的项。
- redundant explicit link（34 条）：`[`Foo`](Foo)` 冗余。
- 同名歧义（4 处）：`loop_engine::run_turn` 同时是函数与模块、`mirri-acp::run`、`mirri-core::todo`。

三类均可用 doc 注释层面的改动解决，不需要改动任何公共 API；rustdoc 自身给出的修法是加括号（`run_turn()`）。

### 2.4 覆盖面缺口（下一次还会长告警的结构原因）

- gate 与 CI 的 clippy 都不带 `--all-features`，非默认特性下的代码从不 lint。
- rustdoc 完全不在门禁内；`multiple-versions` 被有意降为 warn，新增重复不会红。
- 无 `[workspace.lints]`、无 `clippy.toml`，全部使用 rustc 默认档。
- Windows 侧：`rust-native-build.yml` 只打包不 lint；本地未安装 `cargo xwin`。
- 本地/CI 不一致：CI 给 cargo-deny 传 `--all-features`，而 `deny.toml` 已有 `[graph] all-features = true`，且本机 cargo-deny 0.22 拒绝该参数——本地无法复现 CI 的那条命令。

## 3. 批次

### B0 门禁骨架（不改代码行为）

- 新增 `[workspace.lints]` 三张表（rust / clippy / rustdoc），所有 crate 接 `[lints] workspace = true`；rustdoc 表先进 warn，B3 清零后升 deny。
- `scripts/gate.mjs` 新增 `rust-doc`、`rust-deny`、`rust-dep-versions` 三个阶段（排在 clippy 之后、测试之前）。
- clippy 统一补 `--all-features`（gate 与 CI 同步）。
- CI 的 cargo-deny 参数与 `deny.toml` 对齐，去掉与 `[graph] all-features` 重复且本地不可复现的 `--all-features`。

验收：`pnpm gate:rust` 绿；`node scripts/gate.mjs --list` 可见新阶段；`cargo clippy --workspace --all-targets --all-features -- -D warnings` exit 0。

### B1 wildcard 91 → 0（不靠 allow）

- 19 个内部 crate 补 `publish = false`（`mirri-test-support` 已有）。
- 新增 `rust/scripts/check-dep-versions.mjs`：外部依赖必须写具体版本约束、禁止裸 `*`；内部 path 依赖的目标 crate 必须 `publish = false`。
- `deny.toml` 的 `wildcards` 改为 `allow`，注释指向该守卫——把「内部不发布所以不需要版本号」这条设计意图机器化，同时外部依赖的洞由脚本关。

验收：`cargo deny check` wildcard 计数 0；给外部依赖写 `*` 时脚本 exit 1。

### B2 duplicate 收敛

- 第一批（自身 pin）：`sha2` 0.10→0.11、`toml` 0.8→0.9、`base64` 0.22→0.23、mirri-os `nix` 0.29→0.31、`getrandom` 统一 0.3，并把 base64 / toml / getrandom 收进 `[workspace.dependencies]`。
- 第二批（棘轮）：`multiple-versions` 由 warn 升 deny，配 skip 台账（沿用 `advisories.ignore` 的 `reason` + review 日期约定），gate 断言台账条目数只减不增。
- ~~portable-pty 单独记账~~ → ✅ **已替换**（2026-11-28，B2 收尾批）：`mirri-os::pty` 改为原生后端（Unix：`libc::openpty` + std `Command` + pre-exec 会话设置；Windows：ConPTY `CreatePseudoConsole` + `CreateProcessW`，均自 portable-pty 0.9.0（MIT）同构移植、行为对齐点记录在模块头），`portable-pty` 依赖整链摘除——台账 49 → 39（bitflags / nix / cfg_aliases / thiserror / thiserror-impl 五簇十条全消）。退出码语义对齐（signal 死亡 → code 1）、`EIO` 即 EOF、kill 幂等、控制终端建立均保留；Unix 侧由 mirri-os all_group + mirri-core terminal_misc_group（88 例真实 PTY）背书，Windows 侧 `cargo check/clippy --target x86_64-pc-windows-msvc` 编译/lint 验证、无真机运行覆盖（portable-pty 时代同样没有）。

验收：`cargo deny check` exit 0 且重复条目数等于台账条目数；新增任一重复则门禁红。

### B3 rustdoc 290 → 0 并上闸

- 先清 redundant explicit link（机械），再逐 crate 修 unresolved link 路径，最后处理 4 处同名歧义（`run_turn()` / `run()` / `todo!` 括号写法，不改 API）。
- `rustdoc::broken_intra_doc_links` 先 warn 清零，再升 deny。

验收：`RUSTDOCFLAGS=-D warnings cargo doc --workspace --no-deps --all-features` exit 0。

### B4 抑制债务（收益最慢，按批推进）

- `await_holding_lock` 44 处：按 B4 裁决（parking_lot `send_guard` 允许 guard 跨 await）收敛为 crate 级一处 allow + 注释指向裁决。
- `dead_code` 40 处：逐条「接线或删除」，优先 `mirri-os/src/search.rs`（7 条）。
- `too_many_arguments` 50 处：先做测试侧，评估以参数对象收口。

## 4. 明确不做

- 给 91 条内部依赖逐条补 `version`：纯视觉收益，每次发版要动 91 行，且需要扩 `sync-version.mjs`。
- 全局 `multiple-versions = "allow"`：会把新增重复一起放进来。
- rustfmt 一次性 `cargo fmt`：134 文件 809 处，与告警无关但确实是「格式无门禁」。建议独立批次、单独 commit、低峰期做，之后 `cargo fmt --check` 上闸。

## 6. 执行状态（滚动更新）

分支 `chore/rust-warning-debt`，2026-11-28。

| 批次 | 状态 | 结果 |
|---|---|---|
| B0 | 完成 | `[workspace.lints]` 三表落地（`unsafe_op_in_unsafe_fn` / `dbg_macro` / `todo` deny；rustdoc 五类 deny）；20 个 crate 全部 `[lints] workspace = true`；gate 新增 `rust-deny`、`rust-doc`、`rust-dep-versions`；clippy 补 `--all-features`；CI 同步并去掉与 `[graph] all-features` 重复的 deny 参数 |
| B1 | 完成 | 19 个内部 crate 补 `publish = false`；`cargo deny` wildcard 91 → **0**；新增 `rust/scripts/check-dep-versions.mjs`（4 条 node:test 用例）+ gate stage + CI job |
| B3 | 完成 | rustdoc 288 → **0**（124 未解析 / 119 私有项 / 34 冗余目标 / 7 HTML 与反引号 / 4 同名歧义）；rustdoc 五类 lint 升 deny；gate 新增 `rust-doc`，CI 在 rust-test job 末增 doc 步骤 |
| B2 | 完成 | 第一批：sha2 0.10→0.11、toml 0.8→**1.2**（决策见下）、base64 0.22→0.23、mirri-os nix 0.29→0.31、getrandom 统一 0.3，base64 / toml / getrandom 收进 `[workspace.dependencies]`；deny 默认图重复 20 → **19**，lock 级 28 → **24**（sha2 链整簇、toml 簇整簇清零；getrandom 3 代→3 代中 0.2 仅剩 ring 的图外边、nix 3 代→2 代）。第二批：`multiple-versions` warn→deny + 49 条 (name, cohort) `skip` 台账（reason + review 日期）；新增 `rust/scripts/check-dup-ledger.mjs`（lock 级 1:1 覆盖 + 只减不增棘轮 + review 日期约定，7 条 node:test）+ gate stage `rust-dup-ledger` + CI 步骤；全量 `cargo test --workspace` 全绿 |
| B4 | 完成（三批全落地） | `await_holding_lock` 44 → **8**：42 处测试侧收敛为「测试 crate/模块一处 allow + 环境锁串行化裁决注释」，host.rs 生产侧 2 处收为模块级一处指向 SDR-B4-01；mirri-cli watcher.rs 保留 1 处精确误报注记。`dead_code` 40 → **6**（实测余量全为带裁决保留）：15 处删除（含 4 处过期 allow、fork_pipeline 等 3 处实为活代码的过期抑制、`TurnFlowHooks`/`ActiveCompaction` 的无主 cancel 字段、search.rs 7 处之外的散点）、2 处 `_` 前缀命名约定取代 allow、6 处逐条裁决为「带注记保留」（MessageStart 流完整性、AgentMetaParams wire 契约、has_exited 指向 determinization 计划 Task 6、compaction 常量待 max_output_size 接线、recorded-request Debug 字段）。`too_many_arguments` 50 → **2**（+1 处 doc 提及）：41 处参数对象化（含 `run_turn` / `run_one_turn` / `TurnFlowHooks::new` 等 34 个 fn、约 250 个调用点），2 处过期 allow 删除，2 处按裁决保留带注记（`mock_route` 单调用点同名实参直传、`schedule_session_cron_pass` 双调用点 + cfg(test) 条件参）；`fn_params_excessive_bools` 清零 |

B3 的判据说明：跨 crate 但目标不是本 crate 依赖的项（例如 `mirri-proto` 的文档提到 `mirri-core` 的类型）在依赖方向上不可能解析，这类统一写成代码片断；同 crate 私有项同理。存量里约 40 处属于该形态。

B4 的判据说明（口径细化）：`await_holding_lock` 的 44 处实测是**两种裁决**——host.rs 生产侧 2 处是 SDR-B4-01 的 send_guard 形态，测试侧 42 处是环境锁（std Mutex）跨 await 的串行化形态。原口径「crate 级一处 allow」一刀切会把 mirri-core 全部生产代码的该 lint 关掉，真实的 std guard 跨 await 将不可见；因此按裁决边界收口：测试 crate/模块各一处、host.rs 模块级一处，其余位置 lint 保持在位。

B4 对 `too_many_arguments` 生产侧的评估与执行结果：参数对象只在两种形态回本——(a) 多调用点 + 稀疏旋钮（`start_with_parts` 的 9 调用点形态）；(b) 同类型参数并列易串位。生产侧多数是引擎管道的上下文传递，收口为 `XxxInputs`/`XxxParts` 参数对象（调用点写具名字段）。执行中沉淀的机械规则：借用字段统一 `'a`（`&mut MutexGuard<'_, T>` 这类反模式字段拆 `'b`）、`mut` 参数在解构中保留、cfg 门控函数的结构体同带 cfg、跨 crate 调用点用外部路径或全限定名。不回本的两个形态按裁决保留带注记：单调用点同名实参直传（`mock_route`）、cfg(test) 条件参（`schedule_session_cron_pass`）。

B4 执行中发现的开放项（与本批无关，已用对照实验归因）：`bh8_silence_warning_tests::should_not_warn_when_silence_warn_secs_is_zero` 的对照臂在**全量 `cargo test --workspace` 上下文下确定性失败**（工作区上下文单跑/隔离跑/模块跑均绿），且在本批改动之前的 a9c25101 基线上以相同形态失败——属存量的上下文敏感测试（1s 墙钟窗口 + 忙碌瞬时 `try_lock` 停靠判定），非本批回归。根因（负载下的投递竞态或窗口假设）待独立排查。

B2 的决策记录（偏离原计划处）：原写 toml 0.8→0.9，实测 toml 0.9 自带 winnow 0.7 + toml_datetime 0.7，与 toml_edit 0.25 链（proc-macro-crate / borsh-derive）的 winnow 1.x / toml_datetime 1.x 并存——升 0.9 后 winnow 重复不降反显。改升 toml 1.2（与 0.9 同一 API 面：全 workspace 零代码改动编译、全量测试全绿）后 toml 簇（toml_edit / toml_datetime / serde_spanned / winnow）全部收敛为单一版本。台账按 **Cargo.lock** 键控，比 deny 默认图更严：dev/build 边上的 rand 0.10、bit-set、bit-vec、quick-error、windows-sys、getrandom 0.2 共 5+ 个名字在图外，cargo-deny 对这些行报 `unnecessary-skip` / `unmatched` warning（warning 级、不拦截，属预期）。skip 语义实测：条目按**版本节点**豁免，≥2 个未豁免版本才报 duplicate——因此「已入账名字新增 major」在 cargo-deny 侧不可见，由 check-dup-ledger 的 1:1 覆盖规则拦截。

## 7. 风险与依赖

- B2 的 sha2 0.11 / toml 0.9 有 API 面变化（`Digest` 用法、`toml::Value` 解析路径），必须按包跑测试，不能只看编译过。（执行实测：两者的调用面均零改动通过编译与全量测试；toml 最终取 1.2，见 §6 决策记录。）
- B1 的守卫脚本必须比 cargo-deny 的 wildcard 判定更严格，否则等于把 91 条换成 0 条检查。
- B3 全为注释改动，风险最低，可最先合并。
