#!/bin/sh
# 用 demo 的 FabricLauncher 真启动游戏，可选同时训练 AOT cache。
#
# 需要（环境变量）：
#   JAVA     JDK 28 的 java
#   LOADER   fabric-loader / sponge-mixin / asm / mixinextras（冒号分隔）
#   LIBS     Minecraft 依赖库
#   NATIVES  lwjgl 的 *-natives-linux.jar
#   GAME     client.jar
#   BAKED    烘焙产物（baked 目录或 baked.jar，排在 mod jar 之前）
#   MODS     mod jar（必须留在 classpath 上：META-INF/services、assets 还在里面）
#   GD       gameDir，AD assetsDir，AI assetIndex
#
# 追加参数会原样传给 Minecraft。训练 cache 时加：
#   -XX:AOTCacheOutput=xxx.aot -Daotium.exitAfter=40 [-Daotium.preload=1]
#
# 如果包里含 Sodium，装配 JVM 还必须是：
#   -XX:+UnlockDiagnosticVMOptions -XX:+AOTStreamableObjects
# 因为 Sodium 会把 sun.util.locale.BaseLocale 的缓存撑到 262,160 B 的 CHM 节点数组，
# 而 AOTMappedHeapWriter 默认拒绝任何 > 256 KiB 的对象（见 docs/画饼（TODO）5.1）。
set -eu

: "${JAVA:?}" "${LOADER:?}" "${LIBS:?}" "${NATIVES:?}" "${GAME:?}" "${BAKED:?}" "${MODS:?}" "${GD:?}" "${AD:?}" "${AI:?}"
HERE=$(cd "$(dirname "$0")" && pwd)
BUILD="$HERE/../../build/demo"
mkdir -p "$BUILD/launch"

javac -cp "$LOADER" -d "$BUILD/launch" "$HERE/AotiumLauncher.java" "$HERE/LaunchGame.java"

exec "$JAVA" -Xmx2g "$@" \
  -Dfabric.gameJarPath="$GAME" \
  -cp "$BUILD/launch:$BAKED:$GAME:$LIBS:$NATIVES:$LOADER:$MODS" \
  aotium.demo.launch.LaunchGame \
  --gameDir "$GD" --assetsDir "$AD" --assetIndex "$AI" \
  --username Player --uuid 00000000000000000000000000000000 \
  --accessToken 0 --clientId 0 --xuid 0 --userType legacy \
  --version 26.3 --versionType release --width 1280 --height 720
