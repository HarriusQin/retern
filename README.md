# ReTern（归燕）

**A Resumable Remote Terminal Protocol**

连接可以中断，工作可以继续。

> **项目状态：实验性研究原型（v0.3.0，未经独立安全审计）。**
> 不要把 ReTern 用于生产环境、真实凭据或不受信网络；它不是 SSH 的即插即用替代品。
> 安全边界与漏洞报告见 [SECURITY.md](SECURITY.md)，贡献方式见 [CONTRIBUTING.md](CONTRIBUTING.md)，变更见 [CHANGELOG.md](CHANGELOG.md)。

ReTern 是一个支持断网恢复的远程终端协议。服务端保留会话，客户端重连后回到原来的程序。服务端在 PTY 上运行命令，由 libghostty-vt 解释字节流。客户端收到可见网格的无损差分，自行决定局部绘制或全屏刷新。输入和缩放反向发送。默认使用基于 UDP 的 QUIC。命名会话优先协商 `retern/2`，同一设备可以用一条已认证连接打开多个窗口。旧单终端及池仍支持各自的原生协议。

**English:** ReTern is an experimental, unaudited remote terminal protocol prototype: QUIC with hybrid post-quantum key exchange (X25519MLKEM768), Ed25519 + ML-DSA-65 mutual authentication, lossless terminal-state diffing on libghostty-vt, session recovery across outages, multi-device sharing, and connection multiplexing. Single-link two-machine measurements against SSH, Mosh and Eternal Terminal are in `docs/`. Not production-ready — see [SECURITY.md](SECURITY.md).

