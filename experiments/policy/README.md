# 原生 v3 可复核实验

[运行与结论](../../docs/session3.md) · [协议](../../PROTOCOL.md#615-带写入确认的原生会话-tern-session3) · [汇总](summary.json) · [采集器](collect.py) · [复算器](report.py)

## 离线核对

在项目根目录使用 Python 3.11+。复算只读 JSONL。退出回归测试还需要本地的 release 版 ReTern。

```sh
python3 experiments/policy/report.py > target/policy-check.json
diff -u experiments/policy/summary.json target/policy-check.json
python3 -m unittest discover -s experiments/policy
python3 -m unittest discover -s experiments/economics
```

复算校验用例顺序与数量、协议标志、每次输入的包边界、方向与长度、各阶段字节和包数、丢包触发区间、旧端与断线重连结果。`collect.py` 在一次性临时目录应用[计量补丁](../economics/meter.patch)，使用原生二进制。远端身份和草稿均在临时目录。草稿只键入并退出，不发送模型请求。不要把真实会话输入作为负载。

| 数据 | 成功记录 | 条件 |
| --- | ---: | --- |
| [pilot](pilot.jsonl) | 6 | 双端与单端协商、基础用例 |
| [main](main.jsonl) | 63 | 初版，7 个工作负载 × 3 种传输 × 3 轮 |
| [ab](ab.jsonl) | 16 | 初版，32 次输入，交替打开和关闭短画面合并 |
| [loss](loss.jsonl) | 9 | 初版，第 9 次上行后丢首个至少 30 B 的下行包，160 ms 周期 |
| [long](long.jsonl) | 8 | 初版，各 48 次输入，与 main 的 16 次预测对照 |
| [checks](checks.jsonl) | 5 | 修正退出竞态、分离输入块直达后，掩码与静默、重启与切断 UDP |
| [confirm](confirm.jsonl) | 8 | 同上，7 个 v3 用例和 Claude Code v2 复核 |
| [compat](compat.jsonl) | 3 | 强制 v1，保留的旧 v2 二进制轮流做客户端、服务端 |
| [tuned](tuned.jsonl) | 63 | 最终策略，给有收益但未抵消耗时的首个窗口一次复查机会。重新轮换三种传输顺序 |

[追加的 Claude Code 对照](draft.jsonl)含 9 个独立会话，v2、v3 和 v3 关闭短画面合并各 3 次，顺序轮换。两批 63 场及其余各组共 190 条成功记录。

主表只用 tuned，不把调参样本混入。main 的 Claude Code v2 第 3 轮有一次观察器在退出时遇到 EPIPE，服务端退出码 0。采集器终止，修复前按原参数补跑这一条。后续用[本地半关闭测试](test_shutdown.py)重现了相同症状并核对结束标记完整、截断、缺失三条路径。没有把失败样本记为零耗时。数据文件只保存完整记录。

## 重新采集

两端按项目说明构建。Linux 客户端需能以已核对主机密钥的 SSH 启动 Mac 上的临时测试命令，Mac 需能运行 Neovim、Codex 和 Claude Code。设置 `HOST` 为 SSH 目标，`IP` 为 Mac 地址，`REMOTE` 为 Mac 项目绝对路径。原生协议认证不使用管理 SSH。

```sh
set -e
out=$(mktemp -d target/repeat.XXXXXXXX)
for suite in pilot main ab loss long checks confirm tuned draft
do
  python3 experiments/policy/collect.py "$HOST" "$IP" "$REMOTE" --suite "$suite" > "$out/$suite.jsonl"
done
# 确认两端均有保存的旧版 target/policy/tern-v2 后，可执行这一段
if test -x target/policy/tern-v2; then
  python3 experiments/policy/compat.py "$HOST" "$IP" "$REMOTE" > "$out/compat.jsonl"
fi
python3 experiments/policy/report.py --directory "$out" > "$out/summary.json"
```

复算器允许新目录缺少可选的 `compat.jsonl`。采集器的 `--skip N` 跳过前 N 个已完成用例，`--until N` 只运行到第 N 个。重新采集用两端当时构建的程序，套件名只决定负载、顺序和协议开关。初版和调优版的历史策略不同，重新用同一构建跑两组只能测重复性。首轮初版的多字节输入不参加退避，后续构建即使暂停模板扫描也单独检查直接写入。

## 口径

- `opening` 到负载就绪后约 380 ms。`steady` 从首次输入前到末次观测和排空。`through_window` 是两个阶段之和。ReTern 另列 `exit_udp`。不要把管理连接的 `ssh_tx/rx`、`up/down` 加进原生会话。Linux CPU 由应用进程计数差得到，含观察器，不含 Python 转发器。Mac 取整场命令，SSH 的 sshd 未计入。
- `lengths` 记录稳态 UDP 载荷，正数上行，负数下行。`event_offsets` 在发送每次输入前截取计数。区间中可能包含后台输出或先前的反馈。只有中间区间恰好一上一下才进入包对直方图。它无法识别加密包里具体有哪些帧。
- `combined`、`inline_frames`、`ref_saved`、`search_ns` 是服务端最终连接的整场统计，涵盖初始和收尾。`ref_saved` 为选中引用相对普通候选省去的表示字节，已扣额外网格校验。它不包含估算的分包收益，也没有扣除未来修复。不得再次从实测 UDP 字节中扣减。
- 统计每项三个独立会话的中位数。延迟将三轮 48 次观测合并，P95 取最近秩。重启、丢包与长窗口均为单次场景验证。比较数据报数和 TCP 段数时，需考虑 TCP 确认段、不同计数层与可能的分段卸载。没有估算外层隧道、链路或物理字节。
