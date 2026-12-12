use anyhow::Context;
use async_trait::async_trait;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use fluent_bundle::FluentArgs;
use futures::StreamExt;
use p256::pkcs8::EncodePrivateKey;
use p256::SecretKey;
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, KeyUsagePurpose};
use rivo_a2a::{
    begin_pairing, build_instance_control_jsonrpc_request, claim_pairing,
    create_client_pairing_identity, discover_lan_candidates, fetch_agent_card, psk_peer_id,
    A2aDelegationRequest, A2aIdentityStore, A2aPeerId, A2aTaskClient, A2aTaskId, A2aTransport,
    A2aTrustSnapshot, A2aTrustState, JsonRpcRequest, KeyringA2aIdentityStore, KeyringMtlsTransport,
    PskTransport, MAX_MDNS_TTL_SECONDS, SPEC_REVISION, WIRE_PROTOCOL_VERSION,
};
use rivo_a2a_server::{
    is_allowed_bind_address, server_spki_sha256, A2aHttpsListener, A2aServer, A2aServerFileConfig,
    ApprovalBroker, ClientCertificateIssuer, InboundSessionDriver, InboundSessionEvent,
    InboundSessionProjector, InboundSessionRef, InboundSessionStart, InstanceControlHandler,
    KeyringClientCertificateIssuer, KeyringServerMaterialStore, LocalApproval, LocalApprovalQueue,
    LocalApprovalRequest, PairingRegistry, PairingState, ServerError, ServerStateStore,
};
use rivo_i18n::{LocalLanguageManager, LocaleId, ReloadableLanguageCatalog};
use rivo_instance_control::{
    host_capabilities, registry_path, request_named_pipe, ControlRequest, ControlScope,
    InstanceRegistry, LanControlEnvelope, SkillRegistry,
};
use rivo_llm::{ProviderKind, ReasoningEffort};
use rivo_policy::{CapabilityProfile, PolicyProfile};
use rivo_session::{
    commit_model_routing_change, commit_model_routing_draft, config_file_path,
    delete_model_routing_config, discover_provider_models, merged_model_catalog,
    merged_vendor_catalog, model_catalog_sources, model_providers, plan_model_routing_change,
    plan_model_routing_delete, provider_models, read_default_catalog, read_file_config,
    read_model_routing_draft, refresh_provider_models, resolve_available_route,
    upgrade_file_config, validate_model_routing_config, vendor_catalog_sources, AgentEvent,
    ApprovalScope, AuthConfig, ConfigOverrides, FileConfig, Intent, ModelCatalogEntry,
    ModelDiscoveryCache, ModelSelection, ProviderConfig as RoutingProviderConfig,
    ProviderSelection, ResolvedConfig, Session, SessionEvent, TurnOptions, VendorCatalogEntry,
};
use rivo_tools::mcp::{
    McpClient, McpConnectOptions, McpServerConfig, McpToolRisk, McpToolsetConfig, McpTransport,
};
use rivo_tools::oauth::{McpHttpAuth, OAuthConfig};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static CONTROL_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
use std::time::Duration;

mod app_server;
mod browser_extension_smoke;
mod diagnostics;
mod instance;
mod language;
mod output;
#[cfg(test)]
#[path = "release_version.rs"]
mod release_version;
mod sessions;
mod terminal_runtime;
mod ui;
mod upgrade;
mod a2a_cmd;
mod mcp_cmd;
mod tui_runner;
use a2a_cmd::*;
use mcp_cmd::*;
use tui_runner::*;
mod workspace;
use output::{
    parse_query_format, print_query, resolve_query_format, QueryOutput, QueryOutputFormat, Table,
};
use sessions::run_sessions_command;
#[cfg(test)]
use sessions::{run_sessions_command_at, run_sessions_command_at_with_terminal};
use terminal_runtime::TerminalRuntime;

/// `rivo run` 的稳定参数接口。
#[derive(Parser, Debug)]
#[command(name = "rivo run", version = env!("RIVO_VERSION_DISPLAY"), about = "运行一个 Rivo 任务")]
struct RunCli {
    /// UI 与默认模型回复语言，必须是 canonical BCP 47 locale。
    #[arg(long = "language")]
    language: Option<String>,
    /// 模型发布方的规范 ID。
    #[arg(long)]
    vendor: Option<String>,
    /// 仅本次运行读取 API key 的环境变量名。
    #[arg(long)]
    api_key_env: Option<String>,
    /// 已配置的 Provider 连接 ID。
    #[arg(long)]
    provider_id: Option<String>,
    /// 自动选择 Provider，覆盖配置中的默认 Provider。
    #[arg(long, conflicts_with = "provider_id")]
    auto_provider: bool,

    /// 精确模型 ID；覆盖配置中的默认模型。
    #[arg(long)]
    model: Option<String>,

    /// 能力模式：general、research、plan、coding 或 review；mcp 为旧配置兼容别名。
    #[arg(long, value_parser = parse_capability)]
    profile: Option<CapabilityProfile>,

    /// 安全档位：strict、medium 或 full_control（workspace 为兼容别名）。
    #[arg(long, value_parser = parse_policy)]
    policy: Option<PolicyProfile>,

    /// 推理强度：default、low、medium 或 high；仅作用于当前 Turn。
    #[arg(long, value_parser = parse_reasoning_effort)]
    reasoning_effort: Option<ReasoningEffort>,

    /// 当前任务的工作区根目录。
    #[arg(long)]
    workspace: Option<PathBuf>,

    /// 仅为当前 Turn 显式启用 Web 工具。
    #[arg(long)]
    network: bool,

    /// 仅为当前 Turn 显式启用本机 CDP 浏览器工具。
    #[arg(long)]
    browser: bool,

    /// 仅为当前 Turn 显式启用 Windows Computer Use 工具。
    #[arg(long)]
    computer: bool,

    /// 仅为 coding run 显式启用受确认保护的原始 Shell 工具。
    #[arg(long)]
    shell: bool,

    /// 覆盖配置中的本机 Chrome/Edge CDP 地址。
    #[arg(long)]
    browser_cdp_url: Option<String>,

    /// 仅为当前 Turn 显式启用配置 allowlist 中的 MCP server；可重复指定。
    #[arg(long = "mcp-server")]
    mcp_servers: Vec<String>,

    /// 为当前 Turn 选择 MCP toolset，格式为 <server>/<toolset>；可重复指定。
    #[arg(long = "mcp-toolset", value_parser = parse_mcp_toolset)]
    mcp_toolsets: Vec<String>,

    /// 为当前 Turn 选择已完成本机配对的 A2A peer；可重复指定。
    #[arg(long = "a2a-peer")]
    a2a_peers: Vec<String>,

    /// 在当前 Turn 记录并显示追踪摘要。
    #[arg(long)]
    trace: bool,

    /// 关闭默认可见的内部子代理委派工具。
    #[arg(long)]
    no_subagents: bool,

    /// 同时运行的内部子代理数；默认 5。
    #[arg(long)]
    max_subagents: Option<usize>,

    /// 关闭当前 Turn 的持久记忆召回。
    #[arg(long)]
    no_memory_recall: bool,

    /// 从标准输入读取 UTF-8 任务；不能与 --prompt 同时使用。
    #[arg(long, conflicts_with = "prompt")]
    stdin: bool,

    /// 本次运行的任务描述或输入文本。
    #[arg(long, required_unless_present = "stdin")]
    prompt: Option<String>,

    /// Import a local PNG/JPEG/WebP image as a user attachment; repeat up to eight times.
    #[arg(long = "image")]
    image: Vec<PathBuf>,

    /// 输出格式：text 供人阅读；jsonl 供脚本稳定消费。
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,

    /// 授权策略。未指定时，TTY 使用 prompt，其他环境使用 deny。
    #[arg(long, value_enum)]
    approval_mode: Option<ApprovalMode>,

    /// 审批清单 JSON；只在 approval-mode=manifest 时允许变更工具。
    #[arg(long, requires = "approval_mode")]
    approval_manifest: Option<PathBuf>,
}

#[derive(Debug, Parser)]
#[command(
    name = "rivo config",
    about = "管理 Rivo Vendor、Model、Provider 和 Credential",
    disable_help_flag = true,
    disable_help_subcommand = true,
    after_help = "Examples:\n  rivo config show\n  rivo config provider list\n  rivo config model list"
)]
struct ConfigCli {
    #[command(subcommand)]
    command: Option<ConfigCommand>,
    /// 显示帮助。
    #[arg(
        short = 'h',
        long = "help",
        action = clap::ArgAction::Help,
        global = true
    )]
    help: Option<bool>,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// 显示配置文件路径。
    Path,
    /// 显示脱敏后的有效配置。
    Show,
    /// 验证配置和模型目录。
    Validate,
    /// 设置配置项。
    Set(ConfigValueArgs),
    /// 清除配置项；部分集合项需要 VALUE 指定目标。
    Unset(ConfigValueArgs),
    /// 管理本地 Credential。
    Credentials {
        #[command(subcommand)]
        command: Option<CredentialsCommand>,
    },
    /// 预览 Vendor/Model 到实际 Provider 的确定性路由，不发起调用。
    Route {
        #[arg(long)]
        vendor: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        provider_id: Option<String>,
        /// 查询输出格式：text（默认）、table 或 json。
        #[arg(long, value_enum)]
        format: Option<QueryOutputFormat>,
    },
    /// 管理本地 Vendor 目录（list|show|set|remove）。
    Vendor {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 管理规范 Model 目录（list|show|set|remove）。
    Model {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 管理实际 Provider 连接（list|show|set|remove）。
    Provider {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Args)]
struct ConfigValueArgs {
    /// 配置项名称。
    key: String,
    /// 配置值；unset mcp.server 时用于指定 server 名称。
    value: Option<String>,
}

#[derive(Debug, Subcommand)]
enum CredentialsCommand {
    /// 显示 Credential 文件路径。
    Path,
    /// 列出 Credential 名称和保存状态，不显示密钥正文。
    Show,
    /// 交互式保存 Credential，或从环境变量读取。
    Set {
        /// Credential 名称。
        name: String,
        /// 从指定环境变量读取 API key。
        #[arg(long, value_name = "ENV")]
        from_env: Option<String>,
    },
    /// 删除 Credential。
    Unset {
        /// Credential 名称。
        name: String,
    },
    /// 将旧版明文 Credential 迁移为加密存储。
    Migrate,
}

impl ConfigCommand {
    fn into_args(self) -> Vec<String> {
        match self {
            Self::Path => vec!["path".into()],
            Self::Show => vec!["show".into()],
            Self::Validate => vec!["validate".into()],
            Self::Set(args) => config_value_args("set", args),
            Self::Unset(args) => config_value_args("unset", args),
            Self::Credentials { command } => credentials_args(command),
            Self::Route {
                vendor,
                model,
                provider_id,
                format,
            } => {
                let mut values = vec!["route".into(), "--vendor".into(), vendor];
                if let Some(model) = model {
                    values.extend(["--model".into(), model]);
                }
                if let Some(provider_id) = provider_id {
                    values.extend(["--provider-id".into(), provider_id]);
                }
                if let Some(format) = format {
                    values.extend([
                        "--format".into(),
                        format.to_possible_value().unwrap().get_name().into(),
                    ]);
                }
                values
            }
            Self::Vendor { mut args } => {
                let mut values = vec!["vendor".into()];
                values.append(&mut args);
                values
            }
            Self::Model { mut args } => {
                let mut values = vec!["model".into()];
                values.append(&mut args);
                values
            }
            Self::Provider { mut args } => {
                let mut values = vec!["provider".into()];
                values.append(&mut args);
                values
            }
        }
    }
}

fn config_value_args(command: &str, args: ConfigValueArgs) -> Vec<String> {
    let mut values = vec![command.to_owned(), args.key];
    values.extend(args.value);
    values
}

fn credentials_args(command: Option<CredentialsCommand>) -> Vec<String> {
    let mut values = vec!["credentials".into()];
    match command.unwrap_or(CredentialsCommand::Show) {
        CredentialsCommand::Path => values.push("path".into()),
        CredentialsCommand::Show => values.push("show".into()),
        CredentialsCommand::Set { name, from_env } => {
            values.extend(["set".into(), name]);
            if let Some(environment) = from_env {
                values.extend(["--from-env".into(), environment]);
            }
        }
        CredentialsCommand::Unset { name } => values.extend(["unset".into(), name]),
        CredentialsCommand::Migrate => values.push("migrate".into()),
    }
    values
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum OutputFormat {
    Text,
    Jsonl,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum ApprovalMode {
    Prompt,
    Deny,
    Manifest,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalManifest {
    version: u32,
    workspace: String,
    rules: Vec<ApprovalRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalRule {
    tool_name: String,
    arguments_sha256: String,
    scope: ApprovalScope,
    #[serde(default = "default_max_calls")]
    max_calls: u32,
}

fn default_max_calls() -> u32 {
    1
}

struct ManifestApprovals {
    rules: Vec<ApprovalRule>,
    used: Vec<u32>,
}

impl ManifestApprovals {
    fn load(path: &std::path::Path, workspace: &std::path::Path) -> anyhow::Result<Self> {
        let bytes =
            std::fs::read(path).with_context(|| format!("无法读取审批清单: {}", path.display()))?;
        let manifest: ApprovalManifest = serde_json::from_slice(&bytes)
            .context("审批清单必须是符合 approval-manifest-v1 的 JSON")?;
        if manifest.version != 1 {
            anyhow::bail!("不支持的审批清单版本: {}", manifest.version);
        }
        for rule in &manifest.rules {
            if rule.tool_name.trim().is_empty()
                || rule.max_calls == 0
                || rule.arguments_sha256.len() != 64
                || !rule
                    .arguments_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                anyhow::bail!(
                    "审批清单规则无效：tool_name、arguments_sha256 和 max_calls 必须有效"
                );
            }
            if rule.scope != ApprovalScope::Once {
                anyhow::bail!("CLI 审批清单仅支持 scope=once");
            }
        }
        let declared = std::path::PathBuf::from(&manifest.workspace)
            .canonicalize()
            .with_context(|| format!("审批清单 workspace 不存在: {}", manifest.workspace))?;
        let actual = workspace.canonicalize().with_context(|| {
            format!(
                "当前 workspace 不存在，无法校验审批清单: {}",
                workspace.display()
            )
        })?;
        if declared != actual {
            anyhow::bail!(
                "审批清单 workspace 与当前任务不匹配: {} != {}",
                declared.display(),
                actual.display()
            );
        }
        let used = vec![0; manifest.rules.len()];
        Ok(Self {
            rules: manifest.rules,
            used,
        })
    }

    fn allows(
        &mut self,
        tool_name: &str,
        arguments: &serde_json::Value,
        scope: ApprovalScope,
    ) -> bool {
        let arguments_sha256 = canonical_json_sha256(arguments);
        for (index, rule) in self.rules.iter().enumerate() {
            if rule.tool_name == tool_name
                && rule
                    .arguments_sha256
                    .eq_ignore_ascii_case(&arguments_sha256)
                && rule.scope == scope
                && self.used[index] < rule.max_calls
            {
                self.used[index] += 1;
                return true;
            }
        }
        false
    }
}

fn canonical_json_sha256(value: &serde_json::Value) -> String {
    fn write_value(value: &serde_json::Value, output: &mut String) {
        match value {
            serde_json::Value::Object(map) => {
                output.push('{');
                let mut values = map.iter().collect::<Vec<_>>();
                values.sort_by(|left, right| left.0.cmp(right.0));
                for (index, (key, value)) in values.into_iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    output.push_str(&serde_json::to_string(key).expect("JSON key serializes"));
                    output.push(':');
                    write_value(value, output);
                }
                output.push('}');
            }
            serde_json::Value::Array(values) => {
                output.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    write_value(value, output);
                }
                output.push(']');
            }
            _ => output.push_str(&serde_json::to_string(value).expect("JSON value serializes")),
        }
    }
    let mut canonical = String::new();
    write_value(value, &mut canonical);
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // rustls 0.23 requires an explicit process-level provider when both
    // provider backends are available in the workspace.
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
    let exit_code = match run_program().await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("rivo: {error:#}");
            2
        }
    };
    // Returning normally is semantically equivalent to `process::exit` for
    // this binary, while still allowing runtime instrumentation (including
    // LLVM coverage used by the black-box CLI tests) to flush at shutdown.
    std::process::ExitCode::from(exit_code as u8)
}

