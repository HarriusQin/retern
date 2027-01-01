# ReTern v7 与四种远程终端传输方式

2027-01-01，Linux 客户端到 macOS 服务端。比较现有 ReTern v7、Mosh 1.4.0、Eternal Terminal 7.1.1（ET）、OpenSSH 10.6p2 和同一 OpenSSH 加 `-C`。本轮只增加测试能力，未调整 ReTern 的编码、检查阈值、拥塞控制或默认版本。

## 结论

- ReTern v7 在八种负载中有 7 种的主通道载荷最小，包括 48 B 输入块、交替面板、滚动、重绘、Neovim、Codex、Claude Code。单键回显的 ET 载荷更小，ReTern 的包数更少。
- Mosh 关闭本地预测后，常规回显的中位等待比 ReTern 长约 10 ms。单次下行丢弃后，Mosh 的三次等待中位数为 101.17 ms，ReTern 为 183.59 ms。默认预测开启时，Mosh 在 Neovim 的首次可见中位数只有 0.40 ms。接收端预测与丢包恢复应该分别优化。
- ReTern 和 SSH 的常规回显时间接近。节省字节的主要收益出现在大量重复输出。Claude Code 上 v7 与 ET 的平均载荷只差 125 B，约 3%，小于两轮间可能出现的重绘波动。详见[可复算汇总](../results/compare/summary.json)。

## 一次输入从哪里开始、在哪里结束

- 两端使用同一组真实应用或受控程序。窗口 96×24。Neovim 使用 `-u NONE -i NONE -n`。Claude Code 运行 `--bare`，Codex 使用隔离目录和本地测试配置。两者只编辑草稿，不发送模型请求。
- 粘贴每次覆写 48 个确定性 ASCII 字符，其余每次输入一个字符。测量从驱动写入开始，到本地观察器读到预期文字为止。每次匹配后再等 25 ms。与其他应用复用同一套可见文字判定。Mosh 和 ET 使用本地伪终端，和 SSH 一样通过 Ghostty VT 解释 ANSI。ReTern 通过中继观察已重建网格。没有测量 GPU 绘制、显示器扫描或真实键盘事件。
- 主表关闭 Mosh 的本地预测。这样计时需要看到远端更新。另测默认和强制预测，避免忽略 Mosh 在操作手感上的优势。逐次文字匹配无法验证所有样式、历史滚屏和光标状态。ReTern 额外检查完整状态序列回执，其他协议没有接入这个回执。
- [第一组](../results/compare/paired.jsonl)交替运行 v7、Mosh、SSH -C。[第二组](../results/compare/tcp.jsonl)交替运行 ET、SSH。每组各跑两轮，第二轮反序，合计 80 个会话、2,560 次输入。各组分时运行。ET 初测的登录提示符与 Claude Code 相似，出现一次等待超时。收紧应用就绪条件后补跑缺失的会话。主表只包括完整的 32 次输入。修正了 ET 异常退出清理，另行强制中断客户端，未生成残缺记录，后台服务与辅助进程均退出。
- 除去 SSH 引导、应用预热和退出。开始测量前静置 380 ms，末次输入后保留 25 ms 间隔和 380 ms 收尾时间。ReTern 和 Mosh 由同一个回环转发器计数，统计主数据通道的完整加密 UDP 载荷。SSH 和 ET 用 Linux `ss -tinp` 按客户端进程统计 TCP 数据字节与报文段。ET 的临时服务管理连接、ReTern 的引导连接均不计入主数据通道。这组数据不适用于比较短命令的总连接成本。
- UDP 转发器增加一次本机收发，也可能改变路径元数据和传输行为。TCP 与 UDP 的计数都不包含 IP、链路或隧道封装。每个表格单元的字节数是两轮平均值。时间统计合并两轮 64 次输入。两轮样本无法支持毫秒以内的稳定排名。

## 每 32 次输入的双向载荷

