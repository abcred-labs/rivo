# Rivo CLI 安装

## 安装最新版本

在 Linux 或 macOS 中以管理员权限运行短安装命令：

```sh
curl -fsSL https://github.com/abcred-labs/rivo/releases/latest/download/rivo-install.sh | sudo sh
rivo --version
```

在管理员 PowerShell 中运行 Windows 安装命令：

```powershell
irm https://github.com/abcred-labs/rivo/releases/latest/download/rivo-install.ps1 | iex
rivo --version
```

脚本会检测支持的平台和架构，下载匹配的 manifest 与归档，校验两份摘要后安装完整资源目录。
Unix 安装到 `/usr/local/lib/rivo` 并通过 `/usr/local/bin/rivo` 提供入口；Windows 安装到
`%ProgramFiles%\Rivo\current` 并加入系统 PATH。脚本支持 `--version`、`--install-root`、
`--base-url`（PowerShell 使用对应的命名参数）。归档未签名，SHA-256 只验证完整性，不证明发布者身份。
Unix 使用其他 `--install-root` 时，启动链接会写入 `<install-root>/bin/rivo`，便于本地镜像测试且不会修改 `/usr/local/bin`。

每个 Release 都会上传 `rivo-install.sh` 和 `rivo-install.ps1`。仓库中的
`print-install-commands.py` 只打印手动归档命令，不执行安装或修改 PATH。

## 中国大陆安装

中国大陆网络直连 GitHub 下载通常很慢或被中断，请让安装器改用下载镜像：

| 环境变量 | 镜像地址 | 替换的原始地址 |
| --- | --- | --- |
| `RIVO_GITHUB_MIRROR` | `https://github-mirror.abc.red` | `https://github.com`（manifest、安装脚本和归档地址） |
| `RIVO_RELEASE_ASSETS_MIRROR` | `https://gh-release-assets.abc.red` | `https://release-assets.githubusercontent.com`（GitHub 实际下载时使用的重定向地址） |

Linux 或 macOS：`sudo` 默认清除环境变量，需用 `sudo env` 传入：

```sh
curl -fsSL https://github-mirror.abc.red/abcred-labs/rivo/releases/latest/download/rivo-install.sh | sudo env RIVO_GITHUB_MIRROR=https://github-mirror.abc.red RIVO_RELEASE_ASSETS_MIRROR=https://gh-release-assets.abc.red sh
rivo --version
```

Windows 管理员 PowerShell（等价的命名参数为 `-GithubMirror`、`-ReleaseAssetsMirror`）：

```powershell
$env:RIVO_GITHUB_MIRROR = 'https://github-mirror.abc.red'
$env:RIVO_RELEASE_ASSETS_MIRROR = 'https://gh-release-assets.abc.red'
irm https://github-mirror.abc.red/abcred-labs/rivo/releases/latest/download/rivo-install.ps1 | iex
rivo --version
```

安装器逐跳跟随 HTTPS 重定向，并把每一跳改写到对应镜像。归档仍会按下载到的 manifest 和
`.sha256` 校验；需注意配置 `RIVO_GITHUB_MIRROR` 会同时将 manifest 与 `.sha256` 路由至该镜像
（信任边界包含镜像运营方），仅配置 `RIVO_RELEASE_ASSETS_MIRROR` 时则仍直接从 `github.com`
获取 manifest。如需独立锚定 GitHub 构建溯源，请对归档执行
`gh attestation verify <archive> --repo abcred-labs/rivo`。两个变量都必须是 `https://` 地址，
可单独使用。`--base-url` 是另一回事：它指向自建的目录布局
（`<platform>-<arch>/release-manifest.json`），不是 GitHub 代理。

`rivo upgrade` 同样识别这两个变量（不会持久化，需放在升级命令的环境中）：

```sh
sudo env RIVO_GITHUB_MIRROR=https://github-mirror.abc.red RIVO_RELEASE_ASSETS_MIRROR=https://gh-release-assets.abc.red rivo upgrade --apply
```

## 手动安装固定版本

Rivo 当前发布五种便携归档：Windows amd64 为 `.zip`，Linux amd64/arm64 和 macOS amd64/arm64 为 `.tar.gz`。当前 Release 不提供 MSI、PKG 或 DEB。

## 下载、校验和解压

