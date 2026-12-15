# Windows 客户端采集和离线验证

## 采集边界

| 后端 | 数据源 | 实际覆盖 |
| --- | --- | --- |
| `windows`，完整包默认 | Winsock IPv4 加可降级的 WinDivert | 启动时可用的 IPv4 网卡，驱动补充回环、IPv6 和后加入网卡。驱动失败时保留原生源并报告降级。 |
| `native`，无驱动预览包唯一选项 | Winsock `SIO_RCVALL` | 启动时已启用、可绑定的非回环 IPv4 接口。无可用接口则失败。需要管理员权限和原有防火墙规则。 |
| `windivert` | 仅只读驱动 | 供旧命令行兼容。独立 scanner 在没有桌面订阅或自定义源时仍用此方式。 |

加速器、回环代理、IPv6、虚拟网卡、动态切换网卡、客户端方向可见性都需要实机验证。仅看到下行时，可能丢失消耗请求、按键映射、位置和攻击证据。看不到握手时无法建立解码状态。缺包后仅在原有双帧确认条件成立时恢复。不能据此认为无驱动模式能等价替代所有环境。浏览器画面识别走独立的屏幕共享、Worker 和 WASM 路径。

桌面进程由 `market_passive.run` 唯一打开采集源。驱动适配器位于 scanner 的 `receive_source.py`，只启用 SNIFF 和 RECV_ONLY。原生和驱动副本都先经过 `game_transport.tcp_packet` 的游戏进程归属过滤。独立的更新助手在进程切换时需要短暂重叠收包，沿用启动后端，仍按旧格式保存原始临时交接记录。

`CaptureFeed` 给频道和位置监听器各一个最多 8192 项的队列。市场、频道、位置仍各自拥有连接状态、超时和失效策略。慢消费者单独失效，市场写盘不会阻塞其他队列的分发。两个来源可能报告相同 TCP 段，由各方向的 Stream 按序列号合并，禁止按载荷相等丢弃合法重复消息。

## 解码和业务

* `client-rust` 是 PyO3 扩展。三个消费者共享 Rust TCP 重组实现，单流待处理上限为 512 段和 1 MiB。快照读写通过 pending 属性复制，清理时须重新赋值。服务端正文和 IV 推进使用 Rust，表仍来自已有常量。握手、帧头、缺口恢复和客户端 AES 由现有实现处理。源代码工具没有扩展时使用 Python，发行包自检要求 Rust 可用。
* `market_frames` 处理帧边界和恢复。库存快照、刷图单连接库存、市场 Session 各自处理有序消息。市场先落盘再通知，上传、界面和客户端更新各自消费已有接口。界面维护、配置轮询和录像刷新最高每秒 5 次，库存变化即时发布。正常交接强制冲刷录像，突然崩溃可能丢掉最后一批未刷新的录像。
* 录像的标准行用 serde_json 读取。控制记录和旧格式交给原 JSON 读取器。历史、本场追赶和旧版交接共用 `apply_frame`。保留旧编号映射、缺失客户端 IV 时的背包差量回退、用户排除列表和手动分场。r22 会重新计算，未调整协议常量、价格或统计公式。
* 该版本仍依赖 Python、cryptography、psutil、OpenCV、WebView 和第三方参考算法与资源。新增依赖和许可证见 `client-rust/Cargo.lock`、包内 COPYING.Rust 和 THIRD_PARTY_NOTICES.md。无驱动包仅移除 WinDivert，并非完全无第三方依赖。

## 本地回归

使用 Windows x64 Rust 工具链和安装了 requirements-shared.txt 的 Python 3.12，先初始化固定的 scanner 子模块。在仓库根目录运行以下 PowerShell 命令。

```powershell
$env:PYO3_PYTHON = (Get-Command python).Source
cargo fmt --manifest-path client-rust/Cargo.toml --check
cargo clippy --locked --manifest-path client-rust/Cargo.toml --all-targets -- -D warnings
cargo build --locked --manifest-path client-rust/Cargo.toml --release
if ($LASTEXITCODE) { throw 'Rust build failed' }
Copy-Item client-rust/target/release/cw_transport.dll client-rust/target/release/cw_transport.pyd -Force
$env:PYTHONPATH = "$PWD/client-rust/target/release;$PWD/scanner;$PWD"
python -X utf8=0 -m unittest test_market_passive test_client_transport
python -X utf8 -m unittest test_market_handoff test_proxy_transport test_game_opcodes test_grind_replay test_grind_reconcile test_collector_update
```

完整包按 SHARED_DEPLOYMENT.md 构建。仅在已推送的干净 main 上用 `python build_unified_client.py --native-preview` 构建额外的无驱动 ZIP。其独立文件名不符合稳定更新的发布匹配规则，禁用自动更新。两包均可通过 `--version`、`--self-test` 和 `--scanner-self-test` 离线自检。正常打开客户端会沿用现有数据目录、扫描意图和联网行为。隔离验证时使用新的 `--home`，勿同时运行两个版本或覆盖正式安装。正式发布需另行核对兼容性、第三方许可及对应源码。
