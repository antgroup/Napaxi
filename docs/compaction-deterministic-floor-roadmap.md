# compaction deterministic floor — 升级路线图（审计基线）

> 来源：DIMA 工单 2026111100120544211（OpenClaw 巡检 2026-11-11）。
> 本文件记录 OpenClaw #197105 / #197179 的"deterministic floor"语义、Napaxi 现状基线对照、
> 以及后续精修 CR 的升级行动项。本 CR **不引入任何生产改动**，仅确立 audit baseline +
> 回归测试 + 路线图文档。
>
> 11-16 更新（DIMA 工单 2026111600120683137，OpenClaw 巡检 2026-11-16）：增补 11-12~11-16
> compaction 正确性族延续性（§5），并新增「反向验证 / 设计参照」备忘条目（§6）。仍不引入
> 生产改动。
>
> 11-17 更新（DIMA 工单 2026111700120722148，OpenClaw 巡检 2026-11-17）：
> 增补 11-17 窗口 compaction 正确性族延续性（§5 新增一行），并扩充 §6 defensive-design
> boundary 簇（per-page skills-used REVERT 两例并轨 + OAuth MCP 单 owner 对齐验证
> + subagent 持久族 + compaction 准备工作线程化 + secrets redaction + restart
> 资源退役族互链）。仍不引入生产改动。
>
> 11-18 更新（DIMA 工单 2026111800120760358，OpenClaw 巡检 2026-11-18）：
> 增补 11-18 窗口延续性（§5 末追加一行），并新增 §6 子节「11-18 新增条目」——含
> defensive-design boundary 簇第 3 对（#200899 = 11-17 REVERT #196065 答案形态：
> admission-prepare + lazy-invalidate + immutable-witness）、#200249 簇 subagent
> 持久续修（outage/steer/expiry 第 4 迭代）、sandbox checkpoint lease-contention
> 仲裁族。仍不引入生产改动。
>
> 11-21 更新（DIMA 工单 2026112100120846655，OpenClaw 巡检 2026-11-20~11-21）：
> 增补 11-21 窗口 compaction 正确性族延续性（§5 末追加一行），并扩充 §6
> defensive-design boundary 簇（sealed-history read-only accessor 隔离族
> #202547/#203037/#203039 + Postgres compaction 批读 #202104 + #203008
> tool-surface-in-trigger 结构性观察）。4/5 多进程/持久族单进程不撞，1 项
> #203008 映射仅落前瞻复检记录。仍不引入生产改动，未修改任何 Napaxi 源码
> （连注释也不改）。
>
> 11-13 更新（DIMA 工单 2026111300120606307，OpenClaw 巡检 2026-11-13）：
> 增补 11-13 窗口 compaction 正确性族延续性（§5 line 105 既有 "11-13 prefix
> append-only / OAuth 单 owner" 一行保留不变），并新增 §6 子节「11-13 新增条目」
> ——含四条「对 Napaxi 的启发」：(1) provider 端 prompt-cache prefix append-only
> + system prompt pin 设计参照（#198100/#197925 映射）；(2) compaction ×
> skill-snapshot 不替换当前已加载 copy 设计参照（#198029 映射）；(3) OAuth
> token refresh 单 owner 仲裁基线（#198214 映射 + 11-04/11-06/11-10 monotonic
> 续）；(4) memory 嵌入缓存 exact-dup 退役 / sandbox 原子快照免冗余 freeze
> （#195369/#198128 映射，承 11-12 daemon 资源族，与
> `docs/process-hosting-roadmap.md` §4 互锚）。本轮三处均当前不撞 OpenClaw bug、
> 无新立项归档、无现状缺口需立刻补，仍不引入生产改动，未修改任何 Napaxi 源码
> （连注释也不改）。
>
> 12-15 更新（DIMA 工单 2026121500121717925，OpenClaw 巡检 2026-12-15，第 36 窗）：
> 增补 12-15 窗 compaction/prompt 前瞻性条目（§6 新增「12-15 新增条目」）。本窗 5+1
> 主料中 2 项（#216648 / #222714）为 Napaxi via-design 同形态已持 target posture 的
> ALIGN 双利好，4 项（#222445 / #222464 / #222452 / #218281）为 day-one 备忘仍非
> 当前 bug；上轮待落地语言句 #4de9b108d7 已随 #167（2026121200121549273）落 main，
> 本窗一并复证。仍不引入生产改动，未修改任何 Napaxi 源码（连注释也不改）。

## 1. OpenClaw 修复语义

- **#197105 `fix(compaction): keep a deterministic record when summarization is refused`**
  summarizer 拒绝时，旧实现 `compactWithoutSummary` 丢压缩区、只留一行 notice——对承载中的
  durable turn 等同"丢永久记录"。修复 carry 一份 **model-free deterministic floor**：
  - 用户消息 **verbatim**（newest first、按预算、omissions 计数）；
  - 最被引用 identifiers；
  - 最后 assistant replies；
  - credential shapes redacted；
  - 后续 notice 指向 stored transcript；
  - floor messages 按 recorded origin 归因（避免 inter-session/internal/multi-sender 输入
    被当成 user 自语）。

- **#197179 `keep the deterministic floor on successful summaries`**
  每个成功生成的 summary 在 session commit 点附 floor：
  - floor 自身 6,000-char 预算独立于 `maxSummaryChars`，按 foreground token budget 缩/丢；
  - cut walk 为 floor 留位；
  - next compaction 从 carried summary 剥旧 floor，**floors 不累积**；
  - no-summary artifacts 保各自 floor。

## 2. Napaxi 现状 ground check（本周基线）

模块 `crates/core/src/context/compaction.rs`：

- `summarize_middle`（compaction.rs:149）：LLM summarizer 失败时 fallback 到
  `summarize_middle_locally`，strategy=`local_summary_fallback`，显式 warn
  "Context compaction LLM summary failed; falling back to local summary"
  （compaction.rs:179）。**起点高于 OpenClaw 修复前的"drop 一行 notice"**——不会丢永久记录。

- `summarize_middle_locally`（compaction.rs:192）的保真度差距：
  - user 消息走 `compact_text_preview(&message.content, 280)`——截到 280 字符 + "..."，
    非 verbatim 全保留；
  - `bullet_list(&user_items, 8)`——仅保留前 8 条 user item，第 9 条起 **完全丢弃**，
    无 omission 计数；
  - 产物是合成 bullet 摘要（User Goals / Assistant Progress / Tool Outcomes 三段），
    无"最被引用 identifiers"提取、无 credential shape redact。

  → 即"已有 fallback、非 drop"，但在 summarizer 失败/截断处仍有保真度差距：
  真实用户原话（尤其较长/含关键约束的旧 user 措辞）被截断成 bullet 而非 verbatim 保留。

