# 工具调用 · 命令匹配与路径守卫缺陷核查（Context）

> 快照日期：2026-11-30 · 类型：context（现状盘点 + 缺陷实证）
> 本文只盘点**当前状态**，不含已裁决决策（设计裁决见 [tools/path-guard-design.md](tools/path-guard-design.md)）。
> 代码事实以 `rust/crates/` 当前工作区为准，全部 file:line 当场核实。

## 1. 命令拆段与匹配现状

| 机制 | 现状 | 位置 |
|---|---|---|
| 拆段 | 按 `&&`/`||`/`|`/`|&`/`;`/`&`/换行扫描，**无引号状态机**（模块注释自认 "deliberately shallow: no quote state machine"） | `rust/crates/mirri-core/src/permission/command_facet.rs:71`（`split_raw`）、模块注释 `:11-14` |
| 命令替换 | `$(...)`/`${`/反引号/`<(...)`/`>(...)` 的段标为 Unparsed，恒不命中放行（保守） | `command_facet.rs:101`（`has_substitution`）、`:106` |
| 规则匹配 | 整条逐字相等 或 全段 glob 命中；Unparsed 段恒 false | `command_facet.rs:191`（`command_matches_pattern`） |
| 危险提示 | 段首词判定（`sudo`/`rm -rf 外部`/`mkfs`/`dd if=`/`shutdown`/`reboot`） | `command_facet.rs:124`（`danger_reason`） |
| 目录切换提取 | `cd`/`chdir`/`pushd`（含 `builtin`/`command` 前缀）；token 用空白切分后 `unquote` | `command_facet.rs:234`（`extract_directory_switch`）、`:207`（`unquote`） |
| Windows 反斜杠 | 元字符表按平台区分（POSIX 含 `\`，Windows 不含），`cd C:\...` 可提取（回归测试钉住） | `command_facet.rs:255-259`、测试 `:470-493` |

### 1.1 缺陷实证（2026-11-29 核查；deny 行为断言经 2026-11-29 双评审修正——规则匹配为**全段命中**语义，`command_facet.rs:201`）

| 输入 | 当前行为 | 预期（对应 US） |
|---|---|---|
| `echo "x; rm -rf /"` | 拆出段 [`echo "x`, `rm -rf /"`]；`rm *` deny 因全段语义**不命中**；危险提示触发（段首 `rm` 误伤）+ 放行规则失配恒询问 | 不拆（US-PG1） |
| here-doc 内含 `sudo reboot` 行 | 该行成独立段；`sudo *` deny 不命中（首段 `cat <<EOF` 不匹配）；危险提示触发 | 不拆（US-PG1） |
| `rm -rf "/tmp; x"`（真实危险命令、参数含引号分隔符） | 拆成两段后 `rm *` deny **失配漏判**（全段语义下第二段 `x"` 不匹配） | 整条命中禁令（US-PG1） |
| `git commit -m "fix; cleanup"` | 拆两段，allow `git commit *` 只覆盖前段，恒询问 | 不拆（US-PG1） |
| `cd "/tmp/my dir"`（带空格引号目标） | 提取失败返回 `None`，**执行目录审查不看此目标** | 完整提取并审查（US-PG2） |
| `bash -c 'rm -rf /'`、`eval "..."` | 段首词非 `rm`，`rm *` deny **绕过**；属动态执行形态——deny 不穿透，设计以询问兜底（US-PG5/PG-ADR-2） |
| `(rm -rf x)`、`if true; then rm -rf x; fi`、`X=1 rm -rf x` | 段首词非 `rm`，`rm *` deny **全部绕过** | 剥除包装后命中（US-PG5） |
| `xargs rm -rf x` | 段首词 `xargs`，deny 绕过 | 字面目标剥除后命中（US-PG5） |

注：批次 A 落地后本表「当前行为」列即为历史快照。

注：通配型 deny 规则（如 `Bash(*rm -rf*)` 命中任何提及该字样的单段文本）的"拦文本"行为是规则语义使然（用户写了包含匹配），不属拆段缺陷；引号感知拆段不改变该行为。

## 2. 路径分类与 symlink 现状

| 机制 | 现状 | 位置 |
|---|---|---|
| 三态分类 | Inside（沙箱内）/ Outside（干净绝对路径，进授权链）/ Escape（相对逃逸、symlink 携出、不可读链接——**工具层硬拒绝、永不可授权**） | `rust/crates/mirri-core/src/tools/path_security.rs:58`（enum）、`:212`（`classify_with_fs`） |
| symlink 携出判定 | 词法在内、规范在外 → Escape；悬空链接解析目标递归判定（防 `O_CREAT` 逃逸） | `path_security.rs:315-322`、`:477`（`canonicalize_allow_missing` 悬空分支 `:485-519`） |
| Bash 侧 Escape | 执行目录审查中 Escape → Ask 但 **grant_dir=None**（symlink 逃逸与相对逃逸同等，无法目录授权） | `rust/crates/mirri-core/src/permission/policies.rs:1240-1250` |
| `ln -s` 创建 | 无任何专门策略：目标在工作区外的链接创建零询问零登记 | （无实现） |
| 文件工具消费 | Read/Write/Edit/Glob/Grep/ReadMediaFile 经 `classify_tool_path` 统一分类 | `path_security.rs:403` |

