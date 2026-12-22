# MikageArt3m1s

[Alphaly2K/art3m1s-core](https://github.com/Alphaly2K/art3m1s-core) 的 fork，为 [Mikage](https://github.com/Mikage-Next/Mikage-Next) 提供 Artemis Engine 支持。只保留 Artemis 部分，其他引擎由 Mikage 各自的 fork 负责。

```bash
cargo check --all-targets
./scripts/test-all.sh
```

Apple 平台使用 Metal，Linux 使用 Vulkan（用于无窗口测试），GL 需手动启用 `gl-backend`。

接口文档见 [doc/HOST_INTEGRATION.md](doc/HOST_INTEGRATION.md) 和 [doc/FFI_REFERENCE.md](doc/FFI_REFERENCE.md)，沿用上游原文，其中关于其他引擎的章节不适用于本仓库。与上游的差异见 [MIKAGE.md](MIKAGE.md)。

许可证：MPL-2.0；`crates/pf8` 为 MIT，Mikage 新增的文件为 GPL-3.0-or-later（见文件头）。
