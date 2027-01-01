# 共享连接与会话隔离

在托管机上运行 `retern new work`。用 `Ctrl+]` 脱离后，在本机执行 `retern work` 就可以接回。按照[设备配对说明](workspace.md)给第二台设备授权后，也可以执行 `retern macbook:work`。同一台设备要连接第二个会话时，托管机使用相同监听地址和端口共享它，再单独授权即可。

## 三种状态分别由谁持有

| 对象 | 管理内容 | 结束时的影响 |
|---|---|---|
| 会话 Session | PTY、终端网格、输入水位、设备授权 | 结束该会话的全部挂接，其他 PTY 继续运行 |
| 挂接 Attachment | 一个窗口的角色、控制凭据、显示基线和待确认输入 | 释放该窗口，控制权不会自动转给只读窗口 |
| 连接 Connection | 对端身份、协商能力、QUIC 传输和多条流 | 受影响的挂接分别恢复，控制权与输入仍由各会话核对 |

本机窗口直接访问同用户套接字。网络功能按需启动一个按身份隔离的进程，同时服务本机的出站连接与共享端口。每个命名 PTY 保留独立进程。没有注册或挂接时，网络进程在短暂空闲后退出。没有安装登录服务，也不修改系统网络设置。

新协议的[首流认证和后续挂接](../PROTOCOL.md#621-连接复用-retern2)只复用同一身份、目标地址和服务端指纹的连接。第一个会话授权成功后，其他窗口直接申请新流。所有流都要过各自 PTY 的授权检查。处于同一 QUIC 连接的流仍共享拥塞和路径故障。操作某一会话的 `unshare`、`revoke` 或 `stop` 不会撤销其他会话。

单终端和固定槽位池共用会话执行循环。命名会话也使用相同的 PTY 写入、缩放、终端解释及编码逻辑，另外维护一组活动挂接。旧版中继可用短命令访问，但它的单写者限制和原有恢复凭据仍然有效。现存会话没有在线升级为共享会话。保留兼容入口、按需网络代理及相应测试后，`src/` 中 Rust 源码从 14,054 行增加到 14,731 行。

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

## 复验

从项目根目录运行。混合版本、回环基准和双机成本对照使用事先保存的旧版 `target/converge/retern-old`。双机脚本通过已信任的 SSH 主机启动隔离测试进程，终端数据走 QUIC。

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
