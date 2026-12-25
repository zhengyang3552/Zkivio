# Kivio 跨端连接规范

适用于桌面观察端、桌面与独立宿主、Kivio Link 和手机。对话和任务始终由原宿主执行。任何一层掉线都不能把远端请求改投本机，或把另一个账号、另一台设备的缓存当作当前数据。界面和数据归属沿用[多设备切换设计](multi-device-switching.md)和[环境约定](environments.md)。

## 统一线路契约与局域网证书指纹直连

桌面观察端、独立宿主、`Kivio Link` 与手机客户端共用同一套线路发现、广播顺序、配对链接与防降级规则：

1. **宿主 `directEndpoints` 权威广播顺序**（`GET /api/v1/descriptor` 与 `Kivio Link` 目录）：
   - **第一顺位：公信 CA Tailscale Serve HTTPS**（`https://<machine>.tail*.ts.net/`，`tlsFingerprint` 省略）。具备标准系统 CA 证书与 WireGuard 跨网可达性，桌面、浏览器与手机均可直接校验连接。
   - **第二顺位：伴生局域网证书指纹 HTTPS**（`https://<ip>:<tls_port>/`，携带 `tlsFingerprint: "sha256:<64位小写十六进制>"`）。当宿主开启 `Kivio Link` 或局域网网页访问时自动启用持久化 ECDSA P-256 自签名证书（保存在宿主私有目录 `kivio_link/lan_tls.json`，`0700`/`0600` 原子写入，绝不使用系统钥匙串）；同一方案内物理局域网网卡（`kind: "lan"`）排在虚拟 Mesh 网卡（`kind: "tailnet"`）之前。
   - **第三顺位：局域网明文 HTTP**（`http://<ip>:<port>/`）。仅在开启局域网网页访问时供同源浏览器 `SessionBasic` Cookie 配对使用，**严禁**用于承载 `OwnerFullDevice` / `Kivio Link` 的 DPoP 凭据。
2. **统一叶子证书指纹校验与扫码配对格式**：
   - 指纹固定对服务端 X.509 **叶子证书原始 DER 字节**计算 SHA-256（`sha256:<64-lowercase-hex>`），客户端在 TLS 握手中以常量时间比对指纹（桌面经本机回环 `PinnedTlsProxyManager`，Android 经 `OkHttp` 自定义 `X509TrustManager` + `HostnameVerifier`，iOS 经 `URLSession` 独立指纹会话 `SecCertificateCopyData` 校验）；格式非法或指纹不匹配一律失败关闭（Fail-Closed），且不与普通公信 CA 连接池混用。
   - 一次性扫码配对链接统一使用 URL Fragment（绝不随 HTTP 请求出站）：公信 HTTPS 为 `https://<host>[:port][/prefix]/#pair=<code>`，伴生局域网 HTTPS 为 `https://<host>:<port>[/prefix]/#pair=<code>&fp=sha256:<64-hex>`。
3. **云托管学习线路生命周期与内部会话隔离**：
   - 从 `Kivio Link` 目录学到的直连线路（含 Tailscale HTTPS 与局域网 `tlsFingerprint` 直连，上限最多保留前 3 条有效 HTTPS 线路）与主账号同生命周期：账号登出、切换或 `LOGIN` 失效时同步锁定并清理所有云托管学习线路，保留用户独立扫码的手动直连；当宿主轮换 `tlsFingerprint` 时立即断开旧流并按新指纹重建连接。
   - 宿主内部会话（如数字员工群聊房间的成员隐藏席位 `conv_bgs_*`）仅向打开该群聊房间的视图推送实时 `chat_protocol` 帧，严禁进入 `ShellStream` 目录快照/增量、收件箱待办交互或 `Kivio Link` 云端活动列表。

## 一条连接只由一处负责重试

| 层次与负责人 | 哪个信号有效 | 出错时用户还能做什么 |
| --- | --- | --- |
| [宿主到 Link 的隧道](../../../crates/kivio-remote/src/kivio_link/tunnel.rs) | 连接后收到环境与版本匹配的 Hello | 宿主继续本地执行。由宿主负责重新拨号，Link 回收失效的流 |
| [Link 接纳与设备发现](../../../crates/kivio-link-server/README.md) | WebSocket 升级成功、该握手仍有效、凭据和绑定仍匹配 | 一台设备探测慢时仍能看到其他设备。设备列表中的在线只代表隧道 |
| [桌面连接管理](../../../src/environment-runtime/supervisor.ts)和手机端每条授权的 Session | 核对宿主身份、会话、协议后接受对应连接的响应 | 当前会话恢复前保留已经核验的只读预览。项目切换、打开选择器都不能各自再启动一条重连循环 |
| [目录同步](../../../src/environment-runtime/shellState.ts) | 同一连接上的完整快照或序列连续、已确认同步的增量 | 目录未就绪时可保留缓存，失败提示可手动重试。探测成功不能单独解锁依赖目录的操作 |
| 对话与写入 | 原宿主、原授权和原命令编号的回执 | 优先恢复当前对话、待审批事项和未决回执。未知结果继续核对，禁止因超时创建第二次发送 |

