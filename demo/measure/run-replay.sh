#!/bin/sh
# 类加载段 A/B：同一批类、三种 loader、有/无 AOT cache。
#
# 需要：
#   JAVA   JDK 28
#   JARDIR 只放 jar 的目录（client / 库 / 烘焙产物 / mod，全都要是 jar）
#   CLASSES 类名清单（每行一个，可用 unzip -l | grep .class 生成）
#
# 用法：
#   demo/measure/run-replay.sh app            # 无 cache 基线
#   demo/measure/run-replay.sh knot           # 自定义 loader（AOT 拿不到收益）
#   AOT=1 demo/measure/run-replay.sh app      # 走 record/create/生产 三步
set -eu

: "${JAVA:?}" "${JARDIR:?}" "${CLASSES:?}"
MODE=${1:-app}
HERE=$(cd "$(dirname "$0")" && pwd)
BUILD="$HERE/../../build/demo"
mkdir -p "$BUILD/measure"
javac -d "$BUILD/measure" "$HERE/Replay.java"
CP="$BUILD/measure"

case "${AOT:-0}" in
  1)
    "$JAVA" -Xmx8g -cp "$CP" -XX:AOTMode=record \
      -XX:AOTConfiguration="$BUILD/t.aot" \
      aotium.demo.measure.Replay "$MODE" "$JARDIR" "$CLASSES"
    "$JAVA" -Xmx8g -cp "$CP" -XX:AOTMode=create \
      -XX:AOTConfiguration="$BUILD/t.aot" -XX:AOTCache="$BUILD/c.aot" -version
    exec "$JAVA" -Xmx8g -cp "$CP" -XX:AOTCache="$BUILD/c.aot" \
      aotium.demo.measure.Replay "$MODE" "$JARDIR" "$CLASSES"
    ;;
  *)
    exec "$JAVA" -Xmx8g -cp "$CP" \
      aotium.demo.measure.Replay "$MODE" "$JARDIR" "$CLASSES"
    ;;
esac
