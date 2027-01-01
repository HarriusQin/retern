# ReTern（归燕）

*A Resumable Remote Terminal Protocol* — Share a terminal across devices and reconnect over QUIC after an outage.

ReTern 让你在多台设备之间切换，继续使用同一个终端。关掉窗口，程序仍在原来的机器上运行。网络中断时，客户端会自动重连。

本机窗口通过 Unix 套接字连接。跨设备时，ReTern 通过 QUIC 发送屏幕差分，多个窗口可以共用一条连接。首次配对和断线恢复都无需 SSH。

> **实验性项目，未经独立安全审计。** 请勿用于生产环境、真实凭据或不受信网络。详见[安全说明](SECURITY.md)。

## 构建

需要 Rust 1.96+、C/C++ 工具链和 CMake。Linux 还需 Zig 0.17.x，macOS 使用预构建的 Ghostty XCFramework。首次构建需要联网。

```sh
cargo build --locked --release
export PATH="$PWD/target/release:$PATH"
```

上面的 `export` 只对当前 shell 生效。另开窗口时，在项目目录重新执行该命令。

## 本机使用

下面的命令在当前目录启动一个名为 `work` 的 shell 会话。

```sh
retern new work
```

按 `Ctrl+]` 脱离，再运行 `retern work` 回到同一会话。在 shell 中执行 `exit` 会结束会话。

| 操作 | 命令 |
|---|---|
| 列出本机会话 | `retern ls` |
| 只读查看 | `retern work --readonly` |
| 接管输入，原窗口转为只读 | `retern takeover work` |
| 查看连接和控制权 | `retern status work` |

## 跨设备连接

会话默认只在本机可用。按[设备配对指南](docs/workspace.md#从另一台机器连接)共享 `work`，核对双方指纹并授权。假设托管机别名为 `macbook`，在另一台设备上运行以下命令即可查看屏幕。

```sh
retern macbook:work --readonly
```

每个会话同一时间只允许一个窗口输入。要[接管输入](docs/workspace.md#移交和撤销控制权)，先在托管机授权，再按 `Ctrl+]` 脱离只读窗口，运行 `retern takeover macbook:work`。

---

[文档索引](docs/README.md) · [协议规范](PROTOCOL.md) · [双机实测](docs/convergence.md) · [贡献指南](CONTRIBUTING.md) · [更新记录](CHANGELOG.md)

可任选 [MIT](LICENSE-MIT) 或 [Apache 2.0](LICENSE-APACHE) 许可。
