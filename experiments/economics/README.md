# ReTern 会话成本复算

[模型、推导和解释](../../docs/model.md) · [双机原始计数](measurements.jsonl) · [汇总](summary.json) · [计量补丁](meter.patch)。实验不改客户端、服务端、Quinn 或默认协议。使用 Python 3.11+ 标准库，在仓库根目录运行。

```sh
python3 experiments/economics/model.py
python3 experiments/economics/model.py --json > target/economics-check.json
diff -u experiments/economics/summary.json target/economics-check.json
python3 -m unittest discover -s experiments/economics
```

模型读取本目录的 54 个完整会话，复核原有 [echo](../echo/measurements.jsonl)、[ack](../ack/measurements.jsonl)、[rtt](../rtt/measurements.jsonl) 中所有带方向的 UDP 包长，以及 [18 次认证对照](../../results/session2/handshake.jsonl)。不同实验仅分表比较。训练与检验按每个会话的样本数划分。`eligible_n` 是在拟合假设下 ReTern 载荷不多于 SSH 的正整数区间。空数组表示无解，右端 null 表示没有上界。`first_screen` 单独给出滚屏的一次性余项与每次更新的估计。`ipv4_scenario` 按 UDP/IP 28 B 或 TCP/IP 40 B 计，不含选项、隧道、链路头与卸载修正。

## 重新采集

需要已经建好的 Linux、Mac 两端 release 程序、可信的管理 SSH、可达的 UDP、Linux 的 ss 和 /proc、Mac 的 /usr/bin/time 及各应用。主机参数与 [bench.py](../../scripts/bench.py) 相同。原生连接两端使用新建临时身份。管理 SSH 用于启动受控环境，ReTern 身份认证及数据传输均走原生 QUIC。AI CLI 只在临时空目录操作未提交草稿。每次成功的 ReTern 测量都须通过服务端最终回执。不要对正在使用的终端输入做采集。

```sh
sh experiments/economics/collect.sh "$HOST" "$IP" "$REMOTE" > target/economics-new.jsonl
python3 experiments/economics/model.py --source target/economics-new.jsonl
```

采集器只在 target 下的临时目录给现有基准脚本副本打补丁。先按应用交替顺序跑 3 轮 16 次输入，接着各跑 1 轮 48 次。最后用普通回显单测 3 对空闲 24 秒后的 16 次输入。若某次中断，用 `SKIP` 指定已有完整行数，继续追加到同一份新记录。`UNTIL` 是本次要完成的最后一条序号，从 1 开始。不要用新记录覆盖本目录的原始样本。

本次采集在完成第 20 条后，执行脚本的进程收到终止信号，临时目录清理，下一项未能导入计数模块。该项在建连前中止，从第 21 条续采。后续按相同顺序分批完成。另有一次 10 秒空闲的[试跑](pilot.jsonl)，未纳入统计。

## 窗口和计量误差

- `opening` 截止到应用就绪再等 380 ms。包含认证、初始网格和应用初始化。Neovim 已进入插入模式。ReTern 从临时转发器观察到的首个 UDP 包起算。SSH 从该测试 TCP 连接的累计计数起算，禁用复用、压缩，运行仓库的 raw PTY 桥。远端启动脚本计入 SSH 测试连接。ReTern 的服务管理连接单列，不计入对照。
- `idle` 是可选的无输入阶段。`steady` 从上一阶段终点计到末次发送、等待画面和目标间隔结束后再等 380 ms。每次输入都等到确认内容，实际间隔可以超过 80 ms。`through_window` 直接读取终点累计量，逐方向核对其等于此前各段之和。`exit_udp` 另计至原生程序关闭，SSH 的退出日志采用不同口径，故不加入共同终点。
- ReTern 的正包长为上行，负包长为下行。记录长度，不读取密文内容。SSH 使用 Linux ss 的 bytes_sent、bytes_received、segs_out 和 segs_in。TCP 纯确认也计段，重传和分段卸载影响口径。不要把两个数据源当物理链路抓包。`up/down` 含管理流量，`state_bytes` 覆盖会话首尾，都不用于计算交互载荷。
- 客户端 CPU 是窗口内所测 Linux 进程各线程 schedstat 的差，PSS 是窗口结束时 smaps_rollup 快照。ReTern 计 open 和 watch，SSH 计 ssh 和 observe。Python 测试器、UDP 观测器和 ReTern 管理 SSH 排除在客户端 CPU 之外。观察器路径不同。这是测试配置的代价，无法分离 VT、协议和进程间通信。Mac 的 time -lp 覆盖整个命令及其子进程，计时分辨率约 10 ms，未计 SSH 服务进程。
- 每次运行观测目标内容首次出现在网格的时间。未启用预显，不含物理显示延迟。`ready_ms` 对 ReTern 含管理端启动，`native_ready_ms` 从运行 open 起计。两者不作同一含义的时延比较。单次留出只检验一种长度，无独立路径或跨日保证。
