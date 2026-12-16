# Windows 客户端采集和离线验证

## OneBanana 独立 Rust 测试版 v0.8.41

- 接收路径以二进制地址匹配进程和连接，兼容 IPv4 映射地址。持有 TCP 表缓冲区，补充源连续处理 32 个包后非阻塞检查原始套接字。探针比较四种 IPv6 回环绑定和解析前的固定标记。本机仍未收到 ::1 双向被动载荷。加速器若能明确指定游戏入口，可使用固定回环转接。两级代理和备用入口仅用本机合成数据验证。
- r30 对原时间精度内的相邻场次进行边界校正。区分经过完整重放的旧记录与仅补全身份的旧记录。r7 前的历史版本核对保留当前补记及旧口径差额，按旧规则一致不表示新规则合计相同。早期独立分段只作核对。回放复用连接状态，并按已知录像结构读取服务端帧，非标准格式仍走通用解析。


- 双栈本机转接通过可选 dual_stack 开启。只接受游戏进程持有的连接，只转到配置的固定本机端口。入口绑定原子化，停止后只维持当前连接的转发。被动模式下，网卡变化会触发独立 Packet Monitor 会话重建。原始 IPv6 无 IP 头时仅在 SYN 或可能的握手处按限速重查 TCP 表，仍要求唯一归属。
- 历史修复 r29 记录有符号差额和核对依据。旧 SQLite 摘要按 grind_replay.replay_group 的五秒节拍和 grind_tracker.bridge_exp 的跨连接规则核对，单独标记手动暂停期间的重连经验。实时与普通录像仍排除该项。用按角色排序的场次索引筛选候选，时间重叠及同起点判断不依赖收益。旧摘要仍可读，源库只读。
- 云端扫货按当前轮次、租约和剩余预算检查。写入本机结算日志后才能发送购买操作。恢复只上报原结果，不进行第二次操作。设备级互斥锁避免并行上报，服务端明确确认后才移除记录。
- 双栈测试和模拟云接口均可离线运行。未使用真实账号进行交易。商用加速器是否允许单独指定代理入口、能否确认游戏进程归属以及是否使用外层加密，仍需分环境确认。


[本机使用说明](client-rust/desktop/README.md) 记录本机兼容性结果及缺口。新入口在 `client-rust/desktop`，依赖传输库时关闭默认的 Python 适配层。Winsock 和可选的系统 Packet Monitor 独立会话输出到同一条连接状态机，无需 WinDivert。只有进程所有权确认的流才进入解码。新 SYN 触发所有权刷新，不缓存未确认的载荷。协议、背包、账本、重算、读屏、上传、更新和 Win32 窗口分别放在独立模块。既有 Python 包保留供兼容性对照。

从仓库根目录用 PowerShell 7.2 以上版本运行以下命令。打包前同步主分支和 scanner，输出目录放在仓库外。

```powershell
cargo test --locked --release --manifest-path client-rust/desktop/Cargo.toml
cargo clippy --locked --manifest-path client-rust/desktop/Cargo.toml --all-targets -- -D warnings
./client-rust/build_preview.ps1 -OutputDir "$env:TEMP/onebanana-038"
```

三个本地验收测试需额外输入。CW_TEST_PREVIEW_ZIP 仅传入本机刚构建的可信测试包绝对路径，测试会解压并启动其中的隐藏窗口自检，校验正确与错误的启动信号。CW_OFFLINE_REFERENCE 传入私有摘要索引路径，索引是包含 path 和 cases 的数组。每个 case 的 indices 为原会话文件内的服务端与客户端索引，digest 为独立参考解码产生的分方向 SHA-256。私有文件和索引不入库。正式清单没有独立 Rust 项时只查询版本。浏览器和服务器构建不变。

### v0.8.39 设备授权、扫货与实时明细

