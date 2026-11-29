package aotium.demo.launch;

import java.io.File;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.HashMap;
import java.util.Map;
import java.util.TreeSet;
import java.util.zip.ZipFile;

import net.fabricmc.api.EnvType;
import net.fabricmc.loader.api.entrypoint.PreLaunchEntrypoint;
import net.fabricmc.loader.impl.FabricLoaderImpl;
import net.fabricmc.loader.impl.launch.FabricLauncherBase;
import net.fabricmc.loader.impl.launch.MappingConfiguration;
import net.fabricmc.loader.impl.game.minecraft.MinecraftGameProvider;

/**
 * 用 {@link AotiumLauncher} 真启动 Minecraft，以及训练 AOT cache 时要做的额外动作。
 *
 * <h2>启动序列</h2>
 * 照 {@code Knot.init} 抄，只删掉 Mixin 那两步：
 * <pre>
 *   setLauncher / setProperties / mappingConfiguration
 *   provider.locateGame → setGameProvider → initialize
 *   FabricLoaderImpl.load() → freeze() → unlockClassPath()
 *   preLaunch entrypoints
 *   provider.launch(app classloader)   // 内部就是 Main.main(args)
 * </pre>
 *
 * <h2>mod 的 main 入口为什么不用手动调</h2>
 * Fabric 的 entrypoint 钩子是打在主类上的 {@code Hooks.startClient}。
 * 26.x 里这个钩子落在 {@code net.minecraft.client.Minecraft} 的构造器里，
 * 而那个补丁在烘焙时已经写进字节码了（烘焙的三个 game patch 之一）。
 * 早期版本手动 {@code invokeEntrypoints("main")} 会因为 {@code Bootstrap} 还没跑而失败，
 * 现在的顺序由游戏自己保证。
 *
 * <h2>几个训练用的开关（都用 -D 传入）</h2>
 * <ul>
 *   <li>{@code -Daotium.preload=1}：启动前把整个 classpath 的类 {@code forName} 一遍。
 *       实测 48,458 类 / 8.3 s。cache 会从 169 MB 涨到 458 MB，但「到菜单」反而慢约 0.3 s
 *       （启动时要 bulk-load 更多类）。要不要开取决于优化目标是「到菜单」还是「进世界」。</li>
 *   <li>{@code -Daotium.exitAfter=40}：N 秒后 {@code System.exit(0)}，让 JVM 正常退出，
 *       {@code -XX:AOTCacheOutput} 才会写 cache（直接 kill 不会写）。</li>
 *   <li>{@code -Daotium.clearLocaleCache=1}：训练期每 500 ms 清空
 *       {@code sun.util.locale.BaseLocale.CACHE}。理论上能减小堆归档压力，
 *       但对 Sodium 那组**无效**（错误发生在装配子进程重建对象图时）。</li>
 * </ul>
 */
public final class LaunchGame {

    private LaunchGame() {
    }

