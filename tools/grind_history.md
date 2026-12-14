# 网页刷图录像回归

用 Node 24+ 和安装了 opencv-python 的 Python，在仓库根目录运行。工具使用当前工作树的 web/grind/reader.wasm 和前端记账代码，不访问生产服务。

```powershell
.venv\Scripts\python.exe tools/grind_history.py "$HOME/Desktop/record/history/suite.json" --out "$HOME/Desktop/record/history/reports"
```

私有样本、抓包、物品表及对账结果保留在本机。suite.json 是录像列表，items.json 是以物品 ID 为键的英文名表。可用 --case 名称 选择一场，可重复指定。默认检查无遮挡的漏报、全程多报、角色等级和遮挡信号。加 --strict 后每一类事件的精确率和召回率都必须达到 99.9%，包括被遮住的事件。两种模式均保留全部漏报和多报明细。

| 本机样本 | 输入 | 检查范围 |
| --- | --- | --- |
| nov27 | 2560×1440 MP4，10 Hz，6753 帧 | 金币和物品，75 级 |
| 20261208-012826、013751、013822、014957（共用日期前缀） | 2802、63、3450、10606 张消息区裁图 | 金币、物品、经验与遮挡。首段从抓包恢复时开始计分 |
| dec08-idle | 770 张分钟全图 | 空闲误报和等级 |
| dec14、dec14-live | 3451 张无损全图及其 2632 张在线采样子集 | 金币、物品、经验与等级。两个模式分别计分，汇总只用全图一次 |

每条配置有 name、source（相对清单所在目录）、mode、frames（期望帧数）、truth（从客户端本地抓包回放提取的 [Unix 秒, mesos/loot/exp, 金额或物品英文名或经验, 数量] 数组）。可选 since 指定抓包覆盖起点，masked 是独立标注的被挡事件时间数组，level 指定期望等级。只在评分时使用账本与遮挡标注。与事件相差不超过 1.6 秒、同类型同数值同数量才能配对，按时间顺序逐条消耗，不能重复使用同一条结果。物品名按服务端唯一最近候选规则纠错，纠错明细在 resolved 字段。

- video 指定 hz、epoch。视频缺少绝对时间时，预先用唯一金额事件的时间差中位数对齐，之后固定时间轴。组队加成可分成多行，视频模式保留经验汇总供对照，不逐行匹配经验。
- crop 指定 base、origin、size，将 frames.jsonl 对应的 -n.png 消息区贴回参考背景。参考背景只用于定位，不能验证状态栏或消耗。
- full 仅读取 frames.jsonl 对应的 -full.png，不能验证采样间隙。
- png 使用连续编号和微秒时间戳，sampled 为真时跳过 _extra。用 grind_screen_parity.py 可直接对比一场 PNG 与客户端抓包。

新样本先固定抓包参考和可见性标注，再跑解码器。不要把采样帧数当成事件数，也不要将不可见事件计为命中。无历史数据的环境可运行 Rust 的 reader::notices 合成测试。
