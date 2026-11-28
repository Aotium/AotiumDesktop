# 画饼（TODO）：构建期烘焙与 AOT 启动

> 这是一份目标与缺口清单，不是承诺、排期或“已经可发”的说明。
>
> 写作目的：把“想要什么、边界在哪、还缺什么、哪里不清楚”写清楚，避免把调研结论当成已完成的实现。

---

## 1. 目标

做一个**锁定的 Fabric 整合包发行版**，满足：

1. 构建期把入口补丁、Class Tweaker / Access Widener、`@Environment` 剥离、Mixin 等全部应用到客户端 jar。
2. 运行时**不产生任何字节码改写**，不依赖运行时 Mixin / agent / 自定义 ClassLoader。
3. 游戏、Fabric API、mod 的类都由 **app classloader** 加载，以便进入 Project Leyden AOT cache。
4. 启动形状尽量接近原版：固定 classpath、固定主类、固定 JVM 参数。
5. 桌面负责烘焙；手机只负责消费产物、训练本机 AOT、运行游戏。
6. 只支持 Fabric，只支持明确列出的 Minecraft / Loader / Java 版本组合。

最终体验的目标是：**锁定包启动更快，且行为与“正常 Fabric 启动”逐类等价**。  
“更快”是产品目标；“逐类等价”是正确性底线。

---

## 2. 明确不支持

以下不是“以后再说”，而是当前画饼阶段就排除的边界：

- **手机端本地烘焙：不支持。**
  - 手机不跑 baker，不跑 JDK，不跑 `javac`。
  - 手机只接收 baked 产物，做本机 AOT 训练，然后启动。
- **手机端 per-mod 适配仓库：不做。**
  - 不按 mod 建仓库，不为每个 mod 写一套烘焙代码。
- **运行时安装/更新 mod、切换 Fabric API 版本、改 config：不支持。**
  - 锁定包是前提，不是可选功能。
- **运行时自定义 ClassLoader、运行时 Mixin、Java agent 改写：不支持。**
- **所有 mod 都能烘：不支持。**
  - 运行时造类、jar 内嵌 native、依赖 `findLibrary`、运行时调用 Mixin API 等，必须拒绝或明确记录。
- **跨设备复用 AOT cache：不支持。**
  - 桌面训练出的 cache 不能直接给手机；AOT 训练必须在目标设备完成。
- **云端烘焙：不做。**
  - 只考虑本机桌面或局域网内桌面代烘。
- **依赖 Fabric 官方提供 AOT/烘焙支持：不假设。**
  - 官方没有这个承诺；方案必须在“官方不支持”的前提下成立。

---

## 3. 目标架构

```text
桌面（构建端）
  MineBaker（通用烘焙器）
    输入：client.jar + mods/ + config/ + loader/api 版本
    输出：baked client.jar + bake-manifest.json + 兼容性报告
  兼容矩阵 / 拒绝清单
  局域网服务：配对、任务、进度、产物传输

手机（运行端）
  Tessera Mobile
    请求烘焙 / 接收产物
    校验 manifest
    本机 AOT 训练
    启动游戏
    回传崩溃与兼容性结果（可选）
```

要点：

- **桌面做重活**：全量类转换、插件求值、冲突检测、产物校验。
- **手机做本机的事**：AOT 训练、启动、游玩。
- **连接方式不是 KDE Connect**：不引入 KDE Connect 依赖，也不要求用户安装它。
  - 需要一个轻量的局域网配对与传输层。
  - 手机端由 Tessera Mobile 承担，不另起一个“连接器 App”。

---

## 4. 四条硬不变量

这四条不是优化项，是方案成立的前提：

1. **运行时 classpath 与烘焙时逐字节一致**
   - 路径、顺序、内容都要一致。
   - 禁止 `mods/*` 通配符；classpath 必须持久化为固定列表。
2. **所有游戏 / API / mod 类由 app classloader 加载**
   - 不再有 Knot 的自定义类加载器参与游戏类加载。
3. **运行时零字节码改写**
   - 不调用运行时 Mixin，不加载 Class Tweaker，不跑 transformer。
4. **`bake-manifest` 描述的状态 == 磁盘实际状态**
   - 启动前校验；不一致就拒绝，不静默回退。