单位 B，越小越好。动态应用的不同进程可能产生不同重绘。SSH -C 已检查协商日志，确认实际启用压缩。

| 场景 | ReTern v7 | Mosh | ET | SSH | SSH -C |
| --- | ---: | ---: | ---: | ---: | ---: |
| 单键回显 | 2,134 | 7,761 | **1,612.5** | 2,304 | 2,838 |
| 48 B 输入块 | **3,868** | 13,180.5 | 4,800 | 5,632 | 5,760 |
| 交替面板 | **2,351.5** | 8,712.5 | 40,160 | 40,578 | 20,522 |
| 滚动 | **7,292** | 63,222.5 | 70,608 | 70,638 | 55,878 |
| 重绘 | **2,277** | 7,860.5 | 70,608 | 70,566 | 34,392 |
| Neovim | **2,394** | 9,687.5 | 5,482 | 6,320 | 5,504 |
| Codex | **2,380.5** | 11,018 | 9,673 | 11,188 | 11,212 |
| Claude Code | **4,077** | 9,347 | 4,202 | 5,762 | 5,178 |

## 等待远端画面的时间

每格为 P50 / P95，单位 ms。Mosh 主表使用 `MOSH_PREDICTION_DISPLAY=never`。

| 场景 | ReTern v7 | Mosh | ET | SSH | SSH -C |
| --- | ---: | ---: | ---: | ---: | ---: |
| 单键回显 | 40.26 / 41.74 | 50.40 / 52.41 | 40.38 / 42.54 | 40.50 / 42.80 | 40.39 / 41.86 |
| 48 B 输入块 | 40.53 / 43.60 | 50.74 / 54.33 | 40.29 / 42.12 | 40.22 / 41.43 | 40.45 / 41.86 |
| 交替面板 | 42.67 / 44.67 | 52.20 / 55.10 | 42.09 / 45.45 | 41.87 / 44.75 | 41.64 / 43.50 |
| 滚动 | 43.42 / 45.34 | 53.53 / 56.83 | 43.83 / 45.52 | 42.54 / 44.50 | 42.99 / 45.42 |
| 重绘 | 42.62 / 44.25 | 51.97 / 53.65 | 43.52 / 45.10 | 42.57 / 44.17 | 42.55 / 44.03 |
| Neovim | 41.56 / 43.07 | 51.35 / 53.81 | 41.03 / 43.73 | 40.71 / 42.43 | 40.95 / 44.58 |
| Codex | 44.48 / 47.25 | 54.08 / 56.10 | 43.80 / 46.03 | 43.76 / 47.75 | 43.94 / 49.80 |
| Claude Code | 47.51 / 58.02 | 57.95 / 73.72 | 46.18 / 57.83 | 46.74 / 54.14 | 48.09 / 56.76 |

## 为什么单键回显要同时看包数

| 传输方式 | 上行 B | 下行 B | 双向包数 | 载荷 B | 含最小头部估算 B |
| --- | ---: | ---: | ---: | ---: | ---: |
| ReTern v7 | 1,088 | 1,046 | 65.5 | 2,134 | 3,968 |
| Mosh | 2,584.5 | 5,176.5 | 99 | 7,761 | 10,533 |
| ET | 812.5 | 800 | 100 | 1,612.5 | 5,612.5 |
| SSH | 1,152 | 1,152 | 98 | 2,304 | 6,224 |
| SSH -C | 1,430 | 1,408 | 100 | 2,838 | 6,838 |

估算列按观察到的每个 TCP 段加 40 B、UDP 数据报加 28 B。模型只计入最小 IPv4 和 TCP 或 UDP 头部。TCP 选项、网卡合并与分段、重传、隧道和物理链路都可能改变实际成本。没有把估算数当成抓包值。

## 本地预测与直连复核

