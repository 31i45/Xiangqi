# 第三方组件与许可声明

本项目的应用代码使用 MIT 许可证，见根目录 [LICENSE](LICENSE)。随完整包分发的第三方组件如下。

## Pikafish

- **组件**：Pikafish 中国象棋引擎，版本 `Pikafish-2026-09-06`。
- **许可**：GNU General Public License v3.0（GPLv3）。
- **上游来源**：<https://github.com/official-pikafish/Pikafish>
- **对应版本**：<https://github.com/official-pikafish/Pikafish/tree/Pikafish-2026-09-06>
- **对应发布页**：<https://github.com/official-pikafish/Pikafish/releases/tag/Pikafish-2026-09-06>

应用不链接 Pikafish 代码，而是以独立子进程方式通过 UCI 协议调用 `pikafish.exe`。Pikafish 仍按其自身 GPLv3 条款授权，不因随本应用分发而改为 MIT。

完整包在 `engine/pikafish/` 下完整包含 Pikafish 的 `Copying.txt`、`AUTHORS` 与 `NNUE-License.md`，未移除版权与许可信息。本包使用上游未修改的引擎二进制；如需获取对应源代码，请访问上述上游仓库的 `Pikafish-2026-09-06` 标签。若再分发修改过的 Pikafish，须遵守 GPLv3 并提供相应源代码。

## NNUE 权重

- **组件**：Pikafish 配套 NNUE 权重 `pikafish.nnue`。
- **许可**：以 Pikafish 上游随附的 `NNUE-License.md` 为准。

NNUE 权重的授权独立于本应用的 MIT 许可。完整包在 `engine/pikafish/NNUE-License.md` 中保留原始许可文本；源码可从上述 Pikafish 对应标签及其发布资产获取。

## 许可边界

- 应用代码（本仓库 `crates/`、`assets/` 等）：MIT。
- Pikafish 引擎：GPLv3，独立程序，经 UCI 子进程调用。
- NNUE 权重：适用 `NNUE-License.md`。

各许可证条款以随包原文为准。
