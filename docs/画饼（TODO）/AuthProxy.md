# 画饼（TODO）：身份代理（Auth Proxy）

> 这是一份**移植评估**，不是承诺、排期或“已经可发”的说明。
> 配套阅读：`FabricBaker.md`（构建期烘焙与 AOT 启动）。
>
> **2026-12-19 评估**：读的对象是 `modrinth/code` 的 HEAD
> `676baf893829b4719050a01267e3fd037c56a587`（2026-12-18），并对照
> `minecraft.wiki/w/Java_Edition_protocol/Encryption` 把整条链路走完。
> 本文所有行号以该 HEAD 的工作树为准；“提交”列是该文件最后一次改动的提交，
> 便于 `git show <hash> -- <path>` 复核，不必 checkout。
>
> **结论**：骨架值得借鉴，比“token 直接进 argv”的主流启动器强一整档；
> 但它对外的说辞“恶意模组无法使用你的账号”**不成立**。
> 它防的是“凭据被拿走”，不防“会话期间被借用”。
> 后者在能力模型上无解，不是实现缺陷——移植时承诺必须照这个写。

---

## 1. 它到底是什么

一句话：**把“密钥”降级成“能力”。**

启动器不把真 accessToken 交给游戏，而是发一个每次启动随机生成的假 token；
再用一个 Java agent 把 authlib 的鉴权端点从 Mojang 改写到启动器自己开的
localhost HTTP 服务；该服务在上行请求里把假 token 换成真 token 再转发。
游戏进程从头到尾只有假 token，真 token 只存在于启动器进程的内存里。

对比三条路线：

| 路线 | 游戏进程内的 token | 说明 |
|---|---|---|
| 主流启动器 | **真 token**（argv + `Session` 对象） | 任何 mod 一行反射即可读取，可写盘、可外传、可离线复用 |
| 本方案（Modrinth） | 假 token | 真 token 只在启动器内存；但**可被借用**（见第 5 节） |
| 协议层 MITM login broker | 假 token | 能把 join 绑到具体连接，但挡不住 relay，见第 5 节 |

---

## 2. 参考来源

### 2.1 代码

仓库 `git@github.com:modrinth/code.git`，评估基线：

| 文件 | 最后改动提交 | 日期 | 角色 |
|---|---|---|---|
| `packages/app-lib/src/launcher/sandbox.rs` | `24db6b624` | 2026-12-02 | 启动器侧：真 token 的唯一持有者 |
| `packages/app-lib/src/launcher/mod.rs` | `ecab7c2be` | 2026-12-09 | 启动流程接线 |
| `packages/app-lib/src/launcher/args.rs` | `d84374855` | 2026-12-09 | 假 token 注入 game args |
| `packages/app-lib/src/state/settings.rs` | `495f83f5f` | 2026-12-18 | `SandboxMode`（默认 `Never`） |
| `packages/app-lib/src/util/redactions.rs` | `495f83f5f` | 2026-12-18 | 日志/崩溃报告脱敏 |
| `packages/modrinth-sandbox/src/api/service.rs` | `def33b294` | 2026-12-16 | 本地代理：换 token + 转发 |
| `packages/modrinth-sandbox/src/minecraft.rs` | `6ced924f6` | 2026-12-19 | agent jar 落盘与 `-javaagent` |
| `packages/modrinth-sandbox/agent/…/SandboxAgent.java` | `24db6b624` | 2026-12-02 | Java agent 入口 |
| `packages/modrinth-sandbox/agent/…/AuthTransformation.java` | `24db6b624` | 2026-12-02 | 老 authlib 的 URL 改写 |
| `packages/modrinth-sandbox/agent/…/RealmsTransformation.java` | `24db6b624` | 2026-12-02 | Realms URL 改写（含混淆映射） |

### 2.2 协议

- `https://minecraft.wiki/w/Java_Edition_protocol/Encryption`：
  `serverHash = sha1(serverId + sharedSecret + serverPublicKey)`；
  客户端 `POST sessionserver.mojang.com/session/minecraft/join`
  （body 放 `accessToken`，不在 header）；服务器
  `GET …/hasJoined?username=&serverId=&ip=`。
- 两个关键事实（决定了第 5 节的结论）：
  - `ip` 参数**可选**，原版仅在 `prevent-proxy-connections=true` 时发送，默认 `false`；
  - 对同一玩家，只有**最近一次** join 会让 `hasJoined` 返回 200。

