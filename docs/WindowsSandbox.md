# Windows 沙盒实现方案

> 状态：设计，不是已实现的承诺。
> 对照对象：`crates/aotium-core/src/sandbox.rs`（bwrap）与
> `crates/aotium-xfilter/`（X11 策略代理）。

## 结论

Windows 没有 bwrap 的 mount/pid/user namespace，没有 seccomp，也没有
“把游戏的 X11 连接接到策略代理上”这种窗口级中间层。因此不存在一个 API
能把 Linux 那套配置原样搬过来。

能交付的近似边界是：

1. **AppContainer（最好再降成 LPAC）**：文件、注册表、进程、凭据、设备、
   网络的默认拒绝和每实例 SID。
2. **Job Object 的 UI 限制**：剪贴板、窗口/钩子、桌面切换、系统设置、IME
   与输入注入。Windows 11 24H2 起有 `JOB_OBJECT_UILIMIT_INJECTION`，
   这是 `SendInput`/`keybd_event`/`mouse_event` 的直接对应物。
3. **文件 ACL**：只把当前实例需要读写的目录授给这个 AppContainer SID；
   其余（启动器数据根、账号、用户 home、别的版本）不授权。
4. **独立的 Win32 desktop，或 Windows Sandbox/虚拟机**：屏幕抓取、低级
   键盘钩子和 raw input 在同一桌面内没有公开的 per-process 阻断 API。
   要拿到和 X11 filter 同等级的“看不见其他窗口/输入”，只能换桌面、换
   session 或换 VM。

不应当声称 AppContainer 本身能防截屏。它不能。

## 能否做到“和 Linux 差不多”

可以，但取决于允许不支持“同一个桌面里的一个普通进程”这一形态：

| 允许的形态 | 能覆盖的部分 | 仍然不能保证 |
|---|---|---|
| 同桌面普通进程（AppContainer + Job + ACL） | 读取文件、进程注入、输入注入（24H2+）、剪贴板、持久化、网络默认拒绝 | 屏幕抓取、低级键盘钩子/raw input、系统信息、无 seccomp 的内核面 |
| 专用 Win32 desktop | 上一行 + 与默认桌面其他窗口/输入隔离 | 必须验证 DXGI/显示级抓取和 `lpDesktop` 回默认桌面；不是逐 request 的硬边界 |
| Windows Sandbox/Hyper-V VM | 上述全部，且 JVM 本身被攻破也只在 VM 内 | 需要 Pro/Enterprise/Education、虚拟化、额外启动/性能/兼容成本；Home 没有 Windows Sandbox |

所以结论不是“永远做不到”，而是：

- 只想要“恶意模组拿不到账号、改不了宿主文件、注入不了输入、剪贴板带不出去”，
  AppContainer + Job + ACL 已经能做到，且网络默认拒绝比当前 Linux 实现更严。
- 要连“其他窗口的屏幕、raw input、系统信息”也和 X11 filter 同级，必须
  换 desktop/session，或直接用 VM；只在同一个桌面里加用户态钩子做不到
  security boundary。
- seccomp 和“路径完全不可见”不是防恶意模组的必要条件：AppContainer 是
  Microsoft 承认的安全边界，剩余风险主要是内核/驱动漏洞；如果威胁模型
  包含内核级攻击，VM 才是正确档位。

## Linux 实现到 Windows 的对应关系

