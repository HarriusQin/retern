# 开发与测试

以下命令从项目根目录执行。先按[构建说明](../README.md#构建)生成 `target/release/retern` 和 `target/release/reternd`。两端使用相同的 `Cargo.lock`。测试脚本需要 Python 3.11+。

## 构建选项

Linux 上如果没有系统级 Zig，可先在项目里安装，再运行构建命令。

```sh
uv pip install --target target/zigpkg ziglang==0.17.1
export ZIG="$PWD/target/zigpkg/ziglang/zig"
```

Rust 绑定 0.9.0 使用 libghostty-vt 1.0.1。已有匹配的 Ghostty 离线发布包时，设置 `GHOSTTY_RELEASE_DIR` 指向该目录，例如 `export GHOSTTY_RELEASE_DIR="$PWD/target/tools"`。

## 本机测试

```sh
cargo test --locked --release
python3 scripts/workspace_test.py
python3 scripts/workspace_tty.py
python3 scripts/rebrand_test.py
python3 scripts/check.py
python3 scripts/check.py --profile loss
python3 scripts/check.py --profile burst
```

## 双机基准测试

两台机器都需要完成构建。脚本使用已信任、可非交互登录的 SSH 主机启动隔离测试进程，UDP 端口须在两端之间可达。

| 变量 | 含义 |
|---|---|
| `HOST` | 对端的 SSH 连接名 |
| `REMOTE` | 对端项目目录的绝对路径 |
| `IP` | 对端可达的网络接口地址 |
| `LOCAL_IP` | 对端能访问的本机接口地址 |

### 命名会话

```sh
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE"
python3 scripts/workspace_devices.py "$HOST" "$LOCAL_IP" "$REMOTE" --reverse
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE" --apps
```

默认测试会模拟两次 UDP 中断。`--reverse` 交换两端角色。`--apps` 在隔离环境中测试 Neovim、Codex 和 Claude Code 的草稿交接，不提交提示词。连接复用与故障注入见[双机对照](convergence.md#复验)。

### 交互与流量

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
```

应用参数为 echo、redraw、scroll、nvim、claude、codex。AI 客户端测试使用临时空目录和临时配置，Codex 使用不连外网的本地测试提供方，Claude Code 走 bare 模式。脚本仅对自己创建的空目录处理信任提示，只输入固定的未提交草稿。不要在真实工作区套用自动按键。不同的 CLI 版本或界面语言可能改变菜单和提示符，脚本会在识别失败时超时。默认不记录屏幕，`--inspect` 只适合调试无敏感内容的隔离工作区。

复跑完整对照时请使用新的输出目录，避免覆盖原始记录。

```sh
python3 scripts/matrix.py "$HOST" "$IP" "$REMOTE" results-new
python3 scripts/summary.py results-new
```

## 传输分层测试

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

在命令前加 `RETERN_TRACE=1` 可把输入后第一帧的 PTY、提交、到达、解码耗时写到标准错误，不含按键或画面。连续输入时只关联最近一次写入，不作为逐键因果证明。测总流量时关闭它，以免日志占用 SSH 带宽。

## 一次性实验会话

使用上面的双机环境变量。SSH 负责启动程序并传递一次性票据，屏幕和输入通过 QUIC 传输。服务端按本机用户权限运行命令，断开后回收 PTY。仅在可信环境中试用，**不要记录或分享 `serve` 和 `host` 的首行输出**。

```sh
python3 scripts/connect.py "$HOST" "$IP" "$REMOTE" nvim -u NONE -i NONE -n
python3 scripts/connect.py "$HOST" "$IP" "$REMOTE" /bin/zsh -l
```

将实验选项写在 `HOST` 之前。两端需支持所选版本。默认使用 v3，`--v2` 选择独立的 v2 握手与线格式。

| 选项 | 用途 |
|---|---|
| `--v4` 至 `--v7` | 依次增加行清空、跨帧复用、短期输入引用和自适应校验 |
| `--v7 --early-repair` | 试验[数据报修复](predict.md#自适应数据报修复)，无需开启本地预显 |
| `--v7 --quick-ack` | 请求将 QUIC 最大确认延迟从 40 ms 降至 15 ms，可能增加流量 |
| `--predict` 或 `--predict-fast` | 试验[本地预显](predict.md)或[快速预显](tail.md)，带下划线的字符尚未得到远端确认 |

预显默认关闭。程序可能突然关闭回显，预显的字符仍可能短暂可见。**涉及密码、令牌或私密内容时请勿开启。** 本地终端支持区域滚动时，客户端按输出长度选择绘制方式。可设置 `RETERN_NO_SCROLL=1` 关闭区域滚动。

### 本机中继

在第一个本地终端启动中继，等它打印 `LISTENING`。它以前台进程运行，没有安装自启动服务。名称只能包含 1 到 40 个英文字母、数字、连字符或下划线。

```sh
python3 scripts/connect.py --relay work "$HOST" "$IP" "$REMOTE" nvim -u NONE -i NONE -n
```

在同一台机器、同一用户的另一个终端中运行以下命令。

```sh
target/release/retern join work
```

按 `Ctrl+]` 脱离，重跑 `retern join work` 复用同一个 Neovim。该组合键由本地保留，不能透传给 Neovim。要正常结束会话，请退出远端程序。脱离后中继继续跟踪远端最新网格，五分钟无人连接就回收。只允许一个写者。需要预显时，将 `--predict` 或 `--predict-fast` 加在 `retern join work` 之后。缓存中可能含敏感终端内容，程序不会把它写入缓存文件，但同一账户的其他进程可以接入。

- `target/release/retern status work` 显示状态号、UDP 端口、双向字节数、包数和 RTT，不打印屏幕。
- `target/release/retern migrate work` 为活连接切换本地 UDP 源端口。用下一次远端回显确认路径成功。它不会重启应用。
- `target/release/retern watch work` 是给自动测试用的可写前端，会把可见文本以十六进制输出到标准输出。在真实会话中不要把这些数据记录到日志。

一次性会话只接受一次网络连接。中继退出、服务端退出或断网超过 QUIC 存活期都会结束会话。客户端不会重放离线输入。

## 源码结构

| 文件 | 职责 |
|---|---|
| src/lib.rs、src/wire.rs | 区间差分、行映射、按字节成本选择行内指令、Zstd、原子更新 |
| src/vt.rs、src/pty.rs | 终端采样、稳定行号、PTY 生命周期及测试负载 |
| src/link.rs、src/main.rs | 一次性连接、服务端调度、流量计数和校验 |
| src/session/ | 原生双向认证、接管、令牌轮换、跨连接恢复和输入续传 |
| src/session/share/ | 命名 PTY、同屏多端、每台设备的权限、单写者移交和重连 |
| src/relay.rs | 单写者中继、可见网格缓存、端口迁移、同用户前端 |
| src/client.rs、src/tty.rs | 乱序处理、按键、ANSI 行渲染、TTY 恢复 |

## 终端支持范围

支持活动屏、部分 SGR、宽字符与组合字符、光标位置与可见性、主备屏切换、窗口调整和 DEC 2026 超时。只保证实验网格模型一致，字体、终端字宽策略、默认色及所有模式不会在不同渲染器之间自动等价。当前按键来自本地 TTY 的原始字节，尚未完整协商 Kitty 键盘、鼠标和粘贴模式。原生会话支持双签名认证和跨连接恢复。一次性实验会话仅在原连接存活时支持本机重接。尚无历史拉取、图像或通用 SSH 功能。实验输入与确认共用可靠控制流。服务端退出码非零目前作为错误处理。

## 设计参考

[Mosh 的状态同步](https://mosh.org/#techinfo)与[接收端实现](https://raw.githubusercontent.com/mobile-shell/mosh/master/src/network/networktransport-impl.h)展示了保留参考状态的做法。这里用区间绝对写和连续可见行 ID 来降低客户端持有历史的需求。[RFB CopyRect](https://www.rfc-editor.org/rfc/rfc6143.html#section-7.7.2)启发了对已存在内容的复用。这里从不可变的旧行表读取，避免在滚动过程中覆盖源数据。[VCDIFF](https://www.rfc-editor.org/rfc/rfc3284.html)提供了按指令表达重复内容和字面量的参考。[Ghostty 渲染指南](https://lib.ghostty.org/vt/guide-rendering.html)说明了脏状态及同步输出等待。