| 场景 | Mosh 展示策略 | 首次出现 P50 ms | P95 ms | 低于 10 ms 的次数 |
| --- | ---: | ---: | ---: | ---: |
| 单键回显 | adaptive | 0.23 | 25.24 | 30 |
| 单键回显 | always | 0.23 | 26.70 | 30 |
| Neovim | adaptive | 0.40 | 23.72 | 30 |
| Neovim | always | 0.32 | 22.95 | 30 |

[本地预测试验](../results/compare/prediction.jsonl)每格 32 次输入。`adaptive` 为 Mosh 的默认策略，`always` 仍受预测器自身置信度约束。这里只看字符首次出现，不保证该时刻远端已经执行输入。不能直接与主表的远端等待时间相减。

[绕过转发器的 v7 复测](../results/compare/direct.jsonl)各运行一次，读取中继内的 Quinn 计数。单键回显为 2,437 B、P50 40.13 ms。Neovim 为 2,603 B、P50 41.37 ms。路径和计数器会影响具体数值，应在同一口径内比较。

## 一次下行丢弃后的代价

每轮 12 个输入块，第七次之前额外静置 450 ms。转发器看到下一份上行后，丢弃紧随其后的一份下行加密数据报，不读取内容。用长度确认触发上行至少有 48 B。两端按同一规则处理，不能声称丢掉的是相同语义的更新，因为它也可能是确认或控制数据。[门控复测](../results/compare/loss.jsonl)与先前[未等待上行的预试](../results/compare/loss-pilot.jsonl)分开保存。

| 传输方式 | 触发上行 B | 丢弃下行 B | 第七次等待 ms | 三次中位数 ms | 各轮其余 11 次 P50 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| ReTern v7 | 86 / 86 / 86 | 34 / 34 / 33 | 191.79 / 183.59 / 180.43 | 183.59 | 40.44 / 40.65 / 39.99 |
| Mosh | 117 / 129 / 123 | 142 / 143 / 138 | 101.17 / 101.4 / 100.23 | 101.17 | 50.23 / 50.33 / 51.5 |

[当前服务端](../src/main.rs)在交互模式下按 `2 × RTT + 50 ms` 设定无进展修复期限。[客户端](../src/client.rs)可将部分应用确认推迟约 34 ms，等待下一笔输入一起发送。在 40 ms RTT 下，正常确认就可能用约 74 ms。仅仅把修复定时器压到 60 ms 会有误判的风险。更适合比较的做法是让接收端明确反馈仍可使用的基线，再测量修复额外字节、误触发率和 P95 等待时间。

## 各协议可借鉴的机制

