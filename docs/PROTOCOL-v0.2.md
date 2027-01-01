# Tern 协议草案 v0.2

- 状态：正式协议仍为草案。可运行的差分实验使用独立 ALPN `tern-lab/2`，实现范围及线格式见 §6.8，实测见 [BENCHMARKS.md](../BENCHMARKS.md)。
- 日期：2027-01-01
- 工作名：Tern（可改；下文协议标识、ALPN 等均以它为前缀）
- 规范用语：MUST / MUST NOT / SHOULD / SHOULD NOT / MAY 按 RFC 2119 与 RFC 8174 解释
- 预期实现：Rust，QUIC 栈 quinn + rustls（aws-lc-rs 后端）；终端引擎 libghostty-vt

## 0. 摘要

Tern 是一个私有远程终端协议，面向现代终端模拟器与现代 TUI 应用，全程使用后量子混合密码学。协议把三件事分开：

1. **安全传输**：QUIC v1 + TLS 1.3。密钥交换固定为后量子混合组 X25519MLKEM768；身份认证使用 Ed25519 + ML-DSA-65 混合签名，并通过 TLS 导出器绑定到当前连接。
2. **终端状态**：服务端维护权威终端状态，两端共用 libghostty-vt 作为语义引擎。客户端不重放字节流，只按同步过来的状态渲染。
3. **会话**：会话独立于连接存在。连接断了、客户端进程重启或换设备之后，新连接凭恢复令牌接入同一个会话，按状态号补差分或发快照，历史与图像按需补拉。

### 0.1 关键设计决定

| 决定 | 取值 | 理由 |
|---|---|---|
| 传输 | QUIC v1 + DATAGRAM（RFC 9221），ALPN `tern/1` | 多流无队头阻塞、连接迁移、不可靠数据报 |
| 密钥交换 | 强制 X25519MLKEM768（RFC 10024，0x11EC） | 混合后量子；不允许退化为纯经典 |
| 身份认证 | Ed25519 + ML-DSA-65 混合签名，TOFU | 仅密钥交换后量子挡不住伪造对端 |
| 认证绑定 | TLS 导出器 `EXPORTER-tern-auth-v1` | 签名不能跨连接重放，也不能被中继 |
| 新连接 | 每次完整握手 + 签名认证；v1 不用 TLS 票据与 0-RTT | 去掉重放面与 7 天票据上限 |
| 终端语义 | libghostty-vt，服务端权威 | 现代特性完整，两端一致 |
| 状态同步 | 状态号 + 相对已确认状态的幂等差分 | 丢包、乱序无害，弱网可用 |
| 载体选择 | 小差分走 DATAGRAM，大差分与快照走可靠流 | 延迟与可靠分离 |
| 连接与会话 | 一条连接承载一个会话（v1）；会话脱离连接存在 | 断网数小时后仍可接入 |
| 输入 | 可靠有序流 + 序号去重续传 | 输入不能丢，也不能重复写 |
| 历史与图像 | 按需拉取：历史行号 + 内容寻址 Blob | 不阻塞状态同步 |

## 1. 术语与约定

- **字节序**：多字节整数按网络字节序（大端）。
- **varint**：QUIC 可变长度整数（RFC 9000 §16），1、2、4、8 字节，值域 62 位。
- **连接（connection）**：一条 QUIC 连接及其上的四条逻辑通道。
- **会话（session）**：服务端的一棵 PTY 进程树加它的终端状态、历史和图像，独立于连接存在。
- **状态号（state_num）**：会话内单调递增的 64 位整数，每提交一次终端状态变化加一。
- **差分（StateUpdate）**：把客户端已确认的 `base_state` 状态变成 `state_num` 状态的一组操作。
- **快照（Snapshot）**：某个状态号的完整规范编码，用于首次打开、差分包被淘汰或网格尺寸变化。
- **历史（history）**：滚出可见网格的行，按行号追加保存，走独立拉取通道。
- **Blob**：内容寻址的不可变图像数据块。
- **身份键（IdentityKey）**：Ed25519 + ML-DSA-65 混合公钥。
- **恢复令牌（resume_token）**：服务端签发的不透明字节串，绑定客户端身份，每次接入后轮换。
- **纪元（epoch）**：会话内单调递增的 64 位整数，每次成功接入加一，用于隔离新旧连接。
- **通道绑定值（binder）**：由当前 QUIC/TLS 连接导出的 32 字节值，见 §4.3。

## 2. 目标与非目标

### 2.1 目标

- 完整承载现代终端语义：24 位真彩色、Unicode 字素簇与宽字符、备用屏幕、鼠标/焦点/括号粘贴、Kitty 键盘协议、Kitty Graphics、OSC 8 超链接、OSC 133 提示符标记、同步输出（DEC 2026）、缩放重排（reflow）。
- 带宽与弱网优化：只传屏幕状态差分；丢包和乱序不需要重传即可收敛。
- 后量子安全：密钥交换与身份认证均为混合后量子，抗“先存储、后解密”与伪造。
- 韧性：连接迁移、断网数小时后的会话恢复、客户端重启或换设备后接回。
- 安全默认：端到端全加密，TOFU 主机身份，无明文回退。

### 2.2 非目标（v1）

- 不兼容 SSH 线协议；不提供端口转发、SFTP、agent 转发、X11。
- 不做密码认证与 PKI 证书链（仅公钥 TOFU；证书留作扩展）。
- 不提供进程级持久化：服务端守护进程或主机重启后会话丢失。
- 不做本地预测回显（协议预留扩展位，见 §12）。
- 不建模 Sixel 与 iTerm2 内联图像，仅支持 Kitty Graphics。
- 不提供 UDP 不可达时的回退传输。
- 不支持多客户端同时接入同一会话；同一会话只保留一个活跃连接（其余被纪元隔离）。
- 不使用 TLS 会话票据与 0-RTT。

## 3. 总体结构