### 2.3 这次评估的边界

只读代码 + 协议文档，没有实机跑过；Linux 的进程隔离结论按 bwrap 参数与
seccomp 白名单核对，Windows（AppContainer）/ macOS（seatbelt）的跨进程可读性未逐条验证。

---

## 3. 工作流程

```
(1) 启动器决定沙箱：sandbox::should_sandbox
      │
(2) prepare_session(uuid, 真token, sandboxed)
      ├─ 真 token → LOGIN_HANDLER.sessions: HashMap<Uuid, Arc<str>>
      └─ SERVICE.start(uuid) → 假 token "SandboxAccessToken_" + 32 随机字母数字
                                 secret: 32 随机字母数字
                                 dummy_access_tokens: HashMap<假token, uuid>
      └─ 返回 Session { access_token: 假token, child }
      │
(3) game args 里 ${auth_access_token} / ${auth_session} / ${accessToken} = 假 token
    -Dminecraft.api.session.host = http://127.0.0.1:28881/sandboxauth/session
    -Dminecraft.api.services.host = …/sandboxauth/services
    -Dminecraft.api.discovery.host = …/sandboxauth/discovery   （26.3+ / authlib 10+）
    -javaagent:…/ModrinthSandboxAgent-<sha1>.jar
      │
(4) 游戏（authlib）→ 127.0.0.1:28881 → 代理查 假token→uuid → 问启动器要真 token
      → 真 token 放进上行请求头/体 → 转发到真实 Mojang → 响应原样回给游戏
```

四件事各自的位置：

| 环节 | 机制 | 关键位置 |
|---|---|---|
| 假 token 生成 | 前缀 + 32 位随机字母数字 | `service.rs:218-234` |
| 每次启动的 secret | 32 位随机字母数字，用来保护 `/sandboxapi/*` | `service.rs:231-236` |
| 端点重定向（现代 authlib） | `-Dminecraft.api.*.host` 系统属性 | `service.rs:102-137` |
| 端点重定向（老 authlib） | ASM 改写 `HttpAuthenticationService#constantURL` | `AuthTransformation.java:12-31` |
| token 替换（header） | `Authorization: Bearer <假>` → `<真>` | `service.rs:862-967` |
| token 替换（body） | join 请求的 `accessToken` 字段 | `service.rs:542-591` |
| Realms cookie | `sid=token:<假>:<uuid>` → `<真>` | `service.rs:862-967` |
| 生命周期 | `SandboxApiChild` 引用计数，落 0 关监听 | `service.rs:153-163`、`280-329` |

---

## 4. 实现位置（精确到行）

### 4.1 启动器侧（`packages/app-lib`）

| 位置 | 说明 |
|---|---|
| `src/launcher/sandbox.rs:26` | `SANDBOX_API_PORT = 28881`（固定端口，见第 6 节第 4 条） |
| `src/launcher/sandbox.rs:28-32` | `LOGIN_HANDLER` 与 `SERVICE` 两个全局单例 |
| `src/launcher/sandbox.rs:35-45` | `SimpleLoginHandler`；`login()` 只把 token 塞进 oneshot |
| `src/launcher/sandbox.rs:52-74` | `prepare_session`：**真 token 入表的唯一位置**（64-67），返回值换成假 token（71） |
| `src/launcher/sandbox.rs:80-105` | `should_sandbox`：`Never` / `Always` / `Unrecognized` |
| `src/launcher/sandbox.rs:241` | `command.sandbox_api_child = session.child` |
| `src/launcher/sandbox.rs:259-266` | 路径规则；`:260` 把 `settings_dir`（app 数据库，token 在里面）HardBlock |
| `src/launcher/mod.rs:1320` | 决定是否沙箱 |
| `src/launcher/mod.rs:1339-1343` | `prepare_session(profile.id, credentials.access_token)` |
| `src/launcher/mod.rs:1345-1362` | 用假 token 生成 game args |
| `src/launcher/mod.rs:1363-1385` | 组装 `MinecraftCommand` |
| `src/launcher/args.rs:321-323` | `${accessToken}` / `${auth_access_token}` / `${auth_session}` 三处占位符 |
| `src/state/settings.rs:529-534` | `SandboxMode::Never` 是默认值（即：**默认不生效**） |
| `src/util/redactions.rs:35`、`228-229` | 把 token 替换成 `{MINECRAFT_ACCESS_TOKEN}` |