## 3. 本 CR 的 audit-baseline 回归测试

`crates/core/src/context/tests.rs` 新增
`local_summary_fallback_truncates_long_user_wording_and_omits_beyond_eighth_user_item`：
快照 **deterministic-floor 升级前** 的 `local_summary_fallback` 行为——
- 280-char preview 截断长 user 措辞（unique tail 不存活，非 verbatim）；
- bullet_list(.., 8) 省略第 9 条及之后 user item（无 omission 计数）。

升级后该 test 须更新为「verbatim 保留 + omission 计数」断言，届时改 test，本 CR 不动生产码。

## 4. 升级行动项（后续精修 CR，非本 CR）

把 `summarize_middle_locally` 从"280-char preview + 8 条 bullet 合成摘要"升级为
model-free deterministic floor：
- verbatim 用户消息（newest first、按预算）；
- omission 计数（被截断/省略的 user 条目计数，写入 floor notice）；
- 最被引用 identifiers 提取；
- 最后 assistant replies；
- credential shapes redacted；
- floor 自身预算独立于 summary budget；
- 后续 compaction 从 carried summary 剥旧 floor，防 accumulate。

估时 1–1.5 天（verbatim floor 实现 + omission counting 单测 + 防 accumulate 单测覆盖
二次 compaction）。

## 5. 延续性

延续 compaction 正确性族深化序列：
- 11-08 compaction-watchdog nested-attach；
- 11-10 compaction default-window fallback audit；
- **11-11 deterministic floor（拒/成两路径）**；
- 11-12 floor 纵深 credential-redaction；
- 11-13 prefix append-only / OAuth 单 owner；
- 11-14 skill-snapshot 多入口 / item 冲突；
- 11-15 并发协调 + 中断 abort；
- **11-16 REVERT 并发协调 + manual 扁拷贝 + provider-side compaction 归因 + 重启资源**。
- **11-17 prepare 大 history out-of-thread + REVERT #200159/#196065 skills-used
  per-page 全扫 + subagent 持久族（#200249 簇）+ OAuth MCP 在线 sign-in 单 owner
  （#200538）**。本周 REVERT 反向信号达**两例**（11-16 #196550 + 11-17 #196065，
  两处 per-page/per-session 全扫描/全量共享设计在大型 session 上 cost 不可接受被证伪）；
  Napaxi 单进程同步 in-memory 单 turn 串行 compaction **两形态均不触达**，叠加
  11-15/11-16 反向验证，防御性边界确认。

11-16 #199561 REVERT #196550 是本周首次 REVERT 反向信号：OpenClaw "并发会话共享 compaction
facts" 在 cold-path 成本不可接受而被回退，**反向验证 Napaxi 单会话 compaction 形态为正确基本
形态**（详见 §6 第一条 defensive-design boundary）。

本 CR 只落基线 + 路线图，不动生产路径，与上述序列的"补/审"层一致。

- **11-18 subagent 持久簇门跨窗第 4 迭代（outage/steer/expiry）+ sandbox
  checkpoint lease 仲裁 + session-list admission-prepare 正确形态（#200899
  = 11-17 REVERT #196065 答案）** —— OpenClaw compaction 主题本周转入
  subagent/sandbox 持久资源治理线，与 compaction 正确性族并行持续；本轮
  ground check 全部零命中（Napaxi inline 单进程同步）。

- **11-21 sealed-history read-only accessor 隔离族（#202547/#203037/#203039）
  + Postgres compaction 批读 #202104 + #203008 tool-surface-in-trigger
  结构性观察** —— compaction 线连续第十三窗；并发隔离侧（sealed history
  read-only accessor）落到具体 perf 数据（main-thread CPU −95.5%），持久 I/O
  侧（Postgres 批读）与触发计费侧（#203008 常驻开销计入 trigger）延续。本轮
  ground check 4/5 单进程不撞、1 项 #203008 仅落前瞻复检记录（详见 §6）。

- **12-15 第 36 窗：flush-before-compaction（#216648）+ file-path 跨 checkpoint
  保真（#222714）via-design 双 ALIGN** —— OpenClaw 在「compaction×flush 顺序
  /lifetime」与「checkpoint 跨 merge 休眠节保真」两轴分裂后补丁；Napaxi turn-prep
  同步 inline（`crates/core/src/context/mod.rs:330-353`，flush 必在 compact 之前）
  + `collect_verbatim_quotes` 16_000 预算字段单 owner（`compaction.rs:548/:51`）
  均起点即持。prompt-cache / keep-warm / 长 session reader 三轴 day-one 备忘
  见 §6。

## 6. 不在范围（workitem 已确认非缺口／备忘）

- **#196550 被 #199561 REVERT — 反向验证（defensive-design boundary）**：OpenClaw "并发会话
  共享 compaction facts"（11-15 备忘的"未来若并发须共享 facts"）在 cold-path 成本不可接受被
  回退，跨会话共享 compaction facts **不应被默认基建**。Napaxi `crates/core/src/context/compaction.rs`
  单会话 compaction（`summarize_middle` / `summarize_middle_with_llm` 单 turn 串行，无跨会话
  facts 共享）是被反向验证印证的正确基本形态。**降级 / 撤回 11-15"未来若并发须共享 facts"备忘**：
  若未来确需多会话并发，走"每会话独立 compaction + 共享稳定 transcript 读取缓存"，而非"共享
  compaction facts"。记入本节作为 defensive-design boundary。
- **#199840 manual compaction 省冗余拷贝（设计参照）**：OpenClaw manual preflight 用既有 read-only
  branch accessor 替代可写 SDK copies，省重复 transcript 拷贝。Napaxi manual compact 直接在
  in-memory `Vec<Value>` 上 read in place，无多 worker 跨进程 branch read、无 writable SDK copies
  重复，**不撞**。设计参照：未来 daemon 化 + 跨进程 transcript 共享须用 read-only branch accessor
  而非每路 request writable copy。仅备忘。
- **#198730 provider server-side compaction 当 rebuild point 显式宣告（设计参照）**：OpenAI
  Responses 在 70% context window 触发 server-side compaction，须把 checkpoint 显式宣告为 prompt
  history rewrite（compaction rebuild point）而非 provider drift，否则 prompt-cache audit 误报
  unexplained warm cache breaks。Napaxi 路由当前**无 OpenAI Responses `context_management`
  通路**（仅客户端检测 provider overflow 后 compact-and-retry-once），不撞。设计参照：未来引入
  该路由时须把 server compaction-induced checkpoint 显式宣告为 "compaction rebuild point"——与
  11-13 prefix append-only / system-prompt pin 同处 prompt-cache prefix 协同线。仅备忘。