```
┌────────────────────────── 客户端 ──────────────────────────┐
│ 前端渲染器（只从状态绘制，不解析 PTY 字节流）                 │
│ libghostty-vt：状态、渲染状态、输入编码                       │
│ 同步引擎：应用差分/快照、生成状态确认、输入续传               │
│ 认证与会话管理：身份键、TOFU、恢复令牌                        │
└──────────────────────────┬─────────────────────────────────┘
                           │  QUIC v1（TLS 1.3，X25519MLKEM768）
             控制流 / 输入流 / 状态数据报 / 状态与批量流
┌──────────────────────────┴─────────────────────────────────┐
│ 会话守护进程（session daemon）                               │
│ 会话表：PTY + 子进程 + 权威 libghostty-vt 状态               │
│ 状态历史环、历史日志、Blob 存储、输入序号                     │
│ 同步引擎：生成差分/快照、按确认推进基线                       │
└────────────────────────────────────────────────────────────┘
```

| 层 | 职责 | 载体 |
|---|---|---|
| 传输 | 加密、多流、迁移、拥塞控制 | QUIC v1 + DATAGRAM |
| 认证与会话 | 双向身份、打开、接入、恢复 | 控制流 |
| 状态同步 | 状态号、差分、快照、确认 | DATAGRAM / 服务端单向流 |
| 输入 | PTY 字节、确认、续传 | 客户端单向流 |
| 批量 | 历史、图像 Blob | 客户端发起的双向流（每次请求一条） |

一次“连接并接入”的报文顺序（`[ ]` 表示同一条消息内折叠）：

```
C → S   QUIC Initial（ClientHello，含 X25519MLKEM768 密钥份额）
S → C   ServerHello + Handshake（TLS 1.3，占位自签证书）
C → S   ClientAuthStart { 随机数, 身份键, 请求=Open|Attach, 签名 }
S → C   ServerAuth      { 随机数, 身份键, 结果, 签名 }
S → C   Snapshot 或 StateUpdate（按结果中的 resync 指示）
C → S   StateAck / Input / …
```

## 4. 传输与密码学

### 4.1 传输

- 使用 QUIC v1（RFC 9000、RFC 9001、RFC 9002）与不可靠数据报扩展（RFC 9221）。ALPN 为 `tern/1`。
- 只走 UDP；v1 没有 TCP 回退。
- 每个会话对应一条连接（v1）。一条连接上的载体固定如下：
  - **控制流**：客户端打开的第一条双向流。承载认证、确认、心跳、缩放与会话控制帧。
  - **输入流**：客户端打开的第一条单向流。承载输入帧。
  - **状态流**：服务端打开的单向流，每条流承载一个超长差分或一个快照。
  - **请求流**：客户端为每次历史或 Blob 请求新开的双向流。
  - **数据报**：一条数据报承载一条 StateUpdate，首字节为帧类型 `0x30`，无长度前缀。
- 空闲超时 `max_idle_timeout` 两端默认 60 秒（有效值为两端较小者，RFC 9000 §10.1）。可选“长连接模式”：两端都配置为不超过会话存活时间 `detach_ttl` 的值，使同一条连接在长时间断网后仍能经路径验证恢复；该模式只是优化，恢复不依赖它（§5.4）。
- 服务端必须按连接 ID 而非四元组识别连接；v1 建议单端点部署，不经四元组哈希的负载均衡。

### 4.2 密钥交换与密码套件

- 仅 TLS 1.3。密码套件：`TLS_AES_256_GCM_SHA384`、`TLS_CHACHA20_POLY1305_SHA256`、`TLS_AES_128_GCM_SHA256`。
- 密钥交换：客户端 MUST 提供且协商结果 MUST 为 `X25519MLKEM768`（IANA 0x11EC，RFC 10024）。服务端 MUST NOT 选择纯经典组；协商结果不是后量子混合组时，客户端 MUST 中止并发 `pq_required`。客户端 MAY 额外提供 `SecP384r1MLKEM1024`（0x11ED）。
- v1 MUST NOT 使用 TLS 会话票据与 0-RTT 早期数据；每次新连接都做完整握手与签名认证。理由：完整握手本身只要 1 个 QUIC 往返，票据带来的 7 天有效期上限与重放面不值得承担。
- TLS 层证书仅作占位：服务端发送自签证书，客户端 MUST NOT 以它作为身份依据；身份由 §4.3 的应用层认证建立。

### 4.3 身份与认证

身份键与签名的规范编码：

```
IdentityKey {
  scheme       u16    // 0x0001 = Ed25519 + ML-DSA-65
  ed25519_pub  [32]u8
  mldsa65_pub  [1952]u8
}

Signature {
  scheme         u16    // 0x0001
  ed25519_sig    [64]u8
  mldsa65_sig    [3309]u8
}
```

- 验签规则：两个分量 MUST 都通过；任一失败即失败。
- 指纹：`SHA-256(IdentityKey 的规范编码)`，界面以十六进制或 Base32 显示。
- 已知主机文件：每行 `主机名或地址  端点端口  Base64(IdentityKey 规范编码)`。首次连接为 TOFU：显示指纹；之后指纹变化 MUST 硬失败并提示，除非用户显式更换密钥。
- 通道绑定值：QUIC 握手完成后两端计算

  ```
  binder = TLS-Exporter("EXPORTER-tern-auth-v1", "", 32)
  ```

  签名输入都包含 binder，因此签名不可跨连接重放，也不能由中间人转发给另一条连接。
- 应用层认证在控制流上完成，两次消息即可互相认证并同时完成打开或接入请求。

#### ClientAuthStart（帧类型 0x01，C→S）

```
version          u16       // 1
flags            u8        // 必须为 0，非 0 视为 protocol_error
capabilities     u64       // 能力位图，见 §10.4
client_nonce     [32]u8
client_identity  IdentityKey
request          Request
signature        Signature
```

`Request` 以 `kind`（u8）区分：

```
kind=0 None     （无内容）
kind=1 Open     cols u16, rows u16, px_width u16, px_height u16,
                argc varint, argv[argc]: (len varint, bytes),
                envc varint, env[envc]: (name bytes, value bytes),
                cwd bytes（空表示默认）
kind=2 Attach   session_id [16]u8, resume_token bytes（len varint 前缀）,
                last_state_num u64, last_input_seq u64
```