async fn run_program() -> anyhow::Result<i32> {
    run_program_with_args(std::env::args().collect()).await
}

async fn run_program_with_args(args: Vec<String>) -> anyhow::Result<i32> {
    let help_locale = cli_help_locale(&args)?;
    ui::set_locale(help_locale.clone());
    let mut dispatch_args = args.clone();
    if dispatch_args.get(1).is_some_and(|arg| arg == "--language") {
        if dispatch_args.len() < 3 {
            anyhow::bail!("--language requires a canonical BCP 47 locale");
        }
        dispatch_args.drain(1..=2);
    } else if dispatch_args
        .get(1)
        .is_some_and(|arg| arg.starts_with("--language="))
    {
        dispatch_args.remove(1);
    }
    match dispatch_args.get(1).map(String::as_str) {
        None => {
            print_root_help(help_locale.as_deref());
            Ok(0)
        }
        Some("app-server") => {
            app_server::run(dispatch_args.into_iter().skip(2).collect()).await?;
            Ok(0)
        }
        Some("browser-extension-host") => {
            if dispatch_args.len() > 2
                && matches!(
                    dispatch_args.get(2).map(String::as_str),
                    Some("--help" | "-h")
                )
            {
                println!("Usage: rivo browser-extension-host\n\nRun the Chrome/Edge Native Messaging host and local named-pipe broker.");
                Ok(0)
            } else if dispatch_args.len() != 2 {
                anyhow::bail!("Usage: rivo browser-extension-host")
            } else {
                rivo_tools::browser_extension_host::run()
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                Ok(0)
            }
        }
        Some("browser-extension-smoke") => {
            browser_extension_smoke::run(command_args(&dispatch_args, 2)).await
        }
        Some("browser-extension-seo-smoke") => {
            browser_extension_smoke::run_seo_smoke(command_args(&dispatch_args, 2)).await
        }
        Some("tui")
            if ui::has_explicit_locale()
                && dispatch_args
                    .iter()
                    .any(|arg| arg == "--help" || arg == "-h") =>
        {
            println!("{}", ui::text("cli-tui-help", "Open the interactive terminal workspace.\n\nUsage: rivo tui [OPTIONS]\n\nOptions: --workspace <PATH>  Workspace for this TUI session; -h, --help  Show help"));
            Ok(0)
        }
        Some("tui")
            if dispatch_args.len() == 3
                && matches!(
                    dispatch_args.get(2).map(String::as_str),
                    Some("--help" | "-h")
                ) =>
        {
            println!("{}", cli_text(help_locale.as_deref(), "cli-tui-help", "Open the interactive terminal workspace.\n\nUsage: rivo tui [OPTIONS]\n\nOptions:\n      --workspace <PATH>  Workspace for this TUI session\n  -h, --help              Show help\n\nExamples:\n  rivo tui\n  rivo tui --workspace C:\\path\\to\\project"));
            Ok(0)
        }
        Some("tui") => {
            let workspace = parse_tui_workspace(&dispatch_args)?;
            run_tui(workspace).await?;
            Ok(0)
        }
        Some("config") => run_config_command(command_args(&dispatch_args, 2)).await,
        Some("language") => language::run(command_args(&dispatch_args, 2)).await,
        Some("mcp") => {
            run_mcp_command(command_args(&dispatch_args, 2)).await?;
            Ok(0)
        }
        Some("a2a") => {
            run_a2a_command(command_args(&dispatch_args, 2)).await?;
            Ok(0)
        }
        Some("instance") => {
            instance::run(command_args(&dispatch_args, 2))?;
            Ok(0)
        }
        Some("sessions") => {
            run_sessions_command(command_args(&dispatch_args, 2)).await?;
            Ok(0)
        }
        Some("workspace") => {
            workspace::run_workspace_command(command_args(&dispatch_args, 2)).await?;
            Ok(0)
        }
        Some("diagnostics") => {
            diagnostics::run(command_args(&dispatch_args, 2)).await?;
            Ok(0)
        }
        Some("upgrade") => {
            run_upgrade_command(command_args(&dispatch_args, 2)).await?;
            Ok(0)
        }
        Some("run")
            if ui::has_explicit_locale()
                && dispatch_args
                    .iter()
                    .any(|arg| arg == "--help" || arg == "-h") =>
        {
            println!("{}", ui::text("cli-run-help", "Run a Rivo task.\n\nUsage: rivo run --prompt <TEXT> [OPTIONS]\n       rivo run --stdin [OPTIONS]\n\nOptions: --language <BCP47> --vendor <ID> --model <ID> --provider-id <ID> --format <text|jsonl> --approval-mode <prompt|deny|manifest>\n\nTasks must be supplied with --prompt or --stdin."));
            Ok(0)
        }
        Some("run") if dispatch_args.len() == 2 => {
            print_run_help();
            Ok(0)
        }
        Some("run") => run_cli(dispatch_args.into_iter().skip(1).collect()).await,
        Some("--help" | "-h") => {
            print_root_help(help_locale.as_deref());
            Ok(0)
        }
        Some(option) if option.starts_with('-') => run_cli(dispatch_args).await,
        Some(command) => anyhow::bail!(
            "未知命令: {command}\n\nUsage:\n  rivo <COMMAND>\n\n运行 `rivo --help` 查看可用命令。"
        ),
    }
}

fn command_args(args: &[String], start: usize) -> Vec<String> {
    let mut result = Vec::new();
    let mut index = start;
    while index < args.len() {
        if args[index] == "--language" {
            index += 2;
            continue;
        }
        if args[index].starts_with("--language=") {
            index += 1;
            continue;
        }
        result.push(args[index].clone());
        index += 1;
    }
    result
}

fn parse_tui_workspace(args: &[String]) -> anyhow::Result<Option<PathBuf>> {
    let usage = "Usage: rivo tui [--workspace <PATH>]";
    match args.get(2..) {
        Some([]) => Ok(None),
        Some([option, workspace]) if option == "--workspace" && !workspace.is_empty() => {
            Ok(Some(PathBuf::from(workspace)))
        }
        Some([option]) => option
            .strip_prefix("--workspace=")
            .filter(|workspace| !workspace.is_empty())
            .map(PathBuf::from)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!(usage)),
        _ => anyhow::bail!(usage),
    }
}

fn print_root_help(locale: Option<&str>) {
    println!("{}", cli_text(locale, "cli-root-help", "Rivo — General Agent CLI\n\nUsage:\n  rivo <COMMAND>\n  rivo run --prompt <TEXT> [OPTIONS]\n  rivo run --stdin [OPTIONS]\n\nCommands:\n  run          Run a task\n  tui          Open the interactive terminal workspace\n  workspace    Manage local workspaces\n  config       Manage Vendor, Model, Provider and Credential\n  language     Manage local UI language files\n  sessions     View, resume or delete local sessions\n  mcp          Manage configured MCP servers\n  a2a          Manage A2A peers and the local A2A server\n  instance     Inspect the local Rivo instance\n  diagnostics  Create a redacted diagnostics bundle\n  upgrade      Check or apply platform updates\n  app-server   Start the local JSON-RPC bridge\n\nOptions:\n  -h, --help     Show help\n  -V, --version  Show version\n\nCommon task options: --vendor, --model, --provider-id, --auto-provider, --format and --approval-mode.\nTasks must be supplied explicitly with --prompt or --stdin. Run `rivo <COMMAND> --help` for command help."));
}

fn cli_help_locale(args: &[String]) -> anyhow::Result<Option<String>> {
    let mut locale = None;
    for (index, arg) in args.iter().enumerate() {
        if arg == "--language" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| anyhow::anyhow!("--language requires a canonical BCP 47 locale"))?;
            locale = Some(
                LocaleId::parse(value)
                    .map_err(|error| anyhow::anyhow!("invalid locale: {error}"))?
                    .to_string(),
            );
        } else if let Some(value) = arg.strip_prefix("--language=") {
            locale = Some(
                LocaleId::parse(value)
                    .map_err(|error| anyhow::anyhow!("invalid locale: {error}"))?
                    .to_string(),
            );
        }
    }
    Ok(locale)
}

fn cli_text(locale: Option<&str>, id: &str, fallback: &str) -> String {
    let locale = locale
        .and_then(|value| LocaleId::parse(value).ok())
        .unwrap_or_else(|| LocaleId::parse("en-US").expect("built-in locale"));
    LocalLanguageManager::from_environment()
        .ok()
        .and_then(|manager| ReloadableLanguageCatalog::load(&manager, &locale).ok())
        .and_then(|catalog| catalog.catalog().format(id, None))
        .unwrap_or_else(|| fallback.to_owned())
}

fn print_run_help() {
    RunCli::command().print_help().expect("stdout is writable");
    println!();
}

async fn run_upgrade_command(args: Vec<String>) -> anyhow::Result<()> {
    if matches!(args.as_slice(), [help] if matches!(help.as_str(), "--help" | "-h")) {
        println!(
            "{}",
            ui::text(
                "cli-upgrade-help",
                "Check or apply the latest archive for this platform.\n\nUsage: rivo upgrade [OPTIONS]\n\nOptions:\n      --check  Compare versions without downloading or installing\n      --apply  Download, verify and replace the installed release\n      --yes    Skip the interactive apply confirmation\n  -h, --help   Show help",
            )
        );
        return Ok(());
    }
    let mut apply = false;
    let mut yes = false;
    for arg in args {
        match arg.as_str() {
            "--check" if !apply => {}
            "--apply" if !apply => apply = true,
            "--yes" if apply && !yes => yes = true,
            _ => anyhow::bail!("Usage: rivo upgrade [--check | --apply [--yes]]"),
        }
    }
    if yes && !apply {
        anyhow::bail!("--yes requires --apply")
    }
    upgrade::run(apply, yes).await
}

/// A panic in a TUI reducer, renderer, or input path must not strand the user
/// in raw mode or the alternate screen. The hook is process-wide, so install
/// it once before either of the two TUI screens first enters raw mode.
fn install_tui_panic_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = crossterm::terminal::disable_raw_mode();
            let _ = crossterm::execute!(
                std::io::stdout(),
                crossterm::terminal::LeaveAlternateScreen,
                crossterm::event::DisableBracketedPaste,
                crossterm::cursor::Show
            );
            previous(info);
        }));
    });
}