- **#196868 tool_describe default 不发 output schema**：Napaxi 工具定义静态嵌 prompt
  （`crates/core/src/tools/file/descriptors.rs` 等 const 描述），无动态 tool_describe /
  Tool-Search 按需拉取，不撞 #196868 同形问题。设计参照：若未来引入按需 tool describe，
  须默认只发 description + input schema，output schema 显式 opt-in。仅备忘，不立项。
- **#197230 reindex shadow admission 退役**：Napaxi memory 非 in-place FTS reindex 路径，
  无 SQLite 文件 lifetime admission / POSIX-lock-bound descriptor retention 概念，不构成
  现状缺口。设计参照：若 daemon 化引入 shadow/template/临时 DB 文件，须在删文件前显式
  退役 admission 避免残 inode——与 sandbox template 跨 restart 复用同族资源卫生。仅备忘。

### 11-13 新增条目（DIMA 工单 2026111300120606307）

- **#1 #198100 + #197925 prompt-cache prefix append-only / system-prompt pin
  — 设计参照（provider 端 prompt-cache 协同族）**
  - OpenClaw 形态：compaction 重建 session 窗口后，anthropic prompt-cache prefix
    只追加不改（append-only on every route），系统提示在每条 Anthropic Messages
    路由 pin（transcript-policy 增 system-prompt pin 语义，paraphrase 系统
    prompt 在尾部 turn 触发缓存全失效）；prompt-cache-observability 重写带
    history 模块（+134 行）。
  - **Napaxi ground check（HEAD 复核）**：`rg -ni 'prefix.*append\|prompt.?cache
    \|cache.*prefix\|prompt.*stable' crates/core/src/context/` **零命中** ——
    Napaxi **不在 provider 端做显式 prompt-cache prefix 管理**，每次请求重建
    prefix，无 prefix identity 追踪。
  - **设计参照 / 备备忘**：当前不撞 #198100/#197925 的缓存前缀失效 bug；
    未来若启用 provider 端 prompt cache 做降本，compaction/turn 重建须保证
    prefix append-only（不重排历史）+ system prompt 严格 pin（不在 turn 边界
    paraphrase、不尾部移位），与 compaction 产物保真线同向。与既有 §6 #198730
    条目内 "11-13 prefix append-only / system-prompt pin 同处 prompt-cache
    prefix 协同线" 互锚。仅借鉴设计思路与边界规则，不直接移植代码（OpenClaw
    MIT vs Napaxi GPL-3.0-or-later，见 `THIRD-PARTY-LICENSES.md`）。

- **#2 #198029 compaction × skill-snapshot 不替换当前已加载 copy — 设计参照**
  - OpenClaw 形态：sandboxed session + 已选 skill 时 compaction 用 saved skill
    snapshot（不含 runtime catalogs）**替换**本 turn 已加载 snapshot →
    "Selected skill snapshot must be hydrated before sandbox delivery" →
    自动 compaction 放弃 → 下一 turn context overflow。fix：自动 compaction
    用 turn 已加载 skills；direct path 通过既有 loader 在内存重载 saved copy；
    无文本/schema 变更。
  - **Napaxi ground check（HEAD 复核，行号以 worktree HEAD 为准）**：
    `crates/core/src/context/compaction.rs:753` 仅在工具名过滤中以
    `if crate::skills::is_hidden_skill_tool(name)` 处理 skills——**compaction
    不加载/不替换 skill snapshot**，因此**不撞 #198029 的 snapshot 替换 bug**
    （Napaxi compaction 不接管 skill hydration state，是 Napaxi 当前"不固化
    skill 入 session-internal-snapshot"架构的优点）。
  - **设计参照 / 备备忘**：若未来 Napaxi 引入 sandbox 交付 + skill snapshot
    固化进 session-internal 状态（与 OpenClaw 对齐），compaction 须用当前已
    加载 snapshot 而非 cold saved copy，避免 hydration 漏配 → context
    overflow。仅借鉴设计思路与边界规则，不直接移植代码（OpenClaw MIT vs
    Napaxi GPL-3.0-or-later，见 `THIRD-PARTY-LICENSES.md`）。

- **#3 #198214 OAuth token refresh 单 owner 仲裁 — 基线（承 11-04/11-06/11-10
  monotonic 族，对齐 §6 11-17 #200538）**
  - OpenClaw 形态：共享 OAuth signin token 的 refresh 之前可被任意旁路命令刷新
    → running Gateway 的旧 copy 失配，后续 turn 报 `No credentials found
    for profile` 直到重启。fix：把 refresh 作为唯一 choke point；state-owner
    判断：本进程持 state → 不变；Gateway 持 token 仍有效 → 用现成；Gateway
    持 token 过期 → **写入前 refuse**。NoGateway protocol/config/schema 变更。
  - **Napaxi ground check（HEAD 复核）**：`crates/core/src/mcp/oauth.rs:598
    refresh_server_oauth_if_needed` → `oauth_token_needs_refresh`（:512）
    → `refresh_oauth_tokens`（:523）——**MCP server OAuth refresh 无
    single-owner 仲裁**。Napaxi 当前为**单进程**，故无多 owner 冲突，**当前
    不撞 #198214**。与 `crates/core/src/mcp/oauth.rs:20-38` 已记 11-10
    monotonic-vs-wallclock 不变量（`McpOAuthTokens::expires_at` 等 persisted
    时间戳须留在 `chrono::Utc::now()`，relative timer 须走
    `std::time::Instant`）同处一治理面。
  - **设计参照 / 备备忘**：若 Napaxi 未来实现 (a) 并发多 worker 各持
    MCP server 句柄或 (b) 命令旁路在 agent 进程外 refresh token，须引入
    state-owner 判断、refuse-before-write 防止旁路刷新令主 copy 失配、后续
    turn `No credentials`。与既有 §6 11-17 `#200538 OAuth MCP 在线 sign-in /
    running-Gateway 为 single owner` 条目内 "保留 11-13 备忘：未来若引入并发
    worker / 进程外旁路刷新，须加 state-owner 仲裁" 互锚，承 11-04/11-06/
    11-10 monotonic 族归档。仅借鉴设计思路与边界规则，不直接移植代码
    （OpenClaw MIT vs Napaxi GPL-3.0-or-later，见 `THIRD-PARTY-LICENSES.md`）。