客户端签名：

```
sig_c = Sign(client_sk, "tern/v1 client-auth" || 0x00 || binder
                       || SHA-256(ClientAuthStart 去掉 signature 后的编码))
```

#### ServerAuth（帧类型 0x02，S→C）

```
version                  u16    // 1
flags                    u8     // 必须为 0
negotiated_capabilities  u64
server_nonce             [32]u8
server_identity          IdentityKey
result                   Result
signature                Signature
```

`Result`：

```
kind=0 Opened    session_id [16]u8, resume_token bytes, epoch u64,
                 state_num u64, input_seq_ack u64,
                 history_base_line u64, history_head_line u64,
                 resync u8（固定为 2，见 §5.2）
kind=1 Attached  session_id [16]u8, resume_token_new bytes, epoch u64,
                 state_num u64, input_seq_ack u64,
                 history_base_line u64, history_head_line u64,
                 resync u8（0=无需同步, 1=差分, 2=快照）
kind=2 Denied    code u16, detail bytes（len varint 前缀）
```

服务端签名：

```
sig_s = Sign(server_sk,
             "tern/v1 server-auth" || 0x00 || binder || client_nonce || server_nonce
             || SHA-256(ClientAuthStart 去掉 signature 后的编码)
             || SHA-256(ServerAuth 去掉 signature 后的编码))
```

处理顺序：

1. 服务端验证客户端签名与请求，生成 `Result` 并签名。拒绝时用 `kind=2 Denied`。
2. 客户端先验证服务端签名，再用 `server_identity` 做 TOFU 校验；签名无效或指纹变化 MUST 中止连接。
3. 认证成功后，服务端按 `resync` 随即发送快照或差分；客户端开始正常收发。

备注：一条 ClientAuthStart 约 5.5–6 KB（身份键 1986 字节，签名 3375 字节，另加令牌与请求），走可靠控制流，不在数据报里。

## 5. 会话层

### 5.1 会话对象

打开会话（`Open`）时服务端创建：

- 16 字节随机 `session_id`；
- 一个 PTY 与子进程（可执行程序、参数与环境来自 `Open` 请求，受服务端策略限制；默认登录 shell）；
- 权威终端状态：一个 libghostty-vt 实例，吃 PTY 输出；
- 状态历史环：最近 `state_history_states`（默认 64）个状态、总量不超过 `state_history_bytes`（默认 4 MiB），用于生成差分和重连补差；
- 历史日志：滚出可见网格的行（§8）；
- Blob 存储：本会话的图像数据块（§9）；
- 输入状态：`last_input_seq_applied`；
- `epoch`（打开时为 1）、当前 `resume_token`（32 字节随机，接入后轮换）、归属客户端身份指纹；
- 断开存活时间 `detach_ttl`（默认 24 小时；0 表示无限期）。

服务端 MUST 在会话环境里设置 `COLORTERM=truecolor`；`TERM` 等变量取值由服务端配置，需在实现中固定（见 §15 开放问题）。

### 5.2 打开与接入

- `Open` 成功：服务端返回 `Opened`（`epoch=1`、`state_num` 为初始状态号，`resync=2`），随后发送该状态的快照。
- `Attach` 成功：服务端校验 `session_id`、`resume_token` 与客户端身份三者匹配且令牌未过期；通过后 `epoch` 加一，签发新 `resume_token_new`（旧令牌立即作废），并返回 `Attached`。
  - `resync` 的取值：
    - `0`：客户端 `last_state_num` 等于服务端当前 `state_num`，无需同步。
    - `1`：`last_state_num` 在状态历史环内。服务端随即发送一条 `StateUpdate`：`base_state = last_state_num`，`state_num = 当前`。
    - `2`：`last_state_num` 已不在历史环内（或为 0、或大于当前状态号）。服务端随后发送当前状态的 `Snapshot`。
  - `input_seq_ack` 告诉客户端从哪个输入序号之后续传。
  - `history_base_line`、`history_head_line` 告诉客户端历史的可用区间。
- 认证结果返回后，连接与会话的绑定即刻生效。新连接接入后，旧连接上后续的输入 MUST 被拒绝并返回 `stale_epoch`；服务端 SHOULD 向旧连接发送 `stale_epoch` 错误后关闭该连接。
- `Attach` 失败：`session_not_found`（不存在或已终止）、`resume_denied`（令牌不匹配、已轮换或过期）。

### 5.3 断开与终止

- 连接丢失、心跳超时或客户端发送 `SessionControl{detach}` 都只表示“当前没有客户端接入”，会话继续运行，直到 `detach_ttl` 到期。
- `detach_ttl` 到期：服务端终止进程组（先 SIGTERM，宽限期后 SIGKILL）并关闭会话。
- 客户端 `SessionControl{terminate}` 或 shell 退出：服务端发送 `SessionClosed{reason, exit_code}` 并关闭会话。
- 服务端守护进程或主机重启：会话全部丢失。客户端收到 `session_not_found`，只能提示用户重新打开；v1 不尝试恢复进程（快照与历史的持久化留待后续版本）。

### 5.4 保活与重连

- **心跳**：任一端在 `heartbeat_interval`（默认 20 秒）内没有向对端发送过任何帧时，在控制流发送 `Heartbeat{nonce}`；收到的一方回 `HeartbeatAck{nonce}`。连续 `peer_timeout`（默认 60 秒）未收到对端任何报文即判定连接失效，关闭并进入重连。
- **在线保活**：心跳同时维持 NAT 的 UDP 映射（常见映射几十秒到几分钟回收）。
- **同连接迁移**：客户端地址变化（切换网络、NAT 重绑定）时按 RFC 9000 §9 做路径验证，通过后继续使用同一连接；迁移后拥塞窗口与 RTT 估计被重置。路径验证期间，服务端对未验证地址的发送量受三倍放大限制约束。
- **长连接模式（可选）**：两端把 `max_idle_timeout` 设到覆盖目标断网时长（上限为 `detach_ttl`），服务端保留该连接的内存状态；客户端断网恢复后从新地址发起路径验证，同一连接继续工作。注意 RFC 9000 §8.2 允许端点在无可验证路径时丢弃连接状态，所以该模式不保证成功；失败时退到普通重连。
- **普通重连**：连接失效后新建 QUIC 连接，完整握手与签名认证，按 §5.2 接入会话并补差；所有未确认的输入按序号重发（§7）。
- **触发与退避**：收到操作系统网络变化事件时立即重连；否则指数退避，0.5 秒起、每次翻倍、上限 30 秒，带随机抖动；用户取消即停止。
- 服务端地址：实现维护一个有序端点列表（配置或 DNS SRV `_tern._udp`）；身份按已知主机文件里的公钥判断，不依赖地址是否相同。