### 4.2 代理侧（`packages/modrinth-sandbox`）

| 位置 | 说明 |
|---|---|
| `src/api/service.rs:37` | `MAX_CONNECTIONS = 64` |
| `src/api/service.rs:61-64` | `trait SandboxApiLauncher { fn login(uuid, oneshot) }` —— **唯一需要移植的抽象** |
| `src/api/service.rs:88-96` | `get_dummy_access_token` / `get_secret` / `get_port` |
| `src/api/service.rs:102-137` | `get_jvm_arguments`：secret、port、各 `-Dminecraft.api.*.host`、`-Drealms.environment=local` |
| `src/api/service.rs:153-163` | `Drop`：注销 secret 与假 token，引用计数 −1 |
| `src/api/service.rs:218-259` | `start()`：生成假 token/secret，注册映射，拉起监听 |
| `src/api/service.rs:280-329` | 只 bind `127.0.0.1`，信号量限并发，空转时关监听 |
| `src/api/service.rs:424-...` | `handle_request` 主分派 |
| `src/api/service.rs:470-...` | `/sandboxrealms/*` → `pc.realms.minecraft.net` |
| `src/api/service.rs:542-591` | join 特例：查映射、校验 `selected_profile`、换 body 里的 token |
| `src/api/service.rs:596-686` | `/sandboxauth/discovery`：拉 discovery、把各端点改写到本机 |
| `src/api/service.rs:643` | `custom_session_join`：discovery 给的 join URL 被当作上游 |
| `src/api/service.rs:658`、`726` | `discovered-service` 路径与分发，上游 URL 来自 discovery |
| `src/api/service.rs:752-860` | `proxy_with_replacement`：发请求、手工拼响应（响应不含请求头） |
| `src/api/service.rs:862-967` | `create_headers_with_replacement`：Bearer/Cookie 替换，其余头原样拷贝 |
| `src/api/service.rs:969-996` | `check_authorization_secret`：只保护 `/sandboxapi/*` |
| `src/minecraft.rs:141` | `-javaagent` 常量 |
| `src/minecraft.rs:372-378` | 通用 java_agent（Theseus 的 quick-play 插桩，与本方案无关） |
| `src/minecraft.rs:394-421` | 沙箱 agent jar 落盘 + `-javaagent` + `get_jvm_arguments()` |
| `src/minecraft.rs:565-...` | `create_launcher_jar`：sha1 命名、校验、按访问时间回收 |

### 4.3 Java agent 侧（`packages/modrinth-sandbox/agent`）

| 位置 | 说明 |
|---|---|
| `…/SandboxAgent.java:14-56` | `premain`：按 `-Dmodrinth.sandboxagent.transform.*` 开关注册 transformer |
| `…/SandboxAgent.java:41-46` | `transform.auth` 打开时注册 Realms + Auth 两个 transformer |
| `…/transformation/AuthTransformation.java:12-21` | 挂在 `com/mojang/authlib/HttpAuthenticationService#constantURL` |
| `…/transformation/AuthTransformation.java:25-31` | 四个前缀按系统属性改写（仅 authlib 1.x 需要） |
| `…/transformation/RealmsTransformation.java:13-51` | 挂 `RealmsClient#url` 的 5 种命名（Mojang/intermediary/SRG/MCP） |
| `…/transformation/RealmsTransformation.java:54-60` | 改写成 `/sandboxrealms/…` |
| `…/transformation/Transformation.java:17-...` | `registerObfuscated`：按版本读 `method_*.csv` 混淆映射 |
| `…/transformer/TransformerMap.java:24-...` | ASM `COMPUTE_FRAMES`，按类名/方法名/描述符三元组匹配 |

---

## 5. 它不成立的那部分

这套机制**不能让恶意模组无法冒充你**。攻击链（全程不读真 token）：

1. 模组读自己的假 token（本来就在 argv 里）。
2. 攻击者客户端连目标服务器，走到 Encryption Request，拿到 `serverId` 与服务器公钥，
   自己生成共享密钥，算出 `serverHash`。
3. hash 经 C2 交给模组。
4. 模组 `POST 127.0.0.1:28881/sandboxauth/session/session/minecraft/join`
   （`service.rs:542`：只校验假 token→uuid 与 `selected_profile == uuid`，
   **`serverId` 完全不校验**）。
5. 代理换成真 token 转发到 Mojang，`(uuid, hash)` 被记录。
6. 服务器 `hasJoined` 返回你的 profile → 攻击者以你的身份进入。

