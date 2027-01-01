# 同一终端，多台设备

运行程序的机器是托管机。每个命名会话有一个终端和一份当前画面，可以同时打开多个窗口。只有一个窗口能输入，其他窗口只读。关闭所有窗口后，程序仍在托管机上运行。

## 本机使用

按[构建说明](../README.md#构建)将 `retern` 加入当前 shell 的 `PATH`，然后启动会话。

```sh
retern new work
```

默认在当前目录运行 `$SHELL`。按 `Ctrl+]` 脱离，在另一个窗口运行 `retern work` 接回。窗口标题中的 `writer` 表示可以输入，`readonly` 表示只读。

| 操作 | 命令 |
|---|---|
| 在后台启动指定程序 | `retern new edit -d -- nvim` |
| 列出本机会话和中继 | `retern ls` |
| 查看窗口数、控制者、监听地址和授权数 | `retern status work` |
| 连接会话，无人控制时取得控制权 | `retern attach work` 或 `retern work` |
| 始终只读 | `retern work --readonly` |
| 接管输入，原控制窗口转为只读 | `retern takeover work` |
| 结束整个会话，可能丢失未保存的内容 | `retern stop work` |

只读窗口不会自动取得控制权。要接管，先按 `Ctrl+]` 脱离，再运行 `takeover`。程序使用控制窗口的尺寸。较小的观察窗口跟随光标裁剪，较大的窗口补空白。

会话名和设备别名可用 1 至 40 个 ASCII 字母、数字、下划线或连字符，首字符不能是连字符。名称和子命令冲突时，用 `retern attach 名称`。需要前台托管时，可运行 `reternd workspace work -- /bin/sh`，从另一窗口接入。

## 从另一台机器连接

默认只允许同一系统用户通过本机 Unix 套接字连接，不监听网络端口。以下示例让第二台设备只读查看 `work`。两台机器都需安装 ReTern，并能通过指定的 UDP 端口通信。

### 1. 在第二台设备上查看公开身份

```sh
retern identity
```

通过可信渠道核对完整输出，在托管机上将它赋给 `DEVICE_PIN`。两台机器各自保留私钥，不要传送身份文件。

### 2. 在托管机上共享并授权

将 `IP` 设为第二台设备能访问的托管机 IP 地址。在托管机另开一个窗口运行以下命令。

```sh
retern share work "$IP:4433"
retern grant work "$DEVICE_PIN" read
retern devices work
```

`share` 输出 `SHARING 地址 服务端指纹`。端口填 `0` 时由系统分配，后续命令使用实际返回的端口。也可在创建时用 `retern new work -d --listen "$IP:4433"` 共享，再用 `retern identity` 查看托管机指纹。

### 3. 在第二台设备上连接

通过可信渠道核对托管机指纹，将它赋给 `SERVER_PIN`，并将 `IP` 设为同一个托管机地址。这里用 `macbook` 作为托管机的本地别名。

```sh
retern peer add macbook "$IP:4433" "$SERVER_PIN"
retern macbook:work --readonly
```

地址变化时，先执行 `retern peer remove macbook`，再核对指纹并重新添加。删除别名不会撤销托管机上的授权。

只想在本机测试网络连接时，可运行 `retern share work localhost:0`，按返回的 IPv4 回环地址和端口配对。用两个不同的 `RETERN_HOME` 绝对路径可以模拟两台设备的身份。

## 移交和撤销控制权

**只将控制权授予可信设备。** 能控制 shell 的设备可以用托管用户的权限执行命令，包括管理该用户的其他会话。只读设备也能看到敏感内容，撤销授权无法收回已显示的内容。

1. 在托管机运行 `retern grant work "$DEVICE_PIN" control`。
2. 在第二台设备按 `Ctrl+]` 脱离只读窗口，再运行 `retern takeover macbook:work`。
3. 要将控制权交回本机，在托管机运行 `retern takeover work`。

| 托管机命令 | 效果 |
|---|---|
| `retern grant work "$DEVICE_PIN" read` | 收回写权限，保留只读访问 |
| `retern revoke work "$DEVICE_PIN"` | 撤销该设备对本会话的授权，断开它的所有相关窗口 |
| `retern unshare work` | 关闭本会话的网络共享并清空授权，程序继续在本机运行 |

## 多个会话共用连接

在同一托管机上，用相同的地址和端口共享另一个会话。每个会话独立授权。如果已创建 `edit`，跳过第一条命令。

```sh
retern new edit -d -- nvim
retern share edit "$IP:4433"
retern grant edit "$DEVICE_PIN" control
```

在第二台设备保持 `macbook:work` 在线，另开窗口运行 `retern macbook:edit`。再用 `retern status macbook:work` 查看连接状态。

```text
protocol=retern/2 connections=1 attachments=2 session=work windows=1
```

这表示两个窗口共用一条连接，其中一个窗口连接 `work`。只有本机身份、目标地址和托管机指纹都相同时才能复用连接。查询只显示本机已连接的会话，不会列出远端的其他会话。

## 断线恢复

网络超时或连接重置后，远端窗口会自动重连。出现重连提示时输入暂停，新按键不会排队。控制权仍然有效时，客户端只补发托管机尚未接收的按键。接管、降权或撤销会使原控制权失效，已经交给终端写入线程的按键无法撤回。

客户端退出会丢弃内存中待确认的输入。再次运行 `retern macbook:work` 可查看当前画面。命名会话没有空闲时限，程序或托管进程退出后结束，无法跨主机重启恢复。当前不保存滚屏历史，也不提供分屏。

[双机实测](convergence.md) · [复验步骤](development.md#命名会话) · [协议细节](../PROTOCOL.md#621-连接复用-retern2)
