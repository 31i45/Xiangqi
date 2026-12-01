# 中国象棋

本地人机中国象棋桌面应用，使用 Rust 与 egui 实现，面向 Windows 10/11 x64。无需账号、无需联网即可对弈；完整包内置真实 Pikafish 引擎与 NNUE 权重，解压后双击即可运行。

## 功能

- **对局模式**：本地双人；人机 L1–L8 八档，全部由真实 Pikafish 按搜索预算控制强弱，不使用随机送子或内置弱引擎冒充。
- **时间制**：不限时、超快棋 3+2、快棋 10+5、慢棋 30+10，以及 1–180 分钟、0–60 秒加秒的自定义时间制。
- **棋谱与复盘**：标准中文记谱、棋谱窗口、点击着法复盘、后台分析、复盘子力差曲线，以及棋谱文本导入导出与中文记谱复制。
- **局面工具**：FEN 导入（`--fen` 或自定义起始局面）、复制当前 FEN、常用让子预设（黑方少双马、少双车、少车马炮）、可视化摆棋并校验局面合法性。
- **对局辅助**：评估条、引擎最佳着提示、翻转棋盘、悔棋、认输、提和、被吃子与子力差展示、低时提醒。
- **界面与声音**：木纹、水墨、高对比三套主题；落子/吃子音效、0–100 音量调节与试听。
- **偏好与恢复**：记住上次模式、AI 执方、棋力、时间制、窗口尺寸与最大化状态；每步自动保存恢复点，异常退出后可恢复。
- **引擎可靠性**：引擎连接状态实时刷新；连续故障时暂停对局并冻结计时，可重连、更换引擎或认输，不会静默切换到弱引擎。

## 系统要求

- Windows 10 / Windows 11，x64。
- 完整包为绿色版：无需安装，无需管理员权限，无需单独安装引擎。

## 下载即用

当前版本：**0.3.1**。

1. 从 GitHub Releases 下载 `xiangqi-full-cpu-win64-v0.3.1.zip`。
2. 解压到任意可写目录（例如 `D:\Xiangqi`）。
3. 双击 `中国象棋.exe` 启动。首次启动为本地对弈，之后恢复上次的本地/人机设置。

完整包内已包含 `engine/pikafish/` 下的 Pikafish 可执行文件与 NNUE 权重，人机模式可直接开始。

## 校验下载文件

Release 同时提供 `SHA256SUMS.txt`，其中至少包含 zip、`中国象棋.exe` 与 `pikafish.exe` 的 SHA256。下载后可任选一种方式计算并对照：

PowerShell：

```powershell
Get-FileHash .\xiangqi-full-cpu-win64-v0.3.1.zip -Algorithm SHA256
```

cmd：

```bat
certutil -hashfile xiangqi-full-cpu-win64-v0.3.1.zip SHA256
```

校验解压后的 `中国象棋.exe` 时，把命令中的文件名替换为 `中国象棋.exe`。哈希不区分大小写。

## 未签名说明

本版本的 `中国象棋.exe` 未做代码签名，Windows SmartScreen 可能提示「Windows 已保护你的电脑」。如确认文件来自本仓库 Release 且 SHA256 与 `SHA256SUMS.txt` 一致，可点击「更多信息」→「仍要运行」。

请以 SHA256 校验和公开源码为准；不要运行来源不明的副本。

## 源码构建

需要：

- Rust 1.85 或更高版本（项目使用 edition 2024）。
- MSVC 工具链（`stable-x86_64-pc-windows-msvc`）。

```powershell
# 构建 release 版 GUI
cargo build --release -p xq-gui

# 直接运行
cargo run -p xq-gui --release

# 工作区全量测试（含所有 feature）
cargo test --workspace --all-features
```

真实引擎相关测试在未配置引擎时会自动跳过，不会导致测试失败。

源码仓库不包含 Pikafish 二进制与 NNUE 权重。开发者可设置 `XQ_PIKAFISH_BIN` 指向本机 `pikafish.exe`，或把引擎放到程序同目录的 `engine/pikafish/` 下；仅本地双人模式不需要引擎。

