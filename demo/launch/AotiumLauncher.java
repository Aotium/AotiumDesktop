package aotium.demo.launch;

import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collection;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.jar.JarFile;
import java.util.jar.Manifest;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;

import net.fabricmc.api.EnvType;
import net.fabricmc.loader.impl.launch.FabricLauncherBase;

/**
 * 最小可用的 {@code FabricLauncher}：不定义任何类，所有类都由 app classloader 提供。
 *
 * <h2>为什么不能直接用 Knot</h2>
 * AOT cache 只归档「内置 loader 加载的类」。Knot 用自己的
 * {@code KnotClassLoader} 定义游戏与 mod 的类，于是这些类一个也进不了 cache。
 * 实测：48k 类的 workload 下，保留 Knot 只带来 −3.8% 的收益。
 *
 * 试过让它让位，三种开关都不行，游戏类始终由 {@code KnotClassLoader} 定义：
 * <ul>
 *   <li>{@code -Dfabric.debug.disableClassPathIsolation=true}</li>
 *   <li>{@code knot.setValidParentClassPath(gameJar + mods)}</li>
 *   <li>{@code -Dfabric.classPathGroups=<game + mods>}</li>
 * </ul>
 * {@code KnotClassDelegate.tryLoadClass} 里只有「包名进了 {@code parentSourcedClasses}」
 * 才会走父加载器，而那个集合是靠「某次类确实从父加载器来」才被填的。
 *
 * <h2>为什么这样可行</h2>
 * {@code FabricLauncher} 一共 14 个方法，{@code FabricLauncherBase} 已经给掉
 * {@code isDevelopment()} / {@code getMappingConfiguration()}，剩下 12 个里大半是一行。
 * {@code MinecraftGameProvider} 只依赖这个接口（{@code getTargetClassLoader} /
 * {@code loadIntoTarget} / {@code GameProviderHelper.deobfuscate}），不引用任何 Knot 类型。
 *
 * 副作用（好的）：{@code FabricMixinBootstrap} 由 {@code Knot.init} 调用，这里不调，
 * 所以运行时 Mixin 根本不初始化，符合「运行时零字节码改写」。
 */
public final class AotiumLauncher extends FabricLauncherBase {

    private final List<Path> classPath;
    private final Map<String, byte[]> classBytes = new HashMap<>();
    private final EnvType env = EnvType.CLIENT;

    AotiumLauncher(List<Path> jars) throws IOException {
        this.classPath = List.copyOf(jars);
        for (Path p : jars) {
            if (!p.toString().endsWith(".jar")) {
                continue;
            }
            // 这里建一份 类名 → 字节 的索引，只是为了满足接口里那些
            // 「万一有人问」的方法；真正的类加载走 app classloader。
            try (ZipFile zf = new ZipFile(p.toFile())) {
                for (Enumeration<? extends ZipEntry> en = zf.entries(); en.hasMoreElements(); ) {
                    ZipEntry e = en.nextElement();
                    String n = e.getName();
                    if (!n.endsWith(".class") || n.startsWith("META-INF/")) {
                        continue;
                    }
                    try (InputStream in = zf.getInputStream(e)) {
                        classBytes.putIfAbsent(n.substring(0, n.length() - 6).replace('/', '.'),
                                in.readAllBytes());
                    }
                }
            }
        }
    }

    // --- FabricLauncher 的 12 个方法 ---

    @Override
    public ClassLoader getTargetClassLoader() {
        // 关键就这一行：app classloader。AOT 只认它。
        return ClassLoader.getSystemClassLoader();
    }

    @Override
    public Class<?> loadIntoTarget(String name) throws ClassNotFoundException {
        return Class.forName(name, false, getTargetClassLoader());
    }

    @Override
    public byte[] getClassByteArray(String name, boolean throwExceptions) throws IOException {
        // 返回烘焙产物里的字节，**不做任何变换**。
        byte[] b = classBytes.get(name);
        if (b == null && throwExceptions) {
            throw new IOException("class not found: " + name);
        }
        return b;
    }

    @Override
    public List<Path> getClassPath() {
        return classPath;
    }

    @Override
    public InputStream getResourceAsStream(String name) {
        return getTargetClassLoader().getResourceAsStream(name);
    }

    @Override
    public Manifest getManifest(Path p) {
        try (JarFile jf = new JarFile(p.toFile())) {
            return jf.getManifest();
        } catch (IOException e) {
            return null;
        }
    }

    @Override
    public boolean isClassLoaded(String name) {
        try {
            Class.forName(name, false, ClassLoader.getSystemClassLoader());
            return true;
        } catch (Throwable t) {
            return false;
        }
    }

    // 这三个在「类全部由 app classloader 提供」的形态下没有意义，空实现即可。
    @Override
    public void addToClassPath(Path p, String... allowedPrefixes) {
    }

    @Override
    public void setAllowedPrefixes(Path p, String... prefixes) {
    }

    @Override
    public void setValidParentClassPath(Collection<Path> paths) {
    }

    @Override
    public String getEntrypoint() {
        return "net.minecraft.client.main.Main";
    }

    @Override
    public EnvType getEnvironmentType() {
        return env;
    }

    /** 供 demo 组装 classpath 用。 */
    static List<Path> classPathEntries() {
        List<Path> jars = new ArrayList<>();
        for (String s : System.getProperty("java.class.path").split(java.io.File.pathSeparator)) {
            jars.add(Path.of(s));
        }
        return jars;
    }
}