破坏任意一条的后果不是“慢一点”，而是：

- AOT cache 静默失效；
- 或运行时行为与烘焙时不一致；
- 或两者同时发生。

另外，AOT cache 校验的是 classpath 条目的 **size + timestamp**，不是内容哈希。  
所以“内容相同但重写导致 mtime 变化”也会让 cache 失效；归一化/写入必须避免无意义重写。

---

## 5. 通用烘焙方法

目标是**通用**，不是 per-mod 适配。

### 5.1 主路线：全量离线转换

```text
client.jar + mods/*.jar
  → 扫描全部类
  → 入口补丁
  → Class Tweaker / AW
  → @Environment 剥离
  → 包访问放宽
  → 全局 target → [mixins] 表
  → 离线 Mixin
  → 资源合并 / JiJ 摊平
  → baked client.jar + manifest
```

为什么是全量：

- 不依赖“这次启动实际加载了哪些类”
- 启动、进世界、后续懒加载的类都在构建期处理
- 不需要知道每个 mod 的语义

### 5.2 兼容矩阵，而不是 per-mod 代码

绝大多数 mod 只需要一条数据：

```json
{
  "id": "sodium",
  "versions": ["..."],
  "sha256": "...",
  "status": "ok | needs-adapter | reject",
  "adapter": null,
  "notes": "..."
}
```

只有极少数确实需要代码级处理的 mod，才写一个 adapter 插件。  
**adapter 是例外，不是架构。**

### 5.3 记录-回放：验证手段，不是产品主线

用真实 Fabric Loader 启动一次，拦截 `defineClass` / `getPostMixinClassByteArray`，把转换后的字节 dump 出来，再打包。

优点：

- 插件求值天然真实
- 不需要自己模拟 `IMixinConfigPlugin`

缺点：

- 只覆盖这次运行加载的类
- 后续懒加载的类没有转换
- 依赖一次完整游玩，确定性较差

定位：用来对照“全量离线转换”的输出是否等价，不作为最终产品。

### 5.4 Fork 策略

- **发布形态不 fork Fabric Loader。**
- 优先使用官方 jar；需要改行为时先考虑 overlay jar。
- fork 只用于实验或 upstream PR，不进入产品分发。
- 需要一条“loader 契约测试”：启动前断言依赖的 public 成员仍然存在；失败时明确报错，而不是运行时 `NoSuchMethodError`。

---

## 6. 桌面与手机的分工

### 桌面

- 运行 MineBaker
- 维护兼容矩阵与拒绝清单
- 生成 `bake-manifest.json`
- 计算并记录产物哈希
- 通过局域网提供任务与产物
- 可选：生成差分补丁，减少传输

### 手机

- 不跑 baker
- 不跑 JDK / javac
- 接收并校验 baked 产物
- 用本机 JRE 镜像做 AOT 训练
- 启动游戏
- 可选：把崩溃日志、兼容性结果回传桌面

### 连接计划（TODO）

不是 KDE Connect，也不是“手机远程控制桌面”。需要的是一条**本地构建-消费链路**：

1. 桌面与手机在同一局域网。
2. 首次配对：二维码 / 确认码，绑定设备证书或 token。
3. 手机选择已安装的包/版本，发起 bake 请求。
4. 桌面校验请求只引用白名单内的包，不接受任意路径。
5. 桌面执行 bake，手机轮询/订阅进度。
6. 手机下载产物，校验 `sha256 + size`。
7. 手机本地训练 AOT，启动游戏。
8. 失败时回传 manifest、日志、崩溃报告，桌面可复现/重烘。

安全底线：

- 未配对设备不能提交 bake。
- 不接受任意输入路径、任意 JVM 参数、任意输出目录。
- 传输要加密或至少签名；产物必须哈希校验。
- bake 进程隔离，限制资源与输出目录。

---

## 7. 还缺什么（TODO）

### P0：决定方案是否成立

