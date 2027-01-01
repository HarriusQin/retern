# 共享连接与会话隔离

命名会话可以共用一条 QUIC 连接。每个会话仍独立管理程序、画面和设备权限。操作步骤见[设备配对与控制权移交](workspace.md)。

## 三种状态分别由谁持有

| 对象 | 管理内容 | 结束时的影响 |
|---|---|---|
| 会话 Session | PTY、终端网格、输入水位、设备授权 | 结束该会话的全部挂接，其他 PTY 继续运行 |
| 挂接 Attachment | 一个窗口的角色、控制凭据、显示基线和待确认输入 | 释放该窗口，控制权不会自动转给只读窗口 |
| 连接 Connection | 对端身份、协商能力、QUIC 传输和多条流 | 受影响的挂接分别恢复，控制权与输入仍由各会话核对 |

本机窗口直接访问同用户套接字。网络功能按需启动一个按身份隔离的进程，同时服务本机的出站连接与共享端口。每个命名 PTY 保留独立进程。没有注册或挂接时，网络进程在短暂空闲后退出。没有安装登录服务，也不修改系统网络设置。

[首流认证和后续挂接](../PROTOCOL.md#621-连接复用-retern2)只复用同一身份、目标地址和服务端指纹的连接。第一个会话授权成功后，其他窗口直接申请新流。所有流都要过各自 PTY 的授权检查。处于同一 QUIC 连接的流仍共享拥塞和路径故障。操作某一会话的 `unshare`、`revoke` 或 `stop` 不会撤销其他会话。

单终端和固定槽位池共用会话执行循环。命名会话也使用相同的 PTY 写入、缩放、终端解释及编码逻辑，另外维护一组活动挂接。单终端中继只允许一个写者，不支持只读观察和强制接管。命名会话优先使用 `retern/2`。协商为 `retern-share/1` 时，每个窗口各用一条连接。

撤掉端口上的最后一个共享会话后，网络进程拒绝新的接入请求，保留约一秒让在途画面送达。立即重新共享时，不会沿用先前的注册和设备授权。

## Linux 客户端与 Mac 托管机实测

2027-01-01 使用两端修改前保存的 `retern-share/1` 二进制与最终 `retern/2` 版本。[原始测量](../results/convergence/cost.jsonl)中每轮依次打开四个窗口，首个窗口允许输入，后三个窗口观察同一 PTY。新旧版本各三轮，顺序为旧、新、新、旧、旧、新。首窗口打开后逐字输入 45 个 ASCII 字符并等待回显，再打开其他窗口。

| 指标 | 旧版 | 新版 |
|---|---:|---:|
| 首个窗口到首屏，中位数 | 332.56 ms | 307.99 ms |
| 首个窗口双向 UDP 载荷，中位数 | 17,804 B | 18,959 B |
| 额外窗口到首屏，中位数 | 253.71 ms | 61.63 ms |
| 额外窗口双向 UDP 载荷，中位数 | 17,739 B | 229 B |
| 四次打开载荷之和，三轮中位数 | 72,225 B | 19,700 B |
| 单窗口逐字回显，各轮中位数的中位数 | 65.90 ms | 64.24 ms |
| 单窗口逐字回显，各轮 P95 的中位数 | 84.86 ms | 79.80 ms |

额外窗口的首屏等待时间下降约 76%，载荷下降约 98.7%。首个窗口仍需完整认证，本轮首窗口载荷中位数增加了 1,155 字节。首次远程使用时也有启动代理及本机转发的成本。三轮样本不足以确定单窗口延迟有改善。

计时从启动显示进程到测试程序观察到包含标记的首个网格。载荷是 UDP 代理在该时间段记录的双向字节数，包含握手、QUIC 控制和首个屏幕，不包含 IP 或 UDP 头、SSH 调度或窗口间的按键。额外窗口统计合并每版九次打开。测试画面由短标记及少量回显组成，屏幕越复杂，快照成本越大。

## 其他验证

- [两个 PTY 共用一条连接](../results/convergence/mux.jsonl)覆盖双向托管。Mac 托管时同时切断两个会话的路径，恢复后检查输入顺序及连接数。Linux 托管时直接验证复用和单独取消共享。
- [跨设备交接](../results/convergence/handoff.jsonl)检查确认丢失、输入丢失、接管后旧队列作废和撤销。另用 [Neovim、Codex、Claude Code](../results/convergence/apps.jsonl) 接力编辑未提交的内容。
- [本地故障和新旧版本互通](../results/convergence/local.jsonl)覆盖端口重用、重新授权、两端网络进程各自崩溃、同一 PTY 保留及过期写者被拒绝。[原生回归](../results/convergence/legacy.jsonl)覆盖旧单终端、池、到期和 v4。
- 两端分别通过 135 项 Rust 测试，5 项按原设置忽略。真实终端测试覆盖宽字符、尺寸切换、脱离、慢读者和 PTY 写阻塞。

## 单连接单窗口的测试基线

以下结果来自 `retern-share/1`，每个窗口独占一条连接。

| 条件 | 结果 |
|---|---|
| [Mac 托管，Linux 接入](../results/workspace/final-mac.jsonl) | 两次切断 UDP。第一次丢失一个确认并阻断下一次输入，放通后 2.79 秒看到完整且无重复的输入。第二次断网期间由 Mac 接管，旧端恢复为只读，旧按键未重放。 |
| [Linux 托管，Mac 接入](../results/workspace/final-linux.jsonl) | 直连同一 PTY，双向移交、撤销和后续输入顺序通过。此方向未注入断网。 |
| [Neovim、Codex、Claude Code](../results/workspace/final-apps.jsonl) | Mac 本地开始编辑，Linux 接管并追加，Mac 接回继续编辑。三端看到完整草稿。未保存文件或提交提示词。 |
| 两端本机测试 | 真实 PTY 调整尺寸、中文裁剪、脱离、无人时输出、只读注入、授权降级、慢读者追帧和 PTY 堵塞时释放断连写者通过。 |
| 兼容性 | [旧单终端和池断线](../results/workspace/legacy.jsonl)及 [v4 检查](../results/workspace/nativechecks.jsonl)通过。 |

恢复耗时是一次样本，从代理重新放行到观察到预期文本，包含重试退避。它不能代表一般按键延迟。双机各有 134 项 Rust 测试通过、5 项忽略。Mac 在两次测试运行中出现过系统网络通知注册失败，分别发生在 ACK 实验和主程序套件。随后通知测试单独运行 24 轮、主程序单元测试运行 16 轮以及完整复测均通过，根因尚未确定。系统通知用于提前唤醒重连计时器，订阅失败时仍有定时重试。

## 复验

从项目根目录运行。变量定义见[双机基准测试](development.md#双机基准测试)。混合版本、回环基准和双机成本对照使用事先保存的旧版 `target/converge/retern-old`。双机脚本通过已信任的 SSH 主机启动隔离测试进程，终端数据走 QUIC。

```sh
python3 scripts/convergence_test.py
python3 scripts/convergence_test.py --rebind
python3 scripts/convergence_test.py --crash
python3 scripts/convergence_test.py --client-crash
python3 scripts/workspace_test.py
python3 scripts/workspace_tty.py
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE" --mux
python3 scripts/workspace_devices.py "$HOST" "$LOCAL_IP" "$REMOTE" --reverse --mux
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE" --apps
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE" --cost
```