## 时钟与判活

以下参数是各层自己的等待预算。测量时分开记录服务就绪、隧道接纳、首次有效应答、目录可用、会话可发送的时间。单次 RTT 包含排队和两端处理，不能等同于切换耗时。

| 路径 | 探测与超时 | 处理 |
| --- | --- | --- |
| 宿主 ↔ Link | 建连和 Hello 合计 15 秒。每 25 秒发心跳，连续 75 秒无有效入站或单次隧道写阻塞 75 秒即退出 | 读写独立推进。Link 核对最近三次探测的编号和时间戳，兼容旧宿主主动心跳与活跃流数据。迟到握手和旧代次清理不能顶掉新连接 |
| Link 设备列表 | 每轮最多 4 台并发，共享 3 秒预算 | 到期取消剩余探测。返回前复查授权和连接代次，保持原顺序，按同一设备的身份复用描述 |
| [桌面 RPC](../../../src/environment-runtime/session.ts) | 空闲 5 秒后发编号探测。正常计时下从最后有效入站算，直连 15 秒、Link 30 秒，实际发出后至少给一个探测间隔 | 发出后只认当前编号。暂停跨过截止时间，先给一次新探测机会。工作台单次测量另有 6 秒上限，失败仅提示未响应 |
| 手机前台 RPC | 每 5 秒检查，空闲满 5 秒发编号探测。从发出算直连 18 秒、Link 30 秒，在检查时判定 | 换网仍显示网络可用时检查已有连接。进入后台停止轮询，回到前台重新核对授权。旧帧、迟到的请求失败都不能影响新连接 |

### 退避与恢复

1. 连续瞬时失败时，每次在当前区间内随机等待。区间依次为 0.5–1、1–2、2–4、4–8、8–16、15–30 秒。桌面观察端首次意外断线可立即重试一次。明确配置为非常驻且另有可用设备时，观察端可延长到 5 分钟。手机与桌面的待批准轮询单独计时。
2. 连接稳定 25 秒再清除失败记录。宿主要求这时收到有效协议帧，手机从取得有效目录后计时。握手成功立刻掉线仍应累积等待。桌面和手机遇到撤销、身份冲突、协议不兼容等阻断错误时等待用户操作或有效的凭据变化，焦点变化不能绕过阻断。
3. 桌面恢复窗口时合并 5 秒内的焦点、可见性和页面恢复信号。普通 Link 前台恢复先给原连接 1.5 秒回答，避免健康连接重复握手。重新联网可提前到 150 毫秒发起备用连接。原连接先回答就保留原订阅，备用连接验证成功才接管。
4. 桌面已验证会话的目录订阅停滞 5 秒后，向同一宿主发 HTTP 补读。单次上限 10 秒，网络中断、超时和临时网关错误只在 1 秒后再试一次。权限或身份错误、无效快照不自动重试。收到完整同步或切换连接立即取消补读。失败后工作台的刷新可单独恢复目录。
5. 新旧版本混用不改变账号、签名或存储格式。只有握手协商通过才启用响应流控。文件订阅未开放时走原有受限刷新。单条超窗 WebSocket 消息不能拆成含义不同的多条业务消息。

## 每次调整连接行为时如何验收

| 故障注入 | 必须看到的结果 |
| --- | --- |
| 反复短连接后，稳定 30 秒再中断本地测试中继 | 连续失败分散重试。稳定后恢复首档，原签名和两台宿主的授权可用 |
| 单向失联、无效包、旧 Pong、丢失目录结尾 | 不无限显示健康。能区分隧道中断、单次探测未响应、目录失败 |
| 锁屏唤醒或 Wi-Fi 切换，旧请求延迟到达 | 同一设备只保留一条有效连接。迟到的失败不能覆盖新状态，其他设备可操作 |
| 一台设备很慢，另一台正在聊天 | 设备发现有总时限，慢流独立回收。核对当前聊天、文件订阅及消息编号，模拟模型每条消息只调用一次 |
| 登录过期、身份冲突、撤销授权 | 无密集重试、无跨账号复用、无未授权写入。正常直接配对不随其他账号失效 |