async fn run_cli(args: Vec<String>) -> anyhow::Result<i32> {
    let cli = RunCli::parse_from(args);
    let text = read_task_input(&cli)?;
    let startup_args = serde_json::json!({
        "vendor": cli.vendor.clone(),
        "model": cli.model.clone(),
        "provider_id": cli.provider_id.clone(),
        "auto_provider": cli.auto_provider,
        "profile": format!("{:?}", cli.profile),
        "policy": format!("{:?}", cli.policy),
        "workspace": cli.workspace.clone(),
        "network": cli.network,
        "browser": cli.browser,
        "shell": cli.shell,
        "mcp_servers": cli.mcp_servers.clone(),
        "mcp_toolsets": cli.mcp_toolsets.clone(),
        "api_key_env_set": cli.api_key_env.is_some(),
        "language": cli.language.clone(),
    });
    if cli.max_subagents == Some(0) {
        anyhow::bail!("--max-subagents 必须是正整数");
    }
    if cli.approval_mode == Some(ApprovalMode::Manifest) && cli.approval_manifest.is_none() {
        anyhow::bail!("approval-mode=manifest 必须指定 --approval-manifest <path>");
    }
    if cli.approval_mode != Some(ApprovalMode::Manifest) && cli.approval_manifest.is_some() {
        anyhow::bail!("--approval-manifest 只能与 --approval-mode manifest 一起使用");
    }
    let config = ResolvedConfig::load(ConfigOverrides {
        vendor: cli.vendor,
        api_key_env: cli.api_key_env,
        provider_id: cli.provider_id,
        auto_provider: cli.auto_provider,
        model: cli.model,
        capability_profile: cli.profile,
        policy_profile: cli.policy,
        workspace: cli.workspace,
        browser_cdp_url: cli.browser_cdp_url,
        locale: cli.language,
    })?;
    init_telemetry(&config, "run", &startup_args)?;
    let known_api_keys = config.known_api_keys();
    let session = match Session::connect(config.clone()) {
        Ok(session) => Arc::new(session),
        Err(error) => {
            record_startup_failure(&config, "run", &error)?;
            return Err(session_startup_error(error));
        }
    };
    let media_refs = cli
        .image
        .iter()
        .map(|path| {
            rivo_session::import_media_asset(session.session_id(), path)
                .map_err(|error| anyhow::anyhow!(error))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mcp_toolsets = collect_mcp_toolsets(&cli.mcp_toolsets)?;
    let mut mcp_servers = cli.mcp_servers;
    for server in mcp_toolsets.keys() {
        if !mcp_servers.contains(server) {
            mcp_servers.push(server.clone());
        }
    }
    let options = TurnOptions {
        locale: config.locale.clone(),
        capability_profile: config.capability_profile,
        policy_profile: config.policy_profile,
        reasoning_effort: cli.reasoning_effort.unwrap_or_default(),
        network: cli.network,
        browser: cli.browser,
        computer: cli.computer,
        shell: cli.shell,
        mcp_servers,
        mcp_toolsets,
        trace: cli.trace,
        memory_recall: !cli.no_memory_recall,
        subagents_enabled: config.subagents_enabled && !cli.no_subagents,
        max_subagents: cli.max_subagents.unwrap_or(config.max_subagents),
        a2a_peers: cli.a2a_peers.into_iter().collect(),
    };
    let approval_mode = cli.approval_mode.unwrap_or_else(|| {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            ApprovalMode::Prompt
        } else {
            ApprovalMode::Deny
        }
    });
    let manifest = match (&cli.approval_manifest, approval_mode) {
        (Some(path), ApprovalMode::Manifest) => {
            Some(ManifestApprovals::load(path, &config.workspace)?)
        }
        _ => None,
    };
    execute_headless_turn(
        session,
        text,
        options,
        HeadlessRuntime {
            format: cli.format,
            approval_mode,
            manifest,
            known_api_keys,
            media_refs,
        },
    )
    .await
}

fn read_task_input(cli: &RunCli) -> anyhow::Result<String> {
    if cli.stdin {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        if text.trim().is_empty() {
            anyhow::bail!("--stdin 没有收到非空 UTF-8 任务");
        }
        return Ok(text);
    }

    let prompt = cli
        .prompt
        .as_deref()
        .expect("clap requires --prompt or --stdin");
    if prompt.trim().is_empty() {
        anyhow::bail!("--prompt 必须提供非空任务文本");
    }
    Ok(prompt.to_owned())
}

struct HeadlessRuntime {
    format: OutputFormat,
    approval_mode: ApprovalMode,
    manifest: Option<ManifestApprovals>,
    known_api_keys: Vec<String>,
    media_refs: Vec<rivo_core::MediaRef>,
}

async fn execute_headless_turn(
    session: Arc<Session>,
    text: String,
    options: TurnOptions,
    runtime: HeadlessRuntime,
) -> anyhow::Result<i32> {
    let HeadlessRuntime {
        format,
        approval_mode,
        mut manifest,
        known_api_keys,
        media_refs,
    } = runtime;
    let (sender, mut events) = session.clone().channel();
    sender
        .send(Intent::SetTurnOptions {
            options: options.clone(),
        })
        .await
        .context("设置 Turn options 失败")?;
    sender
        .send(if media_refs.is_empty() {
            Intent::SubmitTask { text }
        } else {
            Intent::SubmitTaskWithMedia { text, media_refs }
        })
        .await
        .context("会话执行失败")?;
    let mut exit_code = 0;
    let mut approval_denied = false;
    let mut terminal_seen = false;
    let mut last_metadata = None;
    let mut tool_arguments = HashMap::<String, serde_json::Value>::new();
    while let Some(SessionEvent { metadata, event }) = events.next().await {
        last_metadata = Some(metadata.clone());
        if format == OutputFormat::Jsonl {
            emit_jsonl_event(&metadata, &event, &known_api_keys);
        }
        let terminal = matches!(
            &event,
            AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
        );
        if options.trace {
            if let AgentEvent::SubagentConfirmationRequired {
                agent_id,
                task_id,
                tool_name,
                ..
            } = &event
            {
                eprintln!(
                    "rivo: subagent confirmation requested agent={agent_id:?} task={task_id:?} tool={tool_name}"
                );
            }
        }
        match event {
            AgentEvent::ModelDelta { text } => {
                if format == OutputFormat::Text {
                    print!("{text}");
                    std::io::stdout().flush()?;
                }
            }
            AgentEvent::FinalAnswer { .. } if format == OutputFormat::Text => {
                if !approval_denied {
                    exit_code = 0;
                }
                println!()
            }
            AgentEvent::FinalAnswer { .. } => {
                if !approval_denied {
                    exit_code = 0;
                }
            }
            AgentEvent::MediaReady { result, .. } => {
                if format == OutputFormat::Text {
                    match &result.delivery {
                        rivo_core::MediaDelivery::LocalPath { path } => {
                            eprintln!(
                                "{}",
                                ui::text_with(
                                    "cli-run-media-ready-path",
                                    &format!("rivo: media ready: {path}"),
                                    &[("path", path.clone())],
                                )
                            );
                        }
                        rivo_core::MediaDelivery::SignedUrl { url, .. } => {
                            eprintln!(
                                "{}",
                                ui::text_with(
                                    "cli-run-media-ready-url",
                                    &format!("rivo: media ready: {url}"),
                                    &[("url", url.clone())],
                                )
                            );
                        }
                    }
                }
            }
            AgentEvent::MediaStarted { operation, .. } => {
                if options.trace {
                    eprintln!(
                        "{}",
                        ui::text_with(
                            "cli-run-media-started",
                            &format!("rivo: media started: {operation:?}"),
                            &[("operation", format!("{operation:?}"))],
                        )
                    );
                }
            }
            AgentEvent::MediaFailed { message, .. } => {
                eprintln!(
                    "{}",
                    ui::text_with(
                        "cli-run-media-failed",
                        &format!("rivo: media failed: {message}"),
                        &[("message", message.clone())],
                    )
                );
                exit_code = 1;
            }
            AgentEvent::Error { message } => {
                eprintln!("rivo: {message}");
                exit_code = 1;
            }
            AgentEvent::Failure { message, details } => {
                eprintln!(
                    "rivo: {} [{}:{}] {}",
                    message,
                    format!("{:?}", details.stage).to_lowercase(),
                    details.code,
                    details.cause
                );
                exit_code = 1;
            }
            AgentEvent::BudgetUpdated {
                used_tokens,
                context_limit_tokens,
                steps,
                max_steps,
            } => {
                if options.trace {
                    eprintln!(
                        "rivo: budget tokens={used_tokens}/{context_limit_tokens} steps={steps}/{max_steps}"
                    );
                }
            }
            AgentEvent::ContextCompressed {
                omitted_start,
                omitted_end,
            } => {
                if options.trace {
                    eprintln!("rivo: context compressed omitted={omitted_start}..{omitted_end}");
                }
            }
            AgentEvent::SubagentQueued {
                agent_id, task_id, ..
            } => {
                if options.trace {
                    eprintln!("rivo: subagent queued agent={agent_id:?} task={task_id:?}");
                }
            }
            AgentEvent::SubagentStarted { agent_id, task_id } => {
                if options.trace {
                    eprintln!("rivo: subagent started agent={agent_id:?} task={task_id:?}");
                }
            }
            AgentEvent::SubagentCompleted { result } => {
                if options.trace {
                    eprintln!(
                        "rivo: subagent completed agent={:?} task={:?} state={:?} steps={}",
                        result.agent_id, result.task_id, result.state, result.usage.steps
                    );
                }
            }
            AgentEvent::ToolRequested {
                call_id, arguments, ..
            } => {
                tool_arguments.insert(call_id, arguments);
            }
            AgentEvent::ConfirmationRequired {
                request_id,
                call_id,
                tool_name,
                ..
            }
            | AgentEvent::SubagentConfirmationRequired {
                request_id,
                call_id,
                tool_name,
                ..
            } => {
                let arguments = tool_arguments.get(&call_id).cloned().unwrap_or_default();
                let allowed = match approval_mode {
                    ApprovalMode::Prompt
                        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() =>
                    {
                        prompt_for_confirmation(&tool_name)?
                    }
                    ApprovalMode::Prompt => {
                        eprintln!(
                            "{}",
                            ui::text(
                                "cli-run-approval-unavailable",
                                "rivo: approval prompt is unavailable without a TTY; request denied",
                            )
                        );
                        false
                    }
                    ApprovalMode::Deny => false,
                    ApprovalMode::Manifest => manifest.as_mut().is_some_and(|manifest| {
                        manifest.allows(&tool_name, &arguments, ApprovalScope::Once)
                    }),
                };
                if !allowed {
                    eprintln!(
                        "{}",
                        ui::text_with(
                            "cli-run-approval-denied",
                            &format!(
                                "rivo: approval denied for {tool_name}; use TTY prompt or an exact approval manifest rule"
                            ),
                            &[("tool", tool_name.clone())],
                        )
                    );
                    exit_code = 3;
                    approval_denied = true;
                }
                sender
                    .send(Intent::Confirm {
                        request_id,
                        allow: allowed,
                        reason: (!allowed)
                            .then_some("CLI approval policy denied this request".into()),
                        scope: ApprovalScope::Once,
                    })
                    .await?;
            }
            AgentEvent::InteractionRequired { request } => {
                eprintln!(
                    "{}",
                    ui::text_with(
                        "cli-run-interaction-noninteractive",
                        &format!(
                            "rivo: non-interactive mode cannot answer interaction {}",
                            request.request_id
                        ),
                        &[("id", request.request_id.clone())],
                    )
                );
                sender
                    .send(Intent::RespondInteraction {
                        request_id: request.request_id,
                        value: "cancel".into(),
                    })
                    .await?;
                exit_code = 1;
            }
            AgentEvent::ModelSelected { selection, route } => {
                if options.trace {
                    eprintln!(
                        "rivo: vendor={} model={} provider={}",
                        selection.vendor, selection.model, route.provider_id
                    );
                }
            }
            AgentEvent::SessionSettingsApplied { .. } | AgentEvent::SessionLocaleApplied { .. } => {
            }
            AgentEvent::PromptPrepared {
                revision,
                instruction_hashes,
                instructions_truncated,
            } => {
                if options.trace {
                    eprintln!(
                        "rivo: prompt revision={revision} instructions={} truncated={instructions_truncated}",
                        instruction_hashes.len()
                    );
                }
            }
            AgentEvent::Started { .. }
            | AgentEvent::ToolObservation { .. }
            | AgentEvent::ConfirmationResolved { .. }
            | AgentEvent::SubagentActivity { .. }
            | AgentEvent::MemoryCandidate { .. }
            | AgentEvent::MemoryRecalled { .. }
            | AgentEvent::MemoryInjected { .. }
            | AgentEvent::MemoryConfirmed { .. }
            | AgentEvent::MemoryRejected { .. }
            | AgentEvent::MemoryDeleted { .. }
            | AgentEvent::RetryAvailable { .. }
            | AgentEvent::GoalUpdated { .. }
            | AgentEvent::GoalContinuationScheduled { .. }
            | AgentEvent::GoalAudit { .. }
            | AgentEvent::GoalCompleted { .. }
            | AgentEvent::GoalBlocked { .. }
            | AgentEvent::PlanCreated { .. }
            | AgentEvent::PlanUpdated { .. }
            | AgentEvent::PlanApprovalRequired { .. }
            | AgentEvent::PlanApproved { .. }
            | AgentEvent::PlanRejected { .. }
            | AgentEvent::PlanExecutionStarted { .. }
            | AgentEvent::PlanStepStarted { .. }
            | AgentEvent::PlanStepCompleted { .. }
            | AgentEvent::PlanStepBlocked { .. }
            | AgentEvent::PlanCompleted { .. } => {}
            AgentEvent::Stopped { reason } => {
                if !approval_denied {
                    exit_code = exit_code.max(1);
                }
                if format == OutputFormat::Text {
                    eprintln!(
                        "{}",
                        ui::text_with(
                            "cli-run-stopped",
                            &format!("rivo: run stopped: {reason}"),
                            &[("reason", reason.clone())],
                        )
                    );
                }
            }
        }
        if terminal {
            terminal_seen = true;
            break;
        }
    }
    if !terminal_seen {
        eprintln!(
            "{}",
            ui::text(
                "cli-run-stream-ended",
                "rivo: session event stream ended without a terminal event",
            )
        );
        exit_code = exit_code.max(1);
        // A correctly functioning Session always emits its own terminal event.
        // Preserve the JSONL consumer contract if a driver/channel failure
        // nevertheless closes the stream after a run has identified itself.
        if format == OutputFormat::Jsonl {
            if let Some(metadata) = last_metadata.map(stream_end_terminal_metadata) {
                emit_jsonl_event(
                    &metadata,
                    &AgentEvent::Stopped {
                        reason: "session event stream ended unexpectedly".into(),
                    },
                    &known_api_keys,
                );
            }
        }
    }
    drop(events);
    drop(sender);
    if let Err(error) = session.shutdown_async().await {
        eprintln!(
            "{}",
            ui::text_with(
                "cli-run-shutdown-failed",
                &format!("rivo: session shutdown failed: {error}"),
                &[("error", error.to_string())],
            )
        );
    }
    Ok(exit_code)
}

fn stream_end_terminal_metadata(
    mut metadata: rivo_session::EventMetadata,
) -> rivo_session::EventMetadata {
    metadata.sequence = metadata.sequence.saturating_add(1);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    metadata.timestamp_utc_ms = metadata.timestamp_utc_ms.max(now);
    metadata
}

fn prompt_for_confirmation(tool_name: &str) -> anyhow::Result<bool> {
    eprint!("rivo: allow {tool_name} once? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn emit_jsonl_event(
    metadata: &rivo_session::EventMetadata,
    event: &AgentEvent,
    known_api_keys: &[String],
) {
    let event = public_jsonl_event(event);
    let value = serde_json::json!({
        "schema_version": 1,
        "session_id": metadata.session_id,
        "turn_id": metadata.turn_id,
        "sequence": metadata.sequence,
        "timestamp_utc_ms": metadata.timestamp_utc_ms,
        "event": event,
    });
    let sanitized = rivo_telemetry::redact_api_keys(&value, known_api_keys);
    println!("{}", sanitized);
}

/// JSONL intentionally projects tool events rather than serializing tool arguments or bodies.
/// Those values can contain user data and are available locally through the bounded session UI.
fn public_jsonl_event(event: &AgentEvent) -> serde_json::Value {
    match event {
        AgentEvent::ToolRequested {
            call_id,
            name,
            arguments,
        } => serde_json::json!({
            "type": "tool_requested",
            "call_id": call_id,
            "name": name,
            "arguments_sha256": canonical_json_sha256(arguments),
        }),
        AgentEvent::ToolObservation {
            call_id,
            name,
            result,
        } => serde_json::json!({
            "type": "tool_observation",
            "call_id": call_id,
            "name": name,
            "truncated": result.get("truncated").and_then(serde_json::Value::as_bool).unwrap_or(false),
            "has_evidence": result.get("evidence").is_some(),
        }),
        AgentEvent::MediaReady { call_id, result } => serde_json::json!({
            "type": "media_ready",
            "call_id": call_id,
            "asset": result.asset,
            "delivery": result.delivery,
        }),
        AgentEvent::MediaStarted { call_id, operation } => serde_json::json!({
            "type": "media_started",
            "call_id": call_id,
            "operation": operation,
        }),
        AgentEvent::MediaFailed {
            call_id,
            operation,
            message,
        } => serde_json::json!({
            "type": "media_failed",
            "call_id": call_id,
            "operation": operation,
            "message": message,
        }),
        AgentEvent::SubagentQueued {
            agent_id,
            task_id,
            call_id,
            label,
        } => serde_json::json!({
            "type": "subagent_queued",
            "agent_id": agent_id,
            "task_id": task_id,
            "call_id": call_id,
            "label": label,
        }),
        AgentEvent::SubagentActivity {
            agent_id,
            task_id,
            activity,
        } => {
            // 与工具事件一致，JSONL 不输出子代理工具的错误正文。
            let mut value = serde_json::json!({
                "type": "subagent_activity",
                "agent_id": agent_id,
                "task_id": task_id,
            });
            match activity {
                rivo_session::SubagentToolActivity::Requested { call_id, name } => {
                    value["kind"] = "requested".into();
                    value["call_id"] = call_id.as_str().into();
                    value["name"] = name.as_str().into();
                }
                rivo_session::SubagentToolActivity::Observed {
                    call_id,
                    name,
                    failed,
                    ..
                } => {
                    value["kind"] = "observed".into();
                    value["call_id"] = call_id.as_str().into();
                    value["name"] = name.as_str().into();
                    value["failed"] = (*failed).into();
                }
                rivo_session::SubagentToolActivity::ConfirmationResolved {
                    call_id,
                    tool_name,
                    allowed,
                    ..
                } => {
                    value["kind"] = "confirmation_resolved".into();
                    value["call_id"] = call_id.as_str().into();
                    value["name"] = tool_name.as_str().into();
                    value["allowed"] = (*allowed).into();
                }
            }
            value
        }
        AgentEvent::SubagentStarted { agent_id, task_id } => serde_json::json!({
            "type": "subagent_started",
            "agent_id": agent_id,
            "task_id": task_id,
        }),
        AgentEvent::SubagentCompleted { result } => serde_json::json!({
            "type": "subagent_completed",
            "agent_id": result.agent_id,
            "task_id": result.task_id,
            "state": result.state,
            "truncated": result.truncated,
            "usage": result.usage,
            "evidence_count": result.evidence.len(),
        }),
        AgentEvent::SubagentConfirmationRequired {
            agent_id,
            task_id,
            request_id,
            call_id,
            tool_name,
            session_scope_available,
            ..
        } => serde_json::json!({
            "type": "subagent_confirmation_required",
            "agent_id": agent_id,
            "task_id": task_id,
            "request_id": request_id,
            "call_id": call_id,
            "tool_name": tool_name,
            "session_scope_available": session_scope_available,
        }),
        _ => serde_json::to_value(event).unwrap_or_else(
            |error| serde_json::json!({"type":"serialization_error","message":error.to_string()}),
        ),
    }
}


async fn run_config_command(args: Vec<String>) -> anyhow::Result<i32> {
    if print_config_help(&args) {
        return Ok(0);
    }
    let command =
        match ConfigCli::try_parse_from(std::iter::once("rivo config".to_owned()).chain(args)) {
            Ok(cli) => cli.command.unwrap_or(ConfigCommand::Show),
            Err(error) => {
                let exit_code = error.exit_code();
                error.print().context("无法输出 config 命令帮助")?;
                return Ok(exit_code);
            }
        };
    let path = std::env::var_os("RIVO_CONFIG")
        .map(PathBuf::from)
        .or_else(config_file_path)
        .ok_or_else(|| {
            anyhow::anyhow!(ui::explicit_text(
                "cli-config-path-unresolved",
                "无法确定配置文件路径",
            ))
        })?;
    run_config_command_at(&path, command.into_args()).await?;
    Ok(0)
}

fn config_route_help_text() -> &'static str {
    "Preview deterministic Vendor/Model routing without making a request.\n\nUsage: rivo config route --vendor <VENDOR> [--model <MODEL>] [--provider-id <PROVIDER>]\n\nOptions: -h, --help  Show help"
}

fn print_config_help(args: &[String]) -> bool {
    let (id, fallback) = match args {
        [help] if matches!(help.as_str(), "--help" | "-h") => (
            "cli-config-help",
            "Manage Rivo Vendor, Model, Provider and Credential.\n\nUsage: rivo config [COMMAND]\n\nCommands: path, show, validate, set, unset, credentials, route, vendor, model, provider\n\nOptions: -h, --help  Show help",
        ),
        [command, help] if matches!(help.as_str(), "--help" | "-h") => match command.as_str() {
            "path" => (
                "cli-config-path-help",
                "Show the configuration file path.\n\nUsage: rivo config path\n\nOptions: -h, --help  Show help",
            ),
            "show" => (
                "cli-config-show-help",
                "Show the redacted effective configuration.\n\nUsage: rivo config show\n\nOptions: -h, --help  Show help",
            ),
            "validate" => (
                "cli-config-validate-help",
                "Validate configuration and the model catalog.\n\nUsage: rivo config validate\n\nOptions: -h, --help  Show help",
            ),
            "set" => (
                "cli-config-set-help",
                "Set a configuration value.\n\nUsage: rivo config set <KEY> [VALUE]\n\nOptions: -h, --help  Show help",
            ),
            "unset" => (
                "cli-config-unset-help",
                "Unset a configuration value.\n\nUsage: rivo config unset <KEY> [VALUE]\n\nOptions: -h, --help  Show help",
            ),
            "credentials" => (
                "cli-config-credentials-help",
                "Manage local credentials.\n\nUsage: rivo config credentials [COMMAND]\n\nCommands: path, show, set, unset, migrate\n\nOptions: -h, --help  Show help",
            ),
            "route" => (
                "cli-config-route-help",
                config_route_help_text(),
            ),
            "vendor" => (
                "cli-config-vendor-help",
                "Manage the local Vendor catalog.\n\nUsage: rivo config vendor <list|show|set|remove> [ARGS]\n\nOptions: -h, --help  Show help",
            ),
            "model" => (
                "cli-config-model-help",
                "Manage the canonical Model catalog.\n\nUsage: rivo config model <list|show|set|remove> [ARGS]\n\nOptions: -h, --help  Show help",
            ),
            "provider" => (
                "cli-config-provider-help",
                "Manage Provider connections.\n\nUsage: rivo config provider <list|show|set|remove> [ARGS]\n\nOptions: -h, --help  Show help",
            ),
            _ => return false,
        },
        [credentials, command, help]
            if credentials == "credentials" && matches!(help.as_str(), "--help" | "-h") =>
        {
            match command.as_str() {
                "path" => (
                    "cli-config-credentials-path-help",
                    "Show the credential file path.\n\nUsage: rivo config credentials path\n\nOptions: -h, --help  Show help",
                ),
                "show" => (
                    "cli-config-credentials-show-help",
                    "List credential names and saved state without showing secrets.\n\nUsage: rivo config credentials show\n\nOptions: -h, --help  Show help",
                ),
                "set" => (
                    "cli-config-credentials-set-help",
                    "Save a credential interactively or from an environment variable.\n\nUsage: rivo config credentials set <NAME> [--from-env <ENV>]\n\nOptions: -h, --help  Show help",
                ),
                "unset" => (
                    "cli-config-credentials-unset-help",
                    "Delete a credential.\n\nUsage: rivo config credentials unset <NAME>\n\nOptions: -h, --help  Show help",
                ),
                "migrate" => (
                    "cli-config-credentials-migrate-help",
                    "Migrate legacy plaintext credentials to encrypted storage.\n\nUsage: rivo config credentials migrate\n\nOptions: -h, --help  Show help",
                ),
                _ => return false,
            }
        }
        _ => return false,
    };
    println!("{}", ui::text(id, fallback));
    true
}

fn print_key_value_query(
    format: QueryOutputFormat,
    values: Vec<(&str, String)>,
) -> anyhow::Result<()> {
    print_query_values(format, None, values)
}

fn print_config_detail_query(
    format: QueryOutputFormat,
    text: String,
    values: Vec<(&str, String)>,
) -> anyhow::Result<()> {
    print_query_values(format, Some(text), values)
}

fn print_query_values(
    format: QueryOutputFormat,
    text_override: Option<String>,
    values: Vec<(&str, String)>,
) -> anyhow::Result<()> {
    let mut table = Table::new([
        ui::text("cli-output-field", "Field"),
        ui::text("cli-output-value", "Value"),
    ]);
    let mut json = serde_json::Map::new();
    let use_key_value_text = text_override.is_none();
    let mut text = text_override.unwrap_or_default();
    for (key, value) in values {
        if use_key_value_text {
            text.push_str(&format!("{key}={value}\n"));
        }
        table.push_row(vec![key.to_owned(), value.clone()]);
        json.insert(key.into(), serde_json::Value::String(value));
    }
    print_query(
        format,
        QueryOutput::new(text, table, serde_json::Value::Object(json)),
    )
}

/// Executes a config command against an explicit path so deterministic tests
/// do not need to mutate the process-wide `RIVO_CONFIG` environment.
async fn run_config_command_at(path: &std::path::Path, args: Vec<String>) -> anyhow::Result<()> {
    let command = args.first().map(String::as_str).unwrap_or("show");
    match command {
        "path" => println!("{}", path.display()),
        "show" => {
            let draft = read_model_routing_draft(path)?;
            println!("{}", toml::to_string_pretty(&draft.config)?);
        }
        "validate" => {
            // Validation of a saved document must not require a successful
            // discovery. Discovery freshness is an execution precondition,
            // not a prerequisite for inspecting or repairing configuration.
            let file = read_file_config(path)?;
            validate_model_routing_config(&file)?;
            println!("{}", ui::text("cli-config-valid", "valid"));
        }
        "route" => {
            let mut route_args = args.to_vec();
            let format = parse_query_format(&mut route_args)?;
            let vendor = route_args
                .iter()
                .position(|value| value == "--vendor")
                .and_then(|index| route_args.get(index + 1))
                .context(ui::explicit_text(
                    "cli-config-route-usage",
                    "用法: rivo config route --vendor <vendor> [--model <model>]",
                ))?;
            let model = route_args
                .iter()
                .position(|value| value == "--model")
                .and_then(|index| route_args.get(index + 1));
            let provider_id = route_args
                .iter()
                .position(|value| value == "--provider-id")
                .and_then(|index| route_args.get(index + 1));
            let file = read_file_config(path)?;
            let format = resolve_query_format(format, file.defaults.query_format);
            let route = resolve_available_route(
                &file,
                Some(vendor),
                model.map(String::as_str),
                provider_id.map(String::as_str),
            )?;
            print_key_value_query(
                format,
                vec![
                    ("vendor", route.vendor),
                    ("model", route.model),
                    ("provider", route.provider_id),
                    ("protocol", route.protocol.to_string()),
                    ("base_url", route.base_url),
                    ("priority", route.priority.to_string()),
                ],
            )?;
        }
        "credentials" => run_credentials_command(path, &args[1..])?,
        "vendor" | "model" | "provider" => {
            run_model_routing_config_command(path, command, &args[1..]).await?
        }
        "set" | "unset" => {
            upgrade_file_config(path)?;
            let draft = read_model_routing_draft(path)?;
            let mut file = draft.config;
            let key = args
                .get(1)
                .ok_or_else(|| {
                    anyhow::anyhow!(ui::text_with(
                        "cli-config-set-usage",
                        &format!("用法: rivo config {command} <key> [value]"),
                        &[("command", command.to_owned())],
                    ))
                })?;
            let value = args.get(2);
            let set = command == "set";
            match key.as_str() {
                "locale" => {
                    file.defaults.locale = if set {
                        let value = value.context(ui::explicit_text(
                            "cli-config-locale-missing",
                            "缺少 locale",
                        ))?;
                        rivo_i18n::LocaleId::parse(value)
                            .map_err(|error| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-locale-invalid",
                                    &format!("locale 无效: {error}"),
                                    &[("error", error.to_string())],
                                ))
                            })?
                            .to_string()
                    } else {
                        "en-US".into()
                    };
                }
                "query_format" => {
                    file.defaults.query_format = if set {
                        Some(
                            QueryOutputFormat::from_str(
                                value.context(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "query_format".into())],
                                ))?,
                                false,
                            )
                            .map_err(|error| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-invalid",
                                    &error,
                                    &[("key", "query_format".into()), ("error", error.clone())],
                                ))
                            })?
                                .into(),
                        )
                    } else {
                        None
                    };
                }
                "vendor" | "model" | "provider_id" => {
                    let target = match key.as_str() {
                        "vendor" => &mut file.defaults.vendor,
                        "model" => &mut file.defaults.model,
                        _ => &mut file.defaults.provider_id,
                    };
                    *target = if set {
                        Some(
                            value
                                .context(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", key.clone())],
                                ))?
                                .clone(),
                        )
                    } else {
                        None
                    };
                }
                "profile" => {
                    file.defaults.capability = if set {
                        Some(
                            value
                                .ok_or_else(|| {
                                    anyhow::anyhow!(ui::text_with(
                                        "cli-config-value-missing",
                                        "缺少 {$key} 的值",
                                        &[("key", "profile".into())],
                                    ))
                                })?
                                .parse()
                                .map_err(|e: String| anyhow::anyhow!(e))?,
                        )
                    } else {
                        None
                    }
                }
                "policy" => {
                    file.defaults.policy = if set {
                        Some(
                            value
                                .ok_or_else(|| {
                                    anyhow::anyhow!(ui::text_with(
                                        "cli-config-value-missing",
                                        "缺少 {$key} 的值",
                                        &[("key", "policy".into())],
                                    ))
                                })?
                                .parse()
                                .map_err(|e: String| anyhow::anyhow!(e))?,
                        )
                    } else {
                        None
                    }
                }
                "workspace" => {
                    file.defaults.workspace = if set {
                        Some(PathBuf::from(
                            value.ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "workspace".into())],
                                ))
                            })?,
                        ))
                    } else {
                        None
                    }
                }
                "budget.max_steps" => {
                    file.defaults.budget.max_steps = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "max_steps".into())],
                                ))
                            })?
                            .parse()?
                    } else {
                        rivo_session::BudgetConfig::default().max_steps
                    }
                }
                "budget.max_retries" => {
                    file.defaults.budget.max_retries = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "max_retries".into())],
                                ))
                            })?
                            .parse()?
                    } else {
                        rivo_session::BudgetConfig::default().max_retries
                    }
                }
                "budget.max_duration_seconds" => {
                    file.defaults.budget.max_duration_seconds = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "max_duration_seconds".into())],
                                ))
                            })?
                            .parse()?
                    } else {
                        rivo_session::BudgetConfig::default().max_duration_seconds
                    }
                }
                "budget.context_limit_tokens" => {
                    file.defaults.budget.context_limit_tokens = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "context_limit_tokens".into())],
                                ))
                            })?
                            .parse()?
                    } else {
                        rivo_session::BudgetConfig::default().context_limit_tokens
                    }
                }
                "budget.max_observation_bytes" => {
                    file.defaults.budget.max_observation_bytes = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "max_observation_bytes".into())],
                                ))
                            })?
                            .parse()?
                    } else {
                        rivo_session::BudgetConfig::default().max_observation_bytes
                    }
                }
                "logging.required" => {
                    file.defaults.logging.required = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "required".into())],
                                ))
                            })
                            .and_then(|value| value.parse().map_err(Into::into))?
                    } else {
                        false
                    }
                }
                "logging.retention_days" => {
                    file.defaults.logging.retention_days = if set {
                        value
                            .ok_or_else(|| {
                                anyhow::anyhow!(ui::text_with(
                                    "cli-config-value-missing",
                                    "缺少 {$key} 的值",
                                    &[("key", "retention_days".into())],
                                ))
                            })?
                            .parse()?
                    } else {
                        rivo_session::LoggingConfig::default().retention_days
                    }
                }
                "mcp.server" => {
                    if set {
                        let raw = value.ok_or_else(|| {
                            anyhow::anyhow!(ui::explicit_text(
                                "cli-config-mcp-json-missing",
                                "缺少 MCP server JSON",
                            ))
                        })?;
                        let server: rivo_session::McpServerConfig =
                            serde_json::from_str(raw).context(ui::explicit_text(
                                "cli-config-mcp-json-invalid",
                                "MCP server JSON 无效",
                            ))?;
                        if let Some(existing) = file
                            .mcp
                            .servers
                            .iter_mut()
                            .find(|existing| existing.name == server.name)
                        {
                            *existing = server;
                        } else {
                            file.mcp.servers.push(server);
                        }
                    } else {
                        let name = value.ok_or_else(|| {
                            anyhow::anyhow!(ui::explicit_text(
                                "cli-config-mcp-name-missing",
                                "缺少 MCP server name",
                            ))
                        })?;
                        file.mcp.servers.retain(|server| server.name != *name);
                    }
                }
                _ => anyhow::bail!(
                    "{}",
                    ui::text_with(
                        "cli-config-unsupported-field",
                        &format!("不支持的配置字段: {key}"),
                        &[("key", key.clone())],
                    )
                ),
            }
            commit_model_routing_draft(path, &draft.revision, &file)?;
            println!(
                "{}",
                ui::text_with(
                    "cli-config-updated",
                    &format!("updated {}", path.display()),
                    &[("path", path.display().to_string())],
                )
            );
        }
        _ => {
            return Err(anyhow::anyhow!(ui::explicit_text(
                "cli-config-usage",
                "用法: rivo config path|show|validate|set|unset|vendor|model|provider|credentials|route"
            )))
        }
    }
    Ok(())
}

