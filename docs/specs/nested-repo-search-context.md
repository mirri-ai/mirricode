# 嵌套仓库搜索（nested-repo-search）现状盘点

> 类型：Reference（现状盘点）· 快照日期：2026-12-21 ·
> 本文档只记录代码事实与调研输出，不含目标、不含决策；目标见 [nested-repo-search-requirements.md](nested-repo-search-requirements.md)，机制见 [nested-repo-search-architecture.md](nested-repo-search-architecture.md)。
> 触发事件：真实会话（下称「触发会话」，标识已脱敏）中聚合工作区的两次文件搜索在文件存在的前提下返回 "No matches found"，agent 盲退 shell 恢复——见 §1.3。

## 1. 现状盘点（代码事实）

### 1.1 触发用户场景（聚合工作区布局）

用户以「聚合 all-in-one 产品管理」形态组织 workspace：主 workspace（独立 git 仓库）下按产品线放置子目录，每个产品是独立的 git 仓库（或不入版本管理的物理目录）。主仓库忽略规则（脱敏示意，与真实布局同构）：

```
/product-group-a/     ← 分类目录，整体被主仓 ignore
/product-group-b/
/team-workspace/
```

快照日实测（`find . -maxdepth 3 -name ".git"`，触发工作区）：16 个嵌套 git 仓库分布在被忽略的分类目录下（产品文档仓、数据库仓、应用仓等，最深在第 3 层），另有分类目录下的**不含 `.git` 的普通目录**（其内容为手写 Jenkinsfile/YAML 配置，触发会话的搜索目标正是它）。

关键事实：主仓库 git 对被忽略目录的处理单元是**目录整体**（`git status --ignored --porcelain` 只显示目录级条目）——忽略规则把整个子树标记为「不属于本仓库」，不区分子树下是构建产物还是嵌套仓库。

### 1.2 搜索工具链的 ignore 处理（rust core，实现基线）

**Glob 搜索层**（`rust/crates/mirri-os/src/glob.rs:136-146`）：`ignore::WalkBuilder` 构建 walker，默认尊重 `.gitignore` / `.ignore` / `.git/info/exclude` / 全局 gitignore；`include_ignored: true` 时**全部关闭**这四种 ignore 源（`builder.ignore(false)` 等四行）。注意 `builder.hidden(false)`（glob.rs:140）意味着**隐藏文件不受默认过滤**——这包括 `.git` 目录本身。被忽略目录的子树完全不可见，无任何提示。

**Glob 工具层**（`rust/crates/mirri-core/src/tools/glob.rs`）：接收 `path` 参数（默认工作目录），对 `workspace_paths` 治理（`Option<Arc<WorkspacePaths>>` 沙箱），`include_ignored` 透传搜索层。输出含计数头与截断尾行（GL-ADR 增强，见 §1.4）。

**Grep 搜索层**（`rust/crates/mirri-os/src/search.rs`）：`rg` 子进程（PATH 探测，rg 15.1.0 实测）。`include_ignored: false`（默认）时 rg 按自身 ignore 链跳过被忽略的目录；VCS 目录（`.git` 等）**无条件排除**（search.rs:33 `VCS_DIRECTORIES_TO_EXCLUDE`，与 `include_ignored` 无关）。多路径时 cwd 钉公共祖先（search.rs:539-546 `rg_invocation`）。

**Grep 工具层**（`rust/crates/mirri-core/src/tools/grep.rs`）：多路径数组（maxItems 32）、块状输出、exclude_line_pattern、字节预算（G-ADR-2 追加 SDR 后）——与本域无直接关系，不展开。

**共同基线**：两层工具的 `include_ignored` 语义 = "关闭全部 ignore 源"——这是一个**全有或全无**开关：打开后 `node_modules`（若被子仓库自身 ignore）会随被忽略的嵌套仓库一起回来。

### 1.3 触发事故还原（触发会话，2026-12-15，标识脱敏）

