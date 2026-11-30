package aotium.demo.bake;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;
import java.util.TreeSet;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import net.fabricmc.api.EnvType;
import net.fabricmc.loader.api.FabricLoader;
import net.fabricmc.loader.api.ModContainer;
import net.fabricmc.loader.impl.launch.knot.Knot;

/**
 * 烘焙器的骨架：让真实的 Fabric Loader 把一切准备好，然后把每个类「加载一遍」，
 * 由 {@link BakeAgent} 在 defineClass 处把字节抄下来。
 *
 * <h2>为什么用真 Loader</h2>
 * Access Widener、Class Tweaker、{@code @Environment} 剥离、Mixin、以及
 * {@code IMixinConfigPlugin} 的求值全都在 {@code Knot.init} 里完成。
 * 一旦自己实现这些（离线 Mixin 服务、复刻插件求值、跨 jar target 表），就等于
 * 复刻一整套 Loader 语义——而桌面本来就能跑 Loader，没有理由付这个代价。
 *
 * <h2>为什么不直接问字节</h2>
 * 见 {@link BakeAgent} 的注释：{@code getClassByteArray} 会漏掉加载期的改写。
 *
 * <h2>枚举范围</h2>
 * 三部分缺一不可：
 * <ol>
 *   <li>Loader 解析结果里每个 mod 的根（{@code getRootPaths()}，嵌套 jar 给出的是
 *       它自己的 zip 文件系统根 {@code /}，可以直接 walk）；</li>
 *   <li>游戏 jar（{@code -Dfabric.gameJarPath}）；</li>
 *   <li><b>整个运行时 classpath</b>——{@code com.mojang.datafixers} 这类库类也会被 mixin
 *       注入接口（例如 {@code TaggedChoiceExtension}），漏了就会在运行时 ClassCastException。</li>
 * </ol>
 *
 * <h2>扫尾</h2>
 * Mixin 会在运行期生成一些类（名字形如 {@code Target$Anonymous$<hash>}），它们不在任何 jar 里。
 * 做法是：扫产物里「被引用但不存在的类名」，在同一个 JVM 里 {@code Class.forName} 一下，
 * agent 就会把它们抓下来；重复几轮直到收敛。实测 26.3 那组一次扫出 1,762 个缺失引用，
 * 三轮共补回 217 个（其中 9 个是上面那种匿名类），剩下的 ~1.6k 是可选依赖。
 *
 * <h2>实测</h2>
 * 48,821 类 → 加载 47,145 / 跳过 mixin 1,601 / 失败 75（全是可选依赖的
 * {@code NoClassDefFoundError}），14.7 s，落盘 45,173 个类。
 */
public final class Bake {

    /** Loader 自带、不属于「整合包内容」的 mod id。 */
    private static final Set<String> BUILTIN =
            Set.of("minecraft", "java", "fabricloader", "mixin", "mixinextras");

    private Bake() {
    }

