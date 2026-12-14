# Session 管理

`mena sessions`（简写 `mena ss`）直接索引 Provider 自己保存的 Session，不会把
对话复制到 mena 数据库。

## 命令行

```sh
mena ss
mena ss --provider codex
mena ss --provider cursor --limit 20
mena ss --include-empty
mena ss --include-subagents
mena ss --json
mena ss rename codex:019f... "重构 Session catalog"
mena ss search "refactor" --limit 20
mena ss inspect codex:019f... --all
mena ss resume codex:019f...
mena ss export codex:019f... --out session.md
mena ss trash list
mena ss trash restore codex:019f...
mena ss --since-days 7
mena ss --include-archived
mena ss restore codex:019f...
mena ss relocate /old/project /new/project
mena ss relocate /old/project /new/project --yes "<token>"
```

为加快大型本地目录读取同时不把对话复制到 mena 数据库，`mena` 在
`$XDG_CACHE_HOME/mena/sessions-v3.bin`（或平台缓存目录）维护一个有界二进制
元数据与目录 mtime 缓存；未变化的 Provider 子目录会直接跳过重新解析，`mena ss search`
也会跨工作线程并发扫描对话文件。

`--provider` 支持 `claude`、`codex`、`cursor`、`gemini`、`goose`、`grok`、
`opencode`、`pi`、`omp` 和 `agy`；`goose` 没有本地 Session 目录，始终列出为空。
`--limit` 必须大于等于 1。Cursor、Grok 与 Antigravity (`agy`) 中没有消息或步骤的草稿默认隐藏，传入
`--include-empty` 后才会显示。Cursor 已归档的 Session 默认隐藏，传入
`--include-archived` 后才会显示。`--since-days N` 只保留最近 N 天（每天 86400 秒）内更新过的 Session。

根据原生元数据识别的 SubAgent 默认在交互列表、纯表格和 JSON 中隐藏。
`--include-subagents` 可以显示，列表内也可按 `a` 切换。先过滤再应用 `--limit`，
因此隐藏的 SubAgent 不占用数量限制。

识别依据是 Codex 的 `session_meta.payload.source.subagent`、OpenCode 的
`parentID`、Cursor 的 `isSubagent`（原生列或 JSON header），以及 Antigravity 的
`parent_conversation_id` / `nesting_depth`。交互列表新增独立的
`Type` 列，子会话显示 `[SubAgent]`，其他行显示 `-`；纯表格在标题前加标记。
详情会在有记录时展示父 Session ID。Codex 的 fork 本身不代表
SubAgent，不会根据标题或时间猜测类型。没有已识别标记的 Provider 继续保留原有行。
Claude 嵌套的 `subagents/` transcript 共用父 Session ID，不能独立恢复，即使开启
此选项也不会作为单独 Session 列出。

已保存 Session 的 Target 格式是 `provider:session-id`。只有在结果唯一时，才允许
省略 Provider 或使用 ID 前缀。

`mena ss rename` 设置 mena 自己保存的显示标题，不会改写 Provider 的 Session 文件。
只含空白的标题会去掉 overlay，恢复 Provider 原生标题。overlay 写在
`~/.config/mena/session-titles.toml`（若设置了 `XDG_CONFIG_HOME`，则为
`$XDG_CONFIG_HOME/mena/session-titles.toml`）。删除 Session 时会一并清掉对应
overlay 条目。

## 交互式浏览器

详情按需加载，因此打开大目录时不会预先解析所有对话。`--list` 直接输出纯表格，
不打开全屏浏览器。同一次运行中通过 `1`–`4` 切页后，查询、选中项、分组、
目录展开、面板焦点与 SubAgent 开关都会保留；按当前页面自己的数字不会重置。
这些浏览状态不写入磁盘。