| Linux 部分 | Linux 实现 | Windows 对应物 | 差距 |
|---|---|---|---|
| 文件系统 | 空根 + 只 bind 需要的目录，其余路径不存在 | AppContainer + 每实例 SID + 显式 DACL | 只能拒绝访问，不能从命名空间里隐藏路径 |
| 进程隔离 | pid namespace + `/proc` 遮蔽 | AppContainer 进程隔离 + Job | 进程名/系统计数器仍可能可见 |
| 系统调用 | seccomp 默认 EPERM | 无对应物 | 没有 per-process syscall allowlist |
| 输入注入 | xfilter 拒绝 XTEST、SendEvent、XInput tap | UIPI（低 IL 不能注入高 IL）+ Job `UILIMIT_INJECTION` | 24H2 前没有 injection UI limit，只能靠独立桌面 |
| 键盘/鼠标监听 | xfilter 拒绝外部输入事件与抓取 | Job `UILIMIT_HANDLES` 限制钩子范围 | 同桌面低级钩子/raw input 仍是缺口 |
| 剪贴板 | X11 选择不属于自己 | Job `UILIMIT_READCLIPBOARD` / `WRITECLIPBOARD` | 基本等价 |
| 截屏 | xfilter 拒绝 GetImage/CopyArea/Composite/DAMAGE 等 | 没有公开的 per-process 阻断 | 需要独立桌面或 VM |
| 音频/设备 | 私有 PulseAudio，不暴露 `/dev/input` 和声卡节点 | AppContainer 默认不给 microphone/camera；不授 capability | 输出音频可用；麦克风和采集类能力默认拒绝 |
| 环境变量/命令行 | 清洗环境；token 走 stdin | 自己构造环境；不继承句柄；真 token 留在启动器 | 可做到 |
| helper 进程 | 自 re-exec 的不可 dump helper | 启动器外的 host helper（或同 exe 的隐藏模式） | 需要处理 Job 和 desktop 的生命周期 |
| 网络 | 故意保留 host 网络 | 默认无网络，显式 capability | Windows 这边反而更严；联机需授 `internetClient` |

## 具体配置

### 1. 身份和文件权限

- 为每个实例（或每次启动）创建 AppContainer profile：
  `CreateAppContainerProfile`；已存在则
  `DeriveAppContainerSidFromAppContainerName`。
- 能力列表默认空。联机时加 `internetClient`；局域网/inbound 需要时再加
  `privateNetworkClientServer` / `internetClientServer`。不要给
  `broadFileSystemAccess`、`webcam`、`microphone`、`location` 这类能力。
- 如果 JVM、显卡和输入法在 LPAC 下能跑，使用
  `PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY =
  PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT`。LPAC 会去掉
  `ALL APPLICATION PACKAGES` 的隐含读权限，更接近 bwrap 的默认拒绝；
  但可能打断 registry/COM/JVM，必须逐项验证。首版可以先普通
  AppContainer，再以 LPAC 作为加固档位。
- 只给这些路径加 ACE：
  - 版本目录：读写；
  - assets、libraries、选中的 Java runtime、启动器自己的 agent jar：
    只读 + 执行；
  - AppContainer 自己的 profile 目录/`TEMP`：读写。
- 启动器数据根、账号文件、`%USERPROFILE%` 下其他目录一律不给 ACE。
  不要用“把用户目录整个授给包 SID”来换省事。
- AppContainer 的访问检查是“用户 SID 和包 SID 的交集”。给叶目录加了 ACE
  不代表能穿过父目录。需要给路径上的祖先目录单独的
  `FILE_TRAVERSE`（不含 `FILE_LIST_DIRECTORY`），或者在 Windows 上实测
  token 的 traverse 行为后再决定。这一点必须在真机上用 `CreateFile`
  验证，不能只看文档。
- ACE 通过 `SetEntriesInAclW` + `SetNamedSecurityInfoW` 加到现有对象上；
  继承 ACE 要带 `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`，让新文件
  也继承。用 per-instance SID 时要在 helper 退出时清理 ACE，并处理崩溃
  留下的状态。
- 还要拦注册表写入和 `HKCU` 下的 Java prefs：AppContainer 默认没有
  `HKCU/HKLM` 写权限，但这依赖 Windows 版本和无 capability；更稳的是
  启动参数加 `-Djava.util.prefs.userRoot=<profile>\prefs`，并让
  `LOCALAPPDATA`/`APPDATA`/`TEMP` 指向 profile。

### 2. Job Object

用 `CreateJobObjectW`，在 `CreateProcessW` 之后、`ResumeThread` 之前
`AssignProcessToJobObject`。子进程继承 Job，不要设置
`JOB_OBJECT_LIMIT_BREAKAWAY_OK` 或 `SILENT_BREAKAWAY_OK`。

