# 同一终端，多台设备

在运行程序的机器上执行 `retern new work`。以后无论从哪个窗口接入，看到的都是这个进程的当前屏幕。关闭所有显示窗口后，程序还在运行。以下示例从项目目录执行，客户端和托管端都使用同一版 ReTern。

## 本机使用

```sh
export PATH="$PWD/target/release:$PATH"
retern new work
# 在会话中按 Ctrl+] 返回启动它的终端
retern ls
retern work
```

`new` 默认在当前目录运行 `$SHELL`。指定程序时可以用 `retern new edit -d -- nvim` 在后台创建会话。去掉 `-d` 就会在交互终端中直接进入。也可以用 `reternd workspace work -- /bin/sh` 前台托管，另开窗口连接。

- `retern work` 是 `retern attach work` 的简写。无人控制时取得控制权。已有控制者时，新窗口只读。窗口标题标明 `writer` 或 `readonly`。
- `retern attach work --readonly` 始终只读。`retern takeover work` 显式接管，旧窗口保持在线并转为只读。已只读的窗口不会自动升级。可先按 `Ctrl+]` 脱离，再执行接管。
- 控制者的窗口尺寸决定程序收到的尺寸。小窗口跟随光标裁剪，较大的窗口补空白。客户端会避开裁剪边缘的半个宽字符。
- `retern status work` 显示网格版本、监听地址、挂接数、控制者所在端和设备授权数。`retern ls` 列出本机命名会话和正在运行的旧中继。旧中继也可用 `retern 名称` 挂接，仍只允许一名写者，不接受只读或强制接管。遇到和命令同名的会话，使用 `retern attach 名称`。
- `Ctrl+]` 只脱离当前窗口。在 shell 中执行 `exit` 或在本机执行 `retern stop work` 会结束整个会话，后者可能丢失未保存的内容。

会话名和设备别名使用 1 至 40 个 ASCII 字母、数字、下划线或连字符，开头不能用连字符。默认使用本机 Unix 套接字，验证对端系统用户，无需 UDP 端口或密钥。要试验回环网络，执行 `retern share work localhost:0`，按下节用返回的实际端口配对。这里的 `localhost` 是 IPv4 回环地址。需要不同设备身份时可用不同的 `RETERN_HOME` 绝对目录。

## 从另一台机器连接

1. 在第二台设备运行 `retern identity`，通过可信渠道核对它输出的公开指纹。两端都保留自己的私钥。
2. 在托管机的另一个本地终端执行下面的命令。将 `$IP` 设为第二台设备可达的具体接口地址，`$DEVICE_PIN` 设为刚核对的完整指纹。

```sh
retern share work "$IP:4433"
retern grant work "$DEVICE_PIN" read
retern devices work
```

`share` 输出 `SHARING 地址 服务端指纹`。端口是 UDP。也可以在创建时指定 `retern new work -d --listen "$IP:4433"`，用 `retern identity` 查看服务端指纹。多个会话可以共用同一个监听地址和端口。端口为 0 时由系统分配，如需共用，请给后续会话传入返回的实际地址和端口。

3. 第二台设备核对服务端指纹，将它设为 `$SERVER_PIN`，然后执行以下命令。

```sh
retern peer add macbook "$IP:4433" "$SERVER_PIN"
retern attach macbook:work --readonly
```

4. 需要交接输入时，在托管机执行 `retern grant work "$DEVICE_PIN" control`。第二台设备脱离只读窗口后执行 `retern takeover macbook:work`。要把控制权交回本机，在本机执行 `retern takeover work`。

| 托管机命令 | 效果 |
|---|---|
| `retern grant work "$DEVICE_PIN" read` | 立即收回该设备的写权限，保留显示 |
| `retern revoke work "$DEVICE_PIN"` | 会话删除这台设备的授权并关闭它所有的连接 |
| `retern unshare work` | 关闭网络共享，清空授权，继续本地运行 |

设备别名绑定一个地址、端口与服务端指纹。换地址时在客户端先执行 `retern peer remove macbook`，再核对后添加。删除别名不会撤销托管机上的授权。设备授权只在当前会话进程内有效。

**请只把控制权授予可信设备。** 控制 shell 的设备能以托管用户身份执行命令，也能操作该用户的本机管理接口。同账户的本机进程属于同一信任范围。只读设备也能看见屏幕上的敏感信息。撤销无法抹去已经送达或记录的内容。

## 一条连接打开两个会话

先完成上面的配对。在同一托管用户下，把第二个会话发布到同一个端口。新会话需要自己的设备授权。