- [连接复用、单窗口成本和双机对照](docs/convergence.md)
- [本地命名会话、跨设备共享和控制权移交](docs/workspace.md)
- [长期断网自动恢复、适用边界与双机实测](docs/outage.md)
- [可选原生 v4、重绘调度、历史引用与双机对照](docs/session4.md)
- [一个原生连接承载 1 至 8 个独立 PTY](docs/pool.md)
- [按输入节奏调节 ACK 的隔离实验](experiments/clock/README.md)
- [可选原生 v3、回显合并、成本选择与双机对照](docs/session3.md)
- [统一成本模型、普通回显下限与新双机预测检验](docs/model.md)
- [快速恢复、v7 数据通道和 SSH 双机对照](docs/session2.md)
- [原生双向认证、断线自动恢复和双机实测](docs/session.md)
- [快速预显、QUIC 确认等待与单键长尾实测](docs/tail.md)
- [可撤销的本地预显、自适应数据报修复与双机实测](docs/predict.md)
- [ReTern v7、Mosh、Eternal Terminal、SSH 和 SSH -C 双机对照](docs/compare.md)
- [v7 自适应网格校验、确认窗口与双机实测](docs/guards.md)
- [v6 共享输入、自动失活、网格校验与错误恢复](docs/shared.md)
- [双机成本、重复信息审计、SSH 压缩对照与可选 v5 模板](docs/cost.md)
- [交互调度、短连接 ID、慢接收端恢复与 SSH 对比](docs/scheduling.md)
- [按负载选择行编码和本地绘制算法，附双机实测](docs/adaptive.md)
- [表达与解读的边界及可选 --v4 实验](docs/conditional.md)
- [协议 v0.3 与实验线格式](PROTOCOL.md#69-交互传输与本地缓存-tern-lab3)
- [v3 传输分层、缓存与运动补偿实测](TRANSPORT.md)
- [v2 双机实测与采样条件](BENCHMARKS.md)
- [原始草案备份](docs/PROTOCOL-v0.1.md)

## 构建

两端均使用 Rust 1.96+ 和相同的 Cargo.lock。需要可用的 C/C++ 工具链、CMake 和首次构建时的网络连接。Linux 还需要 Zig 0.17.x，macOS 使用预构建的 Ghostty XCFramework。Rust 绑定 0.9.0 锁定 libghostty-vt 1.0.1。脚本使用 Python 3.11+ 标准库。

```sh
cargo build --locked --release
cargo test --locked --release
python3 scripts/rebrand_test.py
python3 scripts/check.py
python3 scripts/check.py --profile loss
python3 scripts/check.py --profile burst
```

本次 Linux 环境的 Zig 在项目内。若本机 PATH 中没有 Zig，可先运行以下命令。指定已有构建目录也可避免依赖脚本再次下载 Ghostty。

```sh
export ZIG="$PWD/target/zigpkg/ziglang/zig"
export GHOSTTY_RELEASE_DIR="$PWD/target/tools"
```

新环境可用 `uv pip install --target target/zigpkg ziglang==0.17.1` 安装到项目内。只在已有匹配的离线发布包时设置 GHOSTTY_RELEASE_DIR。macOS 本次构建使用该变量指向项目内的 target/tools。

## 从 Tern 升级

构建会生成客户端 `target/release/retern` 和独立服务端 `target/release/reternd`，两者均支持 `--help` 和 `--version`。原有脚本把可执行文件改为 `retern` 即可，`serve-session`、`serve-pool` 子命令仍受支持。旧实验结果、票据和部分协商名称保留原始标记。

新安装默认用 `~/.retern`。没有该目录且 `~/.tern/identity` 已存在时，继续使用整个旧目录，避免复制私钥或分叉轮换凭据。两目录并存时默认用新目录。可用绝对路径 `RETERN_HOME` 指定其中一个。原有 `TERN_*` 设置继续有效，同名 `RETERN_*` 设置优先。正在运行的中继无需重启，`retern join NAME` 可直接接入。

## 一个终端，多个窗口

从项目目录执行 `target/release/retern new work` 即可进入一个本机持久会话。按 `Ctrl+]` 脱离，程序继续运行。另开窗口可执行以下命令。

```sh
target/release/retern ls
target/release/retern work
target/release/retern work --readonly
target/release/retern takeover work
```

默认仅使用同一系统用户的 Unix 套接字。要从另一台设备接入同一 PTY，先在本机显式共享并授权设备，再从对端执行 `retern macbook:work`。在同一 UDP 地址共享其他会话时，窗口自动复用连接，每个会话仍单独授权。详见[设备配对、权限、回环测试和撤销](docs/workspace.md)。命名会话与下方的单终端和终端池分别创建。

## 兼容已有的单终端和池

客户端运行 `target/release/retern identity`，服务端运行 `target/release/reternd identity`。通过可信渠道核对双方公开身份。原生入口 `retern/1` 从首次连接起就独立于 SSH，兼容原有 `tern-session/2` 和 `tern-session/1`。服务端指定允许的客户端和程序，默认断开后保持 PTY 24 小时。

```sh
# Mac 服务端
target/release/reternd "$IP:4433" "$CLIENT_PIN" -- nvim -u NONE -i NONE -n
# 客户端第一个终端
target/release/retern open work "$IP:4433" "$SERVER_PIN"
# 客户端第二个终端
target/release/retern join work
```

若要试用原生 v3，在服务端 `reternd` 和客户端 `retern open`、`retern resume` 命令前加 `RETERN_SESSION_V3=1`。本地 `join` 无需设置。单端开启时自动协商旧版。

保持本地中继和前端运行，网络中断后会自动重连到原 PTY，服务端默认保留 24 小时。用 `target/release/retern status work` 查看重试状态，详见[长期断网恢复](docs/outage.md)。若中继进程已退出，先执行 `target/release/retern resume work`，再从另一终端执行 `join`。身份和恢复凭据默认保存在 `~/.retern`，请保护好该目录。服务端进程退出后 PTY 无法恢复。参见[使用方法、安全边界和四种应用的双机测试](docs/session.md)。

## 通过 SSH 启动一次性会话

从客户端项目目录执行。要求已信任 SSH 主机密钥、可非交互登录，且两端 UDP 可达。HOST 是 SSH 连接名，IP 是服务端的具体接口地址，REMOTE 是服务端项目绝对路径。脚本不把票据放到命令行，默认启动目录为 SSH 登录目录。

```sh
python3 scripts/connect.py "$HOST" "$IP" "$REMOTE" nvim -u NONE -i NONE -n
python3 scripts/connect.py "$HOST" "$IP" "$REMOTE" /bin/zsh -l
```

在明确不涉及密码、令牌或私密内容的会话里，可以试用本地预显。给直连命令加上 `--predict`，例如 `python3 scripts/connect.py --v7 --predict "$HOST" "$IP" "$REMOTE" nvim -u NONE -i NONE -n`。已有中继可用 `target/release/retern join work --predict`。带下划线的预显字符尚未确认，远端可以改写或撤回。**默认关闭。程序可能突然关闭回显，预显有短暂暴露输入的风险。** [查看判定条件和测试结果](docs/predict.md)。

也可将 `--predict` 换成 `--predict-fast`，一个符合条件的字母得到真实回显后即可短暂预显后续字母和数字。它更早地承担误显风险，敏感会话请保持关闭。v7 的独立选项 `--quick-ack` 请求把 QUIC 最大确认延迟从 40 ms 调至 15 ms，可能增加流量。参见[使用边界与双机对照](docs/tail.md)。

支持区域滚动的本地终端会按实际输出长度选择直接绘制或滚动后补画。可用环境变量 `TERN_NO_SCROLL=1` 关闭区域滚动。线性行编码适用于各版本，行清空候选随 `--v4`、`--v5`、`--v6` 或 `--v7` 启用。可在 `connect.py` 的主机参数前增加 `--v5` 实验已确认差分的跨帧复用。`--v6` 额外启用短期输入引用和显示前的网格检查。`--v7` 根据确认进度和引用跨度调整检查频率与长度。两端均需支持相应版本。可在 `--v7` 之后增加 `--early-repair` 单独试验服务端的[自适应数据报修复](docs/predict.md#自适应数据报修复)，不要求开启本地预显。

退出远端程序即可结束。仅在自己的受信环境试用。服务端按本机用户权限运行指定命令，每次创建一个临时监听端口。SSH 只负责启动并传递一次性凭据，终端状态和输入通过 QUIC 传输。不要将 `serve` 的第一行输出粘贴到日志、聊天或公共终端。此一次性入口在当前连接断开后会回收 PTY。

### 保留同一连接的本机中继

在第一个本地终端启动中继，等它打印 `LISTENING`。它以前台进程运行，没有安装自启动服务。名称只能包含 1 到 40 个英文字母、数字、连字符或下划线。

```sh
python3 scripts/connect.py --relay work "$HOST" "$IP" "$REMOTE" nvim -u NONE -i NONE -n
```

在同一台机器、同一用户的另一个终端中运行以下命令。

```sh
target/release/retern join work
```

按 **Ctrl+]** 脱离，重跑 `join work` 复用同一个 Neovim。该组合键由本地保留，不能透传给 Neovim。要正常结束会话，请退出远端程序。脱离后中继继续跟踪远端最新网格，五分钟无人连接就回收。只允许一个写者。缓存中可能含敏感终端内容，程序不会把它写入缓存文件，但同一账户的其他进程可以接入。

- `target/release/retern status work` 显示状态号、UDP 端口、双向字节数、包数和 RTT，不打印屏幕。
- `target/release/retern migrate work` 为活连接切换本地 UDP 源端口。用下一次远端回显确认路径成功。它不会重启应用。
- `target/release/retern watch work` 是给自动测试用的可写前端，会把可见文本以十六进制输出到标准输出。在真实会话中不要把这些数据记录到日志。
- 要连接旧服务端，在 `scripts/connect.py` 后、主机名前加 `--v2`。v2 和 v3 的握手与线格式独立。默认运行 v3。
- v2 至 v7 只在可信环境试用。票据通过已认证 SSH 的管道传输，不要把 `host` 或 `serve` 输出的首行放入日志。两者只接受一次连接。断网超出 QUIC 存活期、中继进程退出或服务端退出都会结束会话。客户端没有离线输入重放。

## 验证

```sh
# 本机为服务端，另一台机器为客户端。LOCAL_IP 为本机可达的 UDP 接口。
python3 scripts/check.py --bind "$LOCAL_IP" --ssh "$HOST" --dir "$REMOTE" --profile clean
python3 scripts/check.py --bind "$LOCAL_IP" --ssh "$HOST" --dir "$REMOTE" --vim

# 反向测试真实交互前端，远端执行固定的输出、读入、查询窗口尺寸。
python3 scripts/tty_test.py "$HOST" "$IP" "$REMOTE"
for case in eof hold idle; do python3 scripts/regression.py "$case"; done

# 两种 SSH 基线与 ReTern 均在同一个远端 PTY 环境运行。逐字回显后退出。
for via in ssh retern ssh-c relay-v2 relay; do
  python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --app nvim --via "$via" --samples 32
done
python3 scripts/summary.py
```

应用参数为 echo、redraw、scroll、nvim、claude、codex。AI 客户端测试使用临时空目录和临时配置，Codex 使用不连外网的本地测试提供方，Claude Code 走 bare 模式。脚本仅对自己创建的空目录处理信任提示，只输入固定的未提交草稿。不要在真实工作区套用自动按键。不同的 CLI 版本或界面语言可能改变菜单和提示符，脚本会在识别失败时超时。默认不记录屏幕，`--inspect` 只适合调试无敏感内容的隔离工作区。

### v3 回归和分层测量

以下命令在 Linux 客户端运行。统计 SSH 连接需要 ss，计数按进程过滤。UDP 包转发测试只面向自有的 IPv4 测试会话。结果目录必须是新路径。

```sh
python3 scripts/ack_test.py
python3 scripts/relay_test.py "$HOST" "$IP" "$REMOTE"
python3 scripts/tty_relay_test.py "$HOST" "$IP" "$REMOTE"
python3 scripts/path_test.py "$HOST" "$IP" "$REMOTE" --v2
python3 scripts/path_test.py "$HOST" "$IP" "$REMOTE"
python3 scripts/check.py --bind "$LOCAL_IP" --ssh "$HOST" --dir "$REMOTE" --v3 --profile burst
python3 scripts/transport_matrix.py "$HOST" "$IP" "$REMOTE" results-new-v3
python3 scripts/transport_summary.py results-new-v3
```

在命令前加 `TERN_TRACE=1` 可把输入后第一帧的 PTY、提交、到达、解码耗时写到标准错误，不含按键或画面。连续输入时只关联最近一次写入，不作为逐键因果证明。测总流量时关闭它，以免日志占用 SSH 带宽。

## 实现边界

| 文件 | 职责 |
|---|---|
| src/lib.rs、src/wire.rs | 区间差分、行映射、按字节成本选择行内指令、Zstd、原子更新 |
| src/vt.rs、src/pty.rs | 终端采样、稳定行号、PTY 生命周期及测试负载 |
| src/link.rs、src/main.rs | 一次性连接、服务端调度、流量计数和校验 |
| src/session/ | 原生双向认证、接管、令牌轮换、跨连接恢复和输入续传 |
| src/session/share/ | 命名 PTY、同屏多端、每台设备的权限、单写者移交和重连 |
| src/relay.rs | 单写者中继、可见网格缓存、端口迁移、同用户前端 |
| src/client.rs、src/tty.rs | 乱序处理、按键、ANSI 行渲染、TTY 恢复 |

支持活动屏、部分 SGR、宽字符与组合字符、光标位置与可见性、主备屏切换、窗口调整和 DEC 2026 超时。只保证实验网格模型一致，字体、终端字宽策略、默认色及所有模式不会在不同渲染器之间自动等价。当前按键来自本地 TTY 的原始字节，尚未完整协商 Kitty 键盘、鼠标和粘贴模式。原生会话支持双签名认证和跨连接恢复，v2 至 v7 仅在原连接存活时支持本机重接。尚无历史拉取、图像或通用 SSH 功能。实验输入与确认共用可靠控制流。服务端退出码非零目前作为错误处理。

## 设计参考

[Mosh 的状态同步](https://mosh.org/#techinfo)与[接收端实现](https://raw.githubusercontent.com/mobile-shell/mosh/master/src/network/networktransport-impl.h)展示了保留参考状态的做法。这里用区间绝对写和连续可见行 ID 来降低客户端持有历史的需求。[RFB CopyRect](https://www.rfc-editor.org/rfc/rfc6143.html#section-7.7.2)启发了对已存在内容的复用。这里从不可变的旧行表读取，避免在滚动过程中覆盖源数据。[VCDIFF](https://www.rfc-editor.org/rfc/rfc3284.html)提供了按指令表达重复内容和字面量的参考。[Ghostty 渲染指南](https://lib.ghostty.org/vt/guide-rendering.html)说明了脏状态及同步输出等待。

按报告顺序完整复跑可用 `python3 scripts/matrix.py "$HOST" "$IP" "$REMOTE" results-new`，再用 `python3 scripts/summary.py results-new` 汇总。输出目录必须是新路径，避免覆盖原始记录。

## 协议文档的阅读范围

- **已实现并验证**：PROTOCOL.md §6.8–§6.21 描述 `tern-lab/2–7`、`tern-session/1–4`、`tern-pool/1`、`retern/1`、`retern-pool/1`、`retern-share/1`、`retern/2` 的线格式，与本仓库的代码和测量结果对应。
- **早期草案（未实现）**：§2–§5 与 §7–§10 是最初的正式协议草案（`tern/1` ALPN、历史行号拉取、图像 Blob 通道、Kitty 键盘/图形等），仅作设计方向参考，不参与协商。
- **实验开关**：v4–v7 编码、预显（`--predict` / `--predict-fast`）、`--quick-ack` 等默认关闭，见对应文档。

## 许可

除另有说明外，本项目按 MIT 或 Apache License 2.0 双许可发布（`MIT OR Apache-2.0`），可任选其一使用：

- [LICENSE-MIT](LICENSE-MIT)
- [LICENSE-APACHE](LICENSE-APACHE)

## 安全

见 [SECURITY.md](SECURITY.md)。摘要：未经独立安全审计；凭据与身份存于 `~/.retern`（0700/0600，未加密）；同一系统用户的进程互信；本地预显可能短暂暴露输入。