- **#4 #195369 + #198128 memory 嵌入缓存 exact-dup 退役 / sandbox 原子快照免
  冗余 freeze — daemon 资源族备备忘（与 process-hosting-roadmap §4 互锚）**
  - OpenClaw 形态 #195369：clean publication 后退役 exact embedding-cache
    duplicates（含新发布与 rebuild 后旧 dup），保留 failed-run /
    disabled-cache / ambiguous-vector / session-only 行；SQLite + PostgreSQL
    双 worker owner。#198128：btrfs checkpoint export 被既有 probe 选中时
    跳过冗余 container freeze，per-command canonical visibility、paused
    live-tree fallback、pending-result recovery 保留。
  - **Napaxi ground check（HEAD 复核）**：`rg -ni 'memory.?core\|embedding.?
    cache\|btrfs\|checkpoint.*export\|atomic.*snapshot' crates/` **零相关
    命中**——Napaxi 现无 memory-core embedding 持久缓存、无 btrfs sandbox
    快照路径，**不撞**。
  - **设计参照 / 备备忘**：若 daemon 化引入 embedding 缓存，clean publication
    后退役 exact dup 保留 failed-run/disabled-cache/ambiguous-vector/
    session-only 行；若引入 atomic snapshot，被 probe 选中的 clean
    checkpoint 跳过冗余 freeze 保 agent 不被打断。承 11-12 daemon 资源族
    （#197230/#195369）+ 11-16 restart 资源退役族（#199873/#7de99f0419），
    与 `docs/process-hosting-roadmap.md` §4 末 11-13 锚点条目互锚，与 §6
    "restart 资源生命周期 daemon 族" 条目（11-17 / 11-18 已记）同簇。仅借鉴
    设计思路与边界规则，不直接移植代码（OpenClaw MIT vs Napaxi
    GPL-3.0-or-later，见 `THIRD-PARTY-LICENSES.md`）。

- **本轮无新立项归档 — 显式声明**：承工单「⚪ 本轮无新立项归档」一节
  显式记一行：本轮三处（prompt-cache prefix / compaction×skill-snapshot /
  OAuth 单 owner）均落在"设计参照/备备忘"层，compaction 主线本周从产物
  保真→安全→prompt-cache 协同的演变属 "update-architectural-direction"
  线索，不立项；gateway/cron owner-retirement + Ctrl+C 取消族延续
  11-04~11-12 monotonic 线，本轮无独立新立项增量。

### 11-17 新增条目（DIMA 工单 2026111700120722148）

- **#196065 被 #200159 REVERT — 反向验证（defensive-design boundary，本周第二例）**：
  OpenClaw 每打开一次 chat 在 first-page skills-used 读扫**全 transcript**，在 36k-event
  session 上每分钟挂 55–60s 上下文，冻结 transcript appends / pendingInputs
  mutations / subagent deliveries；被 REVERT，bounded re-land 改"per-run
  skillsUsed facts, no full scan"。与 11-16 #196550 同形态（per-page/per-session
  全扫描 + 共享 facts 在大型 session 冷启动/反复开销不可接受）。Napaxi
  `crates/core/src/context/` grep `skills.used|skills_used|skillsUsed` 零命中 ——
  **Napaxi 无此 feature，never 触及，非反向回退的受害者**。**防御性边界结论**：
  未来若 Napaxi 引入 per-page/per-session 触发 feature + 全 transcript 扫描基线，
  须预先证 cost（限扫 + per-run facts，**不 each-page full scan**）——与 11-16
  #196550 的"不默认共享 compaction facts"同处一簇，记入本节作 defensive-design
  boundary。仅借鉴设计思路与边界规则，不直接移植代码。

- **#200538 OAuth MCP 在线 sign-in / running-Gateway 为 single owner — 对齐验证 Napaxi 既有方向**：
  OpenClaw 把 running Gateway 成 MCP 共享 sign-in 的单 owner——`openclaw mcp
  login`/`logout` 在 Gateway 运行时也 work，direct chat 内"connect Linear"→
  拿 sign-in link→同 reply 批准→下条消息用 Linear，不重启；安全边界：owner-only +
  direct chat 未处理 untrusted + 链路单次 + PKCE verifier 绑定 + 无
  `gateway.publicOrigin` 时 redirect 走 loopback。**Napaxi ground check**：
  `crates/core/src/mcp/oauth.rs`（use_pkce @ oauth.rs:108/125）、
  `crates/core/src/mcp/oauth_flow.rs`（code_verifier @ oauth_flow.rs:181）、
  `crates/core/src/mcp/types.rs` 已具备 PKCE + `napaxi://oauth/callback` redirect
  flow；Napaxi **单进程**——`mcp login`/`add/configure`/callback 全在同进程，
  "running Gateway = single OAuth MCP owner" 的不变量**天然成立**，不撞
  #200538。**对齐验证**：Napaxi 既有 PKCE/callback 设计方向正确。**保留 11-13
  备忘**：未来若引入并发 worker / 进程外旁路刷新，须加 state-owner 仲裁（并发旁路
  为触发条件，单进程目前不构成）。仅借鉴设计思路与边界规则，不直接移植代码。

- **#200249 簇 subagent requester-settle durable-delivery — daemon-fork 备忘**：
  OpenClaw requester wake 把 child result commit 进 parent transcript 再调 model；
  修复 turn 失败曾记 `delivery=failed/permanent_failure` 导致 broadcast/批量二次
  派发。新语义：**已 commit → 永不再 dispatch；turn answer 前失败 → delivered；
  answer 后 miss channel → 留失败；未 commit → stays owed 无 attempt limit/ladder/expiry**；
  删除 REQUESTER_SETTLE_WAKE_MAX_ATTEMPTS 重试梯 + resolveRequesterSettleRetryState
  + exhausted settle；real-Gateway proof: down 300s 下 base 失败/head 仍 delivered
  不 loop。承 #200279/#200165/#200190/#199868/#197137/#200516 同族。**Napaxi
  ground check**：`crates/` 全目录 grep
  `requester.*settle|child.*result.*commit|delivery.?state|permanent_failure|REQUESTER_SETTLE_WAKE_MAX_ATTEMPTS`
  零命中 —— inline 同步子 agent 调用，**无 requester-settle/durable-delivery
  协议，不撞**。**daemon-fork 备忘**：若未来引入 daemon-distributed subagent +
  requester transcript 持久化，须采 #200249 语义（committed=delivered、
  refused-replay、owed-uncommitted 无梯）——避免重试梯广播放大失败成 batch。仅
  借鉴设计思路与边界规则，不直接移植代码。