`JobObjectBasicUIRestrictions` 的掩码：

| 位 | 值 | 作用 |
|---|---:|---|
| `HANDLES` | `0x0001` | 只能访问同 Job 的 USER handle；钩子只能在 Job 内线程上；广播不外送 |
| `READCLIPBOARD` | `0x0002` | 不能读剪贴板 |
| `WRITECLIPBOARD` | `0x0004` | 不能写剪贴板 |
| `SYSTEMPARAMETERS` | `0x0008` | 不能改系统参数 |
| `DISPLAYSETTINGS` | `0x0010` | 不能改显示设置 |
| `GLOBALATOMS` | `0x0020` | 私有 atom 表 |
| `DESKTOP` | `0x0040` | 不能 `CreateDesktop` / `SwitchDesktop` |
| `EXITWINDOWS` | `0x0080` | 不能注销/关机 |
| `IME` | `0x0100` | 对进程禁用 IME（Windows 11 22H2+） |
| `INJECTION` | `0x0200` | 禁止 `SendInput`/`keybd_event`/`mouse_event`（Windows 11 24H2+） |

`JOB_OBJECT_UILIMIT_INJECTION` 是输入注入的直接答案，但它是 26100 才
有的位；`windows-sys 0.101` 尚未导出，需要本地定义。`IME` 位是
22621+。不要把这些位无条件传给旧系统，旧系统会
`ERROR_INVALID_PARAMETER`：用 `RtlGetVersion` 得到真实 build number，再与
当前 build 支持的掩码取交集。未知 build 应当按“支持”处理，宁可多限制
也不要静默放开。

其他 Job 限制：`KILL_ON_JOB_CLOSE`（若要像 Linux 一样让游戏在启动器
退出后仍活着，就由 host helper 持有 Job）；可选的
`ACTIVE_PROCESS`、CPU/内存限制。JVM 的 `-XX:+UseContainerSupport` 在
Windows 上不保证读得到 Job 的配额，内存仍由 `-Xmx` 和 Job 限制共同约束。

这组 UI 限制解决的是：输入注入、剪贴板、同 Job 之外窗口句柄、桌面/
显示设置、关机。它**不**解决同桌面低级键盘钩子、raw input 监听和屏幕
抓取；这些见下一节。

### 3. 输入、窗口和截屏

- **输入注入**：先靠 `UILIMIT_INJECTION`；24H2 之前用 UIPI（游戏是
  Low IL，启动器是 Medium IL，`SendInput` 不能注入更高 IL 的窗口）加上
  `UILIMIT_HANDLES`。UIPI 只能保证注入不到比它高的进程，不等于全局
  禁止，因此旧系统上要降级说明。
- **剪贴板**：Job 的 read/write 两个位同时置上。Minecraft 如果需要复制
  服务器地址，只能作为显式设置放开，并说明这是信息边界。
- **窗口**：`UILIMIT_HANDLES` 让广播只到同 Job 顶层窗口、钩子只能装到
  同 Job 线程；但低层钩子和 raw input 仍是公开文档未覆盖的缺口。
- **截屏**：`GetDC(NULL)`/BitBlt、DXGI Desktop Duplication、Windows
  Graphics Capture 各有路径。AppContainer 的窗口隔离不等于“桌面 DC
  不可读”。不要把 `UILIMIT_HANDLES` 当成截屏阻断。
- **需要严格隔离时**：
  1. 在 `WinSta0` 创建专用 desktop，把游戏放进去，host helper 在
     `SwitchDesktop` 中切换；游戏 desktop 的 DACL 只授给这个 SID，
     并给 `WinSta0\Default` 加该 SID 的 deny ACE，阻止它回到默认桌面。
     Job 的 `UILIMIT_DESKTOP` 再阻止它自己创建/切换桌面。
  2. 必须验证：专用 desktop 是否能挡住 DXGI/显示级抓取；游戏是否能
     通过 `CreateProcess(..., lpDesktop=WinSta0\Default)` 逃回默认桌面。
     如果任一成立，这一档也不能宣称“防截屏”。
  3. 要让“恶意模组绝对看不到其他窗口、键盘和屏幕”，使用
     **Windows Sandbox（Hyper-V VM）** 或独立 session/VM。VM 边界才是
     与“另一个桌面/另一个显示服务器”同级的保证。代价是启动时间、
     GPU 加速和 mod 兼容性。

