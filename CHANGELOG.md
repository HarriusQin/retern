# 更新记录

## 0.3.0 — 2027-01-01（首个公开版本）

ReTern（归燕，A Resumable Remote Terminal Protocol）是 Tern 的更名与后续版本。

- 状态差分编码：行 ID 区间覆盖差分、紧凑回显、运动补偿、Zstd、快照与本地绘制；v4–v7 为显式开启的实验。
- 原生会话：Ed25519 + ML-DSA-65 双签名认证、TLS 通道绑定、凭据轮换、快速恢复、跨连接恢复（默认保留 24 小时）、长期断网自动重试与保留期协商。
- 连接池：一条认证连接承载 1–8 个 PTY（`retern-pool/1`）。
- 命名会话与设备共享：本地/远程挂接、单写者与接管、按设备授权（`retern-share/1`）。
- 连接复用：`retern/2` 一条连接承载多个会话，按会话独立授权。
- 统一成本模型与双机实测数据（SSH / Mosh / Eternal Terminal 对照）。
- 更名：可执行文件 `retern` / `reternd`，默认目录 `~/.retern`（兼容已有 `~/.tern`）。

已知限制：未经独立安全审计；终端覆盖仍不完整（无滚动历史拉取、无 Kitty Graphics 图像，未完整协商 Kitty 键盘、鼠标和粘贴模式）；服务端或宿主进程重启后不恢复 PTY；实验性开关默认关闭。

更早的草案存档：`docs/PROTOCOL-v0.1.md`、`docs/PROTOCOL-v0.2.md`。