- account 处理浏览器授权、回环回调校验和本机凭据保护。cloud 异步刷新设备和扫货状态，watch 仅转发关注页所需请求。WebView2 通过请求拦截区分主界面与嵌入页，两者不监听固定 TCP 端口。登录时临时打开本机回调端口。
- buyer、checkout、priority 和 purchase 处理本机同意、租约、规则、优先目标与结算。普通扫描不购买。diagnostics 处理限时只读会话。services 处理历史、对比、分享、反馈与标定。实际联网、购买和授权边界见包内说明。
- 回放版本 r28-2026-12-15。wire 处理缺少 SYN 时分片到达的握手。repair 核对历史分段。details、party 与 timeline 维护有界的实时明细，回放汇总和批量修复省略实时图表，恢复摘要通过单个后台写任务保存。
- --self-test 用隔离数据加载原版 React 主界面与悬浮窗。可将 CW_UI_TEST_DIR 设为本机空目录，输出 scan、settings、live、history、run、sweep、account 七张 PNG，CW_TEST_LINKED=1 可显示模拟授权态。--check-loopback 检查 16 条主动转接路径。纯被动 IPv6 回环仍有缺口。未验证特定商业加速器。
- 保留 Python 版作离线对照。没有发布正式版或更改网站服务。

### v0.8.38 旧版界面

- 使用仓库已有 desktop_ui 页面、语音与样式，按 web/react/.vite/manifest.json 打包本地客户端页。WebView2 从内存接收资源，不开启 HTTP 监听端口。仅固定本地主文档可调用原生接口。外部页面保留原版 iframe 限制，不能访问 Rust 调用接口。独立浏览器资料保存在测试版目录下。
- 主程序和数据处理仍为 Rust，复用原版 React/JS 展示层。COPYING.WebView2 包含 webview2-rs MIT 声明及 Microsoft.Web.WebView2 1.0.2592.51 的许可证与通知。COPYING.Frontend 汇总前端依赖许可，两者随打包合入现有声明文件。
- --self-test 在隐藏窗口中加载主界面和悬浮窗，检查扫描、刷图、设置、历史、扫货与账号未登录面板。仅测试时可设置 CW_UI_TEST_DIR 到本机空目录，导出不含私人数据的 scan.png 和 settings.png。未修改解析和历史计账，仍用 r27。详见包内 README 的联网能力说明。

### v0.8.37 验收范围

- OneBanana.exe 与 OneBananaProbe.exe 沿用原测试版目录。更新模块接受新旧两种独立包结构，禁止混装。CW_TEST_PREVIEW_ZIP 还验证子进程延迟异常退出和失败包隔离。清单与正式版保持原状。
- 回放规则 r27-2026-12-15。settings、prices、ledger 与 repair 共享估价和记账配置。通过界面导入旧设置或用 --check-settings 只读校验，--import-settings 会替换本机测试版设置。默认不记录原始帧。Rust 构建脚本只读取原版静态数据，不执行 Python。
- bindings 的本机对照测试通过 CW_BINDING_REFERENCE 指定私有 JSON，包含按顺序排列的 files 及旧版键位和预设摘要。channels 独立测试正向、反向、补扫、返程及续扫。离线测试不操作真实游戏。手动确认后才会向游戏发送跑店或辅助按键。
- 旧版 scanner 子模块保留供原版构建、比对及读屏资产使用。Rust 包不运行其中的 Python 代码。未覆盖的网站、代理及实机边界见包内说明。

### v0.8.36 验收范围

- 正式通道与安装程序不动。回放规则 r26-2026-12-15。旧 Python 业务实现作为对照。客户端测试包无需额外驱动或 Python 解释器。
- bridge 用于可配置入口的本机代理，显式二次确认，限制双方为回环地址。监听端检查 TCP 四元组和 PID，转发流走 wire.ordered，被动流走 wire.feed，二者复用解码器和 live.Sink。--check-loopback 使用当前测试进程和自建目标，不能替代 --check-site 的被动诊断。
- gear 供商店、装备背包与穿戴复用，装备增加与拾取在 2 秒内按物品匹配，不把移动计为新掉落。混合批次校验装备槽位、属性掩码、尾标志及后续普通物品操作，整批成功才入账。现金栏特殊操作仅按已知边界处理，不能推定完整现金资产。pets 的序列号仅在会话内匹配，不序列化。
- repair 通过 Windows 内置 SQLite 只读导入个人历史。--audit-history 输出汇总，rejected_reasons 顺序为超长行、残行、JSON 错误、字段长度错误、十六进制错误。rejected_shops 单列未能解码的商店报文。--repair 单独新建结果供复核。原始录像、私人历史、测试结果与本机转接配置均不得进仓库。

### v0.8.35 验收范围