wire 日志还原的调用序列（会话位于用户级 v3_sessions 存储，工作区目录 `wd_<workspace-hash>`，下表参数为脱敏后的同构还原）：

| # | 调用 | 参数（脱敏示意） | 返回 |
|---|---|---|---|
| 1 | Glob | `pattern: product-group-a/infra/service-x/**/*` | `No matches found` |
| 2 | Glob | `pattern: product-group-a/infra/*` | `No matches found` |
| 3 | Bash | `ls product-group-a/infra/ …` | 成功列出全部内容（shell 不受忽略链约束） |
| 4 | Read ×3 | Jenkinsfile 等 | 正常读取 |

事故形态：agent 的两次搜索都在**文件存在**的前提下返回空，第 5 次调用起盲退 shell。**工具未报告"过滤发生了"**——`No matches found` 与"文件不存在"不可区分。

### 1.4 既有裁决与增强（本域叠在其上）

- `docs/specs/tools/glob-design.md`（GL-ADR-1~4，2026-10-22 已裁决并入 tool-calling 域）：filter/limit 双参数、计数头、双硬上限（10,000 条 / 1 MiB）——**全部已落地**。
- `docs/specs/tools/grep-design.md`（G-ADR-1~4，2026-10-22 已裁决并入）：块状输出、多路径、exclude_line_pattern、字节预算——**全部已落地**。
- 两个设计文档的模型描述里均含一句 ignore 行为披露：Glob 描述（`rust/crates/mirri-core/src/tools/glob.rs:67`）第 2 段 "Respects `.gitignore`... set `include_ignored` to also match ignored files"；Grep 描述（`rust/crates/mirri-core/src/tools/grep.rs:141`）末段 "Hidden files are searched by default; `include_ignored: true` also searches gitignored files"。**描述已披露开关存在，但模型不知道"何时该用"**（该信息不在描述里，触发会话即证明）。
- `docs/specs/tool-calling-requirements.md` US4.4/US4.5 为两工具的需求条目（P0）；`tool-calling-architecture.md` ADR-5/ADR-6 为其架构裁决。
- 沙箱路径治理（workspace sandbox / 授权目录）：本域不改沙箱边界，workspace 内搜索的路径治理照旧（ADR-2 已把 `path` 入参纳入守卫）。

## 2. 竞品机制调研

### 2.1 ripgrep（15.1.0，实测快照 2026-12-21）

**实验环境**（`.tmp/` 下构造：主仓含 `/node_modules/`、`*.log`、`/agg/`（被忽略的聚合目录）三条规则；`agg/product-a` 为嵌套仓库（无自身 ignore），`agg/infra/normal-dir` 为非仓库普通目录，内含命中父仓 `*.log` 规则的文件）：

| 实验 | 命令 | 结果 | 语义 |
|---|---|---|---|
| A | `rg -l X <显式被忽略目录>`（工作区根锚定规则存在时） | 命中 | 显式 argv 路径本身不受目录级忽略拦截（rg 只对"遍历中发现"的目录应用 ignore） |
| T1' | `rg -l "logline" agg/infra/normal-dir`（显式路径进入**非仓库**部分，文件命中父仓**非锚定**规则 `*.log`） | **空** | 父仓非锚定规则对非仓库部分**继续生效** |
| T2' | `rg -l "ignored" agg/product-a`（显式路径进入**嵌套仓库**，文件同样命中 `*.log`） | **命中**（debug.log 返回） | 父仓规则**不跨 `.git` 边界**——嵌套仓库内只有该仓库自身的 ignore 链生效 |
| T3' | cwd=主仓根的遍历搜索 | 空 | 遍历态忽略生效（被忽略目录剪枝） |
| T4' | `rg --files agg/infra/normal-dir agg/product-a` | 两路径都列出 | 显式路径下进入子树，各自按所属链过滤 |

**核心发现（T1'/T2' 对照，2026-12-21 补录的决定性实验）**：

