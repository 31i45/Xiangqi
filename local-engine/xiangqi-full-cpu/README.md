# 完整包母版：xiangqi-full-cpu

本目录是 Windows x64 完整发布包的母版与说明目录，只包含文档，不包含可执行文件或引擎二进制。

发布时由 CI 构建 `xq-gui`、按 `engine/pikafish/engine.lock` 下载并校验 Pikafish，再把下列文件组装成 `xiangqi-full-cpu/`，最终压缩为 `xiangqi-full-cpu-win64-v0.3.1.zip`。

## 最终包结构

```text
xiangqi-full-cpu/
├─ 中国象棋.exe
├─ 使用说明.txt
├─ LICENSE
├─ THIRD_PARTY_NOTICES.md
└─ engine/
   └─ pikafish/
      ├─ pikafish.exe
      ├─ pikafish.nnue
      ├─ AUTHORS
      ├─ Copying.txt
      └─ NNUE-License.md
```

运行时，程序会在自身目录下查找 `engine/pikafish/pikafish.exe`，因此解压后直接双击 `中国象棋.exe` 即可进行本地人机对弈，无需配置引擎路径。

## 组装流程

1. 在 Windows 上执行 `cargo build --release --locked -p xq-gui`，将产物重命名为 `中国象棋.exe`（版本资源为 0.3.1）。
2. 读取 `engine/pikafish/engine.lock` 中的版本、URL 与 SHA256，下载官方 Pikafish 2026-09-06 归档并校验归档哈希。
3. 解压并校验 `pikafish.exe` 与 `pikafish.nnue` 的 SHA256，连同 `AUTHORS`、`Copying.txt`、`NNUE-License.md` 放入 `engine/pikafish/`。
4. 从本目录复制 `使用说明.txt`，并把根目录 `LICENSE` 与 `THIRD_PARTY_NOTICES.md` 一并放入包根目录。
5. 生成 zip 与 `SHA256SUMS.txt`（覆盖 zip、`中国象棋.exe`、`pikafish.exe`、`pikafish.nnue`、`使用说明.txt`、`LICENSE` 与第三方声明）。
6. 在全新目录解压复验：`--version` 为 0.3.1，人机模式能自动命中引擎并落子。

`SHA256SUMS.txt` 由 CI 生成并作为 Release 附件发布，不放入 zip 内部；其内容覆盖 zip 以及包内全部关键文件。发布工作流会从 `cargo metadata --no-deps` 读取 `xq-gui` 版本，并校验标签必须等于 `v0.3.1`。

## 版本与来源

- 应用版本：0.3.1。
- 引擎：Pikafish `Pikafish-2026-09-06`，来源 <https://github.com/official-pikafish/Pikafish>。
- 引擎许可：GPLv3；NNUE 权重许可见 `NNUE-License.md`。
- 引擎版本、下载地址与哈希以 `engine/pikafish/engine.lock` 为准。

## 不入库内容

以下文件只存在于 CI 产物或本地 `dist/`，**不提交到仓库**：

- `中国象棋.exe`
- `engine/pikafish/pikafish.exe`
- `engine/pikafish/pikafish.nnue`
- 生成的 zip 与 `SHA256SUMS.txt`
- `target/` 与临时组装目录

仓库中只保留本说明、`使用说明.txt`、`PACKAGE_MANIFEST.txt`，以及 `engine/pikafish/` 下的许可文件与 `engine.lock`。

## 分发说明

完整包为绿色版，无需安装、无需管理员权限。`中国象棋.exe` 未做代码签名，可能触发 SmartScreen 提示；请提示用户按 `SHA256SUMS.txt` 校验后再运行。
