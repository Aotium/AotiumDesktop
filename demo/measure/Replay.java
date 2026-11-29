package aotium.demo.measure;

import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.security.CodeSource;
import java.security.SecureClassLoader;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;

/**
 * 类加载段的可重复测量台：同一批类，用三种装载方式 × 有/无 AOT cache 跑。
 *
 * <p>它不启动游戏，只做「加载 + 链接 + 强制解析」，因此可以干净地隔离出
 * 「loader 类型」和「AOT cache」这两个变量：
 *
 * <pre>
 *   java -cp replay.jar aotium.demo.measure.Replay app  &lt;jarDir&gt; classes.txt
 *   java -cp replay.jar -XX:AOTMode=record -XX:AOTConfiguration=t.aot \
 *        aotium.demo.measure.Replay app &lt;jarDir&gt; classes.txt
 *   java -cp replay.jar -XX:AOTMode=create -XX:AOTConfiguration=t.aot \
 *        -XX:AOTCache=c.aot -version
 *   java -cp replay.jar -XX:AOTCache=c.aot aotium.demo.measure.Replay app &lt;jarDir&gt; classes.txt
 * </pre>
 *
 * <h2>三种模式</h2>
 * <ul>
 *   <li>{@code app}  —— 类全在 app classpath 上，由内置 loader 定义。这是唯一能吃到 AOT 的形式。</li>
 *   <li>{@code url}  —— 一个 {@link URLClassLoader} 装下所有 jar。
 *       上游 leyden#135 只认「直接实例化的 URLClassLoader + 磁盘 jar」，但归档阶段会因为
 *       {@code URLClassPath$JarLoader.base} 恒为 {@code jar:file:…!/} 被
 *       {@code AOTOopChecker} 拒绝（exit 1，不降级），所以这条路在真实包上不可用。</li>
 *   <li>{@code knot} —— 复刻 Fabric Knot 的行为（自己读 jar、自己 defineClass、
 *       带 jar 的 {@link CodeSource}）。它就是「自定义 loader」的代表：
 *       类一个也进不了 cache，实测 48k 类下收益 −3.8%。</li>
 * </ul>
 *
 * <h2>注意</h2>
 * AOT 的 {@code -XX:AOTMode=create} 不接受 classpath 里的**非空目录**，
 * 所以 {@code <jarDir>} 里的东西必须是 jar；类清单单独用文本文件给。
 */
public final class Replay {

    private Replay() {
    }

    public static void main(String[] args) throws Exception {
        String mode = args[0];
        Path jarDir = Paths.get(args[1]);
        List<String> names = Files.readAllLines(Paths.get(args[2]));

        List<Path> jars = new ArrayList<>();
        try (DirectoryStream<Path> ds = Files.newDirectoryStream(jarDir, "*.jar")) {
            for (Path p : ds) {
                jars.add(p);
            }
        }
        Collections.sort(jars);

        ClassLoader app = ClassLoader.getSystemClassLoader();
        ClassLoader platform = app.getParent();

        long t0 = System.nanoTime();
        ClassLoader cl = switch (mode) {
            // 类由内置 loader 定义：唯一能进 AOT cache 的形态。
            case "app" -> app;
            // 直接实例化的 URLClassLoader（父必须是内置 loader），复刻 leyden#135 的门槛。
            case "url" -> new URLClassLoader(toUrls(jars), platform);
            // 模拟 Knot：自己读 jar、自己 defineClass、CodeSource 指向 jar。
            case "knot" -> new MiniKnot(jars, platform);
            default -> throw new IllegalArgumentException("mode: app | url | knot");
        };

        List<Class<?>> loaded = new ArrayList<>(names.size());
        int fail = 0;
        for (String n : names) {
            try {
                loaded.add(Class.forName(n, false, cl));
            } catch (Throwable t) {
                fail++;
            }
        }
        long loadMs = (System.nanoTime() - t0) / 1_000_000;

        // 强制解析常量池（走反射会触发方法/字段描述的解析），把「链接」也算进去。
        long t1 = System.nanoTime();
        int resolved = 0;
        for (Class<?> c : loaded) {
            try {
                c.getDeclaredMethods();
                c.getDeclaredFields();
                resolved++;
            } catch (Throwable ignored) {
            }
        }
        long resolveMs = (System.nanoTime() - t1) / 1_000_000;

        System.out.printf("RESULT mode=%s jars=%d tried=%d loaded=%d failed=%d resolved=%d "
                        + "loadMs=%d resolveMs=%d%n",
                mode, jars.size(), names.size(), loaded.size(), fail, resolved, loadMs, resolveMs);
    }

    private static URL[] toUrls(List<Path> jars) {
        URL[] urls = new URL[jars.size()];
        for (int i = 0; i < jars.size(); i++) {
            try {
                urls[i] = jars.get(i).toUri().toURL();
            } catch (Exception e) {
                throw new RuntimeException(e);
            }
        }
        return urls;
    }

    /** 复刻 Knot 的装载方式：一次建索引，之后按类名 define。 */
    static final class MiniKnot extends SecureClassLoader {

        private final Map<String, Object[]> index = new HashMap<>();

        MiniKnot(List<Path> jars, ClassLoader parent) throws IOException {
            super("miniknot", parent);
            for (Path jar : jars) {
                try (JarFile jf = new JarFile(jar.toFile())) {
                    for (JarEntry e : Collections.list(jf.entries())) {
                        if (!e.getName().endsWith(".class")) {
                            continue;
                        }
                        try (InputStream in = jf.getInputStream(e)) {
                            index.putIfAbsent(e.getName(), new Object[]{jar, in.readAllBytes()});
                        }
                    }
                }
            }
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            Object[] hit = index.get(name.replace('.', '/') + ".class");
            if (hit == null) {
                throw new ClassNotFoundException(name);
            }
            byte[] bytes = (byte[]) hit[1];
            try {
                CodeSource cs = new CodeSource(((Path) hit[0]).toUri().toURL(),
                        (java.security.cert.Certificate[]) null);
                return defineClass(name, bytes, 0, bytes.length, cs);
            } catch (Exception e) {
                throw new ClassNotFoundException(name, e);
            }
        }
    }
}