```sh
retern new edit -d -- nvim
retern share edit "$IP:4433"
retern grant edit "$DEVICE_PIN" control
```

在第二台设备的不同终端中分别运行下面两条命令，保持两个窗口同时在线。

```sh
retern macbook:work
retern macbook:edit
```

另开窗口运行 `retern status macbook:work`。典型输出有 `protocol=retern/2 connections=1 attachments=2 session=work windows=1`。前两项计数是本机到该服务地址和身份的连接与挂接总数，`windows` 是指定会话在本机的窗口数。查询不会向远端枚举会话。没有挂接的名称会报错。多个本机别名指向相同的地址和服务端指纹时也可以复用。不同本机身份、服务端指纹或地址之间不共用连接。

本机窗口直接接入相应 PTY 进程。首次共享或连接远端时，ReTern 按本机身份启动网络进程，所有挂接和监听都释放后自动退出。撤掉端口上的最后一个共享会话后会拒绝新请求，保留约一秒供已发送的画面排空。可以立即重新共享，旧的注册和设备授权不会沿用。

## 断线和限制

已连接的远端窗口发生网络超时或连接重置时会自动重试。原控制者保留同一份控制权时，客户端按服务端给出的输入序号续发未接收的按键。重连提示出现后暂停输入，期间新按键不会排队。接管、降权或撤销会使旧控制权失效。已交给 PTY 写入线程的输入无法撤回。客户端退出会丢弃内存中的待确认输入，重新运行 `attach` 即可查看最新画面。

命名会话没有闲置到期时间，持续到程序或托管进程退出。它不跨主机重启恢复，不保存历史滚屏，不提供分屏。已有 `open`、`resume` 和终端池会话继续使用原有协议，不能直接转换为命名会话。命名会话优先使用 [retern/2](../PROTOCOL.md#621-连接复用-retern2)，兼容 `retern-share/1`。任一端是旧版时，每个窗口仍需一条独立连接。

## 验证

```sh
python3 scripts/workspace_test.py
python3 scripts/workspace_tty.py
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE"
python3 scripts/workspace_devices.py "$HOST" "$LOCAL_IP" "$REMOTE" --reverse
python3 scripts/workspace_devices.py "$HOST" "$IP" "$REMOTE" --apps
```

双机脚本的 `HOST` 是已信任的 SSH 测试主机，`REMOTE` 是对应项目绝对路径。SSH 只负责启动和清理隔离的测试进程，远端观察、输入和移交走原生 QUIC。默认路径测试会模拟两次 UDP 中断。`--reverse` 交换两端角色，地址改为本机对端可达的 IP。`--apps` 使用临时空目录和配置，依次测试 Neovim、Codex 和 Claude Code 的草稿交接，不提交提示词。

## 首版共享协议的双机验证

下表记录 `retern-share/1` 的基线。当前版本的结果见[连接复用双机验证](convergence.md)。

| 条件 | 结果 |
|---|---|
| [Mac 托管，Linux 接入](../results/workspace/final-mac.jsonl) | 两次切断 UDP。第一次丢失一个确认并阻断下一次输入，放通后 2.79 秒看到完整且无重复的输入。第二次断网期间由 Mac 接管，旧端恢复为只读，旧按键未重放。 |
| [Linux 托管，Mac 接入](../results/workspace/final-linux.jsonl) | 直连同一 PTY，双向移交、撤销和后续输入顺序通过。此方向未注入断网。 |
| [Neovim、Codex、Claude Code](../results/workspace/final-apps.jsonl) | Mac 本地开始编辑，Linux 接管并追加，Mac 接回继续编辑。三端看到完整草稿。未保存文件或提交提示词。 |
| 两端本机测试 | 真实 PTY 调整尺寸、中文裁剪、脱离、无人时输出、只读注入、授权降级、慢读者追帧和 PTY 堵塞时释放断连写者通过。 |
| 兼容性 | [旧单终端和池断线](../results/workspace/legacy.jsonl)及 [v4 检查](../results/workspace/nativechecks.jsonl)通过。 |

恢复耗时是一次样本，从代理重新放行到观察到预期文本，包含重试退避。它不能代表一般按键延迟。双机各有 134 项 Rust 测试通过、5 项忽略。Mac 在两次测试运行中出现过系统网络通知注册失败，分别发生在 ACK 实验和主程序套件。随后通知测试单独运行 24 轮、主程序单元测试运行 16 轮以及完整复测均通过，根因尚未确定。系统通知用于提前唤醒重连计时器，订阅失败时仍有定时重试。