- **#472cd0a2 compaction 准备工作线程化 — 设计参照（async 工作线程化备忘）**：
  OpenClaw 把大型 history 准备工作拆出 Gateway 主线程（新增 compaction-preparation.ts
  +328 行、compaction-floor.ts +110/-39），避免主线程在 compaction 准备阶段被
  blocking。**Napaxi ground check**：`crates/core/src/context/` grep
  `compaction-preparation|prepare.*history|outside.*thread` 零命中 —— 单进程
  同步，**无主线程/worker 划分**，compaction 与执行同线程；"outside the Gateway
  thread" 这样的 thread 解耦对 Napaxi**不直接成立 / 不撞**。**备备忘**：若未来
  Napaxi 引入 async 工作线程，须把大型 history 准备移出执行 keypath 避免 blocking，
  与 §5 11-17 行"compaction 准备工作线程化"同处一线。仅借鉴设计思路，不直接移植代码。

- **#200539 / #200255 secrets 保留 SecretRef / redaction 不扩散明文 — 设计参照**：
  OpenClaw `skills.update` 不得用 plaintext 替换 SecretRef API key；QA live run
  配置 SecretRef 时 live run 须 fail（不准 fallback 明文）。Napaxi 已 11-12
  落地 compaction credential redaction（commit f9d43db，crates/core/src/context/
  compaction.rs summary/preview write-out paths redact credentials）。**扩展参照**：
  skills/credential 配置全路径应保留 SecretRef-not-plaintext、明文 redact；当前
  无 skills.update 同形 API 入口，**不撞**。低优先备备忘。仅借鉴设计思路，不直接移植代码。

- **restart 资源生命周期 daemon 族（#200435/#200504/#200330/#200370/#200136/#200306/#200457/#200383/#200321 等）— 归 daemon 资源退役族**：
  OpenClaw 本窗集中修：completed restart recovery input / published admission
  closures 不保留完成 work（#200435）；startup state 在 signal handlers 前释放
  （#200504）；clean exit 时释放 retained state leases（#200330）；readiness probe
  不冻结主线程（#200370）；catalog refresh 避免文件系统 stall（#200136）；缺
  store 时 first session 允许读（#200306）；Windows home 路径在 SQLite 失败报告
  redact（#200457）；PostgreSQL→SQLite 回退（#200383）；updater 拒下个 release
  （transcript worker re-emits Gateway graph）（#200321）。**Napaxi 现状**：无
  Gateway daemon restart 生命周期、无 readiness probe / catalog refresh —— 全部
  **非现状缺口**。**归 daemon 资源退役族**（承 11-12 #197230/#195369、11-16
  #199873/#7de99f0419）。详细 checklist 落于
  `docs/process-hosting-roadmap.md` §4（见下文文件 B 互锚）。本节仅作互链锚点。
  仅借鉴设计思路与边界规则，不直接移植代码。

### 11-18 新增条目（DIMA 工单 2026111800120760358）

- **#200899 — defensive-design boundary 簇第 3 对（#196065 REVERT 的正确答案形态）**：
  来源：#200899 `perf(gateway): avoid repeated session-list invalidation scans`。
  OpenClaw 11-17 REVERT 把 first-page skills-used per-chat-open full scan 撤了；
  11-18 给出正确替代 = "admission 阶段准备 list membership + invalidate selections
  lazily + 保留 immutable comparison witnesses + Float64 identity vectors 直接填
  避免 temp allocation"，并 "release invalidated selections before idle readers"
  （只 retire populated selections，保 no-next-reader 收集契约，不做重复账务）。
  **Napaxi ground check**：`crates/` grep
  `session.?list.*invalidat|membership.*admission|Float64.*ident|session.?list.?view|comparison witness`
  零命中——单进程同步 in-memory 无 session-list-view-cache / 跨进程 ready tracking，
  **不撞**。**反向验证结论**：OpenClaw 11-17 REVERT 后的正确形态 = admission-prepare +
  lazy-invalidate + immutable-witness，**反推 Napaxi in-memory 同步"按需重算、不缓存
  跨页 membership"的朴素形态 = 正确**；前两对（#196550 共享 facts、#196065 per-page
  scan）反面，本对补"若须加 session-list / membership 视图缓存，正确形态 =
  admission-prepare 而非 per-page / per-session scan"。**不须立刻改**：当前 Napaxi
  in-memory 即未加视图缓存的"朴素 = 正确"形态。**daemon-fork 备忘**：未来 daemon 化 +
  多 session stream 并发若需 session-list / membership 视图缓存，须采
  admission-prepare + lazy-invalidate + immutable-witness 形态，**不**取 11-17
  #196065 per-page full-scan 形态（与第 1 对 #196550 / 第 2 对 #196065 同簇同形态
  denial）。仅借鉴设计思路与边界规则，不直接移植代码（OpenClaw MIT vs Napaxi
  GPL-3.0-or-later，见 THIRD-PARTY-LICENSES.md）。

- **#200249 簇 subagent requester-settle durable-delivery 续修 — daemon-fork
  资源/持久族**（扩既有 §6 #200249 条目，作为续记）：11-18 第 4 窗口迭代：
  - **#200649** "stop losing finished subagent results during access-policy
    outages, steer races and expiry"：三种丢 completed child result 路径分别 fix：
    (a) access-policy outage 被记成永久 delivery failure、policy 恢复后父仍未收到；
    (b) busy parent 用 steer 接 child result、delivery owner 后续切换被记
    intentional non-delivery，父实际收了但记录说没收到、run 后续过期发误导 failure；
    (c) suspended required completion 7 天后被丢且 requester 对话里无任何 notice，
    仅 operator log 记录。某 Gateway 光 access-policy outage 一类一周 25 次失败
    child result。
  - 同簇续修：**#200823** keep subagent results owed after a Gateway restart /
    **#200873** preserve subagent results under each requester turn / **#200924**
    resume requester turns after committed subagent input / **#200760** deliver
    finished results instead of refusing on store path or operator authority /
    **#200807** fail children interrupted by a Gateway crash / **#200636** plugin
    forks read/ls/run owner exec under session policy。
  - **Napaxi ground check（11-18 重跑）**：`crates/` grep
    `subagent.*result.*persist|requester.*settle|child result.*commit|fork.*workspace|session.?fork|delivered.?to.?parent`
    零命中——inline 同步子 agent 调用，无 requester-settle / durable-delivery /
    fork-workspace 协议，本轮所有持久簇 bug 不撞。
  - **daemon-fork 备忘（续 #200249）**：若未来引入 daemon-distributed subagent，须
    同时采 (i) 11-17 #200249 committed-never-replayed 幂等铁律；(ii) 本窗 #200649
    outage / steer-race / expiry 三条 delivery correctness 边界；(iii) Gateway
    重启 / requester turn / committed input 三对 result owed 保护。一并归
    "daemon-fork resource/lifetime 持久族"备备忘。仅借鉴设计思路与边界规则，不直接
    移植代码（OpenClaw MIT vs Napaxi GPL-3.0-or-later，见 THIRD-PARTY-LICENSES.md）。

