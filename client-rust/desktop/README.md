# 一根蕉 · Rust 客户端 v0.8.34 测试版

仅供 Windows x64 本机测试。解压到单独的本地目录，保留原版。双击 ClassicWorldRust.exe 打开工作台。普通权限可读录像、导入截图和检查更新。管理员权限仅用于实时网络采集和探针。此包没有 Python、PyO3、WinDivert 或额外驱动安装程序。

## 使用

- **录像与历史** 接受逐行 JSON 和 .gz，按默认规则只读重算，展示分场、经验、金币、物品和消耗。多文件命令行分别结算再汇总。角色栏显示最后一次识别到的状态。原版历史、价格缓存、设置和数据库均不改写。录像中断时只处理以换行符结束的完整记录。
- **实时采集** 请先以管理员运行，在建立新的游戏连接前开启。只处理系统 TCP 表归属 MapleStory.exe 的连接。界面显示收包方向、解码中断、绑定失败和队列写入失败数。未见完整握手时无法开始解码。Buff 到期前 10 秒显示编号。单次采集上限 24 小时。正常停止后将统计摘要保存到 %LOCALAPPDATA%\ClassicWorldRustPreview\history，可在“录像与历史”中打开同版 JSON 摘要。进程异常退出会丢失未保存统计。
- **画面识别** 仅在游戏位于前台时每半秒读取客户区，复用浏览器端的 Rust 识别器。符合稳定条件的完整商店进入本机队列。屏幕没有显示库存时，在售记录只能表示至少一组。请手动切换商店。导入 RGB/RGBA PNG 仅预览。不会发送键鼠输入。
- **上传市场记录** 只有明确确认并选择官网 member.json 后才发送。每次最多 100 条，逐条核对官网确认。失败时保留未确认记录，可手动重试。不会上传截图、录像或报文。队列在 %LOCALAPPDATA%\ClassicWorldRustPreview\pending，可能包含店名、店主等交易信息。请勿公开此目录或身份文件。
- **检查更新** 空闲时每小时检查官网清单。只接受更高版本的 rust_windows_x64 项，验证官方来源、大小、SHA-256、ZIP 目录和版本，解压到独立 updates 子目录。保留当前程序，需手动启动新版本。现有正式包不会覆盖本测试版。
- **停止** 采集、读屏、回放及上传均可停止。网络请求可能需要等待本次响应或超时。

## 兼容性

本机实测 IPv4 回环、IPv4 首跳 SOCKS5 转 IPv6 可采到双向测试载荷。公网 IPv4 / IPv6 的官网 TCP 握手均能从 Windows Packet Monitor 看见两个方向。IPv6 回环和 IPv6 首跳 SOCKS5 仍收不到双向载荷。可使用画面识别，无法从画面恢复完整背包及客户端报文。没有验证特定商业加速器的实际游戏会话。虚拟网卡刷新期间可能丢握手。系统缺少 Packet Monitor 多会话 API 时只用 Winsock。

本版未覆盖原版的自动跑店、自动切频道、悬浮窗、完整战斗和收益报表、断线历史修复、账号管理、刷图及名单上传、自动换版回滚。请继续保留原版。不得将两版同时采到的同一批商店重复上传。

## PowerShell 自检

GUI 程序输出可通过管道接收。所有示例都不操作游戏账号。

```powershell
.\ClassicWorldRust.exe --self-test | Out-String
.\ClassicWorldRust.exe --version | Out-String
.\ClassicWorldRust.exe --check-updates | Out-String
.\ClassicWorldRust.exe --replay "本机录像.jsonl.gz" | ConvertFrom-Json
.\ClassicWorldRust.exe --scan "本机截图.png" | Out-String
.\ClassicWorldProbe.exe
```

管理员运行探针默认仅用本地自建连接。退出码 2 表示至少一个采集用例未通过。加 --check-site 时还会连接 mxd.ruit.me 的 HTTPS 端口，并在程序旁新建 ClassicWorldProbe.result.json，已有同名文件时拒绝覆盖。数组顺序为客户端方向、服务器方向。socket_exchange 仅表示测试数据收发成功，captured_client 和 captured_server 才是被动采集结果。

## 源码与许可

COPYING.Rust 含对应源码提交链接和 Rust 依赖许可。协议算法衍生部分见 COPYING.MapleLib 与 COPYING.msnet。读屏资产的原始权利与来源见 THIRD_PARTY_NOTICES.md。此测试版无代码签名，仅供本机验证。