- 账本与重算标识 r25-2026-12-15。combat 处理可确认的攻防和队伍状态，ledger 归并场次，prices 将仓库已生成的 NPC 数值表编译进程序，history 写入恢复摘要。构建不启动 Python。
- evidence 和 sync 分离统计与市场上传。identity 允许只读旧配置或注册本机 DPAPI 身份。单元测试使用合成身份和模拟应答，不向官网提交测试数据。
- scanner 的普通读屏与 sweep、route 的主动操作分开。自动化只经 GUI 确认后启用，验收仅跑模板、菜单、状态机和位置回放测试，不把真游戏操作加入回归。
- 安装器、正式通道和生产服务不变。预览包内 THIRD_PARTY_NOTICES.md 追加固定版本 scanner 的来源说明。对外分发前仍需确认上游授权和游戏界面素材许可。

## v0.8.33 兼容包的采集边界

| 后端 | 数据源 | 实际覆盖 |
| --- | --- | --- |
| `windows`，完整包默认 | Rust Winsock 加可降级的 WinDivert | 两路并行。驱动失败时保留原生源并报告降级。 |
| `native`，无驱动预览包唯一选项 | Windows 原生套接字，Rust `SIO_RCVALL` | IPv4 和 IPv6，包括回环和虚拟接口。只能接收操作系统交付给该套接字的包。需要管理员权限。 |
| `windivert` | 仅只读驱动 | 供旧命令行兼容。独立 scanner 在没有桌面订阅或自定义源时仍使用它。 |

### 接口与方向

`client-rust/src/native.rs` 每两秒读取本机单播地址表，按网卡索引、地址和作用域保留现有套接字，关闭已移除地址的套接字，重试绑定失败的地址。网卡切换期间可能漏掉握手，需要重新连接。接收使用非阻塞 WSAPoll 和 IPLEVEL，不开启混杂模式。程序已有的入站防火墙规则仍仅覆盖远端 TCP 8500–8999。不会更改路由、代理配置或新增宽泛规则。普通 Python 开发环境不加载扩展时，旧接口只覆盖启动时的非回环 IPv4。

完整 IP 包由 `ip.rs` 检查长度、分片和扩展头。IPv6 原始套接字可能省略 IP 头。此时使用绑定地址、发送地址和端口查找唯一游戏进程连接，构造仅供内部交接的 IPv6 头，不保留流标签和跳数。无法确定方向的报文跳过。完整包再经相同的进程归属校验。客户端和服务端各自维护 TCP 序号与 IV。原生源没有完整下行握手或上行消息时，可能缺失消耗请求、按键映射、位置和攻击证据。加速器需要在游戏进程一侧保留 Windows 可见的原始 TCP 流。仅外层隧道、加密流或其他进程拥有的连接无法直接解析。回环地址绑定成功不保证本地流量可见。

`native_health.json` 的 interfaces 列出已绑定的 IPv4、IPv6、回环数量、失败数、最近错误和累计变化次数。回环计入相应地址族。game_outbound_datagrams 是两个来源发现的上行副本数，可有重传与重复，不等于应用消息数。local_capture 为驱动补充源的状态。

### 独立验证

在 PowerShell 中执行 `./ClassicWorldProbe.exe`。它以临时端口创建四条本机测试路径，覆盖两种回环地址和两种跨地址族转发。只向自身端点写固定标记，检查首段连接两个方向的套接字副本，输出计数和布尔值。程序不操作游戏、调整防火墙或写入报文。普通权限常见 10013，可在已授权的管理员终端复测。socket_exchange 仅代表连接成功。只有 captured_client 和 captured_server 均为真才说明两向标记可见。退出码 0 表示四条路径均观察到双向标记，2 表示覆盖不足，1 表示程序错误。自检不验证具体加速器、实体网卡切换、游戏协议或防火墙规则。未达到双向覆盖的环境保留完整包。

