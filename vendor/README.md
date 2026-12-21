# vendor

第三方 crate 的源码直接放在这里（含本地修改），不走 crates.io。

- `bwrap-rs/` — 上游 `https://github.com/bramheerink/bwrap-rs`，LGPL-2.1-or-later，
  版本 `0.1.5-alpha`，commit `8659442f885ef6e78d53e144f9e181341f3845b7`，见其 `VENDORED.md`
- `mdt-minecraft/` — 上游 MIT，本地改动见 `mdt-minecraft/VENDORED.md`
- `minecraft-auth/` — 上游 LGPL-3.0-or-later，本地改动见其 `README.md`
- `gpui-renderer-wgpu/` — 上游 Apache-2.0，crates.io 的 `gpui_renderer_wgpu` `0.3.0`
  （zed-industries/gpui 快照）。本地改动在 `src/cosmic_text_system.rs`：位图字形
  不按亚像素偏移栅格化，且每个字形瓦片带上 Minecraft 的阴影副本（四分之一强度、
  右下各一个 font unit，Unifont 因为字形按半个 em 绘制而只走半个 unit）。
  根 `Cargo.toml` 用 `[patch.crates-io]` 固定。
- `gpui-platform-windows/` — 上游 Apache-2.0，crates.io 的 `gpui_platform_windows`
  `0.3.0`。本地改动在 `src/direct_write.rs`：fallback 族同时在内嵌集合与系统集合里
  查（否则中文会被 DirectWrite 换成微软雅黑），内嵌字体不走 DirectWrite 而是用 swash
  栅格化（位图 strike 精确命中、整数像素原点、同一份字形阴影）。
  根 `Cargo.toml` 用 `[patch.crates-io]` 固定。

这两个 crate 是给 `gpui-kit 1.0.0`（`gpui` 0.3.0 一系）打的补丁；`gpui-kit 0.13`
时代对应的是 `gpui-pre-wgpu` / `gpui-pre-windows` 0.3.16，它们的本地改动已移植过去，
旧目录在 git 历史里可取回。

它们的 `.git` 目录曾被导出成 bundle 放在 `.upstream/`；那个目录已经删掉（嵌套 git
仓库在主仓库里只会变成没有内容的 gitlink）。bundle 本身还在 git 历史里，需要时取回：

```sh
rev=$(git log --diff-filter=D --format=%H -1 -- vendor/.upstream/mdt-minecraft.bundle)
git show "$rev^:vendor/.upstream/mdt-minecraft.bundle" > /tmp/mdt-history.bundle
git clone /tmp/mdt-history.bundle /tmp/mdt-history

rev=$(git log --diff-filter=D --format=%H -1 -- vendor/.upstream/minecraft-auth.bundle)
git show "$rev^:vendor/.upstream/minecraft-auth.bundle" > /tmp/auth-history.bundle
git clone /tmp/auth-history.bundle /tmp/auth-history
```

上游 remote 需手动补：

- mdt: <https://github.com/Lavaver/Minecraft-Download-Toolkit>
- auth: <https://github.com/CCBlueX/minecraft-auth-rs>

两个 crate 的 `Cargo.toml` 各自带 `[workspace]`，所以根 `Cargo.toml` 用
`exclude = ["vendor"]` 把它们排除，再按 path 依赖引入。
