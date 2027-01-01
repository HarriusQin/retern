# 更新记录

## 0.3.0 · 2027-01-01

ReTern 首个公开版本。

- [命名会话](docs/workspace.md)支持本机和跨设备连接。每个会话独立授权，同一时间只有一个窗口可以输入。多个会话可以通过 `retern/2` 共用一条连接。
- [单终端](docs/session.md)与[终端池](docs/pool.md)使用 Ed25519 和 ML-DSA-65 双签名认证，支持 TLS 通道绑定、凭据轮换和[断网自动恢复](docs/outage.md)。断开后默认保留 24 小时，终端池支持 1 至 8 个 PTY。
- [屏幕差分](PROTOCOL.md#68-区间覆盖差分与实验配置-tern-lab2)支持行区间更新、紧凑回显、运动补偿、Zstd 压缩和完整快照。
- 发布[成本模型](docs/model.md)及与 [SSH、Mosh、Eternal Terminal 的双机对照](docs/compare.md)。

### 已知限制

本版本[未经独立安全审计](SECURITY.md)。托管进程退出或主机重启后无法恢复 PTY。暂不支持滚动历史拉取和 Kitty Graphics，键盘、鼠标与粘贴模式协商仍不完整。实验性开关默认关闭。
