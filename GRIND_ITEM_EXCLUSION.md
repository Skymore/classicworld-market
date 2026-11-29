# 刷图收益：物品排除（不计价）

按 SDD 写的规格：需求 → 设计 → 任务，随代码一起评审。实现说明的摘要在 `GRIND_TRACKER.md` 的「物品排除（不计价）」一节。

## 需求

基线：`3cc227f`（采集器 v0.8.21，`REPLAY_VERSION` r17-2026-11-27）。2026-11-29 评审通过。

### 背景

刷图期间拾到的每件物品都按市价计入收益，用掉的每件消耗品都按商店价 / 成交中位计入成本，玩家没法按物品跳过（`grind_tracker.Tracker.value`）。「掉落物按」只能一次管所有物品。常见的不准：

- 自己留着用的东西（自己打的药水、任务材料）不会卖，却被算成收入。
- 量大卖不动的东西把收益虚抬。
- 不花钱的消耗（自己打来、别人送、任务奖励的药水）用掉时按价格算成本。
- 同一种药水拾到时算收入、吃掉时又算成本，玩家想让它两边都不算。

### 用户故事

1. 把「红药水」设成掉落不计价，自己抽到的药不再虚抬收益。
2. 把「白药水」设成消耗不计价，自己打来的药用掉不算成本。
3. 在实时页的掉落和消耗清单里点一下就能排除某件物品，不用去找物品编号。
4. 被排除的物品仍然列在清单里（显示数量，标「不计入」）。
5. 在设置里看到并管理所有被排除的物品，可以一个个恢复。
6. 在一台电脑或网站上设的列表，在另一台上也生效。

### 功能需求

| 编号 | 需求 |
| --- | --- |
| FR-0 | 物品排除默认关，在设置页默认折叠的「高级」区里用开关 `exclude_enabled` 打开（同事 review 意见：普通用户界面不变）。关着时实时页不显示眼睛按钮，两个列表保留但不生效（按完整金额）；打开后同样的列表立即生效。开关跟账号同步。 |
| FR-1 | 设置里有两个独立列表：掉落不计价（`exclude_loot`）、消耗不计价（`exclude_used`），按物品 ID，各最多 **100** 件。同一件物品可以只在一边，也可以两边都在。 |
| FR-2 | 掉落不计价的物品按 0 计入掉落价值、净收益、每小时净收益、收益曲线、分段统计和绩效积分；不触发高价掉落提醒。 |
| FR-3 | 消耗不计价的物品按 0 计入消耗成本、净收益和收益曲线；剩余数量和可用时间照常。 |
| FR-4 | 被排除的物品照样显示在清单里：数量不变，金额位置显示「不计入」，排在计价物品后面。 |
| FR-5 | 客户端实时页的掉落和消耗清单里，每行可以一键切换「不计入 / 计入」。装备按物品 ID 整类排除。 |
| FR-6 | 开关打开后，设置页「高级」区在开关下面列出两个列表的物品（图标 + 名称），可以逐个移除；网站的刷图设置页同样可以移除。按名称搜索添加放到以后。 |
| FR-7 | 改动立即生效：当前这一场整场按新列表重算（包括改动前拿到的），最多 5 秒内更新。 |
| FR-8 | 两个列表跟账号同步（`grind_settings_sync`）。 |
| FR-9 | 每一场结束时把当时生效的两个列表记在这一场的记录里；之后再改列表，已结束的记录不重算。 |
| FR-10 | 匿名上传到网站的地图统计（刷图实测、排行榜）不受排除影响，始终是完整金额。 |

非功能：不增加采集线程负担（不在每个 tick 读文件）；账本原始记录不动，可以随时恢复；新旧客户端互相兼容；界面中英双语（`tr()`）。

### 不做什么

单件装备排除；按分类批量排除；自定义单价；金币收入和「花掉的金币」；经验、击杀、掉落率等非金额统计；服务器和数据库结构。

### 验收标准

- AC-1 掉落不计价后 `item_value`、`net` 相应减少；行仍在 `loot` 里，数量不变，`excluded=True`，`basis='不计入'`，排在最后。
- AC-2 消耗不计价后 `consume_cost` 为 0、`net` 相应增加；`consumables` 里仍有这一行。
- AC-3 两个列表互不影响。
- AC-4 移出列表后金额与从未排除时完全一致。
- AC-5 被排除的高价掉落没有 `notable` / `alert`。
- AC-6 被排除的基础掉落不计入 `basic_value`。
- AC-7 `settings.json` 里的非法值被丢弃或截断，不影响其他设置。
- AC-8 账号同步双向生效，非法值被拒绝。
- AC-9 结束的记录带 `excluded`；之后改列表金额不变；重建和重价也用记录里的列表。
- AC-10 `queue_upload` 的分段是完整金额。
- AC-11 前端类型检查通过；实时页切换后几秒内数字更新；`web/tests/grind-exclusion.e2e.mjs` 通过（默认没有眼睛按钮；「高级」默认折叠，打开开关后出现眼睛按钮；眼睛按钮写入两个列表、被排除的行显示「不计入」并排在最后、设置页可移除；关掉开关后列表不再生效）。
- AC-12 `exclude_enabled` 默认 `False`；关着时列表保留但金额与没有列表时相同、行上没有 `excluded`；关着时结束的一场快照为空列表；打开后同样的列表立即生效。

