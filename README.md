# GitBoost

GitBoost 为公开 GitHub 仓库选择可用的 HTTPS 加速线路。仓库里的 `origin` 仍然是 `https://github.com/...`，更换线路时不用修改 remote；GitBoost 写入的规则默认让 push 直连 GitHub。

> GitBoost 只适合加速公开仓库。第三方镜像能够看到仓库路径和传输内容，请勿用它访问私有仓库或传输敏感信息。

## 下载与开始使用

从 [GitHub Releases](https://github.com/DiscoverBox/gitboost/releases) 下载适合当前系统的安装包。第一次使用时，请按 [GitBoost 用户指南](docs/USER_GUIDE.md) 完成安装、路由清单设置和线路确认。

![GitBoost 运行总览](docs/images/guide-overview.png)

## 为什么要做 GitBoost

### 直接使用镜像会修改 remote

很多镜像要求在 clone 时使用镜像地址：

```bash
git clone https://example-mirror.com/https://github.com/owner/repository.git
```

Git 会把 clone 时使用的地址保存到 `remote.origin.url`，具体行为见 [Git clone 文档](https://git-scm.com/docs/git-clone#_description)。镜像失效或更换域名后，已有仓库也要逐个修改 remote。

GitBoost 改用 Git 原生的 [`url.<base>.insteadOf`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-urlbaseinsteadOf) 规则。平时仍然使用原始 GitHub 地址：

```bash
git clone https://github.com/owner/repository.git
```

线路失效时在 GitBoost 中重新检测或切换节点即可，仓库里的 `origin` 不变。

“仅加速清单”沿用 Git `insteadOf` 的 URL 前缀匹配语义，不按仓库身份做精确匹配。例如，加入 `owner/repo` 后，`owner/repo-private` 也可能命中同一条路由。这是当前系统的既定路由特性，不作为待修复问题；如果同一 owner 下存在名称前缀相同且可能包含私有内容的仓库，请不要添加该前缀较短的仓库。

### Claude Code 的 Plugin 也需要访问 GitHub

[Claude Code Marketplace](https://code.claude.com/docs/en/plugin-marketplaces) 支持用 GitHub 的 `owner/repo` 作为来源。例如 [Superpowers Marketplace](https://github.com/obra/superpowers-marketplace) 的安装命令是：

```text
/plugin marketplace add obra/superpowers-marketplace
```

这条命令需要从 GitHub 取得仓库。GitHub 无法稳定访问时，添加 Marketplace、安装 Plugin 和后续更新都可能失败。

开启全局加速，或把对应的公开仓库加入路由清单后，GitBoost 会处理这类 GitHub HTTPS Git 请求。原来的 `owner/repo` 安装方式不用改，其他来源和安装方式见 [Claude Code 官方文档](https://code.claude.com/docs/en/discover-plugins)。

## 系统架构

GitBoost 使用 [Tauri 2](https://v2.tauri.app/) 开发。界面采用 React 19、TypeScript 和 Vite，线路检测、Git 配置和本地数据由 Rust 处理。

```mermaid
flowchart LR
    User["用户"] --> UI["React + TypeScript 界面"]
    UI <-->|"Tauri IPC"| Core["Rust / Tauri 核心"]

    Core --> Route["路由与节点管理"]
    Route --> Catalog["系统节点目录<br/>用户自定义节点"]
    Route --> Probe["HTTP 探测<br/>git ls-remote 检测"]

    Core --> Config["独立 gitboost.gitconfig<br/>include.path 注册"]
    Config --> Git["系统 Git<br/>url.insteadOf 透明重写"]
    Git --> Direct["GitHub 直连"]
    Git --> Mirror["第三方加速线路"]

    Git --> Trace["Git Trace2 事件"]
    Trace --> Core
    Core --> Store["本地设置、健康状态<br/>脱敏使用日志"]
```

GitBoost 不提供代理服务。它只检测第三方线路，并通过独立的 `gitboost.gitconfig` 接入系统 Git。设置、节点状态和脱敏后的使用日志都保存在本机。

## MCP 自动添加公开仓库

在 GitBoost 的“设置”页面开启 MCP 服务后，本机 MCP 客户端可以连接 `http://127.0.0.1:38476/mcp`，并使用 `add_accelerated_repository` 工具。该工具接受 `owner/repository` 或完整 GitHub HTTPS 地址，先通过当前健康线路执行不带用户凭据的匿名 Git 读取；至少一条线路成功后，才会把仓库加入“仅加速清单”。收到 MCP 取消通知，或 GitBoost 退出、在设置中关闭服务时，仍在验证阶段的调用不会新增清单项；服务关闭后，该地址立即停止监听。

以支持远程 MCP 地址配置的客户端为例：

```json
{
  "mcpServers": {
    "gitboost": {
      "url": "http://127.0.0.1:38476/mcp"
    }
  }
}
```

macOS 和 Windows 使用相同的本机地址。工具参数示例：

```json
{
  "repositoryUrl": "openai/codex"
}
```

调用前应先在 GitBoost 中完成线路检测；这个工具只用于已确认公开且至少包含一个提交的仓库，不支持尚无提交、没有 `HEAD` 的空仓库，也不会读取 Token、Cookie、SSH Key 或 Credential Helper。没有健康线路、仓库为空、所有线路均无法匿名读取、仓库已经存在，或当前处于全局加速模式时，调用会返回明确错误并且不会新增清单项。

## 支持的系统

| 系统 | 架构 | 安装包 |
| --- | --- | --- |
| macOS 12 或更高版本 | Apple Silicon（arm64） | `.dmg`、`.app` |
| 64 位 Windows 10/11 | x86_64 | NSIS `.exe`、`.msi` |

当前不提供 Intel Mac、Universal macOS 或 Linux 安装包。Windows 用户需要预先安装 [Git for Windows](https://git-scm.com/download/win)。

> **当前安装包没有正式代码签名。**
>
> macOS 包未使用 Apple Developer ID 证书签名，也未经过 Apple 公证。Windows 包未配置发布者代码签名，可能显示“发布者未知”或触发 SmartScreen。请只从本项目的 [GitHub Releases](https://github.com/DiscoverBox/gitboost/releases) 下载。

### Code signing policy

Windows 安装包默认按未签名软件处理；只有下载的安装包通过 Windows Authenticode 签名验证，才可视为已签名。可在文件“属性”中的“数字签名”页查看签名并确认其有效，或在 PowerShell 中运行 `Get-AuthenticodeSignature -FilePath <安装包路径>`，确认 `Status` 为 `Valid`。请只从本项目的 [GitHub Releases](https://github.com/DiscoverBox/gitboost/releases) 下载。

签名范围、负责人、可验证构建流程和隐私说明见 [Code signing policy](CODE_SIGNING_POLICY.md)。

## 开发与版本发布

### 环境准备

- Node.js 22
- Rust stable 工具链
- npm
- 系统 Git（Windows 使用 Git for Windows）

安装依赖并启动桌面开发环境：

```bash
npm ci
npm run tauri dev
```

### 对比 Iced 原型

Tauri 仍是默认开发和发布入口。Iced 0.14 原型使用 tiny-skia 软件渲染，与 Tauri 共用 Rust 业务核心、MCP 服务和 Trace2 监听。运行原型需要 Rust stable 和 Git 2.32 或更高版本，不需要 Node.js 或 WebView。

**并排对比时使用默认的独立配置。** 在仓库根目录运行以下命令。

```bash
cargo run --release --locked --manifest-path src-iced/Cargo.toml
```

原型将进程内的 `GIT_CONFIG_GLOBAL` 指向应用数据目录 `pro.gitboost.iced/global.gitconfig`。开启加速和恢复配置都只影响独立配置。可以在“设置”刷新线路并测速，在“路由清单”添加公开仓库，开启加速后到“环境诊断”查看地址解析结果。节点检测和下载会访问网络。

在“设置 → 添加节点”中，每行粘贴一个 HTTPS 代理地址，或粘贴 GitBoost 导出的节点 JSON。部分地址被拒绝时，已通过校验的节点仍会保存，弹窗会列出重复数量和失败原因。Windows 和 macOS 还可以在系统文件对话框中选择导入文件和导出位置，在“环境诊断”中选择本地仓库目录。

**需要验证终端里的 Git 时，先从托盘彻底退出 Tauri，再启动系统模式。**

```bash
cargo run --release --locked --manifest-path src-iced/Cargo.toml -- --system-git
```

系统模式和 Tauri 共用 `pro.gitboost.desktop` 数据目录，启动时会重新应用已有的加速设置。更改线路、清单和 MCP 开关也会影响下次运行的 Tauri。两个版本通过文件锁避免并发写入同一配置。旧版本没有这项保护，请勿同时启动。

- 用 `git ls-remote --get-url https://github.com/OWNER/REPO.git` 检查清单内仓库的实际读取地址。该命令只解析地址，不访问远端。要验证 Trace2，可实际执行一次 `git ls-remote https://github.com/OWNER/REPO.git HEAD`，然后查看“使用日志”。只有使用对应配置的 Git 操作才会被监听。
- **退出应用后，已注册的系统 Git 规则会保留。** 如需取消接管，在系统模式的“设置 → 数据与恢复”中选择“恢复 Git 配置”。这会移除 GitBoost 的包含项，保留仓库 remote 和其他 Git 设置。
- MCP 默认关闭，在“设置”中开启。独立模式使用 `http://127.0.0.1:38477/mcp`，系统模式使用 Tauri 的 `http://127.0.0.1:38476/mcp`。
- macOS 和 Windows 上关闭窗口后保留托盘和定时健康检查。左键打开窗口，右键可测速、切换加速或退出。开启“登录时启动”会用 `--background` 在托盘启动当前模式。Iced 启动项独立于 Tauri，请避免两者同时自启接管系统 Git。移动或删除原型程序前请先关闭其启动项。

#### 原生安装与内存对照

测试分支的 [原生对照工作流](.github/workflows/iced-native.yml) 在 Windows x64 和 Apple Silicon 上构建两套 release 程序。Iced 的 NSIS 安装包安装到当前用户的 Programs 目录。macOS 的 DMG 包含可拖入“应用程序”的 .app。两个安装包只用于测试，Windows 未签名，macOS 仅有临时签名，均不参与正式发版。

工作流在临时桌面上从安装目录运行 Iced。内存测试关闭加速、定时健康检查和 MCP。先分别测冷启动、10 次开关和回托盘 60 秒，再从开始菜单或 LaunchServices 打开应用。最后让两个程序同时驻留 2 小时，开始时各开关 10 次，第 30、60、90 分钟各再开关 5 次，每分钟检查托盘。结束后再从托盘打开窗口，并验证卸载保留配置。

两次内存测试之间，工作流用一次性 Iced 配置启用自动线路，通过真实 Git 交替直连和加速浅克隆 `octocat/Hello-World`、`rust-lang/regex`、`DiscoverBox/gitboost` 和 `git/git` 各 3 轮。只读取公开仓库，不检出代码，不推送。`trial.json` 记录耗时、失败、提交和文件树比对、强制终止后的重启及损坏配置恢复情况。中文输入测试通过系统拼音键入 `zhongwen`，空格选词，回车保存。只有节点名称落盘为“中文”才算通过，需单独查看 `ime.status`。托管机网络和输入法组件可能与日常设备不同。

- `comparison.json` 和 `residency.json` 每个阶段记录 7 次采样及中位数。RSS 包含子进程及推定同批启动的 WebKit 服务，跨进程相加可能重复统计共享页。macOS 另记物理内存占用（footprint），Windows 另记进程私有提交量（private）。
- macOS 发送实际鼠标事件，Windows 验证图标已注册并发送托盘鼠标回调。自启测试通过设置界面开关启动项，执行注册表中的命令或加载 LaunchAgent，检查无窗口启动、托盘唤起和取消注册。托管机没有跨重启保留的桌面会话，真实重启登录需要在同一台设备上另验。

### 测试命令

| 命令 | 用途 |
| --- | --- |
| `npm test` | 前端单元测试 |
| `npm run test:scripts` | 版本与发布脚本测试 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | Rust 单元测试 |
| `cargo test --locked --manifest-path src-iced/Cargo.toml` | 共享核心、Iced 交互、节点导入导出与三种窗口尺寸的离屏渲染测试 |
| `npm run test:ui` | Playwright 桌面界面测试 |
| `npm run test:integration` | 使用真实系统节点和 `git ls-remote` 的核心链路集成测试，需要网络 |
| `npm run test:all` | 前端、脚本、Rust 和界面测试；不包含需要网络的集成测试 |

集成测试使用隔离的临时 Git 全局配置，不会修改开发机的 `~/.gitconfig`。

### 构建安装包

在 Apple Silicon Mac 上构建 `.app` 和 `.dmg`：

```bash
npm run build:macos
```

生成的 DMG 还会包含“无法打开时请双击”安装助手。用户把 GitBoost 拖入“应用程序”后，可以运行该助手移除应用的 macOS 隔离标记。

在 64 位 Windows 10/11 上构建 NSIS 和 MSI 安装包：

```powershell
npm ci
npm run build:windows
```

### Release 二进制检查

macOS 和 Windows 的 release profile 均设置 `strip = "symbols"`；Windows MSVC 的 release 可执行文件额外传入 `/DEBUG:NONE`，避免链接器继续生成 PDB 引用。自动构建会检查实际二进制：macOS 仅保留必要的 Mach-O header 符号，Windows 不得携带 COFF 符号表或 CodeView/PDB 引用。运行必需的动态导入和 Windows 链接器元数据仍会保留。去符号只能减少元数据暴露，不会混淆业务代码、隐藏内嵌密钥或阻止反编译。

GitHub Actions 的 **Native builds** workflow 在 `main` 上相关代码变更时运行，也支持手动触发。通过测试、安装包构建及二进制检查后，可从 **Artifacts → GitBoost-macos-arm64 / GitBoost-windows-x64** 下载安装包和 `native-report.json`，保留 7 天。macOS 额外检查 app 严格签名与 DMG 完整性。正式发布仍生成 Draft Release，检查通过后再发布。

BLA 注入脚本 `scripts/bla-native.mjs` 仅保留为手动实验工具，不再参与自动构建或正式发布；原因和实测范围见[三样本反编译对照](docs/protection-audit.md)。发布产物检查会拒绝包含 BLA section 的文件。macOS 使用 ad hoc 签名，不含 Apple Developer ID 签名或公证；Windows 未配置 Authenticode 签名。上述检查不覆盖完整 GUI 与代理功能。

另有独立的[单函数 LLVM 混淆实验](docs/ollvm-audit.md)：使用免费开源 LLVM pass 变换一个真实业务函数，记录 Mac/Windows 对照结果、功能验证和复现步骤。它未接入普通构建或正式发布，不能视为已经获得强逆向保护。

### 版本管理与发布

`package.json` 是应用版本的唯一来源。设置开发版本：

```bash
npm run version:set -- 0.3.0-dev.0
```

正式发布前，确认当前分支是 `main`、工作区没有未提交修改，并已与 `origin/main` 同步：

```bash
npm run release -- 0.3.0
```

脚本会检查仓库状态、更新版本、创建发布提交和 annotated tag，再原子推送 `main` 与 tag。GitHub Actions 随后构建 macOS 和 Windows 安装包，并创建 Draft Release。检查安装包后，还需要在 GitHub 上手动发布。

## 参与项目

问题和建议请提交到 [GitHub Issues](https://github.com/DiscoverBox/gitboost/issues)：

- 提供镜像来源时，请附上服务名称、公开主页或来源地址、可供验证的 GitHub HTTPS 示例、使用限制和已知风险。候选线路会经过真实的 `git ls-remote` 检测。
- 提交 Bug 时，请写明操作系统、GitBoost 版本、复现步骤、预期结果和实际结果。线路或 Git 配置问题可以附上“环境诊断”生成的脱敏报告。不要提交 Token、私有仓库地址或其他敏感信息。
- 提交代码时，请保持改动聚焦，并为新增或修复的行为补充测试。

## License

本项目采用 [**GNU General Public License v3.0（GPL-3.0）**](LICENSE) 开源。