桌面仓库的本地回归命令如下。

```sh
npm test -- src/environment-runtime src/chat/devices/DeviceWorkbench.test.tsx
cargo test --locked --manifest-path src-tauri/Cargo.toml --lib kivio_link::tunnel
cargo test --locked --manifest-path crates/kivio-link-proto/Cargo.toml
cargo test --locked --manifest-path crates/kivio-link-server/Cargo.toml
```

手机仓库按 `host/README.md` 准备本地独立宿主和 Link。设置 `KIVIO_LINK_RESTART_LAB=1` 可对测试脚本自己创建的中继子进程注入中断，使用临时数据库、本地模拟模型、回环网络和两个隔离宿主。只记录计数、阶段、耗时和错误类别。严禁记录账号、凭据、请求正文或用户目录。

机房与真实设备另测。覆盖 Mac ↔ Windows、手机 Wi-Fi ↔ 蜂窝、长时间后台和锁屏唤醒。分别计算冷启动、同连接回访和短暂中断后的恢复耗时，记录重复拨号、未确认写入和补读次数。小样本列原始范围，不能用本机回环结果承诺公网时延。

### 2026-12-16 本地中断对照

在同一台 Mac 上运行两个隔离宿主和同一份新版 Link。每次从启动本地 Link 子进程开始计时，每隔约 100 毫秒检查一次，直到 Link 同时接纳两条隧道。前三次恢复后各等 250 毫秒，第三次后再等 30 秒让心跳完成，然后第四次中断。单位为毫秒。

| 宿主构建 | 第一次 | 第二次 | 第三次 | 稳定后第四次 |
| --- | ---: | ---: | ---: | ---: |
| 改动前 | 1019 | 2036 | 4076 | 8045 |
| 改动后，第一轮 | 917 | 1228 | 3374 | 1019 |
| 改动后，第二轮 | 1024 | 1840 | 3476 | 836 |

改动前，第四次仍按连续失败等待，触发了实验的 4 秒回归上限。两轮新构建均恢复首档，原签名密钥和两台设备的授权继续有效。计时截至隧道接纳，手机登录、目录同步和对话可发送时间另计。重启实验之后再建立手机会话，不能据此推断正在进行的手机会话跨中断的恢复时间。

另用 Swift 传输分别验证改动前宿主配新版 Link、新宿主配桌面仓库 `v4.0.8` 对应的 Link。两种组合都通过了双宿主聊天、模型库条件读取、文件订阅及回执核对。新宿主和新版 Link 也通过了 Kotlin/JVM 联调。手机共享层单独模拟一台离线、另一台继续使用，以及发送成功后丢失回执，验证恢复时沿用原命令编号。

## 多账号容量验收