- [ ] 离线驱动 Mixin 的通用服务：读取配置、资源、插件、目标类，按 priority 应用。
- [ ] 插件求值：在“只有 jar、没有完整安装目录”的条件下，尽量复刻 `IMixinConfigPlugin` 的判定。
- [ ] 全局 `target → [mixins]` 表：跨 jar 合并，不能一个 jar 烘完再下一个。
- [ ] 确定性：`sessionId`、`@Unique` 生成名、加载顺序、`CallbackInfo` shim、MixinExtras 最小集。
- [ ] `@Overwrite` 冲突检测：Mixin 只 warn，需要自己算“谁覆盖谁”。
- [ ] 拒绝清单：运行时 Mixin API、`getMixins()`、native/`findLibrary`、`@Dynamic`、缺失目标等。
- [ ] `bake-manifest.json`：输入/输出哈希、classpath、丢弃项、拒绝项、插件副作用记录。

### P1：运行时与启动器

- [ ] plain-loader：不碰字节码，只负责拉起 FabricLoader 生命周期。
- [ ] 固定 classpath：生成并持久化 `classpath.txt`，训练与启动共用。
- [ ] 启动前一致性校验：manifest、jar 哈希、size、mtime。
- [ ] AOT 训练/组装：训练与运行必须用同一个 JVM build。
- [ ] 缓存失效处理：classpath 变化、JVM 变化、jar 重写时明确拒绝或重训。
- [ ] 修复/回滚：baked 包损坏时能回到上一个可用产物。

### P1：桌面构建端

- [ ] 通用 baker 的 CLI / 库接口。
- [ ] 兼容矩阵的 schema 与校验。
- [ ] 资源合并、JiJ 摊平、重复类处理。
- [ ] 产物签名/哈希/差分。
- [ ] 局域网配对、任务协议、进度、文件传输。
- [ ] 任务隔离与安全边界。

### P2：手机端

- [ ] JRE 镜像（不是完整 JDK）：包含游戏与 AOT 训练所需模块。
- [ ] 本机 AOT 训练入口与进度显示。
- [ ] 产物导入、校验、存储管理。
- [ ] 低内存/低存储设备的降级策略。
- [ ] 崩溃日志与兼容性回传。

### P2：验证与分发

- [ ] 真实整合包矩阵：主菜单、进世界、长时间运行。
- [ ] `-Xverify:all` 全量校验。
- [ ] 与正常 Fabric 启动的日志/行为对照。
- [ ] 字节可复现性验证。
- [ ] 许可证与再分发边界。

---

## 8. 不明确什么

### 技术保真

- 插件求值链能否在“只有 jar、无安装目录”下跑通？
  - 这是最大的未知。
  - 假 `FabricLoader` 是否足够，还是必须用真实 Knot，目前没有结论。
- 跨 jar 的目标合并顺序是否会静默漏烘？
- 93 处 `@Overwrite` 是否真的没有双重覆盖？
- 插件构造函数的副作用（线程、系统属性、平台 hack）不回放时，行为差异有多大？
- mod 上 classpath 后，`ClassLoader.getResource` 与 Fabric `ModResourcePack` 的可见性是否冲突？
- 36 个 Fabric API 模块 + 各 mod 的 AW 合并冲突语义是什么？
- 保留 `@MixinMerged` 但运行时注解类型缺失，是否会影响反射工具？
- 26.x 下 `getMappingResolver().mapMethodName("official", …)` 是否严格 identity？

### 性能与收益

- 烘焙后相对“不烘焙的 AOT”还能多快？
  - 外部有整合包 AOT 的实测，但不等价于“烘焙 + AOT”。
  - 如果增益不足，整个项目的投入产出比不成立。
- 桌面端与手机端的收益是否一致？
- 手机端 AOT 训练的时间、内存、发热是否可接受？
- 低端手机是否只能放弃 AOT，退化为“仅烘焙”？

### 兼容性

- “3–5% 硬坏、5–10% 静默开关失效”只是小样本估计，不是统计结论。
- 真实目标包的拒绝率是多少？
- 运行时造类的 mod（Sodium 顶点序列化器、C2ME DFC）不进入 cache 后，实际影响多大？
- 是否有必须支持、但当前方法无法处理的 mod？

### 产品与分发

- 锁定包的更新策略：整包替换、差分、还是重烘？
- config 变更算不算新 bake key？
- 手机端存储/流量如何管理？
- 局域网配对的安全模型与 UX 是否足够简单？
- 失败时用户看到什么：拒绝、回退、还是“这个包不支持”？

