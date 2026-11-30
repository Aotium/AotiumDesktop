# 画饼（TODO）：构建期烘焙与 AOT 启动

> 这是一份目标与缺口清单，不是承诺、排期或“已经可发”的说明。
>
> **2026-11-29 翻新**：把“已经调通”“已经否决”“还没探索”三件事分开写。
> - 【已验证】有可复现的数字，见第 3 节与 3.0 的基线表；
> - 【不可行】是试过并拿到反证，不是猜测；
> - 【未探索】不是“不行”，只是还没做，不许拿去当结论。
>
> **2026-11-30 落实**：`-XX:+UnlockDiagnosticVMOptions -XX:+AOTStreamableObjects`
> 已从 demo 脚本固化进产品代码，见 3.3、3.7、5.1。以前它只活在 `demo/launch/run-launch.sh`
> 的注释里，产品端训练含 Sodium 的包会在装配阶段必挂。
>
> **2026-11-30 实测（Fabulously Optimized 26.3 / Fabric 0.20.1）**：
> 原包可烘焙但运行时被 ModernFix、OptiGUI/Zoomify（Kotlin 服务资源）、
> ImmediatelyFast、Dynamic FPS 依次挡住。补上嵌套 jar 资源复制后，
> OptiGUI / Zoomify / Dynamic FPS 已能保留在包里，只剩 ModernFix 和
> ImmediatelyFast 仍需移除；该配置 baked 启动 24.0 s。之前的 5-mod
> 配置训练 260 MB AOT cache 后为 14.78 / 14.80 s，新配置尚未重测 AOT。
> 详见 5.2。

---

## 1. 目标

做一个**锁定的 Fabric 整合包发行版**，满足：

1. 构建期把 Access Widener、Class Tweaker、`@Environment` 剥离、Mixin 等全部应用到客户端与 mod 的字节码。
2. 运行时**不产生任何字节码改写**，不依赖运行时 Mixin / agent / 自定义 ClassLoader。
3. 游戏、Fabric API、mod 的类都由 **app classloader** 加载，以便进入 Project Leyden AOT cache。
4. 启动形状尽量接近原版：固定 classpath、固定主类、固定 JVM 参数。
5. 桌面负责烘焙；手机只负责消费产物、训练本机 AOT、运行游戏。
6. 只支持 Fabric；版本范围 **1.14–26.x**（按命名空间分两档，见 3.6）。
7. **烘焙只在本机桌面执行**：没有 CI、没有云端、没有远程构建服务。
   一次烘焙就是启动器里的一次本地任务，一致性检查也是本地的一条命令。

“更快”是产品目标；“逐类等价”是正确性底线。

---

## 2. 明确的边界

- **手机端本地烘焙：不做。** 手机不跑 baker、不跑 JDK、不跑 `javac`。
- **手机端 per-mod 适配仓库：不做。** 不按 mod 建仓库、不为每个 mod 写一套烘焙代码。
- **运行时安装/更新 mod、切换 Fabric API 版本、改 config：不支持。** 锁定包是前提。
- **运行时自定义 ClassLoader、运行时 Mixin、Java agent 改写：不支持。**
- **所有 mod 都能烘：不支持。** 运行时造类、jar 内嵌 native、依赖 `findLibrary`、
  运行时调用 Mixin API 等，必须拒绝或明确记录。
- **跨设备复用 AOT cache：不支持。** cache 绑定 JVM build 与 classpath，必须在目标设备训练。
- **云端烘焙 / CI 烘焙：不做。**
- **跨机器可复现：不承诺。** 目标是“同机、同 toolchain、同输入，两次烘焙产物相同”。

---

## 3. 已经调通的部分【已验证】

### 3.0 基线数字

测法：进程启动 → 日志出现 `Sound engine started`（主菜单）。26.3 / JDK 28（自编译，含 leyden PR #135，
用于对照 URLClassLoader 路线；app 路径与官方 28 行为一致）。

| 配置 | 类数 | 到主菜单 | cache |
|---|---|---|---|
| 26.3 原版，无 cache | 11,383 | 9.10 / 10.31 s | — |
| 26.3 原版，缓存菜单实际加载的类 | — | **4.23 / 4.34 / 4.33 s** | 169 MB |
| 26.3 原版，训练期 preload 整个 classpath | 48,458 | 4.59 / 4.59 s | 458 MB |
| Sodium+Lithium+ModMenu+API（54 mods），无 cache | 48,821 | 15.57 / 15.77 s | — |
| 同上，有 cache | — | **8.29 / 8.57 / 9.20 s** | 220 MB |