fn prompt_masked_password(prompt: &str) -> std::io::Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    rpassword::read_password_with_config(
        rpassword::ConfigBuilder::new()
            .password_feedback_mask('*')
            .build(),
    )
}

fn run_credentials_command(path: &std::path::Path, args: &[String]) -> anyhow::Result<()> {
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!(
            "{}",
            ui::text(
                "cli-config-credentials-help",
                "Usage: rivo config credentials path|show|set <name>|unset <name>|migrate"
            )
        );
        return Ok(());
    }
    match args.first().map(String::as_str).unwrap_or("show") {
        "path" => println!("{}", rivo_session::credentials_file_path(path).display()),
        "show" => {
            for (name, status) in rivo_session::credential_names(path)? {
                let status = match status {
                    rivo_session::CredentialStatus::Encrypted => "encrypted",
                    rivo_session::CredentialStatus::Plaintext => "plaintext (will migrate on use)",
                };
                println!("{name}={status}");
            }
        }
        "set" => {
            let name = args.get(1).context(ui::explicit_text(
                "cli-config-credentials-set-usage",
                "用法: rivo config credentials set <环境变量名>",
            ))?;
            let value = if args.get(2).map(String::as_str) == Some("--from-env") {
                let environment = args.get(3).context(ui::explicit_text(
                    "cli-config-credentials-from-env-usage",
                    "用法: rivo config credentials set <name> --from-env <environment-variable>",
                ))?;
                if args.get(4).is_some() {
                    anyhow::bail!("{}", ui::explicit_text("cli-config-credentials-from-env-usage", "用法: rivo config credentials set <name> --from-env <environment-variable>"));
                }
                std::env::var(environment).with_context(|| {
                    ui::text_with(
                        "cli-config-env-missing",
                        &format!("环境变量未设置: {environment}"),
                        &[("name", environment.clone())],
                    )
                })?
            } else {
                if !std::io::stdin().is_terminal() {
                    anyhow::bail!("{}", ui::explicit_text("cli-config-credentials-noninteractive", "无法读取非交互式输入中的 API key；自动化调用请使用 --from-env <environment-variable>"));
                }
                let value = prompt_masked_password("API key: ")?;
                let confirmation = prompt_masked_password("Confirm API key: ")?;
                if value != confirmation {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-config-credentials-mismatch",
                            "两次输入的 API key 不一致"
                        )
                    );
                }
                value
            };
            if value.trim().is_empty() {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text("cli-config-credentials-empty", "API key 不能为空")
                );
            }
            rivo_session::set_credential(path, name, &value)?;
            println!(
                "{}",
                ui::text_with(
                    "cli-config-credential-saved",
                    &format!("credential saved for {name}"),
                    &[("name", name.clone())],
                )
            );
        }
        "unset" => {
            let name = args.get(1).context(ui::explicit_text(
                "cli-config-credentials-unset-usage",
                "用法: rivo config credentials unset <环境变量名>",
            ))?;
            let draft = read_model_routing_draft(path)?;
            let references = draft
                .config
                .providers
                .iter()
                .filter(|(_, provider)| provider.auth.credential.as_deref() == Some(name))
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>();
            if !references.is_empty() {
                anyhow::bail!(
                    "{}",
                    ui::text_with(
                        "cli-config-credentials-in-use",
                        &format!(
                            "Credential {name} 仍被 Provider 引用: {}；请先修正这些 Provider",
                            references.join(", ")
                        ),
                        &[("name", name.clone()), ("providers", references.join(", "))]
                    )
                );
            }
            rivo_session::unset_credential(path, name)?;
            println!(
                "{}",
                ui::text_with(
                    "cli-config-credential-removed",
                    &format!("credential removed for {name}"),
                    &[("name", name.clone())],
                )
            );
        }
        "migrate" => {
            let count = rivo_session::migrate_credentials(path)?;
            println!(
                "{}",
                ui::text_with(
                    "cli-config-credentials-migrated",
                    &format!("migrated {count} credential(s)"),
                    &[("count", count.to_string())],
                )
            );
        }
        _ => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-config-credentials-usage",
                "用法: rivo config credentials path|show|set|unset|migrate"
            )
        ),
    }
    Ok(())
}