### 4. 网络、凭据和调试

- 默认不给网络 capability。联机只给 `internetClient`；需要局域网或
  做服务器时再按项给 `privateNetworkClientServer`/
  `internetClientServer`。
- 真正的 account token 继续只放在 host 侧，游戏只拿假 token，沿用现有
  auth proxy 思路。AppContainer 默认不能连 loopback，所以代理要么：
  - 对包 SID 做 loopback exemption（范围大，持久，后续应清理）；
  - 或改成带 SID ACL 的 named pipe / 受 WFP 限制的端口；
  - 或在 host helper 上做按包 SID 的出站规则，只放行代理端口。
  最后一种最接近“只开一个口”。
- 不继承句柄。`CreateProcess` 用 `bInheritHandles=FALSE`；需要重定向
  stdio 时用 `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 只放行明确列出的
  句柄，并把父进程的 socket、token、文件句柄关在列表外。
- 环境变量自己构造，不用父进程环境；`HOME`/`USERPROFILE`/`TEMP` 都指向
  sandbox profile，避免 JVM 把配置写回真实用户目录。
- Arthas/JDK attach 需要打开目标进程；AppContainer 的进程隔离会让
  host 侧附加失败或需要额外权限。沙盒开启时按 Linux 的做法把调试作为
  显式出沙盒模式，或者在沙盒启动时就加载 agent，不要依赖事后 attach。

### 5. 启动器和 helper 的结构

- Windows 侧仍建议有一个 host helper（可以是同一 exe 的隐藏参数模式）：
  它拥有 AppContainer 的创建、ACL 授权/清理、Job 句柄、desktop 切换和
  游戏退出后的恢复；游戏本身不继承 helper 的句柄。
- 不要用 `std::process::Command` 直接创建 AppContainer：稳定版 Rust 的
  `raw_attribute`/`spawn_with_attributes` 还是 nightly。需要在 helper 里
  直接调用 `CreateProcessW` 和 `UpdateProcThreadAttribute`。这与 Linux
  helper 的动机不同（不是 bwrap 的单线程要求），而是为了拿到
  `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`、handle list 和
  `CREATE_SUSPENDED`。
- 启动器仍是凭据的唯一持有者；helper 只传假 token/解密后的必要启动
  参数。helper 必须在沙盒外，并保持 Medium/High IL，不能自己也进
  AppContainer。

## 不能等价的部分

- 没有 seccomp：不能把游戏限制在某个 syscall 白名单内。内核攻击面比
  Linux seccomp 版更大。
- 没有 mount namespace：只能拒绝访问，不能隐藏路径。恶意模组仍可能
  通过目录枚举/猜测看到某些系统路径、已安装软件和系统计数器。
- 没有 X11 filter 那种逐 request 的窗口代理：同桌面下，低层键盘钩子、
  raw input 和屏幕抓取需要独立 desktop/session/VM 才能有把握。
- 不能防同一 JVM 内模组互读。所有 mod 共享进程、类加载器和内存；
  沙盒的边界是“游戏/模组 对 宿主”，不是“模组 对 模组”。
- 公开的 Windows 沙盒能力不支持“给一个进程禁止读取整个屏幕，但允许它
  自己渲染”这样的精确策略。`SetWindowDisplayAffinity` 只能管自己的
  窗口，管不了别的进程的窗口被自己抓。

## 为什么不直接套 Sandboxie

Sandboxie-Plus 可以作为“写入不落到宿主”的兼容层，但它不是上面这套
要求的等价替代：

- 它的默认模型是 copy-on-write：宿主文件默认可读，写入才被重定向。要
  阻止恶意模组读账号文件、浏览器数据和其他用户文件，需要把用户空间
  改成默认拒绝的规则；官方预设是 Privacy Mode，官方文档标注需要
  supporter certificate。
- `BlockFakeInput` 在 Sandboxie 4 以后已移除。当前替代品
  `BlockInterferenceControl` 被官方文档明确说明不专门阻止 `SendInput`、
  raw input 或所有模拟输入，而且实验性、不推荐用于游戏。
- `BlockScreenCapture` 只拦截部分 USER32/GDI 路径（`GetDC`、
  `GetWindowDC`、`GetWindowEx`、`PrintWindow` 等），官方文档明确说
  不是完整的截屏防护，也没有覆盖所有捕获 API 或录制方式。
- 网络默认不是默认拒绝；按盒的防火墙规则需要开启全局 WFP 支持，且
  未开启 WFP 时用户态 Winsock 钩子可被绕过。
- 它需要常驻服务和一个已签名内核驱动；便携 exe 要么要求用户另行安装
  并信任该驱动，要么自己承担驱动的分发/安装/Secure Boot 兼容工作。
  它也不是 Microsoft 的 security boundary，驱动本身增加攻击面。

结论：Sandboxie 适合做“别把宿主改脏”的可选兼容层，不适合作为
“恶意模组读不到文件、注不进输入、抓不到屏”的主安全边界。主边界仍应是
AppContainer + Job；屏幕抓取和 raw input 用独立桌面/session/Windows
Sandbox 兜底。

## 代码落点

1. 新增 `crates/aotium-core/src/sandbox_windows.rs`（`cfg(windows)`），
   把上述 SID/profile、ACL、Job、desktop、`CreateProcessW` 封装起来；
   对应 Linux 的 `sandbox.rs` 但不要强行共用 `bwrap` 类型。
2. `launch.rs` 的 `process_command` 目前非 Linux 直接返回
   `std::process::Command`；需要抽象成“普通 command”或“需要自定义创建
   的 launch spec”，由 `spawn_game` 选择。`detach` 的 Windows
   `DETACHED_PROCESS` 逻辑不能覆盖 AppContainer 路径。
3. `settings.rs`/GUI 目前沙盒字段是 `#[cfg(target_os = "linux")]`。需要
   Windows 自己的开关、关闭警告和（如果实现）严格桌面/VM 档位。