| 按键 | 操作 |
|---|---|
| `↑` / `↓`、`j` / `k` | 在可见行之间移动 |
| `PgUp` / `PgDn`、`Home` / `End` | 翻页或跳到边缘 |
| `/` | 过滤 Target、Provider、项目和标题；Enter 关闭输入框 |
| `m` | 搜索对话内容：Enter 启动可取消的扫描，停在第一处命中并以第二行显示片段 |
| `g` | 切换平铺或按项目分组 |
| `a` | 显示或隐藏已识别的 SubAgent Session |
| `Space` | 切换当前行的删除标记 |
| `Enter` / `i` | 打开选中的 Session（或展开分组头） |
| `t` | 重命名选中的 Session（Enter 保存，Esc 取消） |
| `y` | 复制原生恢复命令到剪贴板 |
| `r` | 使用 Provider 原生 CLI 恢复 |
| `R` | 交接（handoff）给另一个已安装的 Agent |
| `d`，再输入小写 `y` | 把选中的 Session，或所有已标记的 Session，移入 mena 回收站 |
| `f` | 切换时间过滤：全部、1 天、7 天、30 天 |
| `?` | 显示完整键位浮层 |
| `2` / `3` / `4` | 跳转到 Skills / MCP / Memories |
| `q` / `Esc` | 退出（存在标记时 `Esc` 先清空标记） |

标记不会锁定浏览器：所有操作仍作用于选中行，`d` 只是把删除对象从选中行换成
整个标记集合。头部以常驻徽章展示已提交的状态——时间过滤、项目分组以及标记数
（存在标记时），状态消息滚走也不会丢失当前过滤信息。受运行中 Agent 保护的
Session 仍会拒绝删除；批量删除时受保护的 Session 会被跳过并提示，而不是阻断
整批删除。

底部独立一行常驻显示 `[a] SubAgents on/off`，即使出现状态消息，也不会遮住开关。
窄终端也保留 `Type` 列，标题截断时仍能看出是不是 SubAgent 会话。

列表使用紧凑 Target（`provider:ID 前 8 位`）以留出标题空间；详情视图、删除确认、导出、剪贴板内容与 `--json` 输出始终携带完整的 `provider:session-id`。对话搜索的命中片段以淡色第二行显示，不改写原标题。全文搜索每步读取 64 KiB，
块之间可按 Esc 取消；超过 64 MiB 的文件计入加载失败并继续扫描。字段过滤接受完整
`provider:session-id`，以空白分隔的查询词必须全部匹配。按项目分组时，每个分组头会以整行宽度显示完整项目路径。

详情视图按键：

| 按键 | 操作 |
|---|---|
| `↑` / `↓`、`j` / `k` | 滚动详情，不改变外层列表选择 |
| `PgUp` / `PgDn`、`Home` / `End` | 在对话内翻页或跳转 |
| `Shift+↑` / `Shift+↓` | 在用户与 Assistant 消息之间跳转 |
| `Tab` / `Shift+Tab` | 选中并高亮下一条 / 上一条可见消息 |
| `f` / `F` | 从选中消息分叉 / 强制上下文分叉；小写 `y` 确认 |
| `s` / `S` | 显示仅对话 / 完整记录 |
| `/` | 在对话中搜索；`Enter` 保留、`Esc` 取消 |
| `n` / `N` | 搜索后跳转到下一个 / 上一个匹配 |
| `c` / `x` | 按当前预览范围复制 / 导出 Markdown |
| `t` | 重命名当前 Session 并返回列表 |
| `y` | 复制原生恢复命令到剪贴板 |
| `r` | 恢复当前 Session |
| `R` | 交接（handoff）给另一个已安装的 Agent |
| `Esc` / `q` | 返回列表 |

仅对话导出以 `-conv.md` 结尾，完整导出以 `-full.md` 结尾；两种范围都会保留
元数据和按模型汇总的用量。

## 从消息分叉新对话

在详情内按 `Tab` / `Shift+Tab` 选择可见消息，整条消息会显示高对比蓝底、亮色文字，
左侧边框也会出现蓝色竖线标记。`f` 打开确认框，
显示分叉位置及方式；小写 `y` 执行，`Esc` 取消。`F` 强制使用上下文方式。
消息选择与滚动独立，不会改写原 transcript。