- **sandbox checkpoint lease-contention 仲裁族 — daemon-fork/sandbox 资源族备备忘**：
  来源：**#200643** `keep sandbox tools from starving behind checkpoints`
  （`local-workspace-lease.ts` +77 行 lease-contention 模型，sandbox 工具不被
  checkpoint 饿死）+ 同簇 **#200669** / **#200787** / **#200800** / **#200984** /
  **#200989** / **#201037** / **#201039**。
  - **Napaxi ground check**：`crates/` grep
    `workspace.?lease|sandbox.*lease|checkpoint.*starv|tool.?lease|workspace.?contention|lease.*contention`
    零命中——Napaxi 工具调同步路径，无 OpenClaw local-workspace-lease 模型、无
    sandbox checkpoint 对工具饿死场景，**不撞**。
  - **daemon-fork/sandbox 备备忘**：若未来 daemon 化 fork worker + sandbox 在
    fork 与 turn 间共享工作目录、引入 checkpoint 仲裁，须参照 workspace-lease
    lease-contention 模型防"工具被 checkpoint 饿死"，并落 #201039 类可观测性
    （"show what keeps sandboxes paused during publication"）记录暂停归因。归
    daemon-fork/sandbox 资源族。仅借鉴设计思路与边界规则，不直接移植代码
    （OpenClaw MIT vs Napaxi GPL-3.0-or-later，见 THIRD-PARTY-LICENSES.md）。

- **sealed-history read-only accessor 隔离族 — daemon-fork/持久化隔离族备备忘**：
  来源：**#202547** `reduce Gateway stalls during compaction rewrites`（含 sealed-history
  隔离）+ 配套 **#203037** `preserve sealed history during endpoint compaction` +
  **#203039** `restore selected subagent payloads once`。
  - OpenClaw 形态：compaction rewrite 匹配/replay 用 **internal read-only branch
    boundary**，使 hydrated payloads 在 preparation 与 publication 之间保持共享，
    保留 writable SDK 与 opaque graph 的隔离（新增 mutation regression + compaction
    transcript benchmark）；endpoint compaction locate assistant checkpoint owner
    时用 internal read-only branch accessor，保 public writable views 与 detached
    rewrite publication isolation，合成持久化 endpoint proof **main-thread CPU
    −95.5% / sampled allocation −96.7%**；合并 durable/published/live registry 行，
    只 restore 最终 selected owners，去掉 turn-context preparation 的重复 payload
    copies。
  - **Napaxi ground check**：`crates/` grep
    `sealed|read.?only|writer.*fence|queue.*compaction|read.?only.*branch|hydrated.*payload`
    零命中——`crates/core/src/context/compaction.rs:125` `compacted_through_message_id`
    是内存边界；单进程 inline-sync 无多进程持久化（Postgres/SQLite 多读多写）并发隔离
    场景，本轮隔离族全部 **不撞**，判为 defensive-design boundary（记录不建）。
  - **daemon-fork 备备忘**：未来 daemon 化 + 多进程持久化若引入 compaction rewrite
    期间 read/write 并发，须采 internal read-only accessor + sealed-history 隔离形态
    （不取直接 mutate live transcript 形态）。仅借鉴设计思路与边界规则，不直接移植
    代码（OpenClaw MIT vs Napaxi GPL-3.0-or-later，见 THIRD-PARTY-LICENSES.md）。

- **Postgres compaction 批读 #202104 — daemon-fork/持久化 I/O 族备备忘**：
  - OpenClaw 形态：批量化 PostgreSQL transcript 读取，使 compaction 期间大 transcript
    读取不再逐行 round-trip（涉及 `conversation-serialization.ts` /
    `session-compaction-prepared.worker.ts` / `session-compaction-render.postgres.test.ts`
    / `session-compaction-render.worker.ts`）。
  - **Napaxi ground check**：单进程 inline 内存 transcript，无持久化逐行 round-trip
    路径；`crates/` grep
    `postgres|pg.?conn|row.*round|transcript.*iter.*db|db.*transcript`
    零相关命中——**不撞**。
  - **daemon-fork 备备忘**：未来若 Napaxi compaction 改为对持久化 transcript 操作，
    须采批量读取而非逐行。仅借鉴设计思路与边界规则，不直接移植代码（OpenClaw MIT
    vs Napaxi GPL-3.0-or-later，见 THIRD-PARTY-LICENSES.md）。