### 上游与法律

- Fabric 官方没有 AOT/烘焙支持；上游 `#244`、`#311`、`#1146`、`#1189` 只作为参考，不构成承诺。
- 如果 Fabric 未来改变 public 成员或加载器结构，overlay / fork 的切换阈值是什么？
- Celeritas / MCFAO 等参考实现的许可证是否允许复用？
- Minecraft 客户端、baked jar、AOT cache 的再分发边界是什么？

---

## 9. 原计划中需要修正的表述

| 原表述 | 问题 | 本文口径 |
|---|---|---|
| “技术上没有未解问题” | 只有外部先例，未在目标版本、真实包上验证 | 关键机制有先例，但仍有未验证项 |
| “约 2.5–3.5 人月” | 依赖复用程度、包规模、兼容性，不是承诺 | 只做阶段验证，不给总工期承诺 |
| “兼容性损失 3–5%” | 样本很小，不是统计结论 | 需要真实包统计后再判断 |
| “不需要 fork” | 依赖 public 成员长期稳定 | 优先不 fork；overlay 兜底；fork 仅实验 |
| “Celeritas 1.2k 行可复用” | 1.8.9 与 26.x/Fabric 差异很大 | 作为模式参考，不是直接移植 |
| “AOT 是护城河” | 更像应用场景，不是技术壁垒 | 价值在“启动器即构建系统”，不在单个 JVM 参数 |
| “手机也能本地处理” | 手机跑 baker/JDK 不现实 | 手机只消费产物 + 本机 AOT 训练；手机端烘焙明确不支持 |

---

## 10. 建议的验证顺序

不排总工期，只排“先证明什么”：

1. **单包 spike**
   - 一个真实小包，跑通通用全量转换。
   - 目标：主菜单 + 进世界 + `-Xverify:all`。
   - 记录：转换类数、跳过数、拒绝数、插件副作用。
2. **确定性验证**
   - 同一输入构建两次，比较产物哈希。
   - 目标：字节一致；不一致则定位到 sessionId / Unique / 顺序 / 资源。
3. **A/B 收益验证**
   - 不烘焙 AOT vs 烘焙 AOT。
   - 如果烘焙的增量收益不足，停止扩大投入。
4. **桌面-手机链路验证**
   - 配对、传输、校验、手机本地 AOT 训练。
   - 目标：手机不跑 baker/JDK，也能完成启动。
5. **兼容矩阵验证**
   - 扩大到目标包的全部 mod。
   - 目标：拒绝项可解释，而不是运行时随机崩。

---

## 11. 参考与边界

外部参考只作为证据/对照，不代表本项目已经采用或验证：

- Fabric Loader `#244`：post-Mixin RFC，提到 cacheability / pre-application / 静态应用。
- Mixin `#311`：AOT Mixing，维护者当时不看好；指出的 AT / MixinPlugin 难点仍有效。
- Fabric Loader `#1146`：自定义 classloader；`URLClassLoader` 会自动加 manifest `Class-Path`。
- Fabric Loader `#1189`：pre-resolution hook；官方更倾向加载期钩子，而不是构建期烘焙。
- Celeritas：1.8.9 的构建期静态补丁先例。
- MCFAO / NativeCraftLauncher：26.x 构建期 Fabric 转换的参考，但目标是 GraalVM 闭世界，不等于 JVM AOT 方案。
- Kelvin：整合包 AOT 的产品先例，证明“不烘焙也能有收益”，但不能替代烘焙收益的验证。
- PaperMC/tack：AOT 缓存校验模型参考，服务端场景，不是客户端底座。

这些参考的共同结论：

> 方向有人试过，但没有一个现成的、官方支持的、可直接复用的“Fabric 烘焙 + AOT”底座。
>
> 所以这份画饼的重点不是“复制谁”，而是把缺口和未知逐项验证。

---

## 12. 一句话

**桌面代烘、手机消费、本机 AOT；通用转换，不做 per-mod 适配；手机端烘焙明确不支持。**  
先把单包、确定性、收益、手机链路四件事验证掉，再谈“能发”。
