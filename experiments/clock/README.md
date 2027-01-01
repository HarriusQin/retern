# 原生会话的确认等待与丢包恢复

`tern-clock-lab` 在原生会话协商到 `auth::echo` 后生效。两端显式启用 v3，或同时允许 v4。应用层的输入确认、显示发送、最终回执和认证流程保持原样。普通 `retern` 使用原版 Quinn。

## 对照方法

两台机器在项目根目录运行 `sh experiments/clock/build.sh`。需要原项目可用的 Rust、Zig、Ghostty 和 Cargo 离线缓存，以及 Python 3 和 patch。脚本将源码和锁文件复制到 `target/clock-repro.*`，从 Cargo 元数据定位已锁定的 Quinn，在副本中只应用[已测过的传输补丁](../ack/adaptive.patch)和[本次接入补丁](native.patch)。构建和检查成功后打印 `LAB=...`。以下 `LAB` 使用 Linux 上的值，`REMOTE` 为 Mac 端的项目绝对路径。

```sh
for mode in base timing cost; do
    TERN_ACK_POLICY="$mode" python3 "$LAB/scripts/bench.py" "$HOST" "$IP" "$REMOTE" \
        --via relay-session --exe target/release/tern-clock-lab \
        --app echo --samples 16 --period-ms 160
done
```

- Linux 脚本在两端设置 `TERN_SESSION_V3=1`，将 `TERN_ACK_POLICY` 传给 Mac 服务端并开启 `TERN_SESSION_STATS=1`。若需 v4，在命令前加 `TERN_SESSION_V4=1`。这个选项仍须双方支持，协商按原程序执行。
- `base` 使用常规请求。未设选项、值未知或协商为 v1/v2 时也走该分支。`timing` 只选择等待时间。`cost` 同时允许探测补发。输出 `ack_clock` 依次为 0、1、2。两种实验模式使用相同的成本函数。
- 可以在命令末尾加 `--drop-at 9 --drop-min-bytes 30`，在第 9 键首次上行后丢弃首个至少 30 B 的下行包。副本里的脚本取消了丢包前额外的 450 ms 停顿。建议单独运行正常和丢包组，轮换顺序。加 `TERN_INTERVALS=118,165` 可在固定目标间隔的基础上改成交替节奏。每键均等待远端画面，实际间隔会受回显耗时限制。
- 比较 `steady.tx + steady.rx`、上下行包数、`median`、`p95` 和丢包轮的 `ms[8]`。流量为本地转发器统计的双向加密 UDP 载荷，包括被丢弃的包，不含 IP/UDP 头、外层隧道、建连和管理 SSH。脚本检查每键画面和服务端 `final=ok`。`ack_extended` 为请求长等待的输出次数，`ack_peak_ms` 为观察到的最大已确认等待，`tail_requeues` 为补发计数。传输计数覆盖整条连接，可能超出稳态窗口。

单机可运行 `python3 experiments/clock/smoke.py`。测试打开临时身份和真实 PTY，在本机 UDP 转发器双向各延迟 27 ms，逐键核对 12 个输入和最终回执。默认运行 `base cost timing-loss cost-loss`，也可传入这些名字的子集。带 `-loss` 的用例在第 9 键执行一次相同的长度筛选。测试会检查非丢包组能否进入指定模式。压力很高时调度抖动可能导致实验退回基线，需结合 `peer_probes` 和 `ack_loss` 判断。该结果不能替代双机实测。

## 选择和保护

服务端记录 PTY 写完输入的通知时刻，只有恰好一个输入确认合入可靠普通回显时才使用该时刻。每连接只保留最近八个间隔，按由旧到新 1 至 n 加权。前 3 个完整间隔收集完毕后，对 40、70、98、125 ms 比较以下估算。40 表示恢复常规配置，Quinn 仍会根据 RTT 限制它。其余档位不超过最小 RTT 的三倍，档位间距避开 Quinn 的 20% 变化抑制。

```text
Pmiss(d) = 加权比例(max(按键间隔 − 最小 RTT, 0) + 5 ms > d)
成本(d)  = 22 B × Pmiss(d)
         + (d − 40 ms) × (0.04 + 3 × max(风险, 0.005)) B/ms
         + 切换请求时的 1.5 B
```

22 B 来自[旧实验的独立确认和顺路确认差额](../ack/README.md)。5 ms 是余量。延迟、风险与请求切换的价格是可检验的实验假设。风险用权重 1/8 的指数平滑估计每次观测间是否发生丢包、拥塞或双向立即确认请求，同一间隔多个信号只计一次。它不能作为真实丢包率。发现信号后先恢复常规配置并冷却 2 秒，恢复学习后风险仍会影响选择。非合并画面、独立应用确认、长停顿和 RTT 突变清空节奏样本。换地址或换连接重新学习。没有额外定时发包，静默期间的降档在下次输出时执行。

探测补发沿用 Quinn 补丁的边界。处理完同一包的确认范围之后，已验证的当前路径收到对端立即确认请求，且最后一个待确认包已经等待至少一个最小 RTT，才允许重排一个同代路径、单个非结束、1 至 16 B 的单向流片段。每次启用至多一次，保留原流偏移和拥塞控制。探测可能出于抖动，补发可能多余。长等待可能放大 RTT 估计和首次丢包代价，未启用额外 RTT 采样。

可另行执行 Quinn 的虚拟链路测试，开发依赖需在本地缓存中。

```sh
cargo test --release --locked --offline --manifest-path "$LAB/quinn-proto/Cargo.toml" \
  --target-dir "$LAB/proto-check" --no-default-features --features rustls-aws-lc-rs --lib
```

## 双机记录

[paired.jsonl](paired.jsonl) 包含 19 场正常、丢包及输入间隔交替的测试。实测取舍见[对照分析](../../docs/session4.md#ack-试验)。重跑使用构建脚本返回的 Linux LAB 目录，Mac 上也须先构建实验版。

```sh
python3 experiments/clock/compare.py "$LAB" "$HOST" "$IP" "$REMOTE" > target/clock-new.jsonl
python3 experiments/next/report.py clock
```

最后一行核算的是仓库保存的记录。实验程序保存每个方向的总长度、包数、单键耗时和丢包标记，不含每个包的长度序列。
