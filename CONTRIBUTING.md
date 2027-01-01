# 贡献指南

- 构建与测试见 [README](README.md)：`cargo build --locked --release`、`cargo test --locked --release`、`python3 scripts/check.py`。
- 双机脚本需要两台可 SSH 的机器（Linux 客户端与 macOS/Linux 服务端）及可达的 UDP 地址。PR 不要求跑全量双机实验，但涉及线格式、认证或编码的改动，请说明已在哪些协议版本（`retern/1`、`retern/2`、`tern-lab/*`）上验证过兼容性。
- 修改协议或编码时：
  - 更新 `PROTOCOL.md` 对应小节与 §16 修改记录；
  - 保持“未实测不写成结论”的写法：给出测量口径、样本量与原始记录位置；
  - 新增行为要有确定性测试或故障注入测试。
- 不要提交：`target/`、`__pycache__/`、`~/.retern` 的内容、真实凭据、屏幕内容或日志。
- 提交信息用简洁的祈使句说明目的即可。