另外两个 measure（类加载段，单独隔离测）：

| 配置 | 加载 | 解析 |
|---|---|---|
| 48,019 类，app classpath，无 cache | 8.19 s | 3.34 s |
| 同上 + cache（436 MB） | 0.35 s | 0.89 s |

**cache 大小与启动速度不成正比**：169 MB（只缓存实际用到的类）比 458 MB（全量 preload）快约 0.3 s，
因为启动时要 bulk-load 那多出来的 3 万个类。Aotium 自己的原版 26.3 缓存是 475 MB / 43,028 类，
正是 `aot-preloader` 在训练期遍历 `java.class.path` 的结果——两者量级一致。

### 3.1 烘焙器（agent 捕获 defineClass）

```
client.jar + mods/*.jar + 全部依赖库
  → (1.14–1.21.x) official → intermediary 重映射     // 26.x 跳过
  → Knot(CLIENT).init(args)                          // 真实 Loader：解析、AW、Tweaker、Mixin、插件求值
  → -javaagent 挂 ClassFileTransformer，在 defineClass 处捕获字节
  → 枚举整个运行时 classpath + Loader 解析结果的 zipfs 根，逐个 Class.forName(name,false,loader)
    （随后 getDeclaredMethods/Fields 强制链接，让 Mixin 生成 Args$N 合成类）
  → 扫尾：产物里“被引用但缺失”的类再 forName 一遍（Mixin 的 $Anonymous$ 等），直到收敛
  → 写出 baked 产物 + bake-manifest
```

实测：48,821 类 → 加载 47,145 / 跳过 mixin 1,601 / 失败 75（全部是可选依赖的 `NoClassDefFoundError`），
**14.7 s**，落盘 45,173 个类。

2026-11-30 补记：只 `forName(..., false)` 不够。FO 的 `DirectoryLister` 被 Mixin
改写成调用 `org/spongepowered/asm/synthetic/args/Args$4`，这个类在链接方法描述符时才由
Mixin 生成；不强制解析，agent 拿不到它，启动直接
`NoClassDefFoundError: org/spongepowered/asm/synthetic/args/Args$4`。
`demo/bake/Bake.java` 现在会在加载后解析字段/方法，`BakeAgent` 也允许捕获
`org/spongepowered/asm/synthetic/args/`。

为什么必须是 agent（见 4.1）：`getClassByteArray` 那条路不保真。agent 路径下
`MappedRegistry` 从 26,999 B 变成 **46,870 B 且含 `ListenableRegistry`**（vanilla 实际是 46,895 B），
`ClientboundCustomPayloadPacketAccessor` 自动带上 Mixin 生成的 `$md$` 转发——**不需要任何手写适配器**。

### 3.2 运行时的 FabricLauncher

12 个方法（大半一行），`getTargetClassLoader()` 返回 app classloader，`getClassByteArray(...,false)`
从 baked 产物读字节（不变换），其余是桩。启动序列照 `Knot.init` 抄，只删掉 Mixin 那两步：

```
setLauncher → provider.locateGame → setGameProvider → initialize
→ FabricLoaderImpl.load() → freeze() → unlockClassPath() → preLaunch entrypoints
→ provider.launch(app classloader)
```

实测：

- mod 解析正常（54 mods，含 Fabric API 的 44 个子模块）；
- `net.minecraft.client.Minecraft` / `Blaze3D` / `Item` / `Items` 全部由 `AppClassLoader` 定义；
- 运行时 Mixin 完全没有初始化（`FabricMixinBootstrap` 不调）；
- **Sodium + Lithium + Mod Menu + Fabric API 能进主菜单**，窗口 SDL/x11，OpenAL 正常。

### 3.3 AOT

- `-XX:AOTCacheOutput` 让训练与装配在同一个进程里完成，绕开 classpath 匹配问题（见 4.4）；
- 能建出 cache 的组合：0 mod（169/458 MB）、Lithium（169 MB）、Fabric API（177 MB）、
  Mod Menu + API（184 MB）、**Sodium + API（218 MB）**、**Sodium+Lithium+ModMenu+API（220 MB）**；