## 6. 终端状态模型与同步

### 6.1 状态模型

协议语义以 libghostty-vt 为参考实现，具体版本在实现中锁定。状态是渲染状态的抽象，包含：

- 两个网格：主屏 `main` 与备用屏 `alt`，各有列数、行数和行内容；`active` 指示当前显示哪个。
- 光标：行、列、可见性、形状。
- 模式位：`mode_bits`（终端 DEC/ANSI 模式的稳定位图，含括号粘贴、鼠标追踪、焦点事件、同步输出 DEC 2026、自动换行等）与 `kitty_flags`（Kitty 键盘协议标志）。
- 像素尺寸（宽、高），用于尺寸报告与图像定位。
- 标题。
- 默认颜色（前景、背景、光标）与调色板覆盖项。
- 超链接表：编号到 URL。
- 图像放置表：每项引用一个 Blob 哈希。
- 样式表：本状态用到的全部样式。

不在状态里的内容：滚动历史（走 §8）、进程与 PTY 本身、引擎内部保存的光标等解析器状态（由两端引擎各自维护，不属于线上状态）。状态是“所见即所得”的渲染输入：编码器 MUST 保证接收方应用完之后，其可见画面与发送方一致。

### 6.2 规范编码

```
Color   = tag u8                        // 0=默认, 1=索引色(u8), 2=真彩(r u8, g u8, b u8)

Style   = fg Color
          bg Color
          underline u8                  // 0 无, 1 单线, 2 双线, 3 波浪, 4 点线, 5 虚线
          underline_color Color
          attrs u16                     // 粗体、淡化、斜体、闪烁、反显、隐藏、删除线、上划线
          hyperlink_id varint           // 0 表示无

Run     = style_id varint
          columns  varint               // 该段覆盖的列数
          text_len varint, text bytes   // UTF-8 字素簇序列，总显示宽度必须等于 columns

RowRecord = columns varint              // 该行的列数
            run_count varint
            runs: Run[run_count]        // 依次覆盖第 0 列到 columns-1 列

Grid    = cols u16, rows u16
          rows: RowRecord[rows]         // 每行的 columns 等于 cols

Cell 的表示规则：空白格是空格字符（U+0020）；宽字符（显示宽度 2）只出现一次，
它的第二列不单独编码；组合字符、ZWJ 序列与变体选择符属于同一个字素簇，放进同一个
text 字段。实现使用 Unicode 扩展字素簇分割与 libghostty-vt 的宽度判定。
```

### 6.3 StateUpdate 与 Snapshot

```
StateUpdate（帧类型 0x30，数据报或状态流）
  state_num   u64
  base_state  u64
  flags       u8        // bit0：payload 为 zstd 帧
  payload_len varint
  payload     bytes     // 未压缩时为 styles + ops 的拼接；压缩时为 zstd(payload)
    styles    varint count + Style[count]
    ops       Op 序列（自定界，直到 payload 结束）

Snapshot（帧类型 0x31，状态流）
  state_num   u64
  flags       u8        // bit0：payload 为 zstd 帧
  payload_len varint
  payload     bytes     // 未压缩时为 StateBody；压缩时为 zstd(StateBody)

StateBody
  active u8                              // 0=主屏, 1=备用屏
  main   Grid
  alt    Grid
  cursor row u16, col u16, visible u8, shape u8
  modes  mode_bits u64, kitty_flags u32
  px     width u16, height u16
  title  bytes (len varint 前缀)
  default_colors fg Color, bg Color, cursor Color
  palette_overrides: varint count + [index u8, Color]
  hyperlinks: varint count + [id varint, url bytes]
  placements: varint count + ImagePlacement
  styles: varint count + Style[count]
```

`ImagePlacement` 的字段沿用 Kitty Graphics 的放置语义，由 libghostty-vt 的图像模型定义：至少包含 `id u32`、`blob [32]u8`（BLAKE3 哈希）、锚点行列、占用行列数、像素偏移、层级与标志位。完整布局在实现前补齐（§15）。

#### 操作码

| 码 | 名称 | 字段 | 语义 |
|---|---|---|---|
| 0x01 | CursorMove | row u16, col u16, visible u8, shape u8 | 设置光标 |
| 0x02 | ModesSet | mode_bits u64, kitty_flags u32 | 整体替换模式位 |
| 0x03 | TitleSet | bytes | 设置标题 |
| 0x04 | PaletteSet | count varint, [index u8, Color] | 覆盖调色板项 |
| 0x05 | DefaultColorsSet | fg Color, bg Color, cursor Color | 设置默认颜色 |
| 0x06 | RowSet | row u16, RowRecord | 用整行内容替换当前活跃网格的一行 |
| 0x07 | Scroll | top u16, bottom u16, delta i16 | 区域 [top,bottom] 内内容整体上移 delta 行（delta 为负则下移），空出的行清空 |
| 0x08 | InsertLines | top u16, bottom u16, at u16, count u16 | 在区域内 at 处插入空行，区域底部的行被挤出 |
| 0x09 | DeleteLines | top u16, bottom u16, at u16, count u16 | 删除区域内 at 起的 count 行，底部补空行 |
| 0x0A | PlacementPut | ImagePlacement | 新增或替换一个图像放置 |
| 0x0B | PlacementDelete | id u32 | 删除一个图像放置 |
| 0x0C | HyperlinkSet | id varint, url bytes | 设置超链接项 |
| 0x0D | HyperlinkDelete | id varint | 删除超链接项 |
| 0x0E | ScreenSwitch | active u8 | 切换当前活跃网格 |