- **原生分叉**：选中 Codex 已完成 turn 的最后一条 Assistant 消息时可用。
  mena 通过 [Codex `thread/fork`](https://learn.chatgpt.com/docs/app-server) 的
  `lastTurnId` 复制至该 turn，保留原生历史和必要元数据、排除后续 turn，再用
  `codex resume` 打开新的 ID。本机协议 schema 必须明确支持 `lastTurnId`；
  旧版本会拒绝操作并提示改用 `Shift+F`。请求限时 15 秒，不请求模型生成新 turn。
  原生附件遵循 Codex 自己的分叉语义。
- **上下文分叉**：任意已加载消息都可作为截断位置，只把截至该消息的历史前缀
  （包含之前的工具和系统记录）交接给新建的 Claude、Codex 或 OMP 对话。
  若原 Provider 属于上述目标且已安装，优先使用它，否则打开目标选择器。
  不调用 OMP 的整会话导入器，不复制完整 Session 的 token/成本汇总。
  这种方式传递上下文，不保留 Provider 的原生对话结构。

两种方式都创建独立对话，不改写原会话；不会回滚工作区文件，也不会恢复历史工具
或进程状态。上下文文件为私有临时文件，目标进程退出后删除。
Codex 分支以第一条 `session_meta` 标识自身，即使包含父会话元数据，也会独立成行、
独立删除；详情在有原生记录时展示父 Session ID。

## 换 Agent 继续

大写 `R` 会保留小写 `r` 的原生恢复语义，并打开目标选择器。界面只展示已安装且
存在受支持路径的目标 Agent。

| 来源 Session | 目标 | 迁移方式 |
|---|---|---|
| Claude Code | Oh My Pi | 原生 `omp --from-claude` 导入 |
| Codex | Oh My Pi | 原生 `omp --from-codex` 导入 |
| 其他到 Claude、Codex 或 OMP 的跨 Agent 路径 | 所选目标 | handoff 后新建 Session |

OMP 的导入参数仍会打开 OMP 自己的来源选择器，因为其 CLI 不接受 mena 已选中的外部
Session ID 或路径。mena 会提示需要再次选择的来源 Target。OMP 会生成自己的新
Session；mena 绝不会把 Claude 或 Codex ID 传给 `omp --resume`。

handoff 会加载有界的完整对话，在记录的项目目录中写入临时 Markdown；Unix 下权限为
`0600`，目标进程退出后自动删除。目标获得的是持久化上下文，而不是实时运行状态：
Tool 结果、进程、权限、hook 和未提交工作区状态都必须重新核验。来源 Session 保持
不变。

## 持久化指标

根据 Provider 原生记录，详情可展示耗时、首 Token 延迟、Token 明细、成本、结束
原因、重试次数和结构化错误。工具调用可展示原生状态、耗时、退出码和错误。

缺失字段直接省略。mena 不会根据公开价格估算成本，也不会在 Provider 未持久化时
为单次 Tool 调用推算 Token。

## JSON 输出

`mena ss --json` 输出稳定的目录字段：

```json
{
  "target": "codex:019f...",
  "agent": "codex",
  "session_id": "019f...",
  "is_subagent": false,
  "parent_session_id": null,
  "title": "Refactor session catalog",
  "project": "/work/mena",
  "log": "/home/me/.codex/sessions/...jsonl",
  "started_at": "2026-08-12T08:00:00Z",
  "updated_at_unix": 1786500000
}
```

`title` 是展示用标题：若有 mena overlay 则用 overlay，否则用 Provider 原生标题
或首条消息预览。目录记录中不存在的字段不会被虚构出来。
`is_subagent` 表示原生元数据是否明确标记为 SubAgent；`parent_session_id`
有记录时为原生 SubAgent 或分支的父 Session ID，否则为 `null`。

## 安全与运行中 Session 关联

恢复命令始终以“程序 + argv”构造，不经过 Shell；启动前还会确认所选项目目录仍然
存在。
跨 Agent 启动同样不经过 Shell。handoff 文件保持私有、非持久化，也不会写入任何
Provider 的 Session 存储。

绿色 active 标记只接受精确的 Provider 原生证据：

- Claude Code 的运行时元数据必须同时匹配 PID、进程启动时间、项目和 Session。
- Grok 读取 `$GROK_HOME/active_sessions.json`（默认 `~/.grok`），要求 PID 匹配；
  该文件若记录了 cwd，还须与活进程一致。文件缺失或过期时，退回“进程只打开一个
  已收录 Session 目录内的文件”（Linux 用 `/proc`，macOS 用 `lsof`）。权威对话
  `updates.jsonl` 常常并不在打开文件之列。
- Pi 与 Oh My Pi 要求运行进程只打开一个已收录的原生对话文件（Linux 使用
  `/proc`，macOS 使用 `lsof`）。
- 恢复参数只能证明进程启动时的 Session，因为 Agent 可能不重启就切换 Session。

项目相同、时间接近或“最近更新”都不能建立精确关联。证据缺失或有歧义时，不会把
任何 Session 标成 active，但删除仍会对该 Provider 的目录执行 fail-closed 保护。
SubAgent 显示开关只影响展示；隐藏的 Session 仍保留在安全目录中，用于运行关联
和删除保护。

删除会把原生文件移到 mena 配置目录下的 `trash/sessions`，并写一份 `session.json`。`mena ss restore` 放回一条记录，且不会覆盖已经存在的路径。Cursor 索引行会先抄进这份清单再删除。新清单保留原生行的全部列与 SQLite 值类型，
包括 `isSubagent`；恢复遇到同键记录会报错并保留回收站条目，不会静默忽略或覆盖。
旧清单只能恢复当时记录下来的字段。

`mena ss relocate` 在 Claude Code 的项目目录改名后搬走对应存储。先预览并打印确认令牌；确认后会先复制备份，再改目录名，并且只改顶层的 `cwd` 和 `projectPath`。符号链接、已存在的目标、最近一分钟写过的文件，以及编码后落在同一个 Claude 目录的两条路径，都会被拒绝。

删除还会拒绝：

- 不在当前目录中的 Session；
- 不安全的 ID 或路径穿越；
- 规范路径或嵌套符号链接逃出 Provider 根目录；
- 被运行中 Agent 保护的 Session。批量删除会跳过受保护的 Session 并提示，
  而不是中止整批操作；受保护的 Session 永远不会被删除。

导出使用原子创建、不覆盖已有文件，并在 Unix 下使用 `0600` 权限。

## Grok Session

Grok 把每个 Session 存在 `$GROK_HOME/sessions` 下，按百分号编码的工作目录分组
（未设置 `GROK_HOME` 时根目录是 `~/.grok`）。编码名超过 255 字节时改用
slug+hash，并在组目录里写 `.cwd` 记录原路径。

```text
$GROK_HOME/sessions/<percent-encoded-cwd>/<session-id>/
  summary.json
  updates.jsonl
```

有 `updates.jsonl` 的目录会进入目录；只有 `summary.json` 的草稿默认隐藏，传入
`--include-empty` 后才会显示。项目路径优先 `summary.json` 的
`info.cwd`，其次组目录 `.cwd`，再其次解码组目录名，绝不会把百分号编码名当作
项目。组级 `prompt_history.jsonl`、根级 `session_search.sqlite`，以及 Session
目录内的 `subagents/` 元数据都不会单独成行。Grok 把子 Session 放在正常的 UUID
目录树里，那些目录会作为独立行出现。

恢复命令是 `grok --resume <session-id>`，只用目录里的 UUID，不用标题，也不用
`-c` / `-s`。删除只拆该 Session 目录整棵树，不改 `session_search.sqlite`，也不
碰 `$GROK_HOME/worktrees` 或 `worktrees.db`。Grok 自己的 `grok sessions search`
在它重建索引之前可能暂时是脏的。

Token 只取文件里已经写死的 `turn_completed.usage` 字段。`costUsdTicks` 不会被
换算成美元。

## Antigravity (`agy`) Session

Antigravity CLI 将会话索引保存在
`~/.gemini/antigravity-cli/conversation_summaries.db`，各会话文件分布在：

```text
~/.gemini/antigravity-cli/
  conversation_summaries.db
  conversations/<session-id>.db
  presence/<session-id>.lock
  brain/<session-id>/.system_generated/logs/{transcript.jsonl,transcript_full.jsonl}
```

`mena` 仅收录 CLI 会话（`app_data_dir = 'antigravity-cli'`），默认隐藏
`step_count = 0` 的草稿（需传入 `--include-empty`），并根据
`parent_conversation_id` / `nesting_depth > 0` 识别 SubAgent。详情优先在读取上限内
解析 `transcript_full.jsonl`，提取 `<USER_REQUEST>` 用户原始输入并累加
`PLANNER_RESPONSE` 中的持久化 Token（`input_tokens`、`cache_read_tokens`、
`output_tokens`）。运行中进程关联支持打开的 `presence/<id>.lock`、`brain/<id>/...`
、`conversations/<id>.db` 文件描述符以及 `--conversation` / `--resume` / `-r`
参数；无法确认具体会话时按 fail-closed 保护整个 Provider。恢复命令为
`agy --conversation <session-id>`；删除会将 `brain/<id>/`、`conversations/<id>.db*`、
`presence/<id>.lock` 以及快照后的 `conversation_summaries` /
`conversation_parents` 行移入 mena 回收站，支持通过 `mena ss restore` 完整还原。