- 真实启动收益：0 mod **9.1–10.3 s → 4.2–4.3 s**；54 mods（含 Sodium）**15.6–15.8 s → 8.3–9.2 s**；
- 54 mods 那组的 cache 里，28,403 次类加载来自 `shared objects file`。

**装配 JVM 必须带 `-XX:+UnlockDiagnosticVMOptions -XX:+AOTStreamableObjects`**，否则含 Sodium 的包装不出来（见 5.1）。
这两个选项已经固化在 `launch/aot_cache.rs` 的 `AOT_JVM_OPTIONS` 里，训练、装配、回放三条命令行共用同一份。

### 3.4 重映射（1.14–1.21.x）

`tiny-remapper` 0.11.1，`official → intermediary`：1.14.4 / 1.16.5 / 1.20.1 / 1.21.1 分别
**3.8 / 3.8 / 5.0 / 5.4 秒**，mappings 1.9–3.6 MB。tiny-remapper 是 LGPL-3.0，与 GPL-3.0-or-later 兼容。

### 3.5 确定性

同一输入跑 4 次（其中一次换 `-Duser.language` 与 `-Dfile.encoding`），**逐类 sha256 完全相同**。

机制上：`sessionId = UUID.randomUUID()` 只活在内存，`@MixinMerged` 在 Mixin 0.8.7 只有
`mixin()` 与 `priority()`；`@Unique` 名 = 计数器 + mixin 源 id。落盘字节里没有随机源。

### 3.6 版本与命名空间

| 版本 | client.jar | 运行时命名空间 | classpath 是否要 intermediary |
|---|---|---|---|
| 26.x | 未混淆 | `official` | **不能有**（放了 Class Tweaker 直接报 namespace 不匹配） |
| 1.14–1.21.x | 混淆 | `intermediary` | **必须有**该版本的 intermediary |

### 3.7 已有的仓库资产（直接复用）

| 能力 | 位置 |
|---|---|
| 去签名 / 去 `Sealed:` / 去 `INDEX.LIST` / 去逐条目 digest / 拒 `Class-Path` / 拒重复条目 | `jar.rs::normalize`，挂在安装、每次启动、`mods/`、修复四处 |
| 固定 classpath 组装 | `launch/build.rs` |
| AOT record → create → 装配 → 失败回滚 → 元数据 | `aot.rs` |
| 三个 AOT 阶段共用的 JVM 选项（训练/装配/回放同源） | `launch/aot_cache.rs::AOT_JVM_OPTIONS` |
| cache 有效性判定（JVM build + 文件存在） | `launch/aot_cache.rs` |
| 内容寻址产物格式 + bspatch 差分 | `patch.rs`（Celeritas `.tpatch`） |
| 安装/下载/校验 | `install.rs`、`aria2.rs` |

---

## 4. 已经否决的路线

### 4.1 `getClassByteArray` 取字节 —— **不可行**

`knot.getClassByteArray(name, true)` 拿到的不等于运行时字节。证据：

- vanilla（`-Dmixin.debug.export=true`）实际改写过的 396 个类里，**277 个（70%）用这条路取到的还是原始字节**；
- `MappedRegistry` 的接口注入整条丢失（vanilla 46,895 B / 取字节 26,999 B），直接导致
  `ListenableRegistry.get()` 抛 `Unsupported registry: minecraft:menu`；
- 补偿尝试全部无效：两次 pass 预热、把游戏类排在 mod 类之前、改调用顺序——字节仍然是原版。

替代方案（3.1 的 agent 捕获）已验证可行。

### 4.2 保留 Fabric 的 Knot 跑 AOT —— **不可行**

- Knot 不会把类定义让给父加载器：`-Dfabric.debug.disableClassPathIsolation`、
  `setValidParentClassPath(...)`、`-Dfabric.classPathGroups=...` 三种开关都试过，游戏类仍由 `KnotClassLoader` 定义；
- 于是 AOT 只归档了 JDK 与 loader 的类：48k 类的 workload 下收益 **−3.8%**（9.55 s → 9.19 s）；
- 结论：必须自己实现 `FabricLauncher`（3.2），没有“给 Knot 一个开关就行”的捷径。

### 4.3 依赖上游 Leyden 的自定义 ClassLoader 支持 —— **当前不可用**