约束：

- StateUpdate MUST NOT 改变网格尺寸（列数、行数）。任何尺寸变化——包括客户端 `Resize` 引起的重排——服务端 MUST 改发 `Snapshot`。
- 对当前活跃网格的 `RowSet`、`Scroll`、`InsertLines`、`DeleteLines` 只作用于活跃网格。
- `ScreenSwitch` 之后的状态由编码器用后续操作补齐（如光标位置），使结果等于权威状态。
- 接收方遇到未知操作码或非法字段 MUST 按 `protocol_error` 断开。

#### 应用规则（幂等）

正式草案的相对操作要求精确基线，绝对区间差分另见 §6.8。客户端维护本地状态号 `local_state`：

1. 收到 `StateUpdate`，若 `base_state == local_state`：依次应用操作，`local_state = state_num`，随后按 §6.4 确认。
2. 若 `state_num == local_state`：重复包，忽略并重新确认。
3. 其他情况（如 `base_state` 落后于本地）：忽略，并发送 `StateAck{local_state}` 提示服务端。
4. 收到 `Snapshot`：只允许当前连接纪元且目标更新的快照原子替换本地状态。旧快照必须丢弃，同号快照只重发确认。首次接入、缺少本地内容时本地状态号为 0。
5. 任何解码或一致性错误：断开连接并按 `protocol_error` 处理。

#### 服务端发送规则

- 每个连接维护 `send_base`：Open 时取初始状态号；Attach 且 `resync` 为 0 或 1 时取 `last_state_num`；`resync=2` 时取快照的状态号（客户端应用快照后即到达该状态）。每当会话产生新状态 `S`，服务端用 `state[ send_base ]` 与 `S` 生成操作，发出 `StateUpdate{state_num=S, base_state=send_base}`。
- 收到 `StateAck{s}`（`s > send_base`）：`send_base = s`；若会话当前状态仍大于 `s`，立即按新基线再生成一条差分。
- 客户端确认停滞（已发送更新但 `ack_timeout` 默认 250 毫秒内无确认推进）时，服务端按当前 `send_base` 重新生成并重发最新差分。重算基线使旧差分不需要重传：新差分总是覆盖“已确认状态 → 当前状态”。
- 选择载体：编码后总长（含 1 字节帧类型）不超过 `max_datagram_size` 时走 DATAGRAM；否则新开一条状态流写入 `StateUpdate` 帧并 FIN。
- 可靠状态流上同一时刻最多保留一条未确认更新；期间有更新的状态时，服务端 MAY 用 RESET_STREAM 取消旧流并以同一 `send_base` 重发新差分。
- 压缩：仅当协商了 `zstd` 能力且 payload 超过 512 字节时才 SHOULD 压缩；压缩级别 1；不使用任何依赖秘密或跨上下文的字典。

### 6.4 确认

- 客户端在控制流发送 `StateAck{state_num}`，值为最新已应用状态号。确认 SHOULD 合并发送，间隔不小于 8 毫秒；收到无法应用的非重复更新时应立即发送一次。
- 服务端只接受单调递增的确认；回退的确认忽略。

### 6.5 状态历史环与补差

- 服务端为每个会话在内存中保留最近若干状态的规范表示，上限 `state_history_states`（默认 64）与 `state_history_bytes`（默认 4 MiB），超出从最旧一端淘汰。
- 接入时 `resync=1` 的补差，由客户端请求的状态 `last_state_num` 与服务端当前状态直接对比生成；`send_base` 与状态历史环引用同一批状态，被淘汰时改发快照（`resync=2`）。

### 6.6 会话内的刷新节奏

- 服务端把终端变化合并为状态提交，提交间隔 `frame_interval` 默认 16 毫秒（可在 8–33 毫秒间配置），一次提交对应一个 `state_num`。
- 终端处于同步输出模式（DEC 2026）时暂缓提交。MUST 设置有限超时，默认 1 秒；重复置位不得延长截止时间。超时、进程退出时解除等待并提交，避免程序退出导致永久冻结。输入后的交互刷新可提前执行。

### 6.7 缩放与重排

- 客户端在控制流发送 `Resize{cols u16, rows u16, px_width u16, px_height u16}`。
- 服务端调整模拟器与 PTY 窗口大小，触发重排，提交新状态；因网格尺寸改变，服务端 MUST 发送 `Snapshot`。
- 客户端收到快照后不再单独重排：快照本身即重排后的结果。
- 连续快速缩放只保留最后结果（合并提交）。

### 6.8 区间覆盖差分与实验配置 `tern-lab/2`

#### 正确性条件

设同一会话、同一纪元的连续提交为 S₁…Sₜ。区间差分 D(b,t) 必须满足对任意 b ≤ k < t，Apply(Sₖ,D(b,t)) = Sₜ。接收端已显示 t 或更新状态时直接丢弃。只比较 Sᵦ 与 Sₜ 的端点不够。例如某格从 A 改到 B 又改到 A，停在 B 的接收端仍需收到 A。

- 每个可见行都有独立于屏幕坐标的 ID。只对连续可见的同一行保留 ID。行离开视口后其 ID 永久退役，重现时另分配。新 ID 单调分配，不复用。
- 编码器维护布局最后变化版本、每行出生版本、最后修改版本和各格最后修改版本。布局在区间内变过就发送目标行映射，即使最终排列与起点相同。映射从应用前的行表同时读取，禁止边移动边读取。
- 对出生版本 ≤ b 的行，沿用该行并绝对覆盖所有最后修改版本 > b 的格。对出生版本 > b 的行，每次均先置空再定义全部非默认格。不能因接收端已有新行的中间版本而跳过清空。
- 每次携带绝对光标坐标及可见性。主备屏变化、尺寸变化或者状态来源无法追踪时设置屏障，跨屏障只能发快照。接收端先在临时行表解码，校验位置、宽字符占位、行数和长度后原子发布。
- 证明分两类。旧行在每一个允许的中间状态都存在，未写的格在整个区间内恒等于目标，写入的格直接取目标值。新行完全重建，与中间版本无关。绝对行映射确定最终顺序。故从任意允许的中间版本得到相同结果。相对 Scroll、依赖当前内容的复制、XOR 等不具有该性质。