async fn run_model_routing_config_command(
    path: &std::path::Path,
    kind: &str,
    args: &[String],
) -> anyhow::Result<()> {
    let mut args = args.to_vec();
    let operation = args.first().map(String::as_str).unwrap_or("list");
    if kind == "provider"
        && operation == "set"
        && matches!(args.get(1).map(String::as_str), Some("--help" | "-h"))
    {
        println!(
            "{}",
            ui::text(
                "cli-config-provider-set-help",
                "Manage Provider connections.\n\nUsage: rivo config provider set <ID> --base-url <URL> [--credential-name <NAME>] [--enabled <BOOL>] [--priority <N>] [--refresh] [--confirm <TOKEN>]\n\nOptions: -h, --help  Show help",
            )
        );
        return Ok(());
    }
    let format = if matches!(operation, "list" | "show") {
        parse_query_format(&mut args)?
    } else {
        None
    };
    let operation = args.first().map(String::as_str).unwrap_or("list");
    let is_read_only = matches!(operation, "list" | "show" | "providers")
        || (kind == "provider"
            && operation == "models"
            && matches!(
                args.get(1).map(String::as_str).unwrap_or("list"),
                "list" | "remote"
            ));
    if !is_read_only {
        upgrade_file_config(path)?;
    }
    let draft = read_model_routing_draft(path)?;
    let format = if matches!(operation, "list" | "show") {
        resolve_query_format(format, draft.config.defaults.query_format)
    } else {
        QueryOutputFormat::Text
    };
    if kind == "model" && operation == "providers" {
        let model_id = args.get(1).context(ui::explicit_text(
            "cli-config-model-providers-usage",
            "用法: rivo config model providers <model-id>",
        ))?;
        let models = merged_model_catalog(&draft.config)?;
        let model = models.get(model_id).with_context(|| {
            ui::text_with(
                "cli-config-model-not-found",
                &format!("Model 不存在: {model_id}"),
                &[("id", model_id.clone())],
            )
        })?;
        let providers = model_providers(&draft.config, &model.vendor, model_id)?;
        if providers.is_empty() {
            println!(
                "{}",
                ui::text_with(
                    "cli-config-no-provider",
                    &format!(
                        "no available provider for model={model_id} vendor={}",
                        model.vendor
                    ),
                    &[
                        ("model", model_id.clone()),
                        ("vendor", model.vendor.clone())
                    ],
                )
            );
            return Ok(());
        }
        for route in providers {
            println!(
                "{}\tavailable\tpriority={}",
                route.provider_id, route.priority
            );
        }
        return Ok(());
    }
    if kind == "provider" && matches!(operation, "models") {
        let models_operation = args.get(1).map(String::as_str).unwrap_or("list");
        let provider_id = args.get(2).context(ui::explicit_text(
            "cli-config-provider-models-usage",
            "用法: rivo config provider models list|remote|refresh <provider-id>",
        ))?;
        let provider = draft.config.providers.get(provider_id).with_context(|| {
            ui::text_with(
                "cli-config-provider-not-found",
                &format!("Provider 不存在: {provider_id}"),
                &[("id", provider_id.clone())],
            )
        })?;
        match models_operation {
            "list" => {
                println!("provider={provider_id}");
                println!(
                    "supported={}",
                    provider
                        .discovery
                        .supported
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "unknown".into())
                );
                println!(
                    "last_checked_at={}",
                    provider
                        .discovery
                        .last_checked_at
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "never".into())
                );
                if let Some(error) = &provider.discovery.last_error {
                    println!("last_error={error}");
                }
                for model in provider_models(&draft.config, provider_id)? {
                    println!("{}\t{}", model.model, model.vendor);
                }
            }
            "refresh" => {
                let updated = refresh_provider_models(path, &draft.revision, provider_id).await?;
                let discovery = &updated.config.providers[provider_id].discovery;
                if discovery.supported != Some(true) || discovery.last_error.is_some() {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-config-discovery-failed",
                            "模型发现失败；请检查 Provider 连接与认证引用",
                        )
                    );
                }
                println!("supported=true");
                print_discovered_models(discovery);
            }
            "remote" => {
                for model in discover_provider_models(path, provider_id).await? {
                    println!("{model}");
                }
            }
            _ => {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-config-provider-models-usage",
                        "用法: rivo config provider models list|remote|refresh <provider-id>"
                    )
                )
            }
        }
        return Ok(());
    }
    match operation {
        "list" => match kind {
            "vendor" => {
                let sources = vendor_catalog_sources(&draft.config)?;
                let mut table = Table::new(["ID", "Display name", "Source"]);
                let mut json = Vec::new();
                let mut text = String::new();
                for (id, value) in merged_vendor_catalog(&draft.config)? {
                    let source = format!("{:?}", sources[&id]);
                    text.push_str(&format!("{id}\t{}\tsource={source}\n", value.display_name));
                    table.push_row([id.clone(), value.display_name.clone(), source.clone()]);
                    json.push(serde_json::json!({"id": id, "display_name": value.display_name, "source": source}));
                }
                print_query(
                    format,
                    QueryOutput::new(text, table, serde_json::Value::Array(json)),
                )?;
            }
            "model" => {
                let filters = parse_model_list_filters(&mut args)?;
                if let Some(vendor) = &filters.vendor {
                    if !merged_vendor_catalog(&draft.config)?.contains_key(vendor) {
                        anyhow::bail!(
                            "{}",
                            ui::text_with(
                                "cli-config-vendor-not-found",
                                &format!("Vendor 不存在: {vendor}"),
                                &[("id", vendor.clone())]
                            )
                        );
                    }
                }
                let sources = model_catalog_sources(&draft.config)?;
                let mut table = Table::new([
                    "ID",
                    "Vendor",
                    "Display name",
                    "Protocols",
                    "Enabled",
                    "Priority",
                    "Source",
                ]);
                let mut json = Vec::new();
                let mut text = String::new();
                for (id, value) in merged_model_catalog(&draft.config)? {
                    if filters
                        .vendor
                        .as_deref()
                        .is_some_and(|vendor| value.vendor != vendor)
                        || !filters.state.includes(value.enabled)
                    {
                        continue;
                    }
                    let source = format!("{:?}", sources[&id]);
                    text.push_str(&format!(
                        "{id}\t{}\t{}\t{}\t{}\t{}\tsource={source}\n",
                        value.vendor,
                        value.display_name,
                        format_supported_protocols(&value.supported_protocols),
                        value.enabled,
                        value.priority
                    ));
                    table.push_row([
                        id.clone(),
                        value.vendor.clone(),
                        value.display_name.clone(),
                        format_supported_protocols(&value.supported_protocols),
                        value.enabled.to_string(),
                        value.priority.to_string(),
                        source.clone(),
                    ]);
                    json.push(serde_json::json!({"id": id, "vendor": value.vendor, "display_name": value.display_name, "supported_protocols": value.supported_protocols.iter().map(ToString::to_string).collect::<Vec<_>>(), "enabled": value.enabled, "priority": value.priority, "source": source}));
                }
                print_query(
                    format,
                    QueryOutput::new(text, table, serde_json::Value::Array(json)),
                )?;
            }
            "provider" => {
                let mut table = Table::new(["ID", "Base URL", "Priority", "Enabled"]);
                let mut json = Vec::new();
                let mut text = String::new();
                for (id, value) in &draft.config.providers {
                    text.push_str(&format!(
                        "{id}\t{}\t{}\t{}\n",
                        value.base_url, value.priority, value.enabled
                    ));
                    table.push_row([
                        id.clone(),
                        value.base_url.clone(),
                        value.priority.to_string(),
                        value.enabled.to_string(),
                    ]);
                    json.push(serde_json::json!({"id": id, "base_url": value.base_url, "priority": value.priority, "enabled": value.enabled}));
                }
                print_query(
                    format,
                    QueryOutput::new(text, table, serde_json::Value::Array(json)),
                )?;
            }
            _ => unreachable!(),
        },
        "show" => {
            let id = args.get(1).context(ui::explicit_text(
                "cli-config-show-id-missing",
                "show 需要 ID",
            ))?;
            match kind {
                "vendor" => {
                    let value = merged_vendor_catalog(&draft.config)?
                        .get(id)
                        .with_context(|| {
                            ui::text_with(
                                "cli-config-vendor-not-found",
                                &format!("Vendor 不存在: {id}"),
                                &[("id", id.clone())],
                            )
                        })?
                        .clone();
                    print_config_detail_query(
                        format,
                        toml::to_string_pretty(&value)?,
                        vec![("id", id.clone()), ("display_name", value.display_name)],
                    )?;
                }
                "model" => {
                    let value = merged_model_catalog(&draft.config)?
                        .get(id)
                        .with_context(|| {
                            ui::text_with(
                                "cli-config-model-not-found",
                                &format!("Model 不存在: {id}"),
                                &[("id", id.clone())],
                            )
                        })?
                        .clone();
                    print_config_detail_query(
                        format,
                        toml::to_string_pretty(&value)?,
                        vec![
                            ("id", id.clone()),
                            ("vendor", value.vendor),
                            ("display_name", value.display_name),
                            (
                                "supported_protocols",
                                format_supported_protocols(&value.supported_protocols),
                            ),
                            ("enabled", value.enabled.to_string()),
                            ("priority", value.priority.to_string()),
                        ],
                    )?;
                }
                "provider" => {
                    let value = draft.config.providers.get(id).with_context(|| {
                        ui::text_with(
                            "cli-config-provider-not-found",
                            &format!("Provider 不存在: {id}"),
                            &[("id", id.clone())],
                        )
                    })?;
                    print_config_detail_query(
                        format,
                        toml::to_string_pretty(value)?,
                        vec![
                            ("id", id.clone()),
                            ("base_url", value.base_url.clone()),
                            ("priority", value.priority.to_string()),
                            ("enabled", value.enabled.to_string()),
                        ],
                    )?;
                }
                _ => unreachable!(),
            }
        }
        "set" => {
            let id = args.get(1).context("set 需要 ID")?.clone();
            let provider_id = id.clone();
            let values = routing_flags(&args[2..])?;
            let allowed: &[&str] = match kind {
                "vendor" => &["display-name"],
                "model" => &[
                    "vendor",
                    "display-name",
                    "protocols",
                    "enable-protocol",
                    "disable-protocol",
                    "reasoning",
                    "priority",
                ],
                "provider" => &[
                    "base-url",
                    "credential-name",
                    "enabled",
                    "priority",
                    "confirm",
                    "refresh",
                ],
                _ => anyhow::bail!("未知配置对象"),
            };
            if kind == "provider" && values.contains_key("protocol") {
                anyhow::bail!(
                    "Provider 不再携带协议：协议由模型决定；请使用 `config model set <id> --enable-protocol/--disable-protocol/--protocols` 调整模型协议"
                );
            }
            for key in values.keys() {
                if !allowed.contains(&key.as_str()) {
                    anyhow::bail!("未知参数: --{key}");
                }
            }
            let mut config = draft.config;
            match kind {
                "vendor" => {
                    config.vendors.insert(
                        id,
                        VendorCatalogEntry {
                            display_name: required_flag(&values, "display-name")?.into(),
                        },
                    );
                }
                "model" => {
                    // 本地条目优先，否则以内置条目为基础，以便覆盖内置模型的协议列表。
                    let merged = merged_model_catalog(&config)?;
                    let previous = merged.get(&id);
                    let mut supported_protocols = values
                        .get("protocols")
                        .map(|value| parse_supported_protocols(value))
                        .transpose()?
                        .or_else(|| previous.map(|model| model.supported_protocols.clone()))
                        .unwrap_or_default();
                    if let Some(value) = values.get("enable-protocol") {
                        for protocol in parse_supported_protocols(value)? {
                            if !supported_protocols.contains(&protocol) {
                                supported_protocols.push(protocol);
                            }
                        }
                    }
                    if let Some(value) = values.get("disable-protocol") {
                        let disabled = parse_supported_protocols(value)?;
                        supported_protocols.retain(|protocol| !disabled.contains(protocol));
                        if supported_protocols.is_empty() {
                            anyhow::bail!("不能禁用模型的全部协议；模型至少需要一个支持协议");
                        }
                    }
                    if supported_protocols.is_empty() {
                        anyhow::bail!("缺少 --protocols；模型必须显式声明至少一个支持协议");
                    }
                    let supported_reasoning_efforts = values
                        .get("reasoning")
                        .map(|value| {
                            parse_supported_reasoning_efforts(value).map_err(anyhow::Error::msg)
                        })
                        .transpose()?
                        .or_else(|| previous.map(|model| model.supported_reasoning_efforts.clone()))
                        .unwrap_or_default();
                    let vendor = match values.get("vendor") {
                        Some(vendor) => vendor.clone(),
                        None => previous
                            .map(|model| model.vendor.clone())
                            .context("缺少 --vendor")?,
                    };
                    let display_name = match values.get("display-name") {
                        Some(name) => name.clone(),
                        None => previous
                            .map(|model| model.display_name.clone())
                            .context("缺少 --display-name")?,
                    };
                    let priority = if values.contains_key("priority") {
                        optional_priority(&values, "priority")?
                    } else {
                        previous.map(|model| model.priority).unwrap_or_default()
                    };
                    let enabled = previous.is_none_or(|model| model.enabled);
                    config.models.insert(
                        id,
                        ModelCatalogEntry {
                            vendor,
                            display_name,
                            supported_protocols,
                            supported_reasoning_efforts,
                            enabled,
                            priority,
                        },
                    );
                }
                "provider" => {
                    if values.contains_key("refresh")
                        && values.get("refresh") != Some(&"true".into())
                    {
                        anyhow::bail!("--refresh 不接受值；请直接使用 --refresh");
                    }
                    let previous = config.providers.get(&id);
                    let base_url = values
                        .get("base-url")
                        .cloned()
                        .or_else(|| previous.map(|provider| provider.base_url.clone()))
                        .context("缺少 --base-url")?;
                    let auth = if values.contains_key("credential-name") {
                        let credential_name = required_flag(&values, "credential-name")?;
                        if !rivo_session::credential_exists(path, credential_name)? {
                            anyhow::bail!(
                                "Credential {credential_name} 不存在，请先执行 `config credentials set {credential_name}`"
                            );
                        }
                        AuthConfig {
                            credential: Some(credential_name.into()),
                        }
                    } else {
                        previous
                            .map(|provider| provider.auth.clone())
                            .unwrap_or_default()
                    };
                    let enabled = optional_bool(
                        &values,
                        "enabled",
                        previous.is_none_or(|provider| provider.enabled),
                    )?;
                    let priority = if values.contains_key("priority") {
                        optional_priority(&values, "priority")?
                    } else {
                        previous
                            .map(|provider| provider.priority)
                            .unwrap_or_default()
                    };
                    let discovery = previous
                        .map(|provider| provider.discovery.clone())
                        .unwrap_or_default();
                    config.providers.insert(
                        id,
                        RoutingProviderConfig {
                            base_url,
                            auth,
                            enabled,
                            priority,
                            discovery,
                        },
                    );
                }
                _ => unreachable!(),
            }
            let plan = plan_model_routing_change(path, &draft.revision, &config)?;
            if values
                .get("confirm")
                .is_some_and(|token| token != &plan.confirmation_token)
            {
                anyhow::bail!("确认计划已变化；请重新读取并确认");
            }
            if !plan.provider_impacts.is_empty() && !values.contains_key("confirm") {
                println!("{}", serde_json::to_string_pretty(&plan)?);
                anyhow::bail!("连接变更需要 --confirm <confirmation_token> 确认");
            }
            let committed = commit_model_routing_change(
                path,
                &draft.revision,
                &config,
                values.get("confirm").map(String::as_str),
            )?;
            println!(
                "{}",
                ui::text_with(
                    "cli-config-saved-revision",
                    &format!("saved revision={}", committed.revision),
                    &[("revision", committed.revision.to_string())],
                )
            );
            if kind == "provider" {
                if values.contains_key("refresh") {
                    let refreshed =
                        refresh_provider_models(path, &committed.revision, &provider_id).await?;
                    let discovery = &refreshed.config.providers[&provider_id].discovery;
                    if discovery.supported != Some(true) || discovery.last_error.is_some() {
                        let error = discovery.last_error.clone().unwrap_or_else(|| {
                            ui::text("cli-config-model-discovery-failed", "Provider 模型发现失败")
                        });
                        anyhow::bail!("{error}");
                    }
                    println!(
                        "{}",
                        ui::text_with(
                            "cli-config-discovery-refreshed",
                            &format!("模型发现已刷新: {provider_id}"),
                            &[("provider", provider_id.clone())],
                        )
                    );
                    print_discovered_models(discovery);
                } else {
                    println!(
                        "{}",
                        ui::text_with(
                            "cli-config-discovery-invalidated",
                            &format!("模型发现已失效；请执行 `config provider models refresh {provider_id}`"),
                            &[("provider", provider_id.clone())],
                        )
                    );
                }
            }
        }
        "enable" | "disable" if kind == "model" => {
            let enabled = operation == "enable";
            let ids = args.get(1..).unwrap_or_default();
            if ids.is_empty() {
                anyhow::bail!("用法: rivo config model {operation} <model-id>...");
            }
            let builtin = read_default_catalog()?.models;
            let models = merged_model_catalog(&draft.config)?;
            let mut config = draft.config;
            let mut changed = false;
            for id in BTreeSet::<String>::from_iter(ids.iter().cloned()) {
                let Some(mut entry) = models.get(&id).cloned() else {
                    println!("model={id}\tmissing");
                    continue;
                };
                entry.enabled = enabled;
                let previous = config.models.get(&id).cloned();
                if builtin.get(&id) == Some(&entry) {
                    config.models.remove(&id);
                } else {
                    config.models.insert(id.clone(), entry);
                }
                changed |= previous != config.models.get(&id).cloned();
                println!(
                    "{}",
                    ui::text_with(
                        "cli-config-model-state",
                        &format!(
                            "model={id}\t{}",
                            if enabled { "enabled" } else { "disabled" }
                        ),
                        &[
                            ("id", id.clone()),
                            (
                                "state",
                                if enabled {
                                    "enabled".into()
                                } else {
                                    "disabled".into()
                                }
                            )
                        ],
                    )
                );
            }
            if changed {
                let committed = commit_model_routing_change(path, &draft.revision, &config, None)?;
                println!(
                    "{}",
                    ui::text_with(
                        "cli-config-saved-revision",
                        &format!("saved revision={}", committed.revision),
                        &[("revision", committed.revision.to_string())],
                    )
                );
            }
        }
        "remove" => {
            let id = args.get(1).context("remove 需要 ID")?;
            let plan = plan_model_routing_delete(path, kind, id)?;
            let force = match args.get(2..).unwrap_or_default() {
                [] => false,
                [flag] if flag == "--yes" => true,
                _ => anyhow::bail!("用法: rivo config {kind} remove <id> [--yes]"),
            };
            if !force {
                print_model_routing_delete_plan(&plan)?;
                confirm_model_routing_delete(kind, id)?;
            }
            let committed = delete_model_routing_config(path, &plan, &plan.confirmation_token)?;
            println!(
                "{}",
                ui::text_with(
                    "cli-config-removed-revision",
                    &format!("removed revision={}", committed.revision),
                    &[("revision", committed.revision.to_string())],
                )
            );
        }
        _ => anyhow::bail!(
            "用法: rivo config {kind} list|show <id>|set <id> ...|remove <id> [--yes]"
        ),
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ModelListState {
    All,
    Enabled,
    Disabled,
}

impl ModelListState {
    fn includes(self, enabled: bool) -> bool {
        match self {
            Self::All => true,
            Self::Enabled => enabled,
            Self::Disabled => !enabled,
        }
    }

    fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "all" => Ok(Self::All),
            "enabled" => Ok(Self::Enabled),
            "disabled" => Ok(Self::Disabled),
            _ => anyhow::bail!("--state 必须是 enabled、disabled 或 all"),
        }
    }
}