- **#203008 tool-surface-in-trigger 结构性观察（前瞻，非当前 bug，需复检）⭐本轮重点**：
  来源：**#203008** `stop charging custom state entries as active transcript bytes`
  —— OpenClaw byte-triggered compaction 把 `maxActiveTranscriptBytes` 与 "active
  transcript byte count" 比较，该 count 把每个 `openclaw.system-prompt` checkpoint
  （saved system-prompt + 整个 tool surface）都计入；~200 MCP tools 时 checkpoint 单独
  ~150KB 即触发 compaction，compaction 后仍超 cap、set latch、每条 reply 显示 "bounded
  recent context" notice（guest @garrytan 复现）。真因在
  `transcriptEventContextEligibility`（`session-transcript-projection-append.ts`）：
  `custom` entry 返回 1，所有 byte counter 累加这些行；修复 α 让 `custom` entry 只存
  host/plugin state、**不投影进 model message**，counter 不再计费（latch/notice/cap
  不变）。
  - **Napaxi 同源现象（ground check 已坐实，`crates/core/src/context/budget.rs`
    HEAD 59f2371）**：
    - `build_preflight_snapshot`（budget.rs:370）：`prompt_tokens =
      apply_safety_margin(system_prompt_tokens + message_estimate.total_tokens
      + tool_descriptor_tokens)`（:389-393）——**system_prompt_tokens 与
      tool_descriptor_tokens 都进入 prompt_tokens**。
    - `ContextBudgetPlanner::plan` 触发判定（budget.rs:524-528）：`trigger_tokens =
      context_window_tokens × trigger_ratio`，`total_tokens = prompt_tokens +
      effective_reserve_tokens`，`over_trigger = total_tokens >= trigger_tokens`
      ——**tool_descriptor_tokens 显著抬高 prompt_tokens 即提前触发 compaction**，
      与 OpenClaw"checkpoint 计入 active transcript bytes"同源。
  - **关键形态差异（Napaxi 当前不复现 #203008 完整病灶链）**：触发判定为**每 turn
    实时计算**（preflight/token budget），**不存在持久化 `active_transcript_bytes`
    累加器、不存在 `custom` 行污染、不存在 post-compaction 仍超 cap 的 latch 锁死**——
    OpenClaw 那条"计入累加器 → 压缩后仍超 → 锁 notice"的完整链在 Napaxi 无对应放大。
  - **结构性边界前瞻（需复检）**：Napaxi 把 tool surface 计入 trigger 合理（它真实
    占用 context budget），但 **compaction 可压缩目标只有 history**（tool surface
    无法被 compaction 削减）。若未来 tool surface 单独巨大（200+ MCP tools）导致"即
    触发 compaction 却压缩不动（history 占比小）"的空转，则与 #203008 同源于"开销
    归属分类"问题。**非当前 bug**：建议未来若 Napaxi 支持大 tool surface，复检 trigger
    是否应区分"可压缩体（history）"与"不可压缩常驻（system_prompt + tool
    descriptors）"再决定是否 compaction。本次**仅落观察记录，不改 budget.rs（含注释）**，
    与工单"维持只读 ground check，未修改 Napaxi 任何源码"一致。仅借鉴设计思路与边界
    规则，不直接移植代码（OpenClaw MIT vs Napaxi GPL-3.0-or-later，见
    `THIRD-PARTY-LICENSES.md`）。

### 12-15 新增条目（DIMA 工单 2026121500121717925 / OpenClaw 巡检 2026-12-15）

以下锚点行号均在 worktree HEAD 49f3260（origin/main）上逐条 grep/read 复证，非转述。

- **#1 #216648 flush memory before threshold compaction — 无需改（via-design
  同形态 KEY 证据，(N)/(J) 同根）**
  - OpenClaw 修复语义：request-boundary compaction 重构后 `reason=threshold`
    的 compaction 跳过 reply owner 的 pre-compaction memory flush；FIX 把
    `beforeRecoveryCompaction` 穿进 attempt params 在 threshold summary 之前
    调用 + attempt abort signal 穿进 threshold checkpoint context（任一
    lifetime cancel flush）+ flush 结束 reset memory_flushing 操作态。
  - **Napaxi ground check（HEAD 复证）**：`crates/core/src/context/mod.rs:330`
    `if settings.pre_compaction_memory_flush {` → `mod.rs:331`
    `state.last_memory_flush = Some(run_pre_compaction_memory_flush(...))` →
    `mod.rs:353` `compact_history(...).await` —— turn-prep 同步 inline 单一路径，
    flush 必在 compact 之前；grep `request.?boundary|reason.*threshold|
    outsideExecution` 全零，无 threshold/boundary 分裂窗口。同步 `await` 亦无
    attempt 与 flush detach。
  - **处置**：无需改（已持 target posture，不加固）。**day-one 条款**：若未来
    引入 request-boundary compaction 与 threshold 分裂 + attempt 与 flush
    detach，threshold 分支也接 beforeRecoveryCompaction + attempt abort signal
    绑 flush lifetime + flush 结束 reset memory_flushing 操作态。
  - 互链：12-10 #217081 / 12-11 #212810 / 12-13 #214672 / 12-14 #220092。

- **#2 #222714 keep recorded file paths in checkpoints — 无需改（via-design
  同形态 KEY 证据，(N)/quote-preserve 同根）**
  - OpenClaw 修复语义：compaction checkpoint 重建时丢已记录的 bounded
    file-operation section；FIX 从 merged checkpoint details 重建并在 model/
    quote budget 内预留空间。
  - **Napaxi ground check（HEAD 复证）**：双层已持 target posture ——
    (a) prompt 指令层：`crates/core/src/context/compaction.rs:929`
    `"Preserve exact identifiers, file paths, commands, decisions, constraints,
    pending asks, and tool outcomes."`（较 #222714 更宽）；(b) 结构化层：
    `compaction.rs:548` `pub(super) fn collect_verbatim_quotes(` +
    `compaction.rs:51` `const COMPACTION_VERBATIM_TOTAL_TOKEN_BUDGET: usize =
    16_000`，verbatim_quotes 为结构化预算字段跨 checkpoint carry（单 owner，
    无 multi-checkpoint merge 重建丢路径）。
  - **处置**：无需改（已双层持）。**day-one 条款**：若未来引入 multi-checkpoint
    merge 重建 section 路径，须在当前 model 与 quote budget 内为 file-operation
    section 预留空间，不改 context-limit 处理。
  - 互链：12-09 e073bdd4a6 / 12-10 #216998 / 12-12 #218793 / 12-14 #220092。

- **#3 #222445 keep the prompt prefix stable after a model switch — 需立项
  （day-one 备忘：`(B)/(K)/prefix-stability` 续扩）**
  - OpenClaw 修复语义：model switch 时 sizing history 与 prompt admission 用了
    不同的 prompt series 决策导致 prefix 跳变；FIX 同一 prompt series 决策 +
    switch 前从 request view 退 stale update（retry 未答 request 时不动 live
    update）+ warm 用 recorded source prompt boundary + 保 active series +
    早期 retirement 仅限 typed prompt update。
  - **Napaxi ground check（HEAD 复证）**：无 runtime model switch 路径——
    grep `fn switch_model` crates/ 仅 `crates/core/src/types/mobile.rs:38`
    `/// Allowed models for switch_model validation.` 一条注记（`allowed_models`
    为验证占注，无消费实现）；provider 由 config 固定（`llm/dispatch.rs` 单层
    `LlmProviderRoute`），单 series 单 dispatcher sizing/admission 同源——
    无第二条 series 决策可背离。
  - **处置 / day-one 条款**：若未来引入运行时 model switch + sizing/admission
    分离路径，day-one 须采：同一 prompt series 决策（sizing 与 admission 同源）
    + switch 前从 request view 退 stale update（retry 未答 request 时不动
    live update）+ warm 用 recorded source prompt boundary 规划 cache read
    与 pinned prewarm + 保 active series、无关 fork 不动 + 早期 retirement
    仅限 typed prompt update。
  - 互链：12-11 #217746 / 12-12 #218997 / 12-13 #219694 / 12-14 #219137。