#### 传输与确认

下文只规范可执行实验。它使用独立 ALPN，与 §4、§10 的正式草案不互通。当前仅同步活动可见网格、部分样式、光标与主备屏标志。未实现完整输入模式、会话恢复、历史、图像或长期身份认证。

状态提交默认间隔 16 ms。收到按键后 40 ms 内，PTY 有新输出就提前刷新；同步输出等待仍然生效。活动屏、行内容（含行标识）、光标均不变时，交互模式跳过提交。

1. 通过已认证通道传递一行 `TERN2 地址:端口 证书DER十六进制 一次性令牌十六进制`。端点只接一条 QUIC 连接，30 秒内完成接入。TLS 1.3 只提供 X25519MLKEM768，客户端信任票据中的临时证书并验证 tern.invalid。客户端在首条双向流先发送 32 字节令牌。校验后才启动服务端本地指定的 PTY 命令。不得公开票据或放入命令行参数。
2. 状态数据报或服务端单向流各承载一帧，以数据报边界或 FIN 定界。快照、超出当前数据报上限的差分和停滞修复走可靠流。基础版本取 max(最新应用确认, 最近可靠状态流目标)。已被引用的可靠流不得取消。接收端依开启顺序完成可靠流，早到的数据报若依赖未来基线，仅暂存目标最新的一份，基线就绪后重试。
3. 连接空闲时由 QUIC 每 10 秒保活。即使 PTY 持续写入相同内容或处于同步输出等待，确认超过 max(3 × RTT, 300 ms) 未推进，可靠重发从已确认版本到最新状态的覆盖差分，必要时发快照。确认只能指向已发送的状态。待确认记录上限 1024 条。故意丢弃最后数据报时也必须收敛。
4. 控制流客户到服务方向的标签为 0x80…0xff（确认号增加 tag−127）、0x01（绝对确认号 u64 大端）、0x02（u16 大端长度及原始输入字节）、0x03（宽高各 u16 大端）、0x04（32 字节核对摘要）。确认从 0 开始，可靠有序，严格递增。最后一帧确认后服务端发送 ASCII V，客户端返回 0x04 与按显示顺序拼接每个已应用帧 SHA-256 后再做 SHA-256 的结果。服务端按确认号从独立生成的目标摘要重算，通过后发送 ASCII OK 和 FIN。核对只覆盖实际显示的帧，不要求丢弃的中间帧出现。
5. 单帧摘要输入按序为状态号 u64，光标 x、y 各 u16，可见性与备用屏标志各 u8，行数 u16；逐行 ID u64 和列数 u16；逐格样式 u64、可选下划线 RGB 三字节（样式位 63 为 1 时存在）、宽度 u8、文本字节数 u8、UTF-8 数据。这里所有定长整数均为大端。核对不代替 TLS 认证。

#### 实验状态帧

本小节的 V 表示最短无符号 LEB128，最多 10 字节，值限 u64。坐标从 0 开始。实验帧不用 §1 的 QUIC varint。压缩与解压后帧上限均为 4 MiB。0x32 后为单个独立 zstd 帧，其内容为完整的 0x30 或 0x31 帧，禁止递归。编码器从 96 字节开始试压，级别 1，只有实际变短才采用。

```
Frame  = kind:u8 target:V base:V flags:u8 cursor_x:V cursor_y:V [Map] Op* 0x00
Map    = cols:V rows:V Range*          # 累计恰好 rows 行
Range  = first_id:V (2*count+clear):V # count > 0，ID 连续递增
Paint  = style:V [underline_rgb:3]   # 位 63 指示附加 RGB
Cell   = Paint width:u8 len:V utf8[len]
Op     = 0x01 pos:V count:V Paint printable_ascii[count]
       | 0x02 pos:V count:V Cell       # 重复同一格
       | 0x03 pos:V count:V Cell[count]
       | 0x20…0x7e                    # 在目标光标左一格写默认样式 ASCII
```

- 0x31 快照要求 base=0 且有完整清空映射。0x30 差分要求 0 < base < target。flags 低三位依次为有映射、备用屏、光标可见，其余置零。clear=1 从默认空格行开始，0 复用已有行。无映射则保留行序。ID 非零，单帧不得重复。
- 宽 1…512，高 1…256。pos=y×cols+x，写入按位置递增、互不重叠、不跨行。紧凑 ASCII 操作要求 x>0。width=1 表示单格，2 表示宽字符头，后面必须紧跟 0 宽空文本尾格。文本至多 128 字节，不得含控制字符。默认空格为宽 1 的 U+0020。样式低 25 位为前景，接着 25 位为背景，各自最高位表示显式 RGB，其余为 0xRRGGBB。第 50…57 位依次是粗、淡、斜、闪、反显、隐藏、删除、上划线。第 58…60 位为下划线枚举（0 无，1 单，2 双，3 波浪，4 点，5 虚），61…62 置零，63 指示紧随其后的下划线颜色。
- 编码器跳过完全未改的行。行内按未压缩字节代价做动态规划，允许横跨未变格以省去第二个操作头。当前按必须写入的格作为区间端点，比较单字节、同样式 ASCII、重复格和通用格序列。最坏每行 O(cols²) 时间、O(cols) 辅助空间。压缩是独立的后处理，不声称全帧全局最优。

## 7. 输入通道

- 客户端在认证完成后打开一条单向流作为输入流；每个帧为

  ```
  Input（帧类型 0x20）
    seq   u64       // 会话内单调递增，从 input_seq_ack+1 开始
    data  bytes     // 写入 PTY 的原始字节
  ```