1. **显式指名 ≠ 绕过全部忽略**：显式 argv 路径只是"不被目录级忽略拦截"，路径内文件的过滤仍按所属 ignore 链进行——非仓库部分遵循父仓规则（T1'），嵌套仓库内遵循自身链（T2'）。
2. **父仓规则不跨 `.git` 边界**：同一父仓规则 `*.log`，在嵌套仓库内失效（T2' 命中）、在非仓库部分生效（T1' 被滤）——rg/ignore 生态以 `.git` 目录为忽略链的边界。
3. 早期实验（A/B，触发工作区实测）只验证了锚定规则不压显式路径；T1'/T2' 补齐了非锚定规则 + `.git` 边界的完整语义。

### 2.2 竞品对照表

| 产品 | 对"被忽略的嵌套仓库"的处理 |
|---|---|
| ripgrep | 显式路径不查目录级忽略，路径内按 `.git` 边界应用所属链（§2.1） |
| VS Code | 多根 workspace：每个根是独立的搜索域，各自应用自己的 ignore 链；单根模式下被忽略目录默认不可搜（`search.useIgnoreFiles` 默认开）——但文件浏览器不受限 |
| IntelliJ / JetBrains | 系列产品对 gitignore 的目录默认排除索引，但提供"挂载子项目"能力（把子目录登记为独立 content root，各自索引） |
| Claude Code | 内置 Glob/Grep 尊重 gitignore；对 workspace 内嵌套仓库无特殊处理（同 mirricode 现状） |
| Codex CLI | 同上，尊重 gitignore，无嵌套仓库特判 |

**借鉴裁决（结论，正文引用）**：

1. **借鉴 rg 的显式路径语义**（含 `.git` 边界规则，T1'/T2'）：agent 传的 `path` 是显式意图，目录级忽略不应拦截；路径内按所属链过滤。
2. **借鉴 VS Code 的"多根 = 各自忽略链"**：嵌套仓库成为独立搜索域后，应用**它自己的**忽略链。
3. **不借鉴"全局强制搜索"（include_ignored: true 为默认）**：破坏降噪/安全底线，`node_modules` 洪灌。
4. **不借鉴 IntelliJ 的"手工挂载 content root"**：把预见负担全推给用户，忘了配就复现触发事故；自动发现（零配置）优于手工挂载。

### 2.3 mirricode 现有能力对齐表

| 能力 | 现状 | 嵌套仓库场景下的缺口 |
|---|---|---|
| `include_ignored` 参数（Glob/Grep） | 已有（全有或全无） | 开启后噪声全回来；模型不知道何时该用（描述不教） |
| Glob/Grep 工具层路径守卫 | 已有（ADR-2） | 无缺口——被忽略目录在沙箱内，不受路径守卫阻碍 |
| 会话/索引的多根支持 | 无（单根 workspace） | `codebase-memory` 每域一索引，无嵌套仓库自动发现 |
| 空结果反馈 | `No matches found`（无过滤提示） | "不存在"与"被过滤"不可区分——触发事故的直接缺陷 |

## 3. 边界与关联域

| 相邻域 | 边界划分 |
|---|---|
| tool-calling（E4 内建工具集） | Glob/Grep 的参数契约与输出契约归 tool-calling（US4.4/US4.5、ADR-5/ADR-6）；本域定义搜索可见性语义（忽略与嵌套仓库），接口形状经本域架构文档落位，契约文本回写 tool-calling 域 |
| workspace-management | workspace 的注册/信任/删除归彼域；本域不改 workspace 语义，只扩展搜索可见性 |
| execution-environment（沙箱） | 路径沙箱与授权目录归彼域；本域不改沙箱边界——嵌套仓库天然在沙箱内 |
| codebase-memory（skills 面） | 索引器的仓库发现是本域机制的消费面之一，索引独立建索引属彼域能力 |
| doctor-cli | doctor 输出面归彼域；本域发现结果的呈现遵守彼域约束（零副作用、秒回） |
| rust-core-design | 多根搜索的实现落点（mirri-os 搜索层改造）归本域架构文档定义，rust 内核域的总体分层照旧 |