### 已确认的决定

| 问题 | 决定 |
| --- | --- |
| 历史记录要不要重算 | 不重算，每一场单独记录（FR-9） |
| 公共地图统计 / 排行榜 | 不受影响（FR-10） |
| 默认排除项 | 不预置，两个列表默认为空 |
| 列表上限 | 100（账号里的刷图设置整体限 8192 字节） |
| 按名称搜索添加 | 以后再做（客户端读不到网站的物品目录） |
| CR | 生成 patch 和 MR 说明，由同事 review 后合并 |

## 设计

### 方案概要

排除只是估价时的一层过滤：账本（`run.ledger`）不动，`Tracker.value()` 在算金额时把被排除物品的单价当 0。进行中的一场用设置里的最新列表；一场结束时把列表拷一份快照存进这一场，之后的重建和重价都只用快照。

| 决定 | 理由 | 放弃的做法 |
| --- | --- | --- |
| 估价时过滤，不改账本 | 随时可以恢复；当前这一场里改动之前拿到的东西也能一起重算；采集线程没有额外工作 | 记账时丢掉记录：改了列表就恢复不回来 |
| 结束时冻结快照，存在 `Run` 和记录里 | 历史不重算、每场单独记录 | 给设置变更记带时间的日志：更复杂 |
| `value()` 加 `excluded` 参数 | 匿名地图统计传空集合得到完整金额；实时和历史传这一场自己的列表 | 算两遍再相减：容易和分段、曲线对不上 |
| 只存物品 ID，每个列表最多 100 项 | 账号里整份刷图设置上限 8192 字节（`accounts.rs` `valid_grind_settings`），两个列表约 1.6 KB，不用改服务器 | 连名称一起存：会碰到上限 |

### 设置与数据模型

- `grind_tracker.DEFAULTS` 加 `exclude_enabled=False`、`exclude_loot=[]`、`exclude_used=[]`；`EXCLUDE_LIMIT = 100`。`Tracker.current_exclusions()`：开关打开时取设置里的两个列表，否则 `NO_EXCLUSIONS`；`exclusions()`（进行中）和 `snapshot()`（结束时）都经过它。
- `exclusion_ids(value)`：只保留 `1 <= id <= 9_999_999` 的整数（bool 不算），去重、排序、截到 100 项。`load_settings` 和 `GrindService.save_settings` 都用它清洗。
- `Exclusions(loot: frozenset, used: frozenset)`，`NO_EXCLUSIONS` 为空。
- `Run.excluded`：`None` 表示还在进行、跟随设置；结束后为 `{'loot': [...], 'used': [...]}`。随 `to_json` / `from_json` 保存（`current.json`、更新交接）。
- `Tracker.exclusions(run)`：有快照用快照，否则用设置。`Tracker.snapshot(run)`：结束时取当前设置。

### 金额计算

所有金额都从 `value()` 返回的 `rows` 里取 `amount`，把被排除的 `amount` 置 0 就同时覆盖合计、每小时净收益、曲线（`rate_history`）、时间线（`timeline`，积分的输入）和 `basic_value`。

- `value(run, excluded=None)`：被排除的行 `unit, label = 0, '不计入'`，不算「等待价格」；`rows` 结构 `(entry, unit, label, amount)` 不变。仍然 `prices.want` 它们的价格，恢复计价后立刻有数。
- `summarize()`：掉落行和消耗行加 `excluded`；被排除的掉落 `notable=False`、`alert=False`、`priced=False`；两个清单都把被排除的排在最后；记录加 `excluded` 和 `item_names`（两个列表里物品的名称，给设置页用）。
- `queue_upload()`：`self.value(run, NO_EXCLUSIONS)`，匿名分段始终是完整金额。
- 不变：`finds()`、`drop_view()`（只是展示）、金币和花掉的金币。

### 历史

| 入口 | 改法 |
| --- | --- |
| `Tracker.finish()` | `summarize` 之前 `run.excluded = self.snapshot(run)`；被 `keep` 暂存、后来重新结束或被 `absorb` 合并的一场，在最后一次结束时重新取快照 |
| `grind_replay.replay_once` | 重建用的设置清空两个列表；读取每条旧记录的 `(角色, 开始, 结束, excluded)` 传给 `replay_group` → `ReplayTracker(saved=...)` |
| `ReplayTracker.snapshot` | 找覆盖 `run.started_at` 的旧记录（与 `pieces_of` 一样容差 5 秒），用它的快照；找不到或旧记录没有这一项时用空列表 |
| `grind_replay.reprice_history` | 被排除（行上 `excluded` 或在记录的 `excluded` 里）的掉落行和消耗行不重新定价、金额为 0，再算合计和 `basic_value` |
| `grind_reconcile.apply_pending` | 合并的是进行中的一场，跟随设置，不改 |

