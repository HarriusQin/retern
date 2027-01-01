# 原生 v4 的重绘、缓存和复用对照

实际表现和取舍见[汇总](../../docs/session4.md)。以下脚本从仓库根目录运行。已有 JSONL 可以离线核算，Python 需要 3.11 或更高版本。

```sh
python3 -m unittest discover -s experiments/next
python3 experiments/next/report.py
python3 experiments/next/oracle.py experiments/next/trace.jsonl --fee 22
```

`report.py` 复核组别、顺序、样本数、协商标记、双向计数和丢包所在输入区间。普通计量复用[成本模型](../economics/model.py)。每场双向载荷取和，各场再取中位数。P50 和 P95 在同场景同模式的全部按键上计算，P95 取向上取整的顺序统计量。每键都等待观察器看到预期文字，包括真实网络往返、应用处理和本地解码。没有测显示器扫描时间。

## 双机复跑

两端按主项目说明编译 release，服务端为 macOS，驱动端为 Linux。设置 HOST、IP、REMOTE 分别为已获授权的管理 SSH 目标、该主机 UDP 地址和远端仓库绝对路径。先在两端确认 `target/release/retern` 存在。脚本通过 SSH 在临时目录启动测试服务端，ReTern 自己使用原生双向认证和 QUIC。只在空工作区输入草稿，退出前不按提交键。应先确认目标机安装了相应应用，并已处理首次运行提示。

```sh
mkdir -p target/next
# 两端均执行。只用于复现调优前的对照，不替换正式二进制。
sh experiments/next/build-pilot.sh
# 以下只在 Linux 运行。结果写到独立目录。
out=$(mktemp -d target/next/runs.XXXXXXXX)
for suite in main cycles trace compat loss checks tuned cooldown final; do
    python3 experiments/next/run.py "$HOST" "$IP" "$REMOTE" --suite "$suite" --historical > "$out/$suite.jsonl" || break
done
for flag in --bench --cut --expiry --eof-cut; do
    python3 scripts/pool_test.py "$HOST" "$IP" "$REMOTE" "$flag" || break
done
python3 experiments/next/eof.py "$HOST" "$IP" "$REMOTE"
python3 experiments/next/idle.py
```

- `run.py` 只修改临时脚本副本。首次实测的 v3 使用改动前保留在两端的 `target/next/tern-before`。没有该文件时以当前构建协商 v3，包含新的本地 CPU 优化。两端应采用一致的基线。可用 `--skip N` 跳过已完成的 N 场，`--until N` 限制结束序号。
- [main](main.jsonl) 是调优前的三轮七场景交叉对照。每轮轮换 v3、v4 和 SSH 顺序。[final](final.jsonl) 使用最终构建再做同一轮七场景的 v4 与 SSH 直接对照。每场 16 次输入，目标间隔 80 ms，粘贴每次 48 B。TCP 与 UDP 都统计双向载荷，不含 IP 和传输层首部。ReTern 的管理 SSH 不计入稳态。客户端 CPU 包含观察器，不含计量转发器。远端 time 测量整个命令，精度较粗。网络波动及同机开发任务均可能影响结果。
- [cycles](cycles.jsonl) 使用[固定工作负载](fixture.py)。burst 每次输入后重写 18 次同一区域，每次间隔目标 1 ms，最后一行报告预期文字。cycle 为一次触发后连续 48 次更新，12 种状态各出现四次，每次间隔目标 110 ms。cycle 的等待时间包含程序自身约 5.3 秒的休眠。off 只关 v4 的调度，仍允许引用。两个方向各跑一次，样本量有限。
- [tuned](tuned.jsonl) 使用相同驱动，交替比较第一次 v4 和加了 4 ms 静默收尾的最终版。`pilot.patch` 仅在隔离副本里撤销收尾策略及同期普通会话的退出断线修复。首轮主对照与调优后对照分列。[冷却对照](cooldown.jsonl)的 tail 采用 4 ms 收尾且固定冷却，v4 采用最终版。recover 在首次输入时分两段重画，之后发送普通短画面。加上 `--historical` 时，主对照、周期负载、时序采样和收尾对照使用当时的调度版本。省略时 v4 使用当前构建。
- [compat](compat.jsonl) 检查仅一端开启 v4 时与 v3 的交集、双方默认 v2 和双方 v4。[loss](loss.jsonl) 在第九键丢弃首个至少 30 B 的下行数据报。常规脚本丢包前有 450 ms 间歇。[ACK 对照](../clock/README.md) 在连续输入中丢包，两组不能直接混算。
- [checks](checks.jsonl) 检查静默输入、变形回显和四种场景的断线。另有[首轮复用](pool.jsonl)、[修复后复用](pool-final.jsonl)、[普通会话退出时断线](eof.jsonl)及[本地中继空闲退出](idle.jsonl)。验证拒绝错误身份等负例时子进程可能按预期输出错误。
- [codec.txt](codec.txt) 每行是轮次、版本、操作、平均 ns/轮、未压缩差分总长。两版使用相同的 [codec.rs](codec.rs)，分别链接当时的库，交替执行六轮。可在每个待测版本执行以下命令。每个操作循环 6,000 次，计时覆盖取网格、运动识别、提交和 compact。实际网络与终端绘制另测。

```sh
rustc --edition 2024 -O -L dependency=target/release/deps --extern retern=target/release/libretern.rlib experiments/next/codec.rs -o target/next/codec
target/next/codec
cargo test --release --offline --locked --bin retern history_fixture -- --ignored --nocapture
```

## 在同一事件轨迹上求最低代价

[trace](trace.jsonl) 单独打开服务端 `TERN_TIMELINE=1`。在结算时输出最多 4,096 行计时记录和一个结束标识。没有输入字节、字形、屏幕、摘要或密钥。记录的间隔、尺寸和数量仍可能透露交互模式。收集器只保存以 `TN ` 开头的诊断行。轨迹采集需要额外压缩和格式化，不能用作常规性能数据。

- `TN f t n mandatory selected c1 … ck` 依次表示连接内微秒、状态序号、是否强制、在线画面正文长度，以及从前一至前 k 个已发布基线独立编码当前状态的成本。k 至多 8。首次连接或重连的第一条边使用已核实的实际起点。
- `key` 表示输入进入 PTY 写队列，`write` 为完成水位，`pty` 为读取长度，`grid` 为取网格和比对所用微秒。`ack`、`repair`、`reject` 记录状态号，`resize` 标记尺寸切换。末行记录总帧数和截断标志。缺尾、截断、混入多个连接、负数、时钟回退或缺少候选会被拒绝。
- 对边 i→j 使用独立绝对差分经现有打包器压缩后的长度，加 4 B 长度、4 B 校验、非快照标记及固定附加价 F。默认 F=22 B 是可替换的模型参数。边最多跨 8 次发布，不能跨过强制帧，且 t[j] − t[i+1] 不得超过给定等待预算。第一帧、最后一帧、输入后首个改变、屏幕切换、强检查点及修复边界受保护。
- 递推 `C[0]=0`，`C[j]=min(C[i]+price[i,j]+F)`，保留前驱即可恢复选中的序号。代码对 80 组随机小实例逐一穷举核对。这里优化的是给定候选、原时钟和原强制边界下的发布子序列。不能还原采样前已合并的帧，也没有反事实模拟另一组 ACK、拥塞、模板命中或校验节奏。`selected` 只供诊断，不直接与独立边价格相减。所得值既不是实际 UDP 字节，也不是信息论极限。