struct ModelListFilters {
    vendor: Option<String>,
    state: ModelListState,
}

fn parse_model_list_filters(args: &mut Vec<String>) -> anyhow::Result<ModelListFilters> {
    let mut vendor = None;
    let mut state = ModelListState::All;
    let mut state_seen = false;
    while args.len() > 1 {
        let index = 1;
        let value = args
            .get(index + 1)
            .filter(|value| !value.starts_with("--"))
            .with_context(|| format!("{} 缺少值", args[index]))?
            .clone();
        match args[index].as_str() {
            "--vendor" => {
                if vendor.replace(value).is_some() {
                    anyhow::bail!("配置参数重复: --vendor");
                }
            }
            "--state" => {
                if state_seen {
                    anyhow::bail!("配置参数重复: --state");
                }
                state = ModelListState::parse(&value)?;
                state_seen = true;
            }
            flag => anyhow::bail!("未知参数: {flag}"),
        }
        args.drain(index..=index + 1);
    }
    Ok(ModelListFilters { vendor, state })
}

fn print_discovered_models(discovery: &ModelDiscoveryCache) {
    if discovery.models.is_empty() {
        println!(
            "{}",
            ui::explicit_text(
                "cli-config-no-compatible-models",
                "模型发现成功，但没有发现模型目录中的模型",
            )
        );
        return;
    }
    for model in &discovery.models {
        println!("{model}");
    }
}