- `data` 是客户端用 libghostty-vt 的输入编码器、按照当前同步来的终端模式（Kitty 键盘协议、鼠标追踪、括号粘贴等）编码出的 PTY 字节；粘贴内容与鼠标、焦点事件也走这条流。
- 服务端按序写入 PTY，记录 `last_input_seq_applied`；在控制流周期性回 `InputAck{seq}`（默认至少每 50 毫秒或每 32 个事件一次，接入结果里也带当前值）。
- 连接断开后，客户端从 `input_seq_ack+1` 起重发；服务端丢弃 `seq <= last_input_seq_applied` 的重复输入。
- 服务端 MUST 校验连接的 `epoch` 等于会话当前 `epoch`；否则丢弃输入并回 `stale_epoch`。

## 8. 历史（滚动）通道

- 服务端为每个会话维护单调行号：`history_head_line` 是下一个待分配行号，`history_base_line` 是最旧仍保留的行号，起点均为 1。
- 主屏滚动时滚出可见网格的行按顺序追加到历史，分配行号。备用屏的内容不进入历史（与终端语义一致）。
- 保留上限：`history_max_lines` 默认 100000 行且总量不超过 `history_max_bytes`（默认 16 MiB），按先超者淘汰；淘汰只推进 `history_base_line`。
- 客户端在某条新开的双向流上发送

  ```
  HistoryRequest（帧类型 0x40）
    from_line   u64
    max_lines   u32
    max_bytes   u32
  ```

  服务端返回一条或多条

  ```
  HistoryData（帧类型 0x41）
    base_line   u64      // 服务端当前最早可用行号
    gap         u8       // 1 表示 from_line 已被淘汰，数据从 base_line 起
    styles:     varint count + Style[count]
    line_count  varint
    lines:      RowRecord[line_count]
  ```

  之后 FIN 结束该流。若 `from_line >= history_head_line` 则返回空结果。
- 客户端把拿到的行接到本地回滚视图，并向前推进自己的 `next_history_line`；可在用户向上滚动或接入恢复后在后台按需拉取。`gap=1` 时客户端须在本地标记中间有缺失。

## 9. 图像 Blob 通道

- 服务端模拟器按 Kitty Graphics 协议接收图像；图像解码（如 PNG）在服务端完成，得到规范 Blob：

  ```
  Blob = header { width u32, height u32, format u8 (0=RGBA8), byte_len u64 }
         || pixels
  ```

  `blob_hash = BLAKE3(Blob)`（32 字节）。
- 状态里的 `ImagePlacement` 用哈希引用 Blob；客户端渲染前若本地没有该 Blob，则在一条新双向流上请求：

  ```
  BlobRequest（帧类型 0x42）: hash [32]u8
  BlobChunk  （帧类型 0x43）: offset u64, data bytes   // 可多条，随后 FIN
  ```

  Blob 缺失时服务端在该流上回 `Error{blob_not_found}` 并 FIN。客户端收齐后校验哈希，放入缓存。
- 服务端 MUST 保留当前状态引用到的全部 Blob，只淘汰未被引用的最旧项；单块大小上限 `blob_max_bytes` 默认 16 MiB，超限时拒绝图像（终端内表现为该图像不显示）。
- 客户端缓存按哈希去重，跨状态、跨会话复用。

## 10. 线格式汇总

### 10.1 帧格式

- 除数据报外，所有流内帧采用 `type u8 | length varint | body[length]` 的统一信封。最大帧长 `max_frame_bytes` 默认 16 MiB，超限按 `frame_too_large` 处理。
- 数据报只有一种内容：`0x30 || StateUpdate body`，总长不超过当前 `max_datagram_size`；接收方 MUST 丢弃无法完整解析的数据报。

### 10.2 帧类型表

| 类型 | 名称 | 方向 | 载体 |
|---|---|---|---|
| 0x01 | ClientAuthStart | C→S | 控制流 |
| 0x02 | ServerAuth | S→C | 控制流 |
| 0x10 | StateAck | C→S | 控制流 |
| 0x11 | InputAck | S→C | 控制流 |
| 0x12 | Resize | C→S | 控制流 |
| 0x13 | Heartbeat | 双向 | 控制流 |
| 0x14 | HeartbeatAck | 双向 | 控制流 |
| 0x15 | SessionControl | C→S | 控制流 |
| 0x16 | SessionClosed | S→C | 控制流 |
| 0x17 | Error | 双向 | 控制流或请求流 |
| 0x20 | Input | C→S | 输入流 |
| 0x30 | StateUpdate | S→C | 数据报或状态流 |
| 0x31 | Snapshot | S→C | 状态流 |
| 0x40 | HistoryRequest | C→S | 请求流 |
| 0x41 | HistoryData | S→C | 请求流 |
| 0x42 | BlobRequest | C→S | 请求流 |
| 0x43 | BlobChunk | S→C | 请求流 |

其余控制帧体：

```
StateAck      (0x10): state_num u64
InputAck      (0x11): seq u64
Resize        (0x12): cols u16, rows u16, px_width u16, px_height u16
Heartbeat     (0x13): nonce u64
HeartbeatAck  (0x14): nonce u64
SessionControl(0x15): action u8            // 0=detach（保留会话）, 1=terminate（结束会话）
SessionClosed (0x16): reason u8, exit_code i32
                       // reason: 0=进程退出, 1=客户端终止, 2=TTL 到期, 3=服务端关闭
Error         (0x17): code u16, detail bytes
```

### 10.3 错误码

| 码 | 名称 | 含义 |
|---|---|---|
| 0x0001 | unsupported_version | 协议版本不支持 |
| 0x0002 | pq_required | 未协商到后量子混合组 |
| 0x0003 | auth_failed | 签名或身份校验失败 |
| 0x0005 | session_not_found | 会话不存在或已终止 |
| 0x0006 | resume_denied | 恢复令牌无效、已轮换或过期 |
| 0x0007 | stale_epoch | 连接已被更新的接入取代 |
| 0x0008 | state_unavailable | 请求的状态不存在（实现内部用，线上一般以快照代替） |
| 0x0009 | protocol_error | 帧、状态或操作码非法 |
| 0x000A | frame_too_large | 帧超过上限 |
| 0x000B | compression_unsupported | 未协商却收到压缩 payload |
| 0x000C | blob_not_found | 请求的 Blob 不存在 |
| 0x000D | resource_limit | 会话数、历史、Blob 等资源超限 |
| 0x000E | internal_error | 服务端内部错误 |