    public static void main(String[] args) throws Exception {
        Path out = Paths.get(args.length > 0 ? args[0] : "baked");

        // 1) 真实 Loader：解析 mod、装 AW / ClassTweaker / Mixin / 插件。
        Knot knot = new Knot(EnvType.CLIENT);
        knot.init(new String[0]);
        FabricLoader loader = FabricLoader.getInstance();
        System.out.println("mods = " + loader.getAllMods().size());

        // 2) 枚举：mod 根 + 游戏 jar + 整个 classpath。
        List<Path> roots = new ArrayList<>();
        for (ModContainer mod : loader.getAllMods()) {
            if (BUILTIN.contains(mod.getMetadata().getId())) {
                continue;
            }
            roots.addAll(mod.getRootPaths());
        }
        String gameJar = System.getProperty("fabric.gameJarPath");
        if (gameJar != null) {
            roots.add(Paths.get(gameJar));
        }
        for (String entry : System.getProperty("java.class.path").split(File.pathSeparator)) {
            Path p = Paths.get(entry);
            if (Files.isRegularFile(p)) {
                roots.add(p);
            }
        }
        // Mods are discovered from cwd/mods by the loader, not put on the
        // classpath. Their jars still have to be scanned for META-INF/jars.
        Path modsDir = Paths.get("mods");
        if (Files.isDirectory(modsDir)) {
            try (var stream = Files.list(modsDir)) {
                stream.filter(path -> path.toString().endsWith(".jar")).forEach(roots::add);
            }
        }

        TreeSet<String> names = new TreeSet<>();
        for (Path root : roots) {
            collect(root, names);
        }
        System.out.println("classes = " + names.size());

        // 2b) 嵌套 jar 的类由 agent 落盘，资源不会。Fabric Language Kotlin
        // 的 META-INF/services、Dynamic FPS 的默认配置都在 META-INF/jars/*.jar
        // 里；只把顶层 mod jar 放回 classpath 时，app classloader 看不到它们。
        // 把嵌套 jar 的资源复制到 baked 根，类仍然来自 agent。
        int resources = 0;
        for (Path root : roots) {
            if (Files.isRegularFile(root) && root.toString().endsWith(".jar")) {
                resources += copyNestedResources(root, out);
            }
        }
        System.out.println("nested resources = " + resources);

        // 3) 强制加载：字节由 agent 在 defineClass 处落盘。
        ClassLoader cl = knot.getTargetClassLoader();
        int ok = 0;
        int skipMixin = 0;
        int failed = 0;
        long t0 = System.nanoTime();
        for (String name : names) {
            // mixin 类不能当作普通类加载（Mixin 会抛
            // "Illegal classload request ... cannot be referenced directly"）。
            // 它们的外部调用点（accessor 接口之类）会在别的类初始化时被动加载，
            // 那时 agent 同样能抓到改写过后的字节。
            if (isMixinClass(name)) {
                skipMixin++;
                continue;
            }
            try {
                Class<?> loaded = Class.forName(name, false, cl);
                ok++;
                // 只 define 不链接时，方法描述符里的 Mixin Args$N 仍然不会被
                // 解析，agent 也就抓不到运行时生成的合成类。强制解析一遍字段和
                // 方法，让 defineClass 在 agent 仍挂着时发生。
                try {
                    loaded.getDeclaredMethods();
                    loaded.getDeclaredFields();
                } catch (Throwable ignored) {
                    // 链接失败不算加载失败：扫尾和运行时会再发现缺什么。
                }
            } catch (Throwable t) {
                failed++;
            }
        }
        System.out.println("LOADED ok=" + ok + " mixinSkipped=" + skipMixin + " failed=" + failed
                + " ms=" + ((System.nanoTime() - t0) / 1_000_000));

        // 4) 扫尾：把「被引用但缺失」的类再加载一遍，Mixin 会在此时生成它们。
        sweep(out, cl);
    }

    /** 判断一个类名是否是 mixin 类（按包名启发式，够用就行）。 */
    private static boolean isMixinClass(String name) {
        return name.startsWith("net.fabricmc.fabric.mixin.")
                || name.contains(".mixin.")
                || name.startsWith("net.caffeinemc.mods.sodium.mixin")
                || name.startsWith("net.caffeinemc.mods.lithium.mixin")
                || name.startsWith("org.embeddedt.modernfix.mixin");
    }

    private static void sweep(Path out, ClassLoader cl) throws IOException {
        Pattern ref = Pattern.compile("(?:net|com|org|io)/[A-Za-z0-9_$/]+");
        for (int round = 1; round <= 3; round++) {
            Set<String> present = new HashSet<>(collectOutputNames(out));
            Set<String> missing = new TreeSet<>();
            try (var stream = Files.walk(out)) {
                for (Path p : (Iterable<Path>) stream::iterator) {
                    if (!p.toString().endsWith(".class")) {
                        continue;
                    }
                    // 直接扫常量池里的内部类名：对「缺失引用」来说足够，
                    // 精确解析常量池并不值得。
                    String text = new String(Files.readAllBytes(p),
                            java.nio.charset.StandardCharsets.ISO_8859_1);
                    Matcher m = ref.matcher(text);
                    while (m.find()) {
                        String name = m.group().replace('/', '.');
                        if (!present.contains(name)) {
                            missing.add(name);
                        }
                    }
                }
            }
            if (missing.isEmpty()) {
                System.out.println("SWEEP round " + round + ": nothing missing");
                return;
            }
            int got = 0;
            int no = 0;
            for (String name : missing) {
                try {
                    Class.forName(name, false, cl);
                    got++;
                } catch (Throwable t) {
                    no++;
                }
            }
            System.out.println("SWEEP round " + round + ": missing=" + missing.size()
                    + " loaded=" + got + " unloadable=" + no);
            if (got == 0) {
                return;
            }
        }
    }