fn print_model_routing_delete_plan(
    plan: &rivo_session::ModelRoutingDeletePlan,
) -> anyhow::Result<()> {
    let mut display_plan = serde_json::to_value(plan)?;
    display_plan
        .as_object_mut()
        .expect("model routing delete plan serializes as an object")
        .remove("confirmation_token");
    println!("{}", serde_json::to_string_pretty(&display_plan)?);
    Ok(())
}

fn confirm_model_routing_delete(kind: &str, id: &str) -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        anyhow::bail!("删除需要交互确认；自动化调用请显式传入 --yes");
    }
    eprint!("确认删除 {kind} {id}？此操作不可恢复。 [y/N] ");
    std::io::stderr().flush()?;
    // Use terminal key events instead of a line-buffered read so Ctrl+C is a
    // deterministic cancellation on ConPTY as well as on a native terminal.
    // Restore the caller's raw-mode state even when event reading fails.
    let was_raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw {
        crossterm::terminal::enable_raw_mode()?;
    }
    let answer = (|| -> anyhow::Result<Option<char>> {
        loop {
            match crossterm::event::read()? {
                crossterm::event::Event::Key(key)
                    if matches!(
                        key.kind,
                        crossterm::event::KeyEventKind::Press
                            | crossterm::event::KeyEventKind::Repeat
                    ) =>
                {
                    if key.code == crossterm::event::KeyCode::Enter {
                        return Ok(None);
                    }
                    if key.code == crossterm::event::KeyCode::Char('c')
                        && key
                            .modifiers
                            .contains(crossterm::event::KeyModifiers::CONTROL)
                    {
                        return Ok(None);
                    }
                    if let crossterm::event::KeyCode::Char(character) = key.code {
                        return Ok(Some(character));
                    }
                }
                _ => {}
            }
        }
    })();
    let restore = if !was_raw {
        crossterm::terminal::disable_raw_mode()
    } else {
        Ok(())
    };
    restore?;
    let answer = answer?;
    if !answer.is_some_and(|value| is_affirmative_confirmation(&value.to_string())) {
        anyhow::bail!("已取消删除 {kind} {id}");
    }
    Ok(())
}

fn is_affirmative_confirmation(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn routing_flags(values: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    let mut index = 0;
    while index < values.len() {
        let flag = values[index]
            .strip_prefix("--")
            .context("配置参数必须以 -- 开头")?;
        if flag == "refresh" {
            if let Some(value) = values.get(index + 1) {
                if value == "--refresh" {
                    anyhow::bail!("配置参数重复: --refresh");
                }
                if !value.starts_with("--") {
                    anyhow::bail!("--refresh 不接受值；请直接使用 --refresh");
                }
            }
            result.insert(flag.into(), "true".into());
            index += 1;
            continue;
        }
        let value = values.get(index + 1).context("配置参数缺少值")?;
        if result.insert(flag.into(), value.clone()).is_some() {
            anyhow::bail!("配置参数重复: --{flag}");
        }
        index += 2;
    }
    Ok(result)
}

fn required_flag<'a>(values: &'a BTreeMap<String, String>, name: &str) -> anyhow::Result<&'a str> {
    values
        .get(name)
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .context(format!("缺少 --{name}"))
}

fn optional_priority(values: &BTreeMap<String, String>, name: &str) -> anyhow::Result<u16> {
    let value = values
        .get(name)
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(0);
    if value > 1000 {
        anyhow::bail!("--{name} 必须在 0..=1000");
    }
    Ok(value)
}

/// 按书写顺序解析协议列表；顺序即偏好，重复项被拒绝。
fn parse_supported_protocols(value: &str) -> anyhow::Result<Vec<ProviderKind>> {
    let mut protocols = Vec::new();
    for value in value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let protocol = value
            .parse::<ProviderKind>()
            .map_err(|error| anyhow::anyhow!(error))?;
        if protocols.contains(&protocol) {
            anyhow::bail!("协议重复: {protocol}");
        }
        protocols.push(protocol);
    }
    if protocols.is_empty() {
        anyhow::bail!("协议列表至少需要一个协议")
    }
    Ok(protocols)
}

