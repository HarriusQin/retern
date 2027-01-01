# 普通回显能省掉什么

2027-01-01。Linux 客户端与 macOS 服务端。独立实验程序 `target/release/tern-echo-lab` 使用协商标识 `tern-session/2-echo`。两端都运行实验程序时生效。本实验保留当时的语法和计量。后续[原生 v3](../../docs/session3.md)已加入回显合并及独立的成本选择，不与实验 ALPN 混用。

**保留真实远端字符，只合并输入确认。** 原生版本 2 已经把两个消息装进同一个 UDP 包，但仍分别在控制流、可靠画面流中各发 1 B，各带一个 QUIC STREAM 帧头。测得连续输入时常见下行包长度为 38～39 B。实验版把它降到 32～33 B。样本中上行常见长度为 34 B。

## 编码

只有可靠流的隐式回显能合并。若服务端已有写完 PTY 的输入确认，取走一个计数，给远端显示的 ASCII 字节置最高位。普通回显仍是 `20..7e`，附带一次输入确认的回显是 `a0..fe`。原来带显式序号的长回显在这个实验版本中加 `1c` 前缀。可选的检查点标志 `1d` 位于这些字节之前。两端通过 TLS ALPN 区分语法，旧端保持原有格式。

确认与字符各自有独立语义，无需取待确认队列里的按键做显示。如果输入还未写完，画面不会等待。没有适合的画面时，确认沿用原来的独立通道和 8 ms 合包期限。数据报不能携带隐含确认。重连仍以服务端输入水位对齐，显示上下文按连接重置。

## 双机对照

取应用已就绪之后的双向加密传输载荷。ReTern 记录 UDP 载荷，SSH 使用 Linux `ss` 的 TCP 载荷。都不含 IP、TCP/UDP 头和外层隧道，因此不能由本表直接推算整条链路的字节数。所有样本均等待远端确认画面，未启用推测显示。

| 每轮 16 键，目标间隔 80 ms | 第 1 轮 B | 第 2 轮 B | 第 3 轮 B | 载荷中位数 B | 三轮各自延迟中位数的中位数 ms |
|---|---:|---:|---:|---:|---:|
| 原生版本 2 | 1,187 | 1,211 | 1,208 | 1,208 | 59.53 |
| 实验版 | 1,098 | 1,174 | 1,124 | 1,124 | 54.10 |
| SSH | 1,152 | 1,152 | 1,188 | 1,152 | 55.88 |

三轮轮换运行顺序。实验版比版本 2 的载荷中位数少 7.0%，比 SSH 少 2.4%。第二轮载荷仍高于 SSH。按键频率、ACK 定时和路径波动都会改变结果。合并不减少交互所需的网络往返次数，不能从这几轮推断稳定延迟优势。

| 另外两次对照，每格一轮 | 版本 2 B | 实验版 B | SSH B |
|---|---:|---:|---:|
| 64 键，80 ms | 5,637 | 4,599 | 4,608 |
| 16 键，160 ms | 1,526 | 1,460 | 1,152 |

慢速时单独的 QUIC 确认包重新出现。复测把服务端请求的最大确认等待从 40 ms 改为 120 ms，实验版上行仍各 32 包，载荷分别为 1,464 B 和 1,489 B。锁定的 quinn-proto 0.11.19 在 `connection/ack_frequency.rs` 的 `candidate_max_ack_delay` 中用 RTT 和 25 ms 下限约束请求值。本次没有修改 Quinn 实现。另在第 9 键后丢弃一个至少 30 B 的返程包，默认等待下该键耗时为 299.43、292.84 ms，长等待请求下为 248.08、279.54 ms。四次都恢复并通过最终回执，样本不足以据此改变默认值。两次未取得服务端启动信息的运行在测量前就终止了，表中使用补跑的完整样本。

[23 条原始记录](measurements.jsonl)保留了单键耗时和实测包长。`lengths` 里的正数为上行，负数为下行。`combined` 是整场合并的计数。附加测试覆盖大小写变换、掩码、连续 72 次无回显输入和切断 UDP 10 秒后的恢复。

## 重现

在已有项目依赖的 Linux 和 Mac 目录分别执行 `sh experiments/echo/build.sh`。它把[补丁](echo.patch)应用到 `target` 下的隔离副本，构建独立实验程序并打印 `LAB=...`。下面的 `LAB` 使用 Linux 输出的相对路径。管理 SSH 仅用于启动双机测试和读取计数。测试不使用真实会话的身份或输入。

```sh
python3 "$LAB/scripts/masks.py" "$HOST" "$IP" "$REMOTE"
python3 "$LAB/scripts/session_test.py" "$HOST" "$IP" "$REMOTE" --cut
for exe in target/release/retern target/release/tern-echo-lab
do
  python3 "$LAB/scripts/bench.py" "$HOST" "$IP" "$REMOTE" --via relay-session --exe "$exe" --app echo --samples 16 --period-ms 80 --counters
done
python3 "$LAB/scripts/bench.py" "$HOST" "$IP" "$REMOTE" --via ssh --app echo --samples 16 --period-ms 80 --counters
```

用 `--period-ms 160` 复测慢速输入，使用 `--drop-at 9 --drop-min-bytes 30` 注入一次丢包。实验程序支持 `TERN_ECHO_LONG_ACK=1` 对照 120 ms 请求。