`openjdk/leyden#135`（open，base `premain2`）只覆盖**直接实例化的 `URLClassLoader` + 磁盘 jar**：

- 门槛写在 Java 里：`getClass() != URLClassLoader.class` 直接 false，子类不行；父必须是内置 loader；
- 归档阶段会把 `URLClassPath$JarLoader` 拖进对象图，而 `JarLoader.base` 恒为 `jar:file:…!/`，
  `AOTOopChecker` 只放行 `jrt:`/`file:` → `unrecoverable_writing_error`（exit 1，不降级）；
- 玩具规模（几百类）能过，真实 client.jar（8,857 类）必挂。

不是永久不可行（上游可以修），但**不能写进关键路径**。更早的 `#109`（`setAOTCompatible`）已关闭。

### 4.4 把 classpath 合并成一个大 jar —— **部分不可行**

合并 client + 库 + 烘焙产物成一个 150 MB 的 `runtime.jar` 后，26.3 直接
`NoClassDefFoundError: Could not initialize class org.lwjgl.system.JNI`——**LWJGL 的 native 查找会因为合并而失败**。
另外 mod jar 根目录的 `fabric.mod.json` 会被合并进大 jar，Fabric 会把它当成一个 mod，触发依赖冲突。

结论：合并必须**排除 LWJGL 与 natives**；mod jar 也要留在 classpath 上（见 4.5）。

### 4.5 只把烘焙产物放上 classpath —— **不可行**

烘焙产物只有 `.class`，而 `META-INF/services`、assets、mixin 配置这些资源还在 jar 里。
Sodium 的 `ServiceLoader` 找不到 `PlatformRuntimeInformation` 就 NPE。**mod jar 必须留在 classpath 上**
（排在烘焙产物之后，类仍然来自烘焙产物）。

2026-11-30 补记：顶层的 mod jar 还在也不够。Fabric Language Kotlin 这类 jar 的
`META-INF/services` 在**嵌套 jar**里，烘焙产物只抄 `.class`；OptiGUI、Zoomify 的
Kotlin 反射因此报 `No MetadataExtensions instances found in the classpath`。
Dynamic FPS 的默认配置也在嵌套 jar 的 `assets/dynamic_fps/data/default_config.json`。

`demo/bake` 现在会扫描 cwd/mods 下的顶层 mod jar，递归读取 `META-INF/jars/*.jar`，
把非 class 资源复制到 baked 根；`META-INF/services` 按 provider 行合并去重。
实测 OptiGUI / Zoomify / Dynamic FPS 已能随 baked 产物正常启动。产品端仍需把
这一步纳入正式的 bake 产物格式和 manifest。

### 4.6 自己实现离线 Mixin 服务 / 复刻插件求值 —— **不必要，已从路线里删掉**

跑真 Loader 之后，“插件求值能否在只有 jar 的条件下跑通”“跨 jar target 合并顺序”“`@Overwrite` 双重覆盖”
这三类问题根本不存在——因为求值的就是真的。手写 `IMixinService` 只在“桌面不能跑 Loader”时才值得做。

### 4.7 用 record-replay 只抓 `defineClass` —— **作为产品路线已否决**

只覆盖这次运行加载过的类。已被 3.1 的“全量枚举 + 强制加载 + 扫尾”取代。

### 4.8 手写 accessor 适配器 —— **不必要**

`Implemented via mixin` 那 21 个类（其中 6 个含 `static` 方法）曾用一个 60 行 ASM 适配器修好过一个；
但换成 agent 捕获后，Mixin 生成的 `$md$` 桥和接口转发**自动包含在产物里**，适配器可以删掉。

### 4.9 用 CI 做一致性门禁 —— **不存在**

没有 CI。一致性检查是本地命令（`bake --check`），随用随跑。

---

## 5. 仍未解决 / 未探索

### 5.1 Sodium 曾经阻塞 AOT 装配【已解决，原因值得记住】

| 组合 | 训练+装配 |
|---|---|
| 0 mod / Lithium / Fabric API / Mod Menu + API | ✅ |
| **加 Sodium 0.9.3** | ❌ |

```
[aot,heap] [0] jdk.internal.util.ReferencedKeySet::map
[aot,heap] [2] java.util.concurrent.ConcurrentHashMap
[aot,heap] Cannot archive the sub-graph referenced from
           [Ljava.util.concurrent.ConcurrentHashMap$Node; size 262160, skipped.
```