`prevent-proxy-connections` 默认 `false`，`ip` 参数根本不发；即便某个服开了，
校验的也只是“连接者 IP”，而攻击者就在自己的 IP 上。要绕过也可以让模组开 TCP
隧道，把攻击者客户端的字节从你的出口送出去。

**为什么协议层 MITM 也不是解**：MITM 能验证“join 的 hash 对应着我正在中转的这条连接”，
但验证不了这条连接另一端是谁。模组把攻击者客户端的字节透传进这条连接即可——
启动器看到的字节和玩家本人点“加入服务器”完全一样。除非同时把出口网络限定为
“只允许连到当前被 broker 的目标地址”，那会废掉大量需要自由网络的 mod（Modrinth
自己也明确不限制网络）。所以 MITM 买到的是**归因与绑定**，不是阻止。

顺带一个可用的负面性质：Mojang 只对最近一次 join 回 200，所以攻击者的 join 会覆盖
你正常进服那一次——这是可被检测的信号，但不能当保证（模组可以事后重放你的 hash）。

---

## 6. 移植时必须改的

1. **通配转发 → host + method + path 白名单，默认拒绝。**
   现状是 `/sandboxrealms/*`（`service.rs:470`）和 `/sandboxauth/services/*`
   任意 path/method 全转发，等于把完整账户 API 交出去：改名、换皮肤、
   读 entitlements、以及 Realms 的增删/重置/踢人全在射程内。
   这些**不是游戏运行必需**的。
2. **`/sandboxauth/*` 也要认证。** 现在只保护 `/sandboxapi/*`
   （`service.rs:969`），`/sandboxauth/*` 只认假 token；而假 token 在游戏命令行里，
   Linux 下任何同 UID 的宿主进程都能从 `/proc/<pid>/cmdline` 读到。
3. **校验 peer 凭据。** `SO_PEERCRED` / `LOCAL_PEERPID` / `GetExtendedTcpTable`，
   要求连接方 PID 在本次启动的进程树内。
4. **别用固定端口 28881**，随机端口或 unix socket，消掉抢占与“本机任何进程都能连”。
5. **discovery 的 URI 必须过 host 白名单。** `service.rs:643`/`658`/`726` 把
   discovery 返回的 URL 直接当作带真 token 的转发目标，只依赖那次 HTTPS 不被劫持。

另外几处照抄即可的细节：响应永不回显 Authorization；上游 host 写死；
`HeaderValue` 校验（CRLF 注入）；hop-by-hop 头剥离；1 MiB 请求上限；
5 s 读 / 15 s 连接 / 30 s 读取超时。

---

## 7. 可以砍掉的

维护成本最高、收益最低的两块：

| 砍掉 | 理由 |
|---|---|
| `AuthTransformation`（ASM 改老 authlib） | 只对 authlib 1.x（约 1.16 以下）需要；1.16+ 靠 `-Dminecraft.api.*.host` 即可 |
| Realms 全套 | `RealmsTransformation` + `method_*.csv` 混淆映射 + `sid` cookie + `custom_session_join`；混淆映射是**唯一需要跟着每个新版本维护**的东西，而 Realms 是破坏面最大的部分 |

砍完之后 agent 只剩“URL 重定向 + 可选的文件对话框”，维护面小一个数量级；
方案的核心价值（假 token + 本地代理 + 白名单 + 审计）与它们无关。

---

## 8. Aotium 现状与落点

### 8.1 现状（这决定了移植的边际价值）

| 暴露面 | Aotium 现状 | 依据 |
|---|---|---|
| 账户文件里的 token 原文 | **已不可见**（launcher 数据根、home、credentials 都不挂载） | `crates/aotium-core/src/sandbox.rs:1-15` |
| 进程 cmdline / `ps` | **已不可见**（argv 走 helper 的 stdin） | `sandbox.rs:1711-1716`、`2446`（有断言） |
| 游戏进程内存 | **可见** —— `${auth_access_token}` 就是真 token | `crates/aotium-core/src/launch/build.rs:299-300` |
| 日志/崩溃报告 | 未处理（需要脱敏） | 参照 `redactions.rs` |
| 非 Linux 平台 | **无沙箱**（`pub mod sandbox` 本身只在 Linux 编译） | `crates/aotium-core/src/lib.rs:44-45` |

