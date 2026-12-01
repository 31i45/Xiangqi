# 维护指南

本文说明版本发布、完整包组装、引擎升级、依赖更新、代码签名与仓库卫生的约定。

## 版本与标签

采用语义化版本（SemVer）：`MAJOR.MINOR.PATCH`。

- 不兼容的用户可见变更 → `MAJOR`。
- 向后兼容的功能新增 → `MINOR`。
- 向后兼容的修复 → `PATCH`。

版本号以 `crates/xq-gui/Cargo.toml` 的 `package.version` 为准。发布时：

1. 修改该版本号并同步 `Cargo.lock`，用 `cargo metadata --locked --no-deps --format-version 1` 确认 `xq-gui` 版本正确。
2. `build.rs` 会自动把同一版本写入 exe 的 `ProductVersion` / `FileVersion`，无需另改。
3. 更新 `CHANGELOG.md`，并同步 `README.md`、`local-engine/xiangqi-full-cpu/` 下说明中的版本号与资产名。
4. 提交后打标签 `vX.Y.Z`（例如 `v0.3.1`），标签指向该 Release 的提交。
5. 已发布的标签不移动、不复用；需要修正时发布新的补丁版本。

## 发布检查清单

在干净工作区按顺序执行：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo build --release --locked -p xq-gui
```

然后：

1. 按 `engine/pikafish/engine.lock` 下载 Pikafish，校验归档 SHA256，解压并再次校验 `pikafish.exe` 与 `pikafish.nnue`。
2. 本地组装完整包，确认目录结构与 `local-engine/xiangqi-full-cpu/PACKAGE_MANIFEST.txt` 一致：`中国象棋.exe`、`使用说明.txt`、`LICENSE`、`THIRD_PARTY_NOTICES.md`，以及 `engine/pikafish/` 下的引擎、权重与许可文件。
3. 运行 `中国象棋.exe --version`，确认输出为 `0.3.1`，与 `Cargo.toml`、`Cargo.lock` 及标签 `v0.3.1` 一致。
4. 启动人机对局，确认自动命中随包引擎且 AI 能正常落子。
5. 推送 `v0.3.1` 标签。发布工作流从 `cargo metadata --no-deps` 读取 `xq-gui` 版本并校验标签必须等于 `v0.3.1`，不一致会拒绝发布；等待工作流完成。
6. 核对 Release 资产：`xiangqi-full-cpu-win64-v0.3.1.zip` 与 `SHA256SUMS.txt`；`SHA256SUMS.txt` 作为 Release 附件，覆盖 zip、exe、`pikafish.exe`、`pikafish.nnue`、`使用说明.txt`、`LICENSE` 与 `THIRD_PARTY_NOTICES.md`。
7. 在全新临时目录重新下载 zip，按 `SHA256SUMS.txt` 校验后解压运行，完成一次人机走子。
8. 核对 Release 说明包含版本、功能摘要、未签名/SmartScreen 提示、SHA256 校验方法与已知限制。
9. 清理本地 `target/` 与临时 `dist/`，确认工作树无构建产物。

## Pikafish 升级流程

引擎版本、下载地址与哈希集中记录在 `engine/pikafish/engine.lock`。

1. 从 Pikafish 官方 Release 选定新版本，记录归档 URL 与 SHA256。
2. 更新 `engine.lock` 中的版本、URL 与归档 SHA256。
3. 下载归档并用 `Get-FileHash -Algorithm SHA256` 校验。
4. 解压后计算官方 Windows 可执行文件（归档内通常为 `Pikafish-Windows-x86-64-universal.exe`，包内重命名为 `pikafish.exe`）与 `pikafish.nnue` 的 SHA256，并把文件名与哈希写入 `engine.lock`。
5. 运行 `uci` 握手，确认 `id name` 与版本一致并返回 `uciok`。
6. 同步更新 `THIRD_PARTY_NOTICES.md` 中的版本、标签与来源链接；必要时在 `CHANGELOG.md` 记录。
7. 重新运行发布工作流，确认完整包可复现、引擎可被自动命中。

哈希不一致时以官方归档为准，并记录差异原因；不要跳过校验直接打包。

## 依赖更新

- 使用 `cargo update` 更新 `Cargo.lock`；如需指定包，使用 `cargo update -p <crate>`。
- 更新后必须重跑格式、clippy、全量测试与 release 构建。
- 关注依赖的许可证变化与安全公告；不引入仅用于一次操作的新依赖。
- GitHub Actions 中的第三方 action 固定到具体版本；优先使用 runner 自带工具（如 `gh`）。
- 不提交 `target/`、临时文件或本地路径配置。

## 代码签名接入计划

当前 `中国象棋.exe` **未签名**，会触发 SmartScreen 提示。后续接入计划：

1. 取得代码签名证书（OV/EV），导出为 PFX。
2. 将 PFX 的 Base64 内容放入 GitHub Secrets（例如 `WINDOWS_CERT_PFX_BASE64`），密码放入另一 Secret（例如 `WINDOWS_CERT_PASSWORD`）。
3. 工作流在构建后、打包与计算 SHA256 之前，将 PFX 解码到临时目录，使用 Windows SDK 的 `signtool` 签名：

```text
signtool sign /f <pfx> /p <password> /fd sha256 /tr <timestamp-url> /td sha256 中国象棋.exe
```

4. 签名后立即删除临时 PFX，并在日志中避免输出证书或密码。
5. 先签名 exe，再生成 zip 与 `SHA256SUMS.txt`，确保校验和对应已签名文件。
6. 确认签名有效后，才能从 README 与 Release 说明中移除「未签名」提示。

PFX、密码与时间戳服务凭据**绝不入仓**，也不写入任何提交或文档。

## 待办

- 接入代码签名证书，按「代码签名接入计划」完成签名后移除未签名提示。
- 升级 Pikafish，并同步更新 `engine/pikafish/engine.lock` 中的版本、下载地址、归档大小与各项 SHA256。
- 定期更新依赖（`cargo update`），更新后复跑格式、clippy、全量测试与 release 构建。
- 使用 NVDA 与 Windows 讲述人完成读屏器实际发声的人工确认，确认前不得宣称已完整支持读屏器。

## 仓库卫生

- `.gitignore` 必须覆盖 `target/`、`dist/`、`*.zip`、`artifacts/`、`.screenshots/`、`.trae/`。
- 引擎二进制与 NNUE 权重不入库；`engine/pikafish/` 下仅保留 `AUTHORS`、`Copying.txt`、`NNUE-License.md` 与 `engine.lock`。
- 发布包中的 `中国象棋.exe` 由 CI 生成，不提交仓库。
- 不提交证书、密钥、令牌、个人路径与截图。
- 发布前检查 `git status` 与文件列表，确认公开仓库只含构建与发布所需的最小文件集。

## Release 失败处理

- 手动触发（`workflow_dispatch`）只构建并上传工作流产物，不创建 Release，可用于演练。
- 标签工作流在创建 Release 前失败：修复问题后重新运行；若标签尚未产生有效 Release，可删除并重新打同一标签。
- Release 已创建但资产缺失或校验失败：优先修复后重新上传；若资产已对外发布且内容错误，不要静默覆盖，应删除该 Release 与标签，修正后重新发布，或改发补丁版本。
- 不覆盖已发布版本的资产内容；任何修复都应有新的 SHA256 与明确的发布说明。