Link 的验收单位包括独立账号、宿主隧道、长连接、同时进行的 HTTP 请求和积压字节。一个账号可以有多台设备。每个账号和全进程都有独立的[容量限制和过载处理规则](../../../crates/kivio-link-server/README.md#多用户容量与隔离)。设备发现和会话签发有单独的并发名额。同一隧道上经过签名验证的健康检查结果最多复用 5 秒，不跨连接代次。每次返回设备列表仍执行授权检查。

### 本地复测

在桌面仓库根目录依次执行以下命令。测试仅绑定回环地址，使用临时数据库、独立密钥和模拟宿主。千人场景需要测试进程能打开超过 4,096 个文件描述符，并预留客户端临时端口。不要把测试连到生产服务。

```sh
cargo test --locked --manifest-path crates/kivio-link-server/Cargo.toml
cargo test --locked --release --manifest-path crates/kivio-link-server/Cargo.toml --test db_capacity -- --ignored --nocapture
cargo test --locked --release --manifest-path crates/kivio-link-server/Cargo.toml --test tenant_load -- --ignored --nocapture thousand_active_tenants
KIVIO_LINK_SOAK=1 cargo test --locked --release --manifest-path crates/kivio-link-server/Cargo.toml --test tenant_load -- --ignored --nocapture thousand_active_tenants
```

[多账号测试](../../../crates/kivio-link-server/tests/tenant_load.rs)预先建立 1,024 个不同账号，逐个绑定宿主并生成独立签名。宿主建连、客户端建连、认证发现分阶段进行，各阶段最多 64 个请求并发。要求 1,024 条宿主隧道和 1,024 条客户端 WebSocket 同时在线，每个账号只读到本机签名的设备描述。挂起一个宿主的业务应答，其他 1,023 个账号同时发送三轮消息，每次核对实际收到请求的宿主编号和内容，最后解除挂起。另有用例耗尽一个账号的 64 个普通流名额，检查 HTTP 与 WebSocket 的 429、另一账号正常收发、同账号探测合并和释放名额后恢复。

### 2026-12-16 本机对照

同一台 Mac 上交替运行优化前后的 release 测试程序，各完成 6 次，使用 4 个 Tokio 工作线程。下表的时延取每轮 P95 的中位数。消息应答从该轮共同起跑到收到正确结果，合计 18 轮。峰值常驻内存由 `/usr/bin/time -l` 采集，包含测试客户端、模拟宿主和 Link。开发机同时有其他编译任务，时延有波动。

| 测量项目 | 改动前 | 改动后 |
| --- | ---: | ---: |
| 整个测试进程峰值内存中位数 | 559.03 MiB | 323.70 MiB |
| 宿主握手 | 32.41 ms | 21.91 ms |
| 客户端 WebSocket 建连 | 7.96 ms | 4.45 ms |
| 账号设备列表 | 20.11 ms | 19.24 ms |
| 挂起一台时其余账号的消息应答 | 36.68 ms | 20.86 ms |

各阶段全部通过。设备列表变化较小。消息应答 P95 的单轮范围为改动前 21.39–86.32 ms、改动后 16.42–58.68 ms。早期连续启动测试时，压测机曾出现 `AddrNotAvailable`，当时回环地址上有 16,297 条处于 TIME_WAIT 的连接。等待端口回收后完成复测，最终对照在各组之间检查本机余量。

另一次持续测试用时 92.06 秒。保持 1,024 个账号在线，每隔 5 秒发送一轮，其中 16 个账号每轮发送 64 KiB，其他参与账号发送 4 KiB。前 17 轮保留 128 个账号空闲，最后一轮所有账号同时发送。共核对 16,256 份应答，宿主和内容全部匹配，跨过 75 秒判活窗口后空闲连接仍可用。18 轮的 P95 中位数为 31.08 ms，最慢一轮的 P95 为 110.09 ms。关闭客户端和模拟宿主后，管理接口的隧道、普通流、内部流和缓冲计数均归零，未触发容量上限。

[数据库测试](../../../crates/kivio-link-server/tests/db_capacity.rs)同时执行 6,144 次设备发现读取和 1,024 次宿主连接与断开。随后回收 250 条到期记录。三次独立对照中，回收由 250 次更新合为单次原子更新，耗时从 4.79–11.72 ms 降至 0.49–0.74 ms。

### 线上容量需要另行验证

本地测试不含 1,024 个同时登录的 OAuth 请求、真实模型推理、公网 TLS 和反向代理、外部推送或全天持续流量。预发布环境应覆盖每账号多宿主、多客户端、模型目录和文件混合传输、短时集中重连以及慢读。在同一时间轴上观察网关和服务进程的文件描述符、内存、CPU、流量、排队、拒绝计数、断开后回落和正常账号的 P95/P99。实测可承载人数需要结合这些数据和用户行为计算。

## 设计参考

- [T3 Code 连接运行时](https://github.com/pingdotgg/t3code/blob/4480110b5758633c2d736cccca4bec050bc4a3d3/docs/internals/09_connection-runtime.md)将每个环境的重试交给同一负责人，传输与订阅同步独立。Kivio 的目录补读不会重启健康的会话。
- Orca 的[移动端重连调度](https://github.com/stablyai/orca/blob/fe03581b09cecff9dbd922c862a840cea0a080f8/mobile/src/transport/rpc/rpc-client-reconnect-schedule.ts)、[服务端心跳](https://github.com/stablyai/orca/blob/fe03581b09cecff9dbd922c862a840cea0a080f8/src/main/runtime/rpc/transports/websocket/remote-runtime-server-heartbeat.ts)及[稳定连接后重置退避](https://github.com/stablyai/orca/blob/fe03581b09cecff9dbd922c862a840cea0a080f8/src/main/ssh/connection/reconnect/ssh-reconnect-ladder.ts)分别处理网络事件突发、定时器停顿和反复掉线。Kivio 结合原有 25 秒隧道心跳选取恢复窗口。
- [Socket.IO 的连接恢复说明](https://socket.io/docs/v4/connection-state-recovery/)保留恢复失败后的完整同步路径。[AWS 的超时与随机退避实践](https://aws.amazon.com/builders-library/timeouts-retries-and-backoff-with-jitter/)用于区分可重试读取和可能已执行的写入。