结论：Aotium 已经把 token 挡在**文件系统之外**和 **cmdline 之外**，剩下的唯一暴露面
就是**游戏进程内存里的那个字符串**。这恰好是 auth proxy 唯一能再收掉的一层——
所以在 Aotium 这里它是**有边际价值的**，而不是仪式。

但反过来说，正因为前两层已经收掉了，broker 带来的保密性增量比 Modrinth 那边小；
它的主要增量会是**可观察性**（谁能鉴权、鉴权了几次）和“token 不进 mod 的反射射程”。

### 8.2 一条硬前提

**只在沙箱真正生效时启用。** 在非 Linux（`#[cfg(target_os = "linux")] pub mod sandbox`，见
`crates/aotium-core/src/lib.rs:44-45`）上根本没有沙箱，游戏里任意代码都能直接读
`data/credentials/accounts/*.json`，此时 broker 纯属负收益。启用条件应与
`sandbox::enabled` 一致（`crates/aotium-core/src/launch.rs:508`、`592`），并且 UI 文案必须区分开，不能统一宣称“模组拿不到 token”。

### 8.3 落点

| 要做的事 | 落在哪 |
|---|---|
| 真假凭据分离（账号凭据 vs 游戏可见凭据） | `crates/aotium-core/src/launch.rs:82-90` 的 `Credentials` |
| 假 token 注入（沙箱时） | `crates/aotium-core/src/launch/build.rs:299-300` 三处占位符 |
| broker 服务 + 白名单转发 | 新模块，建议 `crates/aotium-core/src/launch/auth_broker.rs` |
| agent jar 落盘与校验 | `crates/aotium-core/src/launch/agents.rs`（已有 `LEGACY_AGENT` + `ensure_asset` 先例） |
| 审计事件（join 记录、通知） | 现有事件通道 + UI（待确认） |
| 日志脱敏 | 新增，参考 `redactions.rs:35`、`228-229`，并加断言（`accounts.rs:370` 已有“UI 文本不含 access_token”的测试先例） |

---

## 9. 顺序与不变量

**顺序**：沙箱 → broker。反了就是纯仪式。

不变量（破坏任一条，承诺即失真）：

1. 真 token **只在启动器进程内存**出现：不落盘、不进 argv、不进日志、不进崩溃报告。
2. 游戏侧拿到的 token 与真 token 无任何可推导关系（随机 32 位 + 固定前缀）。
3. 代理的转发目标只能来自**代码里的白名单**，不能来自请求参数或 discovery。
4. 响应不得回显任何请求头。
5. 假 token 与 secret 的生命周期 = 子进程生命周期；`Drop` 必须注销。
6. 关闭沙箱时不启用 broker，且 UI 不得声称同一套保证。

---

## 10. TODO

### P0（最小可用）

- [ ] host + method + path 白名单转发，默认拒绝。
- [ ] 假 token 注入 + 三处占位符替换（`build.rs:299-300`）。
- [ ] 真 token 解析走 `trait Launcher::login(uuid) -> Option<token>`（照 `service.rs:61` 的形状），
      不把 token 预先塞进游戏可见结构。
- [ ] 日志/崩溃报告脱敏 + 断言测试。
- [ ] 仅在沙箱生效时启用。

### P1（收紧与可观察）

- [ ] peer 凭据校验；随机端口或 unix socket。
- [ ] join 审计事件 + 通知 + 一键 kill 实例。
- [ ] join 次数限额；可选“只在启动器 UI 发起 quick-play 后开窗口”。
- [ ] discovery/advertised URI 的 host 白名单（若将来支持 26.3+）。

### P2（可选）

- [ ] Realms：只放只读 + join，破坏性方法一律拒绝；不做就整块跳过。
- [ ] 1.16 以下的 authlib ASM 改写（与 `FabricBaker.md` 的版本范围绑定）。
- [ ] 非 Linux 沙箱落地后再谈 broker。

### 明确不做

- [ ] 协议层 MITM login broker。成本极高（全版本握手、代理转发、全程重加密），
      且仍挡不住 relay，只买到归因。接口留好（`login()` 这个 seam）即可。

---

## 11. 一句话

**假 token + 本地代理把“可窃取的长效凭据”换成了“绑进程生命周期的能力”，
这一层值得抄；但“token 不可窃取”不等于“身份不可借用”，
所以移植时要抄骨架、抄协议细节、抄那些踩过的坑，别抄它的结论。**