## 引擎

运行时按以下顺序查找 Pikafish：

1. 配置中的引擎路径（界面设置/偏好）。
2. 环境变量 `XQ_PIKAFISH_BIN`。
3. 程序同目录及其上级目录中的 `engine/pikafish/`（完整包即此布局）。
4. 系统 `PATH`。

完整包内置 **Pikafish 2026-09-06** 与配套 NNUE 权重。应用通过 UCI 协议以子进程方式调用引擎，不链接其代码。源码仓库不提交引擎二进制与权重。

## 配置与数据

偏好、上次对局设置、窗口状态、残局进度、恢复点与棋谱默认保存在：

```text
%APPDATA%\xq-gui
```

可通过环境变量 `XQ_GUI_CONFIG_DIR` 指定其他目录，此时以上数据统一写入该目录。程序不会向安装目录写入用户数据，移动或删除程序目录不会影响已有配置（除非同时删除了配置目录）。

## 联机说明

界面中存在 LAN/联机入口，但其可用性依赖可达的主机或服务端，且中继未做加固。联机不在本版本的支持承诺内；主要使用路径为本地双人对弈与人机对弈。

## 命令行参数

```text
xq-gui [--fen "<完整FEN>"] [--mode local|ai|puzzle|lan] [--theme wood|ink|contrast] [-h|--help] [--version]
```

- `--fen <FEN>`：以指定完整 FEN 作为起始局面。
- `--mode local|ai|puzzle|lan`：本次启动的模式；显式指定时优先于上次设置。
- `--theme wood|ink|contrast`：本次启动的主题覆盖，不写入偏好。
- `-h` / `--help`：显示用法并退出。
- `--version`：显示版本并退出。

未指定 `--mode` 时，程序自动恢复上次的本地/人机模式与设置。完整包中可执行文件名为 `中国象棋.exe`，参数相同。

## 目录结构

```text
Xiangqi/
├─ assets/                          图标等静态资源
├─ crates/                          Rust 工作区
│  ├─ xq-core/                      棋盘、规则、FEN 与中文记谱
│  ├─ xq-ai/                        Pikafish 子进程与棋力档位
│  ├─ xq-play/                      对局、计时、复盘与恢复
│  ├─ xq-gui/                       egui 桌面界面与发布程序
│  └─ ...                           其他支撑 crate
├─ engine/pikafish/                 引擎许可文件与 engine.lock（二进制不入库）
├─ local-engine/xiangqi-full-cpu/   完整包母版与终端用户说明
├─ Cargo.toml
├─ Cargo.lock
└─ rustfmt.toml
```

## 已知限制

本地双人与人机对弈已达到可公开发布的基本完成度；以下为仍存在的限制与未完成项，请按此预期使用。

- 裁判不可判定区采取保守裁决，极少数复杂长将/长捉等边界可能与正式规则存在差异。
- 联机为实验性功能：中继未加固、断线重连未完善，不在本版本的支持承诺内。
- 仅支持 Windows（x64），未提供其他平台构建。
- `中国象棋.exe` 未做代码签名，首次运行可能触发 SmartScreen 提示。
- 已提供无障碍标签与键盘操作，但 NVDA/讲述人的真实发声效果尚未经过人工确认。
- 无安装器与自动更新，升级方式为下载新完整包并替换。

## 路线图

近期：接入代码签名证书、升级 Pikafish 并同步 `engine.lock`、定期更新依赖、用 NVDA 与 Windows 讲述人完成读屏人工确认。

中长期：联机内核收敛 → 互联网直连 → 去中心中继与发现 → 远端引擎 → 指导模式 → 无账号信任体系。完整产品愿景、能力矩阵、差距与里程碑见 [ROADMAP.md](ROADMAP.md)。

## 许可

应用代码使用 MIT 许可证，见 [LICENSE](LICENSE)。

随包分发的 Pikafish 引擎使用 GPLv3，NNUE 权重适用其自带许可；相关说明与源码获取方式见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
