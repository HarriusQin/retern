# ReTern 交互调度与包开销

在[自适应行编码与绘制](adaptive.md)的基础上，优先处理按键后的短回显，减少 PTY 分段造成的重复画面，并让慢接收端可以追上最新的屏幕。交互基准在 Linux 客户端和 Mac 服务端之间运行。窗口压力与同步输出测试另在两台机器上分别使用本地回环。

## 按键后的第一帧

原实现收到 PTY 输出后把定时器重设到当前时刻。单次轮询测试证实这仍可能返回未就绪，需要等下一次运行时唤醒。改为直接发布所有小片段能加快回显，但一次应用写入可能被拆开。Mac 的滚动样例实际出现了 1,024、1,024、44 字节三次读取。如果在每段之后都提交，32 键样本会从 34 帧升至 72 帧，屏幕净荷从 5,141 升至 10,399 字节。

[调度器](../src/pacing.rs)在收到输入后的 40 毫秒内按以下条件选择时机。

- 少于 1,024 字节的读取直接就绪。大块读取开启一次 1 毫秒合并定时，后续大块不会延长截止时间。短尾先到时立即提交。这个阈值来自本次 PTY 行为，读边界不具有消息语义。实际唤醒受系统调度影响。
- 有 8 个或更多状态未确认时，恢复普通的 16 毫秒调度。达到 32 个时暂停发布新状态，继续解释 PTY 字节、处理输入和确认，并为最后一次未交付的差分提供可靠修复。待确认数量回落后采样最新状态。
- DEC 2026 同步输出仍受独立的 1 秒保护计时约束。发布暂停时也记录同步区的起始时刻。这个安排允许跳过中间画面，不能重排或丢弃输入字节。

[阶段计时](../scripts/frame_timing.py)使用同一台 Mac 的单调时钟。下表统计从读取本次输入后的首段 PTY 输出，到把首个变化状态交给 Quinn 的时间中位数，单位为微秒。覆盖 VT 处理、调度等待、摘要、编码、提交，不含网络传播。没有将首段响应等同于完整重绘。每组 32 键，Neovim 还含进入插入模式和退出过程。诊断输出可能扰动计时，主对比另外关闭了跟踪。

| 负载 | 旧调度 | 直接就绪 | 增加分段合并 | 加入行校验复用及短 ID |
| --- | ---: | ---: | ---: | ---: |
| 回显 | 824.5 | 150.5 | 141 | 120.5 |
| Neovim | 769 | 197 | 184 | 183 |
| 滚动 | 1,431 | 616 | 800.5 | 750 |
| 交替填充与清空 | 1,587.5 | 694 | 758.5 | 774 |

计时原始记录见[原版](../results/scheduling/before-timing.json)、[直接就绪](../results/scheduling/clock-timing.json)、[分段合并](../results/scheduling/batch-timing.json)和[行校验复用及短 ID](../results/scheduling/final-timing.json)。这些是加上窗口限制之前的独立诊断轮次。同期[滚动帧数](../results/scheduling/final.jsonl)已回到 34，净荷恢复到 5,141 字节。

## 复用已经校验的行

发送端只有在行 ID 一致、不可变单元格数组仍为同一份分配时，才复用上一状态的逐格校验。尺寸、行号唯一性、光标和变更行照常检查。公开快照和网络解码仍走完整校验。Linux 本地每项 201 次单行变更，512×256 的状态提交 P50 从 816.55 降至 46.84 微秒，96×24 从 9.84 降至 4.32 微秒。测量只包围 `Encoder::replace`，不含构建测试画面和编码。见[提交前](../results/scheduling/commit-before.txt)和[提交后](../results/scheduling/commit-after.txt)。

## 连接 ID 与 UDP 长度