### 10.4 能力位

`capabilities` 为 64 位位图，未知位接收方 MUST 忽略，协商结果取两端按位与：

| 位 | 名称 | 含义 |
|---|---|---|
| 0 | zstd | 支持 zstd 压缩的 StateUpdate / Snapshot payload |
| 1 | kitty_graphics | 支持图像 Blob 通道 |
| 2 | history | 支持历史通道 |
| 3 | resume | 支持会话恢复（v1 必备，置 0 时协商后视为 protocol_error） |

## 11. 状态机

客户端连接：

| 状态 | 进入条件 | 离开 |
|---|---|---|
| Handshaking | 发起 QUIC 连接 | 握手完成 → AuthSent；失败 → Idle |
| AuthSent | 已发 ClientAuthStart | 收到并验证 ServerAuth → Attached；拒绝/验证失败 → Idle |
| Attached | 认证成功，等待 resync 完成 | resync=0 时立即进入 Streaming，否则收到 Snapshot 或差分并确认 → Streaming；传输失效 → Reconnecting |
| Streaming | 正常收发 | 传输失效 → Reconnecting；用户关闭 → Idle |
| Reconnecting | 连接失效 | 新连接成功并接入 → Attached；用户取消 → Idle |

服务端会话：

| 状态 | 说明 |
|---|---|
| Running | 进程在跑，可以有或没有连接接入；无连接时计时 `detach_ttl` |
| Closed | 已结束：进程退出、被终止或 TTL 到期 |

## 12. 扩展预留

- 本地预测回显：`StateUpdate` 的 `flags` bit1 预留给“服务端确认的预测状态”语义；v1 发送方 MUST 置 0。
- 多会话复用一条连接：v1 一条连接只绑定一个会话；后续版本可在各帧加入会话句柄字段。
- 多客户端同时接入、TLS 票据恢复与 0-RTT、Sixel/iTerm2 图像、端口转发、证书认证：均不在 v1 范围。

## 13. 安全考虑

| 威胁 | 对策 |
|---|---|
| 被动监听与“先存后解” | 全程 QUIC 加密；KEX 强制 X25519MLKEM768 混合；不降级到纯经典 |
| 量子伪造对端 | 身份签名 Ed25519 + ML-DSA-65，两个分量都必须通过 |
| 中间人/跨连接重放签名 | 签名输入包含每连接唯一的 TLS 导出器 binder |
| 恢复令牌被盗 | 令牌只是第二因子：接入仍须客户端私钥签名；每次接入轮换，旧令牌立即作废；绑定身份指纹 |
| 新旧连接双写 | `epoch` 递增，旧连接输入被拒 |
| 0-RTT 重放 | v1 不使用 0-RTT 与会话票据 |
| 放大攻击 | QUIC 默认三倍限制；认证前的服务端流量只限 ServerAuth 一条 |
| 资源耗尽 | 认证后才处理会话请求；每会话的状态环、历史、Blob 均有上限；单会话单连接 |
| 压缩侧信道 | 只压缩终端状态本身，字典固定且不跨上下文，不把输入与秘密数据混压 |
| 终端内容中的秘密 | 终端状态与历史只在 QUIC 加密通道内传输；服务端默认不落盘 |

## 14. 验证计划

- **M0 状态差分内核**（先做）：本地 PTY → libghostty-vt → 规范状态与差分编码 → 解码 → 第二个 libghostty-vt 实例；对录制的 TUI 输出（vim/neovim、htop/btop、tmux、less、lazygit 等）逐帧比对两侧规范状态哈希。产出：字节数对比（原始 PTY 流、SSH、Mosh）；任一帧不一致即失败。
- **M1 会话与传输骨架**：quinn + rustls（aws-lc-rs）启用 X25519MLKEM768；身份键与认证；Open/Attach/resume；快照与差分；输入确认与续传；注入丢包、乱序、重复。
- **M2 完整通道**：历史拉取、Blob 通道、Resize/ScreenSwitch、Kitty Graphics、Kitty 键盘。
- **M3 韧性**：连接中断恢复；以可控时钟模拟数小时断网后恢复；长连接模式迁移；纪元隔离；服务端重启行为。
- **M4 基准报告**：0/50/200 ms RTT × 0/5/30/70% 丢包下的交互延迟与字节量，对照 SSH 与 Mosh。

## 15. 开放问题

- 身份签名套件是否改用 ML-DSA-44 + Ed25519（与 OpenSSH 10.6 一致，签名小约 900 字节）。
- `TERM`/`COLORTERM` 与能力通告的具体取值。
- `ImagePlacement` 的完整字段布局（随 libghostty-vt 图像模型确定）。
- 缩放时历史行号与重排的交互规则。
- 各类默认上限与计时器（状态环、历史、Blob、`detach_ttl`、心跳）需在 M0/M3 实测后定稿。
- 多客户端接入、Sixel、服务端地址漫游的优先级。

## 16. 修改记录

- 2027-01-01　v0.2 增加 §6.8 可运行的区间覆盖差分实验，修正旧快照回退、同步输出超时及无需同步时的状态转移。

- 2027-01-01　v0.1 初稿。

## 参考

- RFC 9000（QUIC）、RFC 9001（QUIC 的 TLS）、RFC 9002（QUIC 恢复）
- RFC 9221（QUIC 不可靠数据报）
- RFC 8446（TLS 1.3）
- RFC 10024（TLS 1.3 的 PQ/T 混合密钥协商，X25519MLKEM768）
- FIPS 203（ML-KEM）、FIPS 204（ML-DSA）、FIPS 205（SLH-DSA）
- RFC 2119 / RFC 8174（规范用语）
- libghostty-vt API 文档：https://lib.ghostty.org/vt/topics.html