## 3. 受保护目录与执行目录审查现状

| 机制 | 现状 | 位置 |
|---|---|---|
| 受保护类别 | `Desktop`/`Documents`/`Downloads` 三类（macOS TCC 动机）；首段判定、大小写不敏感 | `policies.rs:1017`（`PROTECTED_HOME_CATEGORIES`）、`:1101`（`protected_category_of`） |
| 参数形态扫描 | 全命令文本按空白+引号切 token，匹配 `~/` 前缀或 **`home.display() + "/"` 字符串前缀** | `policies.rs:1118`（`protected_hit_in_command_text`）、`:1120`（`home_prefix`） |
| 执行目录审查 | `cwd` 参数 + 静态可解 `cd` 目标平权，classify Outside→Ask（带 grant_dir）、Escape→Ask（无 grant_dir） | `policies.rs:1064`（`BashExecutionDirectoryAskPolicy`）、`:1144`（evaluate） |
| `~` 展开 | os_home join；未分类 `~` 目标保守 Ask | `policies.rs:1085`（`expand_home_rooted`） |
| MSYS 翻译 | 分类入口先做 shell 拼写翻译（`/c/X`→`X:\`；无盘符 `/Users/...` 用锚盘符），仅 `/`-rooted 输入 | `rust/crates/mirri-os/src/msys_path.rs:53`（`translate_msys_path`） |

### 3.1 Windows 拼写覆盖矩阵（2026-11-29 核查，纯参数形态扫描）

| 拼写 | 使用者 | 现状 |
|---|---|---|
| `~/Desktop` | Git Bash / macOS | ✅ 命中 |
| `/c/Users/x/Desktop` | Git Bash 最自然写法 | ❌ 漏（`home_prefix` 对不上） |
| `C:\Users\x\Desktop` | 原生 Windows | ❌ 漏（前缀拼 `home + "/"`，分隔符不符） |
| `C:/Users/x/Desktop` | 混合写法 | ❌ 漏 |
| `c:\users\x\desktop` | Windows 大小写不敏感 | ❌ 漏（前缀精确匹配） |
| `~/OneDrive/Desktop`、`~/Library/Mobile Documents/.../Desktop` | 云重定向 | ❌ 漏（首段判定非类目名） |

cd/cwd 候选循环里 `protected_category_of` 同样在翻译前做 `strip_prefix(home)`（`policies.rs:1215`），MSYS/混合拼写拿不到"受保护"理由（只落到通用外部 Ask——询问仍发生，理由降级）。

平台门禁现状：受保护目录策略**无平台门禁**，非 macOS 宿主同样触发"系统授权"措辞的询问（`docs/specs/approval-context.md:275` 已记录该措辞偏差）；Windows 提权确认（UAC）与该类目的对应关系**未验证**（2026-11-29 核查仅覆盖 macOS TCC 动机，Windows 行为待实现批在 Windows 环境实证）。

授权登记现状（链接登记可复用的依据）：目录授权一次批准即扩展沙箱、后续不再询问（grant → `add_additional`，`rust/crates/mirri-server/src/rpc.rs:878-882`、`rust/crates/mirri-embedded/src/embedded_server/additional_dirs.rs:45-52`、`policies.rs:3419` 测试）。

## 4. 披露现状

| 落点 | 现状 |
|---|---|
| 命令工具描述 | 无"文本级匹配、间接执行不在范围"字样（`rust/crates/mirri-core/src/tools/bash.rs` 描述组装处） |
| 工作区边界说明 | 文件工具 Escape 文案明示"以绝对路径陈述以进入授权"（`path_security.rs:420`）；Bash 参数路径不受边界保护这一事实**无任何披露** |
| 用户文档 | tools/权限页无上述两条边界声明（docs/zh、docs/en） |
| builtin-tools §0.5 | 路径守卫规格写"不解析符号链接"（`docs/specs/tool-calling-builtin-tools.md:39`），与实现不符——实现经 `canonicalize_allow_missing` 解析链接（`path_security.rs:291-322`）；属既有规格漂移，随 US-PG3 收敛一并修复 |
| Bash 执行面注释 | `bash.rs:3` 模块注释仍写 Windows 走 `cmd /C`，与 WO3-R1 裁决后的 Git Bash 语义不符（既有注释漂移，随批顺手修正） |

## 5. 边界确认（避免过度归因）

- 命令级匹配的文本级局限是 B-ADR-1 明示裁决（"不做完整 shell 扫描器"），本核查不推翻该裁决，只补充：包装形态（分支词/赋值前缀等确定性形态）可剥除收窄（US-PG5），其余走披露（US-PG4/6）。
- Bash 参数路径不受边界保护是 US-BH10 的范围定义（只管执行目录），非回归；缺的是披露。
- 文件工具的 symlink 防护（含悬空链接）实现完整，本核查**未发现文件工具层 symlink 逃逸漏洞**；缺口在"用户主动解禁无出口"的产品语义与 Bash `ln -s` 无事前询问。
