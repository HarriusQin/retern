# ReTern 文档

[快速开始](../README.md) · [安全说明](../SECURITY.md) · [开发与测试](development.md) · [协议规范](../PROTOCOL.md)

## 会话

| 需求 | 指南 |
|---|---|
| 在本机和多台设备间共用终端，查看或移交控制权 | [命名会话](workspace.md) |
| 由服务端指定程序，只允许已配对的客户端接入 | [单终端与双向认证](session.md) |
| 在一条连接上运行 1 至 8 个相互独立的终端 | [固定大小的终端池](pool.md) |
| 了解单终端和终端池的重试、保留时限与手动恢复 | [长期断网恢复](outage.md) |

## 性能与实测

- [连接复用与会话隔离](convergence.md)涵盖首屏耗时、额外窗口流量和跨设备接管。
- [SSH、Mosh、Eternal Terminal 与 ReTern 对照](compare.md)涵盖普通回显、滚动、重绘、Neovim、Claude Code 和 Codex。
- [统一成本模型](model.md)解释如何权衡流量、延迟和计算量。[成本复算](../experiments/economics/README.md)给出了原始记录和计算方法。
- [基础测试](../BENCHMARKS.md)与[传输分层测量](../TRANSPORT.md)记录了采样条件和统计口径。

## 协议与实现

[协议规范](../PROTOCOL.md)的 §6.8–§6.21 描述已实现的线格式。命名会话的连接复用见 [§6.21](../PROTOCOL.md#621-连接复用-retern2)。

| 主题 | 设计与实验 |
|---|---|
| 会话恢复和回显 | [快速恢复](session2.md) · [合并确认](session3.md) · [重绘调度](session4.md) · [历史引用](history.md) |
| 差分与绘制 | [表达与解读](conditional.md) · [自适应行编码](adaptive.md) · [重复信息与模板](cost.md) |
| 共享状态 | [输入引用与失活](shared.md) · [自适应网格校验](guards.md) |
| 输入延迟 | [交互调度](scheduling.md) · [本地预显与丢包修复](predict.md) · [单键长尾](tail.md) |
| QUIC 确认 | [普通回显](../experiments/echo/README.md) · [合并确认](../experiments/ack/README.md) · [RTT 采样](../experiments/rtt/README.md) · [按输入节奏调整确认](../experiments/clock/README.md) |

协议草案存档见 [v0.1](PROTOCOL-v0.1.md) 和 [v0.2](PROTOCOL-v0.2.md)。