`ReferencedKeySet` 在 java.base 里唯一的用户是 `sun.util.locale.BaseLocale.CACHE`——Sodium 把 locale 缓存
撑到约 2.4 万条（262,160 B 的 CHM 节点数组），超过 heap writer 愿意搬迁的规模，直接判死。

真正的门槛在 JDK 侧：`AOTMappedHeapWriter::is_too_large_to_archive()` 拒绝任何
**字节数 > `MIN_GC_REGION_ALIGNMENT`（256 KiB）** 的对象。那张 CHM 节点数组是 262,160 B——
只超了 16 字节。它位于子图深处（深度 > 1），而 `aotHeap.cpp` 只允许“深度 == 1 的根”被静默跳过，
深处遇到不可归档对象就是 `unrecoverable_writing_error`。

**解决办法**：装配 JVM 加 `-XX:+UnlockDiagnosticVMOptions -XX:+AOTStreamableObjects`。
该开关让 `is_too_large_to_archive()` 无条件返回 false（改用流式写入），于是这个对象能正常归档。

【已落实】两个选项现在在产品代码里，不在 demo 脚本里。`launch/aot_cache.rs` 定义
`AOT_JVM_OPTIONS`，`ensure_aot_jvm_options()` 把它们插到命令行最前面并去重；
训练线（`aot.rs`，`AOTMode=record`）先拿到，装配线（`AOTMode=create`）由训练命令行派生，
回放线（`launch/build.rs`，`-XX:AOTCache=`）显式补上。三处必须同时有，理由不是风格：
配置会记录 flag 状态，训练带、回放不带时 JVM **静默**丢弃缓存，这是这套机制最贵的失败模式。
装配过滤器显式排除 `-XX:AOTMode=` / `-XX:AOTConfiguration=` / `-XX:AOTCache=`，
而不是按 `-XX:AOT` 前缀整体切掉——后者会把 `AOTStreamableObjects` 一起切掉。

结果：Sodium + API → 218 MB cache；Sodium+Lithium+ModMenu+API → 220 MB cache，
**15.6–15.8 s → 8.3–9.2 s（−45%）**，28,403 次类加载来自 `shared objects file`。

之前试过的 `-XX:-AOTCacheParallelRelocation`、训练期循环清空 `BaseLocale.CACHE` 都无效
（后者其实一直没生效：`LazyConstantImpl` 需要 `--add-opens java.base/jdk.internal.lang=ALL-UNNAMED`，
日志里能看到 `clear cache failed`）。

### 5.2 运行时仍要 Mixin 的 mod【未解决】

#### ModernFix

它的烘后代码会读 `ModernFixMixinPlugin.instance`，不初始化 Mixin 时为 `null` → NPE。
方向是“Mixin 只记账”（实例化插件、读配置，但永不调用 transformer），这次没做通：
`MappingConfiguration` 是假的，Mixin 解析 config 时报错。

#### 2026-11-30 Fabulously Optimized 实测

测试对象：FO 15.0.0-beta.5，Minecraft 26.3 / Fabric Loader 0.20.1，48 个顶层 mod。
按 docs 的 demo 烘焙；每次只去掉一个模组，直到主菜单出现。

| 去掉的模组 | 去掉后仍出现的阻塞 |
|---|---|
| ModernFix 5.27.20 | `ModernFixMixinPlugin.instance` null |
| OptiGUI 2.3.0-beta.11 | Kotlin `MetadataExtensions` 缺失 |
| Zoomify 2.17.0 | 同上（嵌套 jar 的 `META-INF/services`） |
| ImmediatelyFast 1.17.1 | `Config not loaded yet` |
| Dynamic FPS 3.11.10 | `Failed to load Dynamic FPS config` |

去掉以上 5 个顶层 mod 后：

- 烘焙枚举 64,241 类；`ok=61,492 / mixinSkipped=2,267 / failed=482`，加载阶段 43.4 s；
- 正常 Fabric Knot 启动到主菜单：32.2 / 37.1 s（两次，机器有波动）；
- baked 产物无 cache：25.26 s；
- 同一 classpath + 260 MB AOT cache：**14.78 / 14.80 s**。
- AOT 训练必须带 `-XX:+UnlockDiagnosticVMOptions -XX:+AOTStreamableObjects`。