64 位平台的 v4 实验使用 Quinn 原生的随机 4 字节连接 ID。每端的选择决定对方发往这一端时使用的 ID。[RFC 9000 §7.2](https://www.rfc-editor.org/rfc/rfc9000.html#section-7.2) 对首次客户端 Initial 的目标 ID 有单独的长度要求。实验中该字段仍为 20 字节。非零连接 ID 保留[连接迁移能力](https://www.rfc-editor.org/rfc/rfc9000.html#section-5.1)。TLS、认证标签、头保护、QUIC 拥塞控制和可靠流不变。

选择的前提是一个实验端口只承载一个会话。短随机 ID 的取值空间较小，[Quinn 随机生成器](https://docs.rs/quinn-proto/0.11.19/quinn_proto/struct.RandomConnectionIdGenerator.html)也没有默认生成器对未知 ID 的快速过滤能力。因此将无状态重置响应的最小间隔调至 1 秒。共享端口或负载均衡部署需要另行评估。在需要恢复默认行为的机器上设置 `TERN_DEFAULT_CID=1` 即可。v2、v3 和 32 位平台保留库默认值。

受控转发器只记录长度和方向。稳定的单字符回显常见 UDP 载荷由[每方向 37 字节](../results/adaptive/recovery.json)降至[每方向 33 字节](../results/scheduling/short-path.json)，单包少 10.8%。计入内层 IPv4 和 UDP 的 28 字节后，一个这样的往返由 130 降至 122 字节。额外 ACK、重传和外层隧道会改变真实总量。另测了[一端 8 字节、另一端 4 字节](../results/scheduling/asymmetric-path.json)和[端口迁移](../results/scheduling/short-migration.json)。

## 压力与恢复

[本地压力测试](../scripts/pressure_test.py)发 64 个按键，程序产生 5,000 次连续重绘，同时丢弃约 640 毫秒下行。原型会耗尽 1,024 个未确认状态并[退出](../results/scheduling/pressure-before.txt)。新版本在 [Linux](../results/scheduling/pressure.json) 和 [Mac](../results/scheduling/pressure-mac.json) 均触及 32 个未确认状态的上限，恢复后完成全部输入，显示并校验最终状态。

追加的测试在窗口满时开启同步输出，故意不发结束标记，并把下行中断再延长两秒。旧逻辑在收到第一帧恢复画面后还要[多等约一秒](../results/scheduling/hold-before.txt)。修正后，第一帧恢复画面到显示已超时的同步内容耗时为 [Linux 0.63 毫秒](../results/scheduling/hold.json) 和 [Mac 0.90 毫秒](../results/scheduling/hold-mac.json)。这里只计网络已恢复、客户端已收到第一帧之后的间隔。

## SSH 配对实测

[最终 v4](../results/scheduling/release/after.jsonl) 和 [SSH](../results/scheduling/release/ssh.jsonl) 各 14 个新会话，同一台 Mac 上运行相同 PTY 程序。每个场景、每种传输各两轮，每轮 32 键，第二轮交换顺序，共 896 次按键。每次等到网格出现目标文本，额外等待 25 毫秒再输入。Neovim 无用户配置，Codex 与 Claude Code 只测未提交草稿，不发出模型请求。ReTern 使用本地中继和 `watch`，SSH 使用未启用压缩的 OpenSSH 与本地 Ghostty 观察器。终点是文本可见，不含显示器刷新。

表中延迟合并两轮计算，单位为毫秒。流量按每个 32 键会话取上下行之和再平均，取整到字节。稳定期使用 Quinn UDP 载荷与 Linux TCP 数据字节，排除启动和退出。全程计入 SSH 引导和应用启动，采用 OpenSSH 会话计数，ReTern 另加发出最终 OK 前的 QUIC 载荷。均不含 IP、TCP、UDP 和隧道头。纯 ACK 在 TCP 数据字节计数中占零。


| 场景 | v4 P50 / P95 | SSH P50 / P95 | 稳定期字节，v4 / SSH | 全程字节，v4 / SSH |
| --- | ---: | ---: | ---: | ---: |
| 纯回显 | 40.05 / 40.98 | 40.36 / 41.82 | 2,311 / 2,304 | 19,260 / 9,864 |
| Neovim | 41.27 / 43.76 | 40.83 / 42.86 | 2,718 / 6,320 | 20,750 / 27,776 |
| Codex | 43.89 / 45.87 | 43.35 / 45.87 | 2,561 / 11,290 | 21,312 / 24,132 |
| Claude Code | 47.77 / 58.36 | 47.15 / 53.42 | 3,892 / 5,522 | 22,404 / 18,304 |
| 滚动 | 43.23 / 46.60 | 42.28 / 43.55 | 7,555 / 70,512 | 24,298 / 77,760 |
| 同内容重绘 | 42.28 / 44.55 | 42.34 / 44.09 | 2,598 / 70,674 | 19,334 / 77,850 |
| 交替填充与清空 | 42.52 / 44.71 | 41.59 / 44.28 | 4,648 / 40,524 | 21,372 / 47,916 |

[汇总](../results/scheduling/release/summary.jsonl)中，ReTern 的 534 个状态均完成校验，最多同时有 4 个未确认状态。纯回显的中位数比 SSH 少 0.31 毫秒，同内容重绘少 0.06 毫秒。另五项比 SSH 多 0.44 到 0.95 毫秒。只有两轮，亚毫秒差距可能落入链路和调度抖动范围。Claude Code P95 仍比 SSH 多 4.94 毫秒。主测试期间补入了满窗口时的同步输出超时修正，普通样本均未触及窗口限制。此前[另一轮配对记录](../results/scheduling/paired/summary.jsonl)保留供判断波动，不与本表混合。

稳定期 Neovim、Codex、Claude Code 的字节分别减少 57.0%、77.3%、29.5%。计入启动后，Neovim 和 Codex 分别减少 25.3% 和 11.7%，Claude Code 多用 22.4%，纯回显多用 95.3%。短会话中的 SSH 引导和 QUIC 建连仍然昂贵。两次测量中的 CLI 动画与帧数可能不同。

[反向测试](../results/scheduling/release/sync.txt)由 Linux 发送，Mac 接收。无注入、间歇丢弃、突发丢弃分别应用 180、101、36 帧，均收敛到状态 180。后两组在接收端对已交付的 QUIC 数据报做丢弃和延迟注入。独立的[转发实验](../results/scheduling/release/recovery.json)在 UDP 层丢弃加密数据报。最后一次测试中，双向中断 1 秒后按键到恢复共 1.861 秒，含中断时间。三次单独丢弃末包的恢复用时分别为 176、177、178 毫秒。另有[热重接与端口迁移](../results/scheduling/release/relay.json)、[新旧 v4 程序互通](../results/scheduling/release/interop.jsonl)、[终端绘制回放](../results/scheduling/release/tty.jsonl)和[退出与等待检查](../results/scheduling/release/regression.txt)。

## 复测

先依照 [README](../README.md) 在两端构建。`HOST`、`IP` 和 `REMOTE` 分别指 SSH 主机、Mac 实验地址和项目绝对路径，输出目录用新路径。压力测试只使用本地回环与自行启动的进程。

```sh
cargo test --locked --release
cargo test --locked --release --test delta single_row_commit_cost -- --ignored --nocapture
python3 scripts/pacing_test.py
python3 scripts/pressure_test.py
python3 scripts/pressure_test.py --hold
python3 scripts/adaptive.py "$HOST" "$IP" "$REMOTE" results-new
python3 scripts/adaptive_summary.py results-new
python3 scripts/path_test.py "$HOST" "$IP" "$REMOTE" --v4 --expect-cid 4
python3 scripts/relay_test.py "$HOST" "$IP" "$REMOTE" --v4
TERN_TRACE=1 python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --via relay-v4 --app echo --samples 32 --counters 2>echo.trace
python3 scripts/frame_timing.py echo.trace
```