4. `windows-sys` 需要增加 `Win32_Security_Isolation`、
   `Win32_System_JobObjects`、`Win32_System_Threading`、
   `Win32_System_StationsAndDesktops`、
   `Win32_System_Environment`、`Win32_Security_Authorization` 等 feature。
5. Windows CI 加真实沙盒测试，至少覆盖：
   - 沙盒内读启动器数据根/用户 home 失败，读授过的 assets 成功；
   - `OpenProcess`/`ReadProcessMemory` 启动器失败；
   - 子进程继承 AppContainer 和 Job，不能 break away；
   - `SendInput`/`keybd_event` 和 `PostMessage` 到启动器的窗口失败；
   - 剪贴板读写失败；
   - 旧的 Windows 10/11 build 上不传 `INJECTION` 位也能启动；
   - 如果实现严格桌面：默认桌面不可打开、截图返回的是游戏桌面、游戏
     失败/崩溃后 helper 能把用户切回默认桌面。

## 参考

- [AppContainer isolation](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)
- [Launch an AppContainer](https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer)
- [JOBOBJECT_BASIC_UI_RESTRICTIONS](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_ui_restrictions)
- [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)：受 UIPI 限制，只能注入相同或更低 IL 的进程。
- [Win32 app isolation overview](https://learn.microsoft.com/en-us/windows/win32/secauthz/app-isolation-overview)
- [MXC UI Policy Schema](https://github.com/microsoft/mxc/blob/main/docs/backends/process-container/UIPolicy_Schema.md)：列出 `INJECTION`/`IME` 位的实际用法和 build 门槛。
- [TreeSetNamedSecurityInfo](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-treesetnamedsecurityinfow)：需要对已有对象树传播 ACE 时使用。