继续补嵌套资源后，只移除 ModernFix 和 ImmediatelyFast：

- Loader 展开 145 个模块，枚举 64,819 类；
- `ok=62,047 / mixinSkipped=2,284 / failed=488`，加载阶段 46.3 s；
- 复制 1,120 个嵌套 jar 资源（services、assets/data、默认配置）；
- baked 产物无 cache 进入主菜单：**24.02 s**；
- OptiGUI、Zoomify、Dynamic FPS 不再需要移除。

剩下的 ModernFix / ImmediatelyFast 不是配置资源缺失，而是 Mixin 插件生命周期问题：
ModernFix 的 plugin instance 为 null；ImmediatelyFast 的 `onLoad` 才能初始化 config，
Mixin 不启动时 config 一直为 null。它们需要 5.2 的“Mixin 记账”，不能靠复制资源解决。

#### 另一个包：26.3-2.3

同样是 26.3 / Fabric 0.20.1，37 个顶层 mod；烘焙完成（53,719 个 class，约 353 MB），
但 baked 启动在 Jasione 的 `preLaunch` 报
`MixinException: Environment conflict ... didn't call MixinBootstrap.init()`。
它和 ModernFix 是同一类问题：mod 在运行时要真实的 Mixin 环境。

### 5.3 行为等价【未验证】

目前只验证到“能进主菜单”。没有做逐类对照、没有进世界、没有长时间运行、没有 `-Xverify:all` 全量校验。

### 5.4 其余

- **更大包的确定性**：更多 mixin 配置、MixinExtras 的 `@Local` 捕获命名、增量烘焙。
- **跨机器可复现**：不承诺，但需要知道差异来自哪里（zip 实现、locale、文件系统顺序）。
- **低端设备**：458 MB 的 cache、训练期 8–40 s 的 CPU，小内存机器要不要降级到“只烘不训”。
- **手机 JRE**：JDK 28 在 Android/bionic 上没有现成构建，AOT 训练必须在目标设备完成。
- **再分发边界**：baked 产物含客户端类，不可分发；只能分发 recipe/patch。结论基本已定，法律措辞未定。

---

## 6. 硬不变量

1. **运行时 classpath 与烘焙时一致**
   - 持久化为固定列表，禁止 `mods/*` 通配符；
   - 校验用 **sha256 + size + mtime** 三件套（JVM 只认后两者，manifest 记 sha256）；
   - 路径用**相对形式**，cwd 固定——AOT 记录会按最长公共前缀改写，绝对路径会让 create 找不到条目。
2. **所有游戏 / API / mod 类由 app classloader 加载**（依据见 4.2）。
3. **运行时零字节码改写**：产物带 `transform: none`，启动前校验；`FabricMixinBootstrap` 不调用。
4. **`bake-manifest` 描述的状态 == 磁盘实际状态**：不一致就拒绝，不静默回退。
5. **jar 内不得存在签名条目**
   - 26.x 的 `client.jar` 自带 `META-INF/MOJANGCS.SF` 与逐条目 SHA-384 摘要；
   - 签名类的 `ProtectionDomain` 带 `CodeSigner`，AOT 无法重建签名链，所有游戏类退回磁盘：
     同一组类签名版 −65%、去签名后 −89%；
   - `jar.rs::normalize` 已经覆盖这条，且它就是这条不变量的验收标准。
6. **命名空间与版本档位一致**（见 3.6），烘焙器与启动器读同一份 namespace 档案。
7. **产物只在写出时 normalize 一次，之后不得再改写**（AOT 校验 size + mtime）。

破坏任意一条的后果不是“慢一点”，而是 cache 静默失效、或行为与烘焙时不一致。

---

## 7. 还缺什么

### P0：把烘焙器做成产品

- [ ] **产物落盘**：固定条目顺序/时间戳/压缩级别；manifest 固定顺序；写完 normalize 一次后不再改写。
- [ ] **`bake --check`**：构建两次 → **逐类**比 sha256 → 报第一个差异类与所在 jar。本地命令。
- [ ] **`bake-manifest.json`**：输入/输出 sha256、classpath 清单与顺序、toolchain 版本
      （loader / sponge-mixin / asm）、丢弃项、拒绝项、`transform: none`。
- [ ] **拒绝清单**：解析失败（UNSAT）、变换失败、运行时造类、jar 内 native、`getMixins()`；
      拒绝要给 Loader 自己的诊断（例如 `sodium breaks iris <=1.12.0` 那种可执行建议）。
