# Aotium Desktop

**胆大心细、敢想敢做的 Minecraft: Java Edition 启动器。**

## 许可

GPL-3.0-or-later。其中 `vendor/bwrap-rs` 为 LGPL-2.1-or-later（上游
<https://github.com/bramheerink/bwrap-rs>，版本 `0.1.5-alpha`，commit
`8659442f885ef6e78d53e144f9e181341f3845b7`，仅在 Linux 构建中启用，来源与本地改动见
`vendor/bwrap-rs/VENDORED.md`）；`vendor/mdt-minecraft` 为 MIT，`vendor/minecraft-auth` 为
LGPL-3.0-or-later；`assets/icons` 里 vendor 的像素图标为 MIT（Gerrit Halfmann 的
pixelarticons，来源与版本见 `assets/icons/NOTICE.md`）。完整第三方声明见根目录 `NOTICE`。

## 构建

只支持在 GNU/Linux（glibc）上构建，且只支持 GNU/Linux（glibc）目标。宿主机或
编译目标只要是其他系统或其他 libc（例如 musl），构建脚本会在最早期直接报错退出。

两个内嵌字体（拉丁字母用像素字体，其余字形落到 Unifont）已经生成并提交在
`assets/fonts/`，普通构建不需要额外的字体工具链：

```sh
cargo build -p aotium-gui
```

只有更新字体时才需要重新生成，并把手动生成的产物一并提交：

```sh
python3 -m pip install fonttools
python3 tools/fetch_pixel_font.py
python3 tools/fetch_unifont.py
```

`tools/fetch_unifont.py` 需要系统里有 `fonttosfnt`（Debian 包名相同）。
两个字体各自的来源、许可与改动见 `assets/fonts/NOTICE.md`。
