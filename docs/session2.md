# 原生会话的快速恢复与 v7 数据通道

2027-01-01，Linux 客户端与 macOS 服务端。默认协商 `tern-session/2`，支持旧版 `tern-session/1`。部署、配对、首次连接和重启命令见[使用指南](session.md)。线格式见[协议 §6.14](../PROTOCOL.md#614-原生快速恢复-tern-session2)。

**这轮最明确的收益是恢复速度和稳态流量。** 在这条路径上，重启中继到重新看到原进程的中位时间从 251 ms 降到 177 ms。Neovim、Claude Code 和 Codex 编辑时的双向载荷都低于 SSH。普通回显仍多传了 3.3%，确认画面也没有在每个应用中都更快。

## 哪些信息可以不再发送

客户端按完整指纹缓存核对过的服务端公开身份，服务端只在会话内存里保留获准的客户端公钥。命中时跳过两份各 1,986 B 的公开身份。每次连接仍使用新的 TLS 通道、随机请求、令牌持有证明及双方新生成的 Ed25519 和 ML-DSA-65 签名。身份缓存可删除，损坏或缺失时重新走完整交换。

快速恢复通过独立 TLS exporter 生成下一令牌。客户端在发请求前把新旧凭据写入原子更新的记录，服务端核准并接管后直接返回输入进度。这省掉一次应用层往返。版本 2 完整交换共 10,918 B，快速交换 6,857 B，均含类型字节和最终水位，未计 TLS、QUIC 和画面。快速交换中仍有 6,750 B 是新签名。当前双签名要求决定了这部分开销，优化没有使用 0-RTT 或跳过验证。

| [回显会话交错测试](../results/session2/handshake.jsonl) | 首次打开 ms | 重启到首屏 ms | 恢复期双向 UDP 载荷 B |
|---|---:|---:|---:|
| 版本 1 | 304.6 | 250.7 | 19,098.5 |
| 版本 2 强制完整交换 | 297.4 | 253.4 | 17,971 |
| 版本 2 快速恢复 | 299.3 | 176.9 | 13,683.5 |

每组 6 次，轮换运行顺序，表中为中位数。恢复从启动新中继进程计时，包含新连接、认证、凭据同步落盘、观察端接入和首次显示匹配内容。此前等待程序离线输出的 650 ms 不计入。相对版本 1，恢复时间降低 29.4%，UDP 载荷降低 28.4%。相对同版完整交换分别降低 30.2% 和 23.9%。QUIC 分包、填充和重传会改变线上的差距。首次打开仍走完整流程。

## 稳态交互与 SSH 对照

同一客户端、服务端和应用。每格为一轮 16 次输入，目标间隔 80 ms。粘贴每次 48 个 ASCII 字节，其他组每次 1 字节。表内延迟从发出输入计到观察端读到对应的远端确认画面。关闭本地预显。Claude Code 和 Codex 仅编辑隔离目录里的草稿，未提交给模型。

| [原始记录](../results/session2/steady.jsonl) | SSH 载荷 B | 原生 1 载荷 B | 原生 2 载荷 B | SSH 中位 ms | 原生 2 中位 ms |
|---|---:|---:|---:|---:|---:|
| 普通回显 | 1,152 | 1,886 | 1,190 | 58.26 | 59.22 |
| Neovim | 3,232 | 2,190 | 1,400 | 54.73 | 58.70 |
| Claude Code | 2,348 | 2,923 | 1,506 | 62.05 | 65.06 |
| Codex | 5,896 | 1,979 | 1,412 | 60.28 | 58.62 |
| 分块粘贴 | 2,816 | 3,554 | 2,072 | 56.81 | 55.81 |
| 滚屏 | 35,128 | 5,308 | 4,585 | 63.28 | 59.37 |

取 `steady.tx + steady.rx`。SSH 使用 Linux `ss` 中该连接的 TCP 载荷计数，关闭压缩。ReTern 使用本地转发器实数双向加密 UDP 载荷。两者都不含 IP、TCP/UDP 首部、隧道封装及建连阶段。管理 SSH 仅用于在 Mac 启动临时环境和收集统计，未计入 ReTern 稳态值。原始 JSON 的 `up/down` 另含管理及启动流量。路径会抖动，部分功能测试在恢复采样期间并行运行。样本量不足以判断长期尾延迟或几毫秒差距的显著性。

### 调优与代价

- **合并确认。** 输入写入结束后最多等 8 ms，把确认和画面交给同一轮 QUIC 发送。有画面就立刻发送，后续确认不会推迟第一条的截止时间。同时沿用 v7 的 QUIC ACK 等待策略。[调优前](../results/session2/before-coalescing.jsonl)普通回显共 69 包、1,998 B，调优后 33 包、1,190 B。此对照包含两项改动，无法单独归因。
- **复用已知信息。** 16 次粘贴全部命中共享输入。整场画面编码含初始和退出帧，从 911 B 降到 104 B。UDP 载荷仍有 2,072 B，其中包含上传的文字和包开销。Neovim 使用 13 次引用，Codex 该轮没有命中。候选表示必须计入校验成本，只有更短才采用。
- **控制缓存寿命。** 发送端和接收端的输入引用分别在 250 ms、1 s 后失效，模板的空闲寿命分别为 2 s、5 s。换连接时立即清空旧引用和未完成的画面队列。未确认按键只保存在中继进程的有界内存里。按键确认与画面确认分别推进。
- **区分预显和确认。** [单独的 Neovim 实验](../results/session2/checks.jsonl)通过真实 PTY 开启 `join --predict-fast`，16 次首次可见时间中位数 0.23 ms。首键 59.55 ms，其余 15 键的推测均得到确认。预显可能泄露本应隐藏的字符，默认关闭。敏感输入不要启用。

## 断网和错误恢复

| [每项一次](../results/session2/recovery.jsonl) | 杀掉中继再恢复到画面 ms | 切断 UDP 10 秒后，从恢复转发到积压输入可见 ms |
|---|---:|---:|
| 普通回显 | 179.18 | 1,220.46 |
| Neovim | 174.89 | 1,235.35 |
| Claude Code | 172.87 | 1,195.41 |
| Codex | 170.07 | 1,205.89 |

重启中继与链路断开是两项独立测量。后者包含 QUIC 重新尝试的等待时间，受断网时点影响。回显测试先丢下行确认，其他应用直接切断双向路径。恢复后要求凭据轮换、已有内容保留且追加文字无重无漏。服务端进程或主机重启后无法恢复 PTY。

- [认证与接管](../results/session2/auth.jsonl)覆盖两次在线接管、旧令牌失效、真实旧版客户端、两种缓存故障和 2 秒过期。另在快速请求落盘后阻断下行，杀掉中继。重新接入后确认纪元到达 3，证明提交成功但确认丢失的会话得到恢复。独立接管测试在首次 QUIC 握手前已退出管理 SSH，本地 PATH 不含 SSH。
- [丢包与回执](../results/session2/checks.jsonl)在第 9 次粘贴后丢弃一个 40 B 的下行 UDP 包，目标画面在 188.8 ms 后出现。该场共发出两次可靠修复，16 个目标和最终回执均通过。另有单元测试覆盖乱序、丢尾帧、输入引用失效、错误检查点、窗口满和错误回执。[原有 v7 入口](../results/session2/legacy-context.jsonl)也通过了三种上下文故障测试。
- Linux 和 Mac 本地各向不读取输入的程序写入 96 KB，确认持续显示到第 64 次进度更新，并在超时后回收进程组。双机真实终端测试另覆盖了前端脱离、重新接入、中文和彩色下划线以及从 96×24 到 110×30 的缩放。

## 复测

在两端构建 release 版本。以下命令在 Linux 项目目录运行，使用自有测试主机和新的临时身份。按[原生会话指南](session.md#重复测试)运行四种断网测试。如果使用旧版可执行文件，设置 `TERN_TEST_CLIENT` 指向其本地路径。`--lost-welcome` 需要远端路径给转发器留出截断回包的时间，脚本会校验确实发生了提交。

```sh
cargo test --release --locked
python3 scripts/session_pressure.py
python3 scripts/session_handoff.py "$HOST" "$IP" "$REMOTE"
python3 scripts/tty_relay_test.py "$HOST" "$IP" "$REMOTE" --session
for fault in --cache-missing --cache-wrong --lost-welcome --expiry
do
  python3 scripts/session_test.py "$HOST" "$IP" "$REMOTE" "$fault"
done

# 每轮变换下列三条命令的顺序
TERN_SESSION_V1=1 python3 scripts/session_test.py "$HOST" "$IP" "$REMOTE"
TERN_SESSION_FULL=1 python3 scripts/session_test.py "$HOST" "$IP" "$REMOTE"
python3 scripts/session_test.py "$HOST" "$IP" "$REMOTE"

for app in echo nvim claude codex paste scroll
do
  for via in ssh relay-session1 relay-session
  do
    python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --via "$via" --app "$app" --samples 16 --period-ms 80 --counters
  done
done
python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --via relay-session --app paste --samples 16 --period-ms 80 --drop-at 9
python3 scripts/bench.py "$HOST" "$IP" "$REMOTE" --via relay-session --app nvim --samples 16 --period-ms 80 --display fast
```