    private static List<String> collectOutputNames(Path out) throws IOException {
        List<String> names = new ArrayList<>();
        try (var stream = Files.walk(out)) {
            for (Path p : (Iterable<Path>) stream::iterator) {
                if (!p.toString().endsWith(".class")) {
                    continue;
                }
                String rel = out.relativize(p).toString().replace(File.separatorChar, '/');
                names.add(rel.substring(0, rel.length() - 6).replace('/', '.'));
            }
        }
        return names;
    }

    /**
     * Copy resources from a jar's META-INF/jars/*.jar entries into the baked root.
     *
     * Resources are deliberately not taken from the top-level jar: it stays on
     * the runtime classpath, so its own assets are already visible. Only the
     * nested jars disappear from that classpath, and they are where Fabric
     * Language Kotlin keeps its service files and Dynamic FPS keeps its default
     * config.
     */
    private static int copyNestedResources(Path jarPath, Path out) throws IOException {
        int copied = 0;
        try (JarFile jar = new JarFile(jarPath.toFile())) {
            for (JarEntry entry : Collections.list(jar.entries())) {
                if (!entry.getName().startsWith("META-INF/jars/")
                        || !entry.getName().endsWith(".jar")) {
                    continue;
                }
                try (InputStream in = jar.getInputStream(entry)) {
                    copied += copyNestedJar(in.readAllBytes(), out, 0);
                }
            }
        }
        return copied;
    }

    private static int copyNestedJar(byte[] archive, Path out, int depth) throws IOException {
        if (depth > 8) {
            return 0;
        }
        int copied = 0;
        try (ZipInputStream zip = new ZipInputStream(new ByteArrayInputStream(archive))) {
            ZipEntry entry;
            while ((entry = zip.getNextEntry()) != null) {
                String name = entry.getName();
                if (entry.isDirectory() || name.endsWith(".class")) {
                    continue;
                }
                if (name.startsWith("META-INF/jars/") && name.endsWith(".jar")) {
                    copied += copyNestedJar(zip.readAllBytes(), out, depth + 1);
                    continue;
                }
                // Manifests, signatures and per-mod metadata are loader input,
                // not resources the baked app classloader should see.
                if (name.equalsIgnoreCase("fabric.mod.json")
                        || (name.toUpperCase().startsWith("META-INF/")
                                && !name.startsWith("META-INF/services/"))) {
                    continue;
                }
                Path target = out.resolve(name).normalize();
                if (!target.startsWith(out.normalize())) {
                    continue;
                }
                byte[] bytes = zip.readAllBytes();
                if (name.startsWith("META-INF/services/")) {
                    mergeService(target, bytes);
                } else if (!Files.exists(target)) {
                    Files.createDirectories(target.getParent());
                    Files.write(target, bytes);
                    copied++;
                }
            }
        }
        return copied;
    }

    private static void mergeService(Path target, byte[] bytes) throws IOException {
        LinkedHashSet<String> lines = new LinkedHashSet<>();
        if (Files.isRegularFile(target)) {
            for (String line : Files.readAllLines(target)) {
                if (!line.isBlank() && !line.trim().startsWith("#")) {
                    lines.add(line.trim());
                }
            }
        }
        for (String line : new String(bytes, java.nio.charset.StandardCharsets.UTF_8).split("\\R")) {
            if (!line.isBlank() && !line.trim().startsWith("#")) {
                lines.add(line.trim());
            }
        }
        Files.createDirectories(target.getParent());
        Files.writeString(target, String.join("\n", lines) + "\n");
    }

    /**
     * 从一个根里收集类名。根可以是目录、jar；嵌套 jar 由 Fabric 以 zip 文件系统形式
     * 给出，此时 {@code getRootPaths()} 返回的是 {@code /}（对那个 zip 而言），
     * 目录分支照样能 walk 出来。
     */
    private static void collect(Path root, Set<String> out) throws IOException {
        if (Files.isDirectory(root)) {
            try (var stream = Files.walk(root)) {
                for (Path p : (Iterable<Path>) stream::iterator) {
                    if (!p.toString().endsWith(".class")) {
                        continue;
                    }
                    String rel = root.relativize(p).toString().replace(File.separatorChar, '/');
                    out.add(rel.substring(0, rel.length() - 6).replace('/', '.'));
                }
            }
        } else if (root.toString().endsWith(".jar")) {
            try (JarFile jar = new JarFile(root.toFile())) {
                for (JarEntry e : Collections.list(jar.entries())) {
                    String n = e.getName();
                    if (!n.endsWith(".class") || n.startsWith("META-INF/")) {
                        continue;
                    }
                    out.add(n.substring(0, n.length() - 6).replace('/', '.'));
                }
            }
        }
    }
}
