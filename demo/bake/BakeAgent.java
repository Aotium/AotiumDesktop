package aotium.demo.bake;

import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.security.ProtectionDomain;

/**
 * 定义捕获 agent：把一个 JVM 里真正交给 defineClass 的字节原样落盘。
 *
 * <h2>为什么需要它</h2>
 * 烘焙要的是「运行时拿到的字节」。用 Fabric 的
 * {@code Knot.getClassByteArray(name, true)} 去问是**不保真**的：
 * <ul>
 *   <li>Mixin 会在**类加载时**改写 mixin 接口本身（把
 *       {@code throw new UnsupportedOperationException("Implemented via mixin")}
 *       换成对目标类上 {@code $md$} 桥方法的调用），这条路拿不到；</li>
 *   <li>实测 vanilla（{@code -Dmixin.debug.export=true}）实际改写过的 396 个类里，
 *       有 277 个（70%）用 getClassByteArray 取到的仍然是原版字节；</li>
 *   <li>{@code net.minecraft.core.MappedRegistry} 的接口注入会整条丢失
 *       （vanilla 46,895 B / 取字节 26,999 B），直接导致
 *       {@code ListenableRegistry.get()} 抛 {@code Unsupported registry}。</li>
 * </ul>
 * JVMTI 的 transformer 在 defineClass 之后、真正定义之前被调用，此时字节已经过
 * Loader 的 AW / ClassTweaker / Mixin / 游戏补丁，正是我们要的东西。
 *
 * <h2>用法</h2>
 * <pre>
 *   java -javaagent:bake-agent.jar=/path/to/outdir \
 *        -Dfabric.gameJarPath=... -cp &lt;烘焙用 classpath&gt; aotium.demo.bake.Bake
 * </pre>
 * 需要 manifest 里带 {@code Premain-Class: aotium.demo.bake.BakeAgent}。
 *
 * <h2>注意</h2>
 * transformer 绝不能改字节（始终 {@code return null}），否则它会变成一次真正的改写，
 * 而这段代码的职责只是旁观。
 */
public final class BakeAgent {

    private BakeAgent() {
    }

    /** 输出目录，来自 {@code -javaagent:...=参数}。 */
    static Path out;

    public static void premain(String args, Instrumentation inst) {
        out = Paths.get(args);
        inst.addTransformer(new ClassFileTransformer() {
            @Override
            public byte[] transform(Module module, ClassLoader loader, String className,
                                    Class<?> classBeingRedefined, ProtectionDomain pd, byte[] buf) {
                if (className == null || buf == null) {
                    return null;
                }
                // JDK 自身与工具链不参与烘焙：它们随 JVM 走，不进 baked 产物，
                // 而且数量巨大（会白白撑大输出目录）。
                //
                // synthetic/args 是例外：Mixin 会给 @ModifyVariable 之类生成
                // Args$N 类，烘后的目标类会直接引用它们。漏掉时启动报
                // NoClassDefFoundError: org/spongepowered/asm/synthetic/args/Args$4。
                boolean syntheticArgs = className.startsWith("org/spongepowered/asm/synthetic/args/");
                if (!syntheticArgs && (className.startsWith("java/")
                        || className.startsWith("jdk/")
                        || className.startsWith("sun/")
                        || className.startsWith("com/sun/")
                        || className.startsWith("org/spongepowered/")
                        || className.startsWith("org/objectweb/asm/")
                        || className.startsWith("net/fabricmc/loader/"))) {
                    return null;
                }
                try {
                    Path f = out.resolve(className + ".class");
                    Files.createDirectories(f.getParent());
                    Files.write(f, buf);
                } catch (Throwable ignored) {
                    // 落盘失败不应该影响加载，文件缺失会在扫尾阶段被发现。
                }
                return null;
            }
        }, false);
    }
}