参考 [SIO_RCVALL](https://learn.microsoft.com/en-us/windows/win32/winsock/sio-rcvall) 和 [Windows 原始套接字](https://learn.microsoft.com/en-us/windows/win32/winsock/tcp-ip-raw-sockets-2)。

桌面进程由 `market_passive.run` 唯一打开采集源。驱动适配器位于 scanner 的 `receive_source.py`，只启用 SNIFF 和 RECV_ONLY。原生和驱动副本都先经过 `game_transport.tcp_packet` 的游戏进程归属过滤。独立的更新助手在进程切换时需要短暂重叠收包，沿用启动后端，仍按旧格式保存原始临时交接记录。

`CaptureFeed` 给频道和位置监听器各一个最多 8192 项的队列。市场、频道、位置仍各自拥有连接状态、超时和失效策略。慢消费者单独失效，市场写盘不会阻塞其他队列的分发。两个来源可能报告相同 TCP 段，由各方向的 Stream 按序列号合并，禁止按载荷相等丢弃合法重复消息。

## 解码和业务

* `client-rust` 包含独立 Rust 自检和 PyO3 扩展。三个消费者共享 Rust TCP 重组实现，单流待处理上限为 512 段和 1 MiB。快照读写通过 pending 属性复制，清理时须重新赋值。服务端正文和 IV 推进使用 Rust，表仍来自已有常量。Rust 校验帧头、执行客户端 AES 和双帧重新对齐。Python 维护握手与回调顺序。源代码工具没有扩展时使用 Python，发行包自检要求 Rust 可用。
* `market_frames` 处理帧边界和恢复。库存快照、刷图单连接库存、市场 Session 各自处理有序消息。市场先落盘再通知，上传、界面和客户端更新各自消费已有接口。界面维护、配置轮询和录像刷新最高每秒 5 次，库存变化即时发布。正常交接强制冲刷录像，突然崩溃可能丢掉最后一批未刷新的录像。
* 录像的标准行用 serde_json 读取。控制记录和旧格式交给原 JSON 读取器。历史、本场追赶和旧版交接共用 `apply_frame`。保留旧编号映射、缺失客户端 IV 时的背包差量回退、用户排除列表和手动分场。r23 重算历史。已关闭的 gzip 录像使用 Rust 批量读取，保留解压后的命令偏移和截止位置。标准映射直接解码，旧映射和命令回退。单行上限 1 MiB，超长行报错。
* `facts.rs` 实现商品行、店主重复身份、角色属性增量、标准捡取、经验值、地面掉落和消失、用药请求与 Buff 读取。自定义标定仍按原 profile 处理。经验归属、药水确认、分场、角色快照、地图、价格、上传、更新和桌面 UI 仍有 Python 逻辑。浏览器画面识别走原有屏幕共享、Worker 和 WASM。
* 新推断仅接受完整的同类装备批量新增。每件的属性掩码有 1 至 3 位，尾部标记 0x40001，从尾部标记起 105 字节。逐条校验非现金标识、槽位范围、唯一性、尾部和整包终点。未识别的变化仍使库存失效，等待新快照。未增加新物品掉落或自动入账规则。
* 该版本仍依赖 Python、cryptography、psutil、OpenCV、WebView 和第三方参考算法与资源。新增依赖和许可证见 `client-rust/Cargo.lock`、包内 COPYING.Rust 和 THIRD_PARTY_NOTICES.md。无驱动包仅移除 WinDivert，并非完全无第三方依赖。

## 本地回归

使用 Windows x64 Rust 工具链和安装了 requirements-shared.txt 的 Python 3.12，先初始化固定的 scanner 子模块。在仓库根目录运行以下 PowerShell 命令。

```powershell
$env:PYO3_PYTHON = (Get-Command python).Source
cargo fmt --manifest-path client-rust/Cargo.toml --check
cargo clippy --locked --manifest-path client-rust/Cargo.toml --all-targets -- -D warnings
$env:Path = "$(python -c 'import sys; print(sys.base_prefix)');$env:Path"
cargo test --locked --manifest-path client-rust/Cargo.toml
cargo build --locked --manifest-path client-rust/Cargo.toml --release
if ($LASTEXITCODE) { throw 'Rust build failed' }
Copy-Item client-rust/target/release/cw_transport.dll client-rust/target/release/cw_transport.pyd -Force
$env:PYTHONPATH = "$PWD/client-rust/target/release;$PWD/scanner;$PWD"
python -X utf8=0 -m unittest test_market_passive test_client_transport
python -X utf8 -m unittest test_market_handoff test_proxy_transport test_game_opcodes test_grind_replay test_grind_reconcile test_collector_update
```

完整包按 SHARED_DEPLOYMENT.md 构建。仅在已推送的干净 main 上用 `python build_unified_client.py --native-preview` 构建额外的无驱动 ZIP。其独立文件名不符合稳定更新的发布匹配规则，禁用自动更新。两包均可通过 `--version`、`--self-test` 和 `--scanner-self-test` 离线自检。正常打开客户端会沿用现有数据目录、扫描意图和联网行为。隔离验证时使用新的 `--home`，勿同时运行两个版本或覆盖正式安装。正式发布需另行核对兼容性、第三方许可及对应源码。