- **#4 #222464 keep idle prompt caches warm on every caching route — 需立项
  （day-one 备忘：`(B)/(K)/cache-pool` + `(J)/provider-pool` 续扩）**
  - OpenClaw 修复语义：idle prompt-cache keep-warm 仅跑 Anthropic Messages 与
    native OpenAI Responses 两路；FIX capability-driven（无 provider-ID 分支）
    扩到所有 cacheable route：transports 拥 prewarm request form
    （Responses 发 `prewarm`，Chat Completions 发 1-token cap；不能返回截短
    reply 的 route `returnsTruncatedOutput=false` 时 refuse）+ provider plugins
    拥 lifetimes（新 `resolvePromptCacheLifetimeMs` hook，Moonshot 自报 5min，
    cache-ttl resolve configured??observed??declared）+ Anthropic-format
    Completions 从 request markers 标 cache tier + thinking budget /
    forced tool choice / JSON response format prewarm 发出前 refuse +
    >16 output token ping 算 miss（idle summaries 豁免）+ Gemini 系统-only
    marker 不报 Anthropic tier；另修 OpenRouter Claude 第二 turn cache miss
    （#196527）。
  - **Napaxi ground check（HEAD 复证）**：grep
    `keep.?warm|prewarm|PROMPT_CACHE_PREWARM|resolvePromptCacheLifetime`
    in `crates/core/src/` 全零；`llm/cache_policy.rs` 只有 `CacheLayout` 断点
    策略（无 prewarm ping、无 lifetime 三态）；`web_search.rs:15 CACHE_TTL`
    是 web 搜索结果缓存非 prompt-cache。
  - **处置 / day-one 条款**：若未来引入 idle keep-warm ping + multi-route
    prewarm，day-one 须采：capability-driven（无 provider-ID 分支）+ transport
    拥 `PROMPT_CACHE_PREWARM_FORMS`（Responses prewarm / Chat Completions
    1-token cap）+ plugin 拥 `resolvePromptCacheLifetimeMs`（如 Moonshot 5min
    自报）+ cache-ttl 三态 `configured??observed??declared` + prewarm 发出前
    refuse `returnsTruncatedOutput=false` / forced tool choice / JSON response
    format / reasoning thinking budget + >16 output token ping 算 miss
    （idle summaries 豁免）+ Gemini 系统-only marker 不报 Anthropic tier。
    修 OpenRouter Claude 第二 turn cache miss（#196527）若复现应一并注明。
  - 互链：12-13 #219224 / 12-14 #220229。

- **#5 #222452 speed up repeat reads of long, compacted sessions — 需立项
  （day-one 备忘：`(J)/long-compacted-reader` 续扩）**
  - OpenClaw 修复语义：长 compacted session 每 repeat read 重新走全量；FIX
    仅对 unchanged message 与 seed 读复用 verified prefix + 保 completed-turn
    anchor 与 model byte budget + writes 与 compaction 时 revalidate。
  - **Napaxi ground check（HEAD 复证）**：`crates/core/src/session/store.rs:31`
    `read_record` Vec 整读 + `compaction.rs:1105`
    `pub(super) fn visible_history_from_state(` 内存切窗；无 verified-prefix
    cache / 无 unchanged-message 与 seed 读复用 / 无 completed-turn anchor /
    无 model byte budget / 无 writes/compaction revalidate。
  - **处置 / day-one 条款**：若未来持久化迁 DB + compacted-context-reader
    引入 prefix cache，day-one 须采：仅对 unchanged message/seed 读复用
    verified prefix + 保 completed-turn anchor 作为 cache 失效边界 + model
    byte budget + writes 与 compaction 时 revalidate。
  - 互链：12-09 #216972 / 12-10 #217486 / 12-13 #218069 / 12-14 #218080。

- **#6 #218281 keep saved MCP tool calls on the original operation — 需立项
  （day-one 备忘：`(M)/tool-restore` 续）**
  - OpenClaw 修复语义：restore chat 时 saved tool 调用未绑回原 operation；
    FIX 绑 saved tool names 到原 operation + 用当前 permissions/executor
    restore + 原 operation 不可验证时 refuse。
  - **Napaxi ground check（HEAD 复证）**：`crates/core/src/turn/orchestration/
    collected.rs:380` 持久 raw_history carry，completed tool results 不重跑；
    grep `saved.?tool|restore.?operation|original.?operation` 全零，无
    chat-restore 重跑 saved tool calls 层。
  - **处置 / day-one 条款**：若未来引入 chat-restore 重跑 saved tool calls，
    day-one 须采：绑 saved tool 到原 operation + 当前 permissions/executor
    verify + 原 operation 不可验证时 refuse。
  - 互链：12-08 #214987（同根延伸）。

- **#7 #4de9b108d7（上轮待落地项收口复证）— 已落地判定**
  - 上轮 workitem 记「compaction summary language 句待用户允许后落地」——
    **在本 base 49f3260 上该病灶态已不成立**：语言句已随 12-12 工单
    （2026121200121549273）#167 落 main。锚点复证：`compaction.rs:921`
    `pub(super) const COMPACTION_SUMMARY_LANGUAGE_DIRECTIVE` +
    `compaction.rs:937` 接进 `compaction_system_prompt()`（cold path 经
    `compaction_cold.rs` system_prompt 继承）+ `compaction.rs:1007` 接进
    `compaction_user_prompt()` + `compaction_assembly.rs:362` warm directive
    路径（注释明示与 `compaction_user_prompt` byte-equal 同位插入）+
    `compaction_warm_tests.rs:73` 测试断言。本 CR 不再改 compaction prompt。
  - **遗留专项（不夹带本 CR）**：`response_language` 显式注入 compaction
    prompt —— 语言句是 OpenClaw 逐字句、carry substring 镜像校验（#167 提交
    注释明示），显式注入会改写句面/新增第二处语言决策并破坏镜像校验，收益低，
    留独立后续工单。
  - 互锚：`docs/process-hosting-roadmap.md` §"11-13 续记"（prompt-cache prefix
    设计参照）。

以上 7 条全部为设计思路与边界规则备忘，不直接移植代码（OpenClaw MIT vs Napaxi
GPL-3.0-or-later，见 `THIRD-PARTY-LICENSES.md`）；本轮零生产代码改动。

## 7. 许可证

OpenClaw MIT vs Napaxi GPL-3.0-or-later（见 `THIRD-PARTY-LICENSES.md`）。仅借鉴设计思路
与边界规则，不直接移植代码；升级行动项逐项记入"重新实现"清单。
