# GitBoost

GitBoost 为公开 GitHub 仓库选择可用的 HTTPS 加速线路。仓库里的 `origin` 仍然是 `https://github.com/...`，更换线路时不用修改 remote；GitBoost 写入的规则默认让 push 直连 GitHub。

> “仅加速清单”默认开启“自动发现公开仓库”。开启加速后，第三方节点可能通过匿名检测获知清单外的仓库名称，包括私有仓库名称。若需保密，请先在“设置 → 加速规则”中关闭自动发现，只添加公开仓库。第三方节点能看到经它加速的仓库路径和传输内容。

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

### 智能重试

智能重试默认关闭。开启加速后，在“设置”中确认终端接入并重开终端，保持桌面端运行。已接入的普通 `git clone` 和显式 `gitboost clone` 共用同一套规则。镜像持续 30 秒低于 50 KiB/s 或传输中断时，最多尝试 3 个不同的节点，最后可尝试一次 GitHub 直连。每次都从头下载。按 Ctrl+C 可取消，检出失败时保留仓库。

请只加速公开仓库。全局模式和自动发现可能向第三方暴露路径。关闭自动发现后，智能克隆按完整清单匹配，其他 Git 操作仍按原生前缀规则处理。复杂参数、SSH、已有目标目录、fetch、pull、push 以及未接入的客户端不自动重试。卸载前请在设置中恢复 Git 配置。详见[终端接入、隐私和恢复](docs/USER_GUIDE.md#智能重试默认关闭)。

“仅加速清单”沿用 Git `insteadOf` 的 URL 前缀匹配语义，不按仓库身份做精确匹配。例如，加入 `owner/repo` 后，`owner/repo-private` 也可能命中同一条路由。这是当前系统的既定路由特性，不作为待修复问题；如果同一 owner 下存在名称前缀相同且可能包含私有内容的仓库，请不要添加该前缀较短的仓库。

### Claude Code 的 Plugin 也需要访问 GitHub

[Claude Code Marketplace](https://code.claude.com/docs/en/plugin-marketplaces) 支持用 GitHub 的 `owner/repo` 作为来源。例如 [Superpowers Marketplace](https://github.com/obra/superpowers-marketplace) 的安装命令是：

```text
/plugin marketplace add obra/superpowers-marketplace
```

这条命令需要从 GitHub 取得仓库。GitHub 无法稳定访问时，添加 Marketplace、安装 Plugin 和后续更新都可能失败。

开启加速后，GitBoost 默认会自动发现这类可匿名读取的公开仓库。关闭自动发现时，可以把对应的公开仓库加入路由清单。原来的 `owner/repo` 安装方式不用改，其他来源和安装方式见 [Claude Code 官方文档](https://code.claude.com/docs/en/discover-plugins)。

## 系统架构

GitBoost 使用 Rust 和 [Iced 0.14](https://iced.rs/) 构建原生桌面界面，通过 tiny-skia 软件渲染。界面直接调用 Rust 业务核心，不依赖 WebView 或前端构建工具。

```mermaid
flowchart LR
    User["用户"] --> UI["Iced 桌面界面"]
    UI <-->|"消息与异步任务"| Core["Rust 业务核心"]

    Core --> Route["路由与节点管理"]
    Route --> Catalog["系统节点目录<br/>用户自定义节点"]
    Route --> Probe["HTTP 探测<br/>git ls-remote 检测"]

    Core --> Config["独立 gitboost.gitconfig<br/>include.path 注册"]
    Config --> Git["系统 Git<br/>url.insteadOf 透明重写"]
    Git --> Direct["GitHub 直连"]
    Git --> Mirror["第三方加速线路"]
    Git -->|"清单外的 HTTPS 读取"| Discovery["本机自动发现"]
    Discovery -->|"可匿名读取，302"| Mirror
    Discovery -->|"无法确认，302"| Direct

    Git --> Trace["Git Trace2 事件"]
    Trace --> Core
    Core --> Store["本地设置、健康状态<br/>脱敏使用日志"]
```

GitBoost 通过独立的 `gitboost.gitconfig` 接入系统 Git。开启自动发现后，本机服务通过当前节点匿名探测仓库，通常缓存 5 分钟，连接异常只缓存 30 秒。Git 跟随重定向直接下载代码。探测遇到连接异常，或 GitBoost 确认镜像读取失败时，会通过固定的公开仓库复检线路。未接入智能重试的命令在换线后需要手动重试。设置、节点状态和脱敏后的使用日志都保存在本机。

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
| macOS 12 或更高版本 | Apple Silicon（arm64） | `.dmg`、`.pkg`、`.app.tar.gz` |
| 64 位 Windows 10/11 | x86_64 | NSIS `.exe`、`.msi` |

当前不提供 Intel Mac、Universal macOS 或 Linux 安装包。Windows 用户需要预先安装 [Git for Windows](https://git-scm.com/download/win)。

> **当前安装包没有正式代码签名。**
>
> macOS 包未使用 Apple Developer ID 证书签名，也未经过 Apple 公证。Windows 包未配置发布者代码签名，可能显示“发布者未知”或触发 SmartScreen。请只从本项目的 [GitHub Releases](https://github.com/DiscoverBox/gitboost/releases) 下载。

### Code signing policy

Windows 安装包默认按未签名软件处理；只有下载的安装包通过 Windows Authenticode 签名验证，才可视为已签名。可在文件“属性”中的“数字签名”页查看签名并确认其有效，或在 PowerShell 中运行 `Get-AuthenticodeSignature -FilePath <安装包路径>`，确认 `Status` 为 `Valid`。请只从本项目的 [GitHub Releases](https://github.com/DiscoverBox/gitboost/releases) 下载。

签名范围、负责人、可验证构建流程和隐私说明见 [Code signing policy](CODE_SIGNING_POLICY.md)。

## 开发与版本发布

### 构建和运行

使用 rustup 安装 [rust-toolchain.toml](rust-toolchain.toml) 指定的 Rust 工具链，并安装 Git 及所在平台的原生编译工具。安装 Python 3.11 或更新版本（Mac 使用 `python3`，Windows 使用 x64 `python`）。首次运行会下载并校验 [VMProtect 核心库](protected/manifest.json)，之后复用本地缓存。在仓库根目录执行以下命令即可运行 GitBoost。Windows 需要 Visual Studio 的 C++ 桌面开发工具和 Windows SDK，macOS 需要 Xcode 命令行工具。

```bash
cargo run --locked
cargo build --locked --release
```

- 默认沿用正式版的 `pro.gitboost.desktop` 目录、系统 Git 配置和 MCP 端口 `38476`。升级前先从托盘退出旧版。启动时会重新应用已启用的配置，无需重新导入仓库清单。全新安装默认关闭加速和 MCP。
- 主窗口使用一个开关控制加速。点击范围可打开“加速规则”，右上角齿轮打开独立设置窗。关闭两个窗口后托盘仍可用。左键唤起主窗，右键可测速、切换加速、下载、打开设置或退出。登录启动项使用 `--background` 参数。要取消系统 Git 接管，请在“设置 → 诊断与恢复”中选择“恢复 Git 配置”。
- 主窗底部和托盘的“文件下载”使用同一个弹窗。主窗聚焦且无弹窗时，按 ⌘V 或 Ctrl+V 可预填 GitHub 文件链接，确认后才发起下载。
- 使用 `cargo run --locked -- --isolated` 测试独立配置。该模式沿用此前试用版的 `pro.gitboost.iced` 目录，使用独立的 `global.gitconfig` 和 MCP 端口 `38477`。独立配置不会自动导入系统 Git。若装过试用版，请先关闭它的登录启动项。

### 测试命令

`npm run test:all` 串行运行主包 Rust 测试和 Node.js 脚本测试。核心库 FFI、Python、联网和安装验证需要单独运行。

| 命令 | 作用 |
| --- | --- |
| `cargo test --locked` | 主包的业务逻辑、Git 配置恢复、CLI 和桌面交互，跳过标记为 `ignored` 的测试 |
| `cargo test --locked --bin GitBoost` | 桌面交互、输入法事件和布局。设置环境变量 `GITBOOST_SCREENSHOTS=iced-screens` 可导出界面截图 |
| `cargo test --locked -p gitboost-core --features ffi` | 单独测试核心库的导出接口 |
| `npm run test:scripts` | 使用 Node.js 22 及以上版本测试清理、版本、发布、镜像、缓存和二进制检查脚本 |
| `cargo build --locked --bin gitboost-cli` | 构建控制台程序，默认启动目标仍为桌面端 |
| `GITBOOST_TEST_CLI="$PWD/target/debug/gitboost-cli" python3 scripts/desktop/test_smart_clone.py` | 在 macOS 或 Linux 使用临时 HOME、OpenSSL 和本机 Git Smart HTTP 验证低速、换线和取消 |
| `python3 -m unittest discover -s scripts/desktop -v` | 桌面测量、智能克隆、核心库校验和打包工具测试。依赖见 [Native builds](.github/workflows/native-builds.yml) 的 Python 安装步骤 |
| `npm run test:integration` | 使用隔离的 Git 配置串行运行主库联网测试，需要 Git LFS、真实系统节点和公开仓库访问权限 |

查看 Python 输出中的 `skipped`。智能克隆实测需要在 macOS 或 Linux 上设置 `GITBOOST_TEST_CLI`，LFS 用例还需要 `git-lfs`。保护版加载测试需要将 `GITBOOST_TEST_CLI` 指向已安装的保护版 CLI，并设置 `PROTECTED_CORE=true`。

[常规 CI](.github/workflows/ci.yml) 在 macOS 和 Windows 运行主包、核心库 FFI 和 Node.js 测试。Windows 还会[启动两个进程验证托盘唤醒](scripts/test-windows-relaunch.ps1)。定时或手动触发 CI 才会追加主库联网测试。

Native builds 的 `live` 选项会让 [trial.py](scripts/desktop/trial.py) 调用 [live_profile.rs](tests/live_profile.rs) 准备独立配置。这个安装版测试不在 `npm run test:integration` 的范围内。

### 构建安装包

安装 Python 3.11 或更高版本。在目标系统运行 `python3 scripts/desktop/package.py build`，Windows 可使用 `python`。脚本只生成安装包，不会在开发机安装或卸载应用。输出位于 `packages/`。

- Apple Silicon Mac 生成 DMG、PKG 和包含 `GitBoost.app` 的压缩包。DMG 内附安装助手。PKG 使用系统安装器将应用安装到 `/Applications`。构建时会解包 PKG，检查安装路径、版本、可执行文件和应用的临时签名。
- Windows x64 还需安装 NSIS 3 和 WiX Toolset 3.14，生成当前用户的 NSIS 安装包和系统级 MSI 安装包。升级请沿用原安装格式。

[Native builds](.github/workflows/native-builds.yml) 在临时 Windows 和 macOS 桌面实测安装、托盘、登录项注册和执行、文件选择器、十次开关窗口、卸载及配置保留。手动触发时可选 `live` 验证真实仓库读取、中文输入和异常恢复，或选 `soak` 进行两小时常驻测试。登录项测试不包含系统重启。macOS 的[拼音专项对照](.github/workflows/iced-ime.yml)还会与原生文本框比较。

### 默认使用 VMProtect 动态库

Windows x64 和 Apple Silicon Mac 上，开发、构建、测试和打包默认启用 `protected-core`。ABI 2 将仓库与代理地址规范化、健康更新、批量选线、克隆重试、复测、下载目标、路由与 Git 错误分类交给 [gitboost-core](crates/gitboost-core/src/logic.rs) 对应的动态库，主程序不编入备用实现。VMProtect Ultimate 3.12 对 13 个业务入口及 ABI 版本入口使用 Ultra 模式（变异和虚拟化）。构建脚本检查 14 个入口的保护模式，任一不符即终止构建。界面、Git 调用、网络请求、第三方依赖和编译器生成的辅助代码不保证被虚拟化。源码仍公开。

**本地制作**　Apple Silicon Mac 需要 Xcode、Parallels 和已登录的 Windows 11 虚拟机，虚拟机中按默认路径安装 Ultimate。制作 Windows 库还需 Rust 的 `x86_64-pc-windows-msvc` 目标、cargo-xwin、LLVM 和 lld-link。首次使用 cargo-xwin 会下载 Windows SDK 和 MSVC 运行库。以下命令只生成本地文件。

```bash
cargo test --locked -p gitboost-core --features ffi
python3 scripts/desktop/protected_core.py produce aarch64-apple-darwin
export PATH="/opt/homebrew/opt/llvm/bin:$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/gcc-ld:$PATH"
python3 scripts/desktop/protected_core.py produce x86_64-pc-windows-msvc
```

两次命令分别打印文件路径、最终文件 SHA-256 和源码摘要。每次保护可能得到不同字节。更新 [manifest.json](protected/manifest.json) 的两个文件摘要、源码摘要和唯一的 `core-v*` 标签。变更核心逻辑、FFI 或相关依赖时重做两份库。变更 ABI 时同步升级导出版本、加载器和构建检查。只改界面或调用端时可以继续使用已锁定的库。

**本机验证与打包**　首次构建会从 GitHub Release 下载对应平台的库到 `target/protected-core/`。离线构建可预先放入清单对应的库。Cargo 会将校验后的库复制到当前构建目录，供应用和测试程序共用。缓存校验失败时构建停止，可运行 `python3 scripts/desktop/protected_core.py fetch aarch64-apple-darwin` 重新下载。Windows 使用 `python` 和 `x86_64-pc-windows-msvc`。

```bash
cargo test --locked
python3 scripts/desktop/package.py build
```

如需对照测试、修改核心逻辑或在 Linux 上做源码测试，给 Cargo 命令添加 `--no-default-features`，例如 `cargo test --locked --no-default-features`。原生打包可使用 `python3 scripts/desktop/package.py build --source-core`。

macOS 把 `libgitboost_core.dylib` 放在应用的 `Contents/Frameworks/`，Windows 的 NSIS、MSI 把 `gitboost_core.dll` 放在安装根目录。两个命令行入口与桌面端共用一份库。单独复制可执行文件会导致依赖核心库的操作失败。构建时检查 SHA-256、平台、保护区段、导出和 ABI。运行时按安装位置加载并检查 ABI 和接口，普通 Git 透传无需加载库。macOS 使用临时签名。文件摘要无法替代发布者签名。

**GitHub Actions**　经维护者确认分发许可和[签名策略](CODE_SIGNING_POLICY.md)后，在本仓库创建与清单标签一致的预发布版本，仅附上 `target/protected-core/` 中的两个成品库。不要上传 `target/vmprotect/`、许可证、日志或未保护的中间文件。`core-v*` 不会触发应用的 `v*` 发布工作流。

常规 CI、拼音对照、Native builds 及版本发布默认使用锁定的核心库，不需要设置仓库变量或安装 VMProtect。手动触发 Native builds 时默认勾选 `protected_core`，取消勾选可构建源码对照版。保护版下载或校验失败会终止构建。制作动态库和验证 FFI 接口时仍直接编译核心源码。

### Release 二进制检查

普通版和保护版的 Release 构建都使用 `obfstr` 处理 3 个节点目录地址、默认代理地址、测速仓库地址、7 条目录提示和 16 条地址校验提示。保护版先编译核心库，再对 14 个入口应用 VMProtect Ultra。地址校验入口负责选择规则和返回错误，逐字符扫描由独立的原生函数执行。以源码方式开发时保留原文。程序运行时会还原字符串，源码和本地缓存仍可读取，不能用这种方式保管密钥。

打包脚本检查桌面端、CLI 和所用的核心库。制作核心库时还会在虚拟化前后分别检查。发现[检查清单](scripts/desktop/package.py)中的完整 UTF-8 或 UTF-16LE 明文会终止构建。调整受保护的地址或提示时，请同步更新 `RELEASE_STRINGS`，并运行 `python3 -m unittest discover -s scripts/desktop -p test_protected_core.py`。

macOS 和 Windows 的 Release 构建启用 Thin LTO，每个 crate 使用一个代码生成单元。`trim-paths = "object"` 清理编译产物中的本机源码路径，保留本地编译诊断路径。`strip = "symbols"` 剥离符号，Windows MSVC 额外传入 `/DEBUG:NONE`，避免链接器生成 PDB 引用。

自动构建检查安装后的桌面端和命令行程序。发现当前工作区、常见用户目录或 Cargo 依赖缓存的路径前缀时，检查失败。相对源码路径和 Rust 标准库的虚拟路径可以保留。macOS 仅保留必要的 Mach-O header 符号，Windows 不得携带 COFF 符号表或 CodeView/PDB 引用。这些构建选项不会混淆业务代码或隐藏内嵌密钥。

工作流生成的安装包位于 `GitBoost-macos-arm64` 和 `GitBoost-windows-x64`，二进制检查报告、界面截图及桌面测试记录位于 `checks-*`，保留 7 天。发布工作流仅在两个平台都验证通过后创建发布草稿。

### 版本管理与发布

`Cargo.toml` 是应用版本的唯一来源。以下命令使用 Node.js 内置模块同步更新 `Cargo.lock`，无需安装前端依赖。

```bash
npm run version:set -- 0.4.2-dev.0
```

正式发布前，确认当前分支是 `main`、工作区没有未提交修改，并已与 `origin/main` 同步：

```bash
npm run release -- 0.4.2
```

脚本会检查仓库状态、更新版本、创建发布提交和 annotated tag，再原子推送 `main` 与 tag。GitHub Actions 随后构建 macOS 和 Windows 安装包，并创建 Draft Release。检查安装包后，还需要在 GitHub 上手动发布。

## 参与项目

问题和建议请提交到 [GitHub Issues](https://github.com/DiscoverBox/gitboost/issues)：

- 提供镜像来源时，请附上服务名称、公开主页或来源地址、可供验证的 GitHub HTTPS 示例、使用限制和已知风险。候选线路会经过真实的 `git ls-remote` 检测。
- 提交 Bug 时，请写明操作系统、GitBoost 版本、复现步骤、预期结果和实际结果。线路或 Git 配置问题可以附上“环境诊断”生成的脱敏报告。不要提交 Token、私有仓库地址或其他敏感信息。
- 提交代码时，请保持改动聚焦，并为新增或修复的行为补充测试。

## License

本项目采用 [**GNU General Public License v3.0（GPL-3.0）**](LICENSE) 开源。

在「设置 → 第三方许可」中可以离线查看[来源和许可声明](NOTICE)。安装包内也附有 `NOTICE` 文件。