- [ ] **启动路径**：baked 产物进 classpath（排在 mod jar 之前）、持久化 `classpath.txt`、关掉 Mixin 初始化。

### P1：AOT 与运行时

- [x] **Sodium × AOT**（5.1）：装配 JVM 加 `-XX:+UnlockDiagnosticVMOptions -XX:+AOTStreamableObjects` 即可，
      54 mods 的包 15.6 s → 8.3 s。**已固化**（2026-11-30）：`launch/aot_cache.rs` 的
      `AOT_JVM_OPTIONS` 是唯一来源，训练、装配、回放三条命令行都从它取。
- [ ] **把 AOT 选项记进 `.aot.json`**：现在只记 JVM build 与 jar 大小，
      选项集变了不会让缓存判为过期；`launch/aot_cache.rs` 的读取端也不校验它。
- [ ] **运行时仍要 Mixin 的 mod**（5.2）：ModernFix、Jasione、OptiGUI/Zoomify 等；
      “Mixin 记账”方案或进拒绝清单。
- [x] **嵌套 jar 的 `META-INF/services` 与默认配置**（4.5）：demo/bake 已复制并合并，
      产品端待接入正式产物格式。
- [ ] **preload 策略**：全量 preload（458 MB，菜单慢 0.3 s）vs 精确 preload（169 MB）；
      可以考虑 `-XX:AOTCodePreloadStart/Stop` 把“到菜单”和“进世界”分开优化。
- [ ] 缓存失效处理扩展到 manifest（classpath 变化、JVM 变化、产物重写时拒绝或重训）。
- [ ] 修复/回滚（`repair.rs` 已有骨架）。

### P2：桌面构建端与手机

- [ ] 局域网配对、任务协议、进度、传输、任务隔离。
- [ ] 手机 JRE 镜像、本机 AOT 训练入口、存储管理与降级策略、崩溃回传。

### P2：验证

- [ ] 真实整合包矩阵：主菜单、进世界、长时间运行、`-Xverify:all`。
- [ ] 与正常 Fabric 启动的日志/行为对照。
- [ ] 许可证与再分发边界。

---

## 8. 建议的验证顺序（全部本地）

1. **烘焙**：一次 bake 记录变换/跳过/拒绝数——现状 48,821 类 / 0 失败 / 14.7 s。
2. **确定性**：`bake --check` 连续通过——现状 4 次逐类全等。
3. **产物可用性**：baked 产物进 classpath 后，无 cache vs 有 cache——现状 0 mod 9.1→4.2 s。
4. **真实启动**：主菜单 + 进世界 + `-Xverify:all`，与正常 Fabric 对照——现状只到主菜单。
5. **兼容矩阵**：扩大到目标包全部 mod，拒绝项可解释。

---

## 9. 参考与边界

- Fabric Loader `#244`（post-Mixin RFC）、`#1146`（自定义 classloader）、`#1189`（pre-resolution hook）。
- Mixin `#311`（AOT Mixing）：AT / MixinPlugin 的难点判断仍然成立。
- Leyden `#135`：见 4.3；`#109`（`setAOTCompatible`）已关闭。
- Celeritas：1.8.9 的构建期静态补丁先例（本仓库 `patch.rs` 已采用其 `.tpatch` 格式）。
- MCFAO / NativeCraftLauncher：26.x 构建期转换参考，但目标是 GraalVM 闭世界。
- Kelvin：整合包 AOT 的产品先例，证明“不烘焙也能有收益”。
- PaperMC/tack：AOT 缓存校验模型参考，服务端场景。

> 方向有人试过，但没有现成的、官方支持的、可直接复用的“Fabric 烘焙 + AOT”底座。
> 所以这份画饼的重点不是“复制谁”，而是把缺口和未知逐项验证。

---

## 10. 一句话

**烘焙 = 跑一遍真 Fabric Loader、用 agent 抄下 defineClass 的字节、写成固定产物；
运行时 = 自己的 FabricLauncher 让 app classloader 定义所有类、Mixin 不初始化；
AOT = 在这两者之上，能建 cache 的组合已经到 4.2 s，Sodium 那一组的 heap 归档已经用
`AOTStreamableObjects` 解开并固化进产品代码。**