| 方案 | 如何利用已有信息 | 与 ReTern 的关系 |
| --- | --- | --- |
| [Mosh 1.4.0](https://github.com/mobile-shell/mosh/blob/mosh-1.4.0/src/protobufs/transportinstruction.proto) | 传递旧状态、新状态、确认和可丢弃的编号。[发送端](https://github.com/mobile-shell/mosh/blob/mosh-1.4.0/src/network/transportsender-impl.h)在已确认状态之外估计接收方可能拥有的较新状态，随 RTT 调整发帧间隔。[屏幕差分](https://github.com/mobile-shell/mosh/blob/mosh-1.4.0/src/statesync/completeterminal.cc)与[本地预测](https://github.com/mobile-shell/mosh/blob/mosh-1.4.0/man/mosh.1)分开。 | 保留接收端自己选择展示方式的权利。值得单测可撤销的预测层，明确区分“本地已显示”和“远端已确认”。 |
| [Eternal Terminal 7.1.1](https://github.com/MisterTea/EternalTerminal/blob/et-v7.1.1/src/base/BackedWriter.cpp) | [SSH 负责引导，独立 TCP 通道维持会话](https://github.com/MisterTea/EternalTerminal#installed-programs)。依序保存可恢复的数据，重接时按对方的接收进度找回缺口。 | 缓存失活应同时有进度依据和容量上限。对稀疏单键交互，ET 的小记录尤其值得比较。跨连接恢复与 ReTern 现有的同连接中继重接是不同能力。 |
| [OpenSSH -C](https://man.openbsd.org/ssh.1#C) | 在 SSH 分组的有效载荷上启用[流式压缩](https://www.rfc-editor.org/rfc/rfc4253.html#section-6.2)。同一压缩上下文可利用先前数据。 | 密集重复的输出可能获益。单键数据很短，应按完整传输成本决定是否压缩。 |
| [ROHCv2](https://www.rfc-editor.org/rfc/rfc5225.html) | 按分组类型使用 3 位或 7 位 CRC 检查重建后的头部。区分动态和静态上下文损坏，提供 NACK 与 STATIC-NACK 等反馈。 | 与 v7 的自适应检查最接近。可借鉴分层失效和恢复，不直接套用头部 CRC 的位数。 |
| [RTP/AVPF PLI](https://www.rfc-editor.org/rfc/rfc4585.html#section-6.3.1) | 接收端报告预测链可能中断，编码端依带宽和拥塞状况决定如何刷新。 | 反馈携带接收端已知事实，具体发送哪种恢复表示仍由发送端选择。 |

ROHC 和 RTP 只参与机制对照。Mosh 的状态编号、ET 的恢复序号和传输层认证都不能单独验证 ReTern 定义的完整可见网格。v7 继续保留每次引用显示前的检查，以及退出时的完整序列回执。

## 下一项值得验证的取舍

v7 的拒绝路径会清空引用并以可靠全量快照恢复。建议先把“输入或模板已过期”和“重建网格摘要不符”区分开。若接收端仍有双方确认、可独立验证的基线，可尝试一次不依赖失效引用的普通区间修复。基线不明确、修复失败或再次校验不符时立即退回完整快照。单纯丢包的超时修复已经可以使用区间差分，优化时应单独统计两条路径。上述分层拒绝尚未实现。

## 复现与运行边界

两台机器均使用项目 release 构建。Mosh、ET 的包解开到各自的 `target/compare`，只为临时进程指定库路径。还可把参数指向已有的可执行文件。本次在两端运行客户端和服务端的对应版本，未注册后台服务。Mosh 通过 SSH 一次性引导。ET 使用仅绑定远端测试地址的独立临时服务、临时目录与私有控制套接字。结束 SSH 管理会话后服务退出。所有对比都是单个客户端。对照不覆盖睡眠数小时、跨网切换、并行会话或重建历史滚屏。

在 Linux 仓库根目录执行。`HOST` 为 SSH 目标，`IP` 为 Mac 的可达私网 IPv4 地址，`REMOTE` 为 Mac 上的项目绝对路径。输出目录请选空目录，原始记录无需重跑即可离线复算。

```sh
python3 scripts/compare_summary.py results/compare
python3 scripts/peer_test.py
python3 scripts/compare_test.py

out=$(mktemp -d)
mosh_client=target/compare/prefix/usr/bin/mosh-client
mosh_server="$REMOTE/target/compare/mosh-server"
python3 scripts/compare.py "$HOST" "$IP" "$REMOTE" --mosh-client "$mosh_client" --mosh-server "$mosh_server" > "$out/paired.jsonl"
python3 scripts/compare.py "$HOST" "$IP" "$REMOTE" --tcp --et-client target/compare/run-et --et-server "$REMOTE/target/compare/run-etserver" --et-terminal "$REMOTE/target/compare/run-etterminal" > "$out/tcp.jsonl"
python3 scripts/compare.py "$HOST" "$IP" "$REMOTE" --loss --mosh-client "$mosh_client" --mosh-server "$mosh_server" > "$out/loss.jsonl"
for app in echo nvim
do
  python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --app "$app" --via relay-v7 --counters >> "$out/direct.jsonl"
  for prediction in adaptive always
  do
    python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --app "$app" --via mosh --mosh-client "$mosh_client" --mosh-server "$mosh_server" --prediction "$prediction" >> "$out/prediction.jsonl"
  done
done
python3 scripts/compare_summary.py "$out"
```