从[最新 Release](https://github.com/abcred-labs/rivo/releases/latest)下载匹配平台的归档、`.sha256` 和对应 `release-manifest-<platform>-<arch>.json`。解压前先校验：

```sh
sha256sum -c rivo-<version>-linux-amd64.tar.gz.sha256
tar -xzf rivo-<version>-linux-amd64.tar.gz
cd rivo-<version>-linux-amd64
export PATH="$PWD:$PATH"
./rivo --version
```

macOS 使用 `shasum -a 256 -c`。Windows PowerShell：

```powershell
(Get-FileHash .\rivo-<version>-windows-amd64.zip -Algorithm SHA256).Hash
Get-Content .\rivo-<version>-windows-amd64.zip.sha256
Expand-Archive .\rivo-<version>-windows-amd64.zip -DestinationPath .\rivo-unpacked
Set-Location .\rivo-unpacked\rivo-<version>-windows-amd64
$env:PATH = "$PWD;$env:PATH"
.\rivo.exe --version
```

计算值必须与 sidecar 第一列相同。归档未签名；SHA-256 只验证完整性，不证明发布者身份。请保持解压目录完整，其中包含 LICENSE、第三方声明、中英文语言资源和 mock provider 示例。Linux 归档支持 Debian 12（glibc 2.36）及更新的兼容 GNU/glibc 系统，并需要 `libdbus-1.so.3`，不是 musl/Alpine 构件。

需要复制命令时可运行：

```text
python scripts/print-install-commands.py --platform linux --arch amd64 --package ./rivo-<version>-linux-amd64.tar.gz --version <version>
```

脚本只打印校验、解压、临时 PATH 和版本检查命令，不调用安装器，也不修改系统 PATH。

## 验证构建来源与 SBOM

除 SHA-256 sidecar 外，0.2.11 起每个归档都有 GitHub 构建来源 attestation，每个平台还有一个
CycloneDX SBOM 资产，名为 `rivo-<version>-<platform>-<arch>.sbom.cdx.json`。attestation 证明
这份归档字节由哪个仓库、tag、提交和工作流构建，这是 SHA-256 sidecar 做不到的。归档仍未做平台代码签名。

使用 [GitHub CLI](https://cli.github.com/)（先 `gh auth login`）：

```sh
gh attestation verify rivo-<version>-linux-amd64.tar.gz --repo abcred-labs/rivo
```

成功时退出码为 0，证书应指向 `abcred-labs/rivo`、`refs/tags/v<version>` 和 `Release` 工作流；
加 `--format json` 可查看详情。归档被改动后验证会失败。

若 GitHub API 访问不便，可用 bundle 离线验证：先经镜像下载归档，再从公开 attestations 接口
（`https://api.github.com/repos/abcred-labs/rivo/attestations/sha256:<归档 sha256>`）取回第一条
attestation 的 `bundle` 对象，保存为单行的 `bundle.jsonl`，然后执行：

```sh
gh attestation verify rivo-<version>-linux-amd64.tar.gz --repo abcred-labs/rivo --bundle bundle.jsonl
```

bundle 必须以 UTF-8 读写（Windows 上 Python 默认使用系统代码页，会破坏被签名的 checkpoint 文本，
请使用 `python -X utf8`）。`gh` 仍要求设置 token，但离线验证不会调用 API。

SBOM 列出每个第三方 Rust crate 的版本、许可证和 Cargo.lock 中的 SHA-256，可交给任何
CycloneDX 1.5 工具（如漏洞扫描器）使用。

## 从源码构建

```powershell
Set-Location runtime
cargo build --release --locked
```

完整环境与门禁见[源码配置与测试](../../SOURCE_CONFIGURATION_AND_TESTING.md)。构建不会访问模型 Provider，也不需要 Credential。

## 升级和卸载

```text
rivo upgrade --check
rivo upgrade --apply
```

`rivo upgrade --check` 只检查当前平台 manifest。`rivo upgrade --apply` 会下载并校验新归档，
在终端请求确认后替换安装，并保留一个上一版本用于回滚。非交互自动化使用
`rivo upgrade --apply --yes`。升级前请停止其他 Rivo 进程；Windows 会使用短生命周期替换助手，
因为运行中的可执行文件处于锁定状态。配置、Credential 和会话数据位于归档目录之外。

卸载时从 PATH 移除归档目录；只有确认要丢弃数据时才删除 `rivo config path`、`rivo config credentials path` 和 `rivo sessions path` 显示的用户文件。

[English](one-click-install.md) | [二进制运行手册](../runbooks/binary-runtime.zh-CN.md) | [配置指南](configuration/README.zh-CN.md)