fn format_supported_protocols(protocols: &[ProviderKind]) -> String {
    protocols
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn optional_bool(
    values: &BTreeMap<String, String>,
    name: &str,
    default: bool,
) -> anyhow::Result<bool> {
    Ok(values
        .get(name)
        .map(|value| value.parse::<bool>())
        .transpose()?
        .unwrap_or(default))
}

fn history_database_path() -> anyhow::Result<PathBuf> {
    let root = rivo_session::data_root_dir().context("无法确定用户数据目录")?;
    Ok(root.join("rivo").join("rivo.db"))
}

async fn delete_history_session_async(session_id: String) -> anyhow::Result<()> {
    let path = history_database_path()?;
    tokio::task::spawn_blocking(move || {
        let store = rivo_storage::Store::open(path)?;
        store.delete_session(&session_id)?;
        rivo_session::remove_media_assets(&session_id);
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("本地会话存储 worker 已中断")?
}

/// `rivo a2a serve` 的 Session 反向适配器。它只从 owner 已加载的普通配置与
/// `a2a-server.toml` 中的固定 alias 构造独立 Session；远端请求不能影响其中任何
/// 一个配置值，也无法取得 `IntentSender`。
struct CliInboundSessionDriver {
    base_config: ResolvedConfig,
    workspace_aliases: BTreeMap<String, PathBuf>,
    active: Arc<
        tokio::sync::Mutex<BTreeMap<InboundSessionRef, (rivo_session::IntentSender, A2aTaskId)>>,
    >,
    approval_broker: Option<Arc<LocalApprovalQueue>>,
}

impl CliInboundSessionDriver {
    fn new(
        base_config: ResolvedConfig,
        workspace_aliases: BTreeMap<String, PathBuf>,
        approval_broker: Option<Arc<LocalApprovalQueue>>,
    ) -> Self {
        Self {
            base_config,
            workspace_aliases,
            active: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
            // 未显式装配时仍 fail-closed；A2A 网络永远没有 approval route。
            approval_broker,
        }
    }

    fn fixed_config(&self, request: &InboundSessionStart) -> Result<ResolvedConfig, ServerError> {
        let workspace = self
            .workspace_aliases
            .get(&request.profile.workspace_alias)
            .cloned()
            .ok_or(ServerError::InvalidRequest)?;
        let capability = CapabilityProfile::from_str(&request.profile.capability_profile)
            .map_err(|_| ServerError::InvalidRequest)?;
        let policy = PolicyProfile::from_str(&request.profile.policy_ceiling)
            .map_err(|_| ServerError::InvalidRequest)?;
        // ServiceProfile validation has already limited policy to strict/medium and
        // research → strict; retain this defensive check at the Session boundary.
        if matches!(policy, PolicyProfile::FullControl)
            || (matches!(capability, CapabilityProfile::Research)
                && !matches!(policy, PolicyProfile::Strict))
        {
            return Err(ServerError::InvalidRequest);
        }
        let mut config = self.base_config.clone();
        config.workspace = workspace;
        config.capability_profile = capability;
        config.policy_profile = policy;
        config.budget.max_duration_seconds = config
            .budget
            .max_duration_seconds
            .min(request.profile.max_duration_seconds);
        Ok(config)
    }
}

#[async_trait]
impl InboundSessionDriver for CliInboundSessionDriver {
    async fn start(
        &self,
        request: InboundSessionStart,
        projector: Arc<dyn InboundSessionProjector>,
    ) -> Result<(), ServerError> {
        let config = self.fixed_config(&request)?;
        let session =
            Arc::new(Session::connect(config.clone()).map_err(|_| ServerError::InvalidRequest)?);
        let (sender, mut events) = session.channel();
        self.active.lock().await.insert(
            request.local_session_ref.clone(),
            (sender.clone(), request.task_id.clone()),
        );
        // `Session` 已创建且本机关联已建立后才把 task 标为 WORKING。这样即便
        // provider 在发出 Started 前初始化失败，FAILED 也能从合法状态转换，且
        // 远端不会看到“已接受但尚未映射 Session”的长期 SUBMITTED task。
        if projector
            .project(
                &request.peer_id,
                &request.task_id,
                &request.local_session_ref,
                InboundSessionEvent::Working,
            )
            .await
            .is_err()
        {
            self.active.lock().await.remove(&request.local_session_ref);
            return Err(ServerError::InvalidRequest);
        }
        let active = self.active.clone();
        let broker = self.approval_broker.clone();
        tokio::spawn(async move {
            let options = TurnOptions {
                locale: config.locale.clone(),
                capability_profile: config.capability_profile,
                policy_profile: config.policy_profile,
                reasoning_effort: Default::default(),
                network: request.profile.network_enabled,
                browser: request.profile.browser_enabled,
                computer: false,
                shell: false,
                mcp_servers: request.profile.mcp_servers.clone(),
                mcp_toolsets: request.profile.mcp_toolsets.clone(),
                // 远端 task 不继承本机 A2A peer、记忆或内部子代理选择；它们都不是
                // ServiceProfile 允许远端调用的 capability。
                a2a_peers: Default::default(),
                memory_recall: false,
                trace: false,
                subagents_enabled: false,
                max_subagents: 1,
            };
            // Local smoke only: hold a mapped task long enough to exercise the
            // cancellation boundary. Normal runs never set this variable.
            if let Ok(value) = std::env::var("RIVO_A2A_SMOKE_HOLD_MS") {
                if let Ok(milliseconds) = value.parse::<u64>() {
                    tokio::time::sleep(std::time::Duration::from_millis(milliseconds)).await;
                }
            }
            if request.profile.capability_profile == "coding"
                && std::env::var("RIVO_A2A_SMOKE_REQUIRE_APPROVAL").as_deref() == Ok("1")
            {
                let local_request = LocalApprovalRequest {
                    task_id: request.task_id.clone(),
                    peer_id: request.peer_id.clone(),
                    skill_id: request.profile.skill_id.clone(),
                    turn_id: format!("a2a-smoke-{}", request.task_id.0),
                    request_id: format!("approval-{}", request.task_id.0),
                    call_id: format!("approval-{}", request.task_id.0),
                    tool_name: "smoke.coding".into(),
                    canonical_args_sha256: hex::encode(Sha256::digest(b"{}")),
                    arguments_summary: "本机 smoke coding 审批".into(),
                    targets: Vec::new(),
                    program: None,
                    side_effects: vec!["workspace_write".into()],
                    redacted_summary: "等待服务端本机授权".into(),
                    expires_unix: unix_now()
                        .saturating_add(request.profile.approval_timeout_seconds),
                };
                if projector
                    .project(
                        &request.peer_id,
                        &request.task_id,
                        &request.local_session_ref,
                        InboundSessionEvent::LocalApprovalRequired,
                    )
                    .await
                    .is_err()
                {
                    active.lock().await.remove(&request.local_session_ref);
                    return;
                }
                let decision = match broker.clone() {
                    Some(queue) => tokio::task::spawn_blocking(move || {
                        queue.request_local_approval(&local_request)
                    })
                    .await
                    .unwrap_or(LocalApproval::Unavailable),
                    None => LocalApproval::Unavailable,
                };
                if !matches!(decision, LocalApproval::ApprovedOnce) {
                    let _ = projector
                        .project(
                            &request.peer_id,
                            &request.task_id,
                            &request.local_session_ref,
                            InboundSessionEvent::Rejected,
                        )
                        .await;
                    active.lock().await.remove(&request.local_session_ref);
                    return;
                }
            }
            if sender
                .send(Intent::SetTurnOptions { options })
                .await
                .is_err()
                || sender
                    .send(Intent::SubmitTask {
                        text: request.message.clone(),
                    })
                    .await
                    .is_err()
            {
                let _ = projector
                    .project(
                        &request.peer_id,
                        &request.task_id,
                        &request.local_session_ref,
                        InboundSessionEvent::Failed,
                    )
                    .await;
                active.lock().await.remove(&request.local_session_ref);
                return;
            }

            let mut tool_arguments = HashMap::<String, serde_json::Value>::new();
            while let Some(SessionEvent { event, .. }) = events.next().await {
                let projection = match event {
                    AgentEvent::Started { .. } => Some(InboundSessionEvent::Working),
                    AgentEvent::ToolRequested {
                        call_id, arguments, ..
                    } => {
                        tool_arguments.insert(call_id, arguments);
                        None
                    }
                    AgentEvent::ConfirmationRequired {
                        request_id,
                        call_id,
                        turn_id,
                        tool_name,
                        arguments_summary,
                        targets,
                        program,
                        side_effects,
                        ..
                    }
                    | AgentEvent::SubagentConfirmationRequired {
                        request_id,
                        call_id,
                        turn_id,
                        tool_name,
                        arguments_summary,
                        targets,
                        program,
                        side_effects,
                        ..
                    } => {
                        let _ = projector
                            .project(
                                &request.peer_id,
                                &request.task_id,
                                &request.local_session_ref,
                                InboundSessionEvent::LocalApprovalRequired,
                            )
                            .await;
                        // 仅本机 broker 可以产生 Confirm；远端 JSON-RPC 不存在对应
                        // 路由。缺 broker、超时或拒绝都发送一次性 deny 并结束 task。
                        // Session 保留原始工具 JSON 以执行；queue 只持久化其 canonical
                        // SHA-256，因此本机批准无法被换绑到不同参数。缺少 hash 时不能
                        // 安全形成一次性许可，直接 fail-closed。
                        let arguments_sha256 = tool_arguments
                            .get(&call_id)
                            .and_then(|arguments| rivo_a2a::canonical_json_sha256(arguments).ok());
                        let decision = match (broker.clone(), arguments_sha256) {
                            (Some(queue), Some(arguments_sha256)) => {
                                let local_request = LocalApprovalRequest {
                                    task_id: request.task_id.clone(),
                                    peer_id: request.peer_id.clone(),
                                    skill_id: request.profile.skill_id.clone(),
                                    turn_id,
                                    request_id: request_id.clone(),
                                    call_id,
                                    tool_name,
                                    canonical_args_sha256: arguments_sha256,
                                    arguments_summary,
                                    targets,
                                    program,
                                    side_effects,
                                    redacted_summary: "等待服务端本机授权".into(),
                                    expires_unix: unix_now()
                                        .saturating_add(request.profile.approval_timeout_seconds),
                                };
                                tokio::task::spawn_blocking(move || {
                                    queue.request_local_approval(&local_request)
                                })
                                .await
                                .unwrap_or(LocalApproval::Unavailable)
                            }
                            _ => LocalApproval::Unavailable,
                        };
                        match decision {
                            LocalApproval::ApprovedOnce => {
                                if sender
                                    .send(Intent::Confirm {
                                        request_id,
                                        allow: true,
                                        reason: None,
                                        scope: ApprovalScope::Once,
                                    })
                                    .await
                                    .is_ok()
                                {
                                    Some(InboundSessionEvent::Working)
                                } else {
                                    Some(InboundSessionEvent::Failed)
                                }
                            }
                            LocalApproval::Rejected
                            | LocalApproval::TimedOut
                            | LocalApproval::Unavailable => {
                                let _ = sender
                                    .send(Intent::Confirm {
                                        request_id,
                                        allow: false,
                                        reason: None,
                                        scope: ApprovalScope::Once,
                                    })
                                    .await;
                                Some(InboundSessionEvent::Rejected)
                            }
                        }
                    }
                    AgentEvent::FinalAnswer { text, .. } => {
                        Some(InboundSessionEvent::Completed { text })
                    }
                    AgentEvent::Error { .. } | AgentEvent::Failure { .. } => {
                        Some(InboundSessionEvent::Failed)
                    }
                    AgentEvent::Stopped { .. } => Some(InboundSessionEvent::Canceled),
                    _ => None,
                };
                if let Some(event) = projection {
                    let terminal = matches!(
                        event,
                        InboundSessionEvent::Completed { .. }
                            | InboundSessionEvent::Failed
                            | InboundSessionEvent::Rejected
                            | InboundSessionEvent::Canceled
                    );
                    let _ = projector
                        .project(
                            &request.peer_id,
                            &request.task_id,
                            &request.local_session_ref,
                            event,
                        )
                        .await;
                    if terminal {
                        break;
                    }
                }
            }
            active.lock().await.remove(&request.local_session_ref);
        });
        Ok(())
    }

    async fn cancel(&self, local_session: &InboundSessionRef) -> Result<(), ServerError> {
        let (sender, task_id) = self
            .active
            .lock()
            .await
            .get(local_session)
            .cloned()
            .ok_or(ServerError::TaskNotFound)?;
        if let Some(queue) = &self.approval_broker {
            // 取消先使已排队/刚批准但尚未消费的许可失效，再投递 Session cancel。
            // 若本机队列不可写，保留 task 为 working，避免报告已取消但副作用仍可执行。
            queue.invalidate_task(&task_id)?;
        }
        sender
            .send(Intent::CancelTurn)
            .await
            .map_err(|_| ServerError::InvalidRequest)
    }
}

struct CliInstanceControlHandler {
    registry: InstanceRegistry,
}

#[async_trait]
impl InstanceControlHandler for CliInstanceControlHandler {
    async fn handle(
        &self,
        _peer: &A2aPeerId,
        envelope: LanControlEnvelope,
    ) -> Result<serde_json::Value, ServerError> {
        let instance = self
            .registry
            .load()
            .map_err(|_| ServerError::InvalidRequest)?
            .into_iter()
            .find(|instance| instance.instance_id == envelope.target_instance_id)
            .ok_or(ServerError::InvalidRequest)?;
        let mut params = envelope.params;
        if let Some(object) = params.as_object_mut() {
            object.insert(
                "idempotency_key".into(),
                serde_json::Value::String(envelope.control.idempotency_key),
            );
            object.insert(
                "confirmation".into(),
                serde_json::Value::Bool(envelope.control.confirmation),
            );
        }
        let response = request_named_pipe(
            &instance.endpoint,
            &serde_json::json!({
                "jsonrpc":"2.0",
                "id": envelope.request_id,
                "method": envelope.method,
                "params": params,
            }),
            Duration::from_secs(10),
        )
        .await
        .map_err(|_| ServerError::InvalidRequest)?;
        if response.get("error").is_some() {
            return Err(ServerError::InvalidRequest);
        }
        Ok(response.get("result").cloned().unwrap_or(response))
    }
}




#[cfg(test)]
mod tests;
