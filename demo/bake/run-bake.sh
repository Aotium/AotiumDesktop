#!/bin/sh
# 烘焙一次整合包：让真 Fabric Loader 把字节变换好，再用 agent 把 defineClass 的字节抄下来。
#
# 需要（全部请给绝对路径）：
#   JAVA    JDK 28（带 AOT 支持）的 java
#   LOADER  fabric-loader / sponge-mixin / asm / mixinextras 的 jar（冒号分隔）
#   LIBS    Minecraft 依赖库（piston-meta 里 libraries 的 artifact，冒号分隔）
#   GAME    client.jar
#   JARDIR  放 mods 的目录（loader 从这里读 mod）
#   OUT     输出目录（会被清空重建）
#
# 说明：
#   26.x 的 client.jar 未混淆，不需要 intermediary；1.14–1.21.x 要先做 official→intermediary
#   重映射，并把该版本的 intermediary 放进 classpath（26.x 放进去反而会让 Class Tweaker 报错）。
set -eu

: "${JAVA:?}" "${LOADER:?}" "${LIBS:?}" "${GAME:?}" "${JARDIR:?}" "${OUT:?}"
HERE=$(cd "$(dirname "$0")" && pwd)
BUILD="$HERE/../../build/demo"
JARTOOL="$(dirname "$JAVA")/jar"
mkdir -p "$BUILD/bake"
rm -rf "$OUT"; mkdir -p "$OUT"

javac -cp "$LOADER" -d "$BUILD/bake" "$HERE/BakeAgent.java" "$HERE/Bake.java"

# agent 的 manifest 必须带 Premain-Class
printf 'Manifest-Version: 1.0\r\nPremain-Class: aotium.demo.bake.BakeAgent\r\nCan-Retransform-Classes: false\r\n\r\n' \
  > "$BUILD/bake/MANIFEST.MF"
"$JARTOOL" --create --file "$BUILD/bake-agent.jar" --manifest "$BUILD/bake/MANIFEST.MF" \
  -C "$BUILD/bake" .
rm -f "$BUILD/bake/MANIFEST.MF"

# cwd 固定成 gameDir，和真实启动保持一致（AOT 记录会按 cwd 折算相对路径）
cd "$JARDIR/.."
exec "$JAVA" -Xmx5g \
  -javaagent:"$BUILD/bake-agent.jar=$OUT" \
  -Dfabric.gameJarPath="$GAME" \
  -cp "$BUILD/bake:$GAME:$LIBS:$LOADER" \
  aotium.demo.bake.Bake "$OUT"