    public static void main(String[] mcArgs) throws Exception {
        installTrainingHooks();

        // Fabric 的加载器在做一堆事之前要求 launcher 与 properties 都已就位。
        // 这两个 setter 是 protected static，demo 里用反射调用。
        Method setLauncher = FabricLauncherBase.class.getDeclaredMethod("setLauncher",
                Class.forName("net.fabricmc.loader.impl.launch.FabricLauncher"));
        setLauncher.setAccessible(true);
        Method setProperties = FabricLauncherBase.class.getDeclaredMethod("setProperties", Map.class);
        setProperties.setAccessible(true);
        setProperties.invoke(null, new HashMap<String, Object>());
        Field mapping = FabricLauncherBase.class.getDeclaredField("mappingConfiguration");
        mapping.setAccessible(true);
        mapping.set(null, new MappingConfiguration());

        AotiumLauncher launcher = new AotiumLauncher(AotiumLauncher.classPathEntries());
        setLauncher.invoke(null, launcher);

        MinecraftGameProvider provider = new MinecraftGameProvider();
        if (!provider.locateGame(launcher, mcArgs)) {
            throw new IllegalStateException("locateGame failed");
        }
        System.out.println("[aotium] game = " + provider.getGameName() + " " + provider.getRawGameVersion());

        FabricLoaderImpl.INSTANCE.setGameProvider(provider);
        provider.initialize(launcher);
        FabricLoaderImpl.INSTANCE.load();
        FabricLoaderImpl.INSTANCE.freeze();
        provider.unlockClassPath(launcher);
        System.out.println("[aotium] mods = "
                + net.fabricmc.loader.api.FabricLoader.getInstance().getAllMods().size());

        // 注意：这里**不**调用 FabricMixinBootstrap.init / finishMixinBootstrapping。
        // 类已经在烘焙时变换过，运行时再让 Mixin 参与就会变成二次变换。

        FabricLoaderImpl.INSTANCE.invokeEntrypoints("preLaunch", PreLaunchEntrypoint.class,
                PreLaunchEntrypoint::onPreLaunch);
        System.out.println("[aotium] launching " + provider.getEntrypoint());
        provider.launch(launcher.getTargetClassLoader());
        System.out.println("[aotium] game returned");
    }

    /** 训练期可选的 preload / 定时退出 / locale 缓存清理。 */
    private static void installTrainingHooks() {
        if (System.getProperty("aotium.preload") != null) {
            long started = System.nanoTime();
            int ok = 0;
            int fail = 0;
            TreeSet<String> names = new TreeSet<>();
            for (String entry : System.getProperty("java.class.path").split(File.pathSeparator)) {
                Path p = Paths.get(entry);
                if (!Files.isRegularFile(p)) {
                    continue;
                }
                try (ZipFile zf = new ZipFile(p.toFile())) {
                    for (var en = zf.entries(); en.hasMoreElements(); ) {
                        String n = en.nextElement().getName();
                        if (!n.endsWith(".class") || n.startsWith("META-INF/")
                                || n.endsWith("module-info.class")) {
                            continue;
                        }
                        names.add(n.substring(0, n.length() - 6).replace('/', '.'));
                    }
                } catch (Throwable ignored) {
                }
            }
            ClassLoader sys = ClassLoader.getSystemClassLoader();
            for (String n : names) {
                try {
                    Class.forName(n, false, sys);
                    ok++;
                } catch (Throwable ex) {
                    fail++;
                }
            }
            System.out.println("[aotium] preloaded ok=" + ok + " fail=" + fail
                    + " ms=" + ((System.nanoTime() - started) / 1_000_000));
        }

        if (System.getProperty("aotium.clearLocaleCache") != null) {
            Thread patrol = new Thread(() -> {
                for (;;) {
                    try {
                        Thread.sleep(500);
                    } catch (InterruptedException e) {
                        return;
                    }
                    try {
                        Class<?> bl = Class.forName("sun.util.locale.BaseLocale");
                        Field f = bl.getDeclaredField("CACHE");
                        f.setAccessible(true);
                        Object lazy = f.get(null);
                        Object set = lazy.getClass().getMethod("get").invoke(lazy);
                        ((java.util.Collection<?>) set).clear();
                    } catch (Throwable ignored) {
                    }
                }
            }, "aotium-locale-patrol");
            patrol.setDaemon(true);
            patrol.start();
        }

        String exitAfter = System.getProperty("aotium.exitAfter");
        if (exitAfter != null) {
            Thread t = new Thread(() -> {
                try {
                    Thread.sleep(Long.parseLong(exitAfter) * 1000L);
                } catch (InterruptedException ignored) {
                }
                System.out.println("[aotium] exitAfter=" + exitAfter + "s reached, System.exit(0)");
                System.exit(0);
            }, "aotium-exit");
            t.setDaemon(true);
            t.start();
        }
    }
}