`REPLAY_VERSION` 改为 r18-2026-11-29，采集器 v0.8.22：估价规则变了（AGENTS.md：改了刷图记账规则发版前要改），更新后重算 30 天的记录，结果里带上 `excluded` 字段；列表为空时金额与之前相同。

### 账号同步

`grind_settings_sync.SHARED` 加两个键；`valid()` 对 `EXCLUSION_PATHS` 要求是 list、长度不超过 100、元素是 1～9,999,999 的整数，不合法的整个忽略。合并规则不变（整个列表算一个设置做三方合并）。服务器不改：共享设置顶层键从 14 个变 16 个，总大小远低于 8192 字节。旧版客户端不认识这两个键，会忽略。

### 前端

| 文件 | 改动 |
| --- | --- |
| `frontend/desktop/grind.ts` | 类型加可选字段；`exclusionChange()` 生成加入 / 移出某一项后的新列表 |
| `frontend/desktop/grind-live.tsx` | `LiveView` 可选的 `onExclude`：传了才在行尾显示眼睛按钮（客户端）；不传（网站实时页、分享页）只显示「不计入」 |
| `frontend/desktop/grind-page.tsx` | 传 `onExclude`，用已有的 `save()` 保存；页面每秒轮询，tracker 最多 5 秒内发布新数字 |
| `frontend/desktop/grind-settings.tsx` | 新增默认折叠的「高级」区（`details.grind-advanced`）：开关「物品排除」；打开后下面两组物品标签，点 × 移除；名称取当前和最近记录的 `item_names`，没有就显示 `#ID` |
| `frontend/src/components/grind-run.tsx` | 历史 / 网站记录详情里被排除的行显示「不计入」并排在最后 |
| `frontend/desktop/overlay-card.tsx` | 悬浮窗的拾取行显示「不计入」 |
| `style.css`、`grind-settings.css`、`grind-live.css`、`scripts/live-css.py` | 样式；`excluded` 加入网站样式的类名清单 |

构建产物 `desktop_ui/`、`web/react/` 不在本 CR 里，由站长发版时生成。

### 风险

| 风险 | 对策 |
| --- | --- |
| 采集线程变慢 | 每条账本只多一次 frozenset 查找；设置仍按 mtime 重载 |
| 重建时快照对不上 | 用空列表，结果与以前的重建一致；`apply_results` 对对不上的记录本来就不覆写 |
| 公共统计被个人排除影响 | `queue_upload` 显式传 `NO_EXCLUSIONS`，有测试 |
| 关了「显示收益」的分享里仍有 `excluded` | 只有物品 ID，不带金额；要隐藏需在服务器 `grind_runs.rs` 的 `MONEY` 里加一项，放到后续 |

## 任务

后端先写测试、再写实现。

- [x] T1 设置：`DEFAULTS` 加 `exclude_loot` / `exclude_used`，`EXCLUDE_LIMIT = 100`，`exclusion_ids()`，`load_settings` 清洗（FR-1，AC-7）
- [x] T2 模型：`Exclusions` / `NO_EXCLUSIONS`，`Run.excluded`（`to_json` / `from_json`），`Tracker.exclusions()` / `snapshot()`（FR-9）
- [x] T3 估价：`value(run, excluded=None)`；`summarize()` 行上的 `excluded`、排序、`notable` / `alert`，记录上的 `excluded` / `item_names`（FR-2～4、7，AC-1～6）
- [x] T4 公共统计：`queue_upload` 用 `NO_EXCLUSIONS`（FR-10，AC-10）
- [x] T5 冻结与历史：`finish()` 取快照；`ReplayTracker.snapshot`；重建时清空列表；`reprice_history` 认快照（FR-9，AC-9）
- [x] T6 账号同步：`SHARED`、`valid()`（FR-8，AC-8）
- [x] T7 桌面保存：`GrindService.save_settings` 校验（FR-1）
- [x] T8 前端类型：`grind.ts`、`grind-run.tsx`
- [x] T9 实时页切换：`LiveView` 的 `onExclude`，`grind-page.tsx` 调用 `save`（FR-4、5、7）
- [x] T10 设置页列表（FR-6）
- [x] T11 只读展示：`grind-run.tsx`（历史与网站详情）、`overlay-card.tsx`（FR-4）
- [x] T12 样式：`style.css`、`grind-settings.css`；`grind-live.css` 只追加本功能的两条规则（见 MR 说明）
- [x] T13 文档：`GRIND_TRACKER.md`、本文件
- [x] T14 验证：相关 Python 单元测试；`tsc` 检查 site 和 desktop；新增 `grind-exclusion.e2e.mjs`；回归 `grind-combat`、`grind-history`、`grind-settings`、`mobile-viewport` e2e 和 `web/tests/*.test.mjs`
- [x] T15 构建产物：在 Windows 上 `pnpm build` 与 `vite build -c vite.desktop.config.ts`，`desktop_ui/`、`web/react/` 随分支提交（AGENTS.md 第 16 条）
- [x] T16 review 意见：放进设置「高级」，加开关默认关（FR-0，AC-12）
- [ ] T17 CR：同事 review 后合并
