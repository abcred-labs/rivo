use super::*;

pub(super) async fn run_mcp_command(args: Vec<String>) -> anyhow::Result<()> {
    if print_mcp_help(&args) {
        return Ok(());
    }
    let mut args = args;
    let operation = args.first().map(String::as_str).unwrap_or("list");
    let format = if matches!(operation, "list" | "show" | "inspect") {
        parse_query_format(&mut args)?
    } else {
        None
    };
    match args.as_slice() {
        [command] if command == "list" => {
            let config = ResolvedConfig::load(ConfigOverrides::default())?;
            let format = resolve_query_format(format, config.query_format);
            let mut text = String::new();
            let mut table = Table::new(["Name", "Enabled", "Capabilities", "Toolsets"]);
            let mut json = Vec::new();
            for server in &config.mcp_servers {
                let toolsets = if server.toolsets.is_empty() {
                    "legacy-all-tools".to_owned()
                } else {
                    server
                        .toolsets
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(",")
                };
                let capabilities = server
                    .allowed_capabilities
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",");
                text.push_str(&format!(
                    "{}\tenabled={}\tcapabilities={}\ttoolsets={}\n",
                    server.name, server.enabled, capabilities, toolsets
                ));
                table.push_row(vec![
                    server.name.clone(),
                    server.enabled.to_string(),
                    capabilities.clone(),
                    toolsets.clone(),
                ]);
                json.push(serde_json::json!({"name": server.name, "enabled": server.enabled, "capabilities": capabilities, "toolsets": toolsets}));
            }
            print_query(
                format,
                QueryOutput::new(text, table, serde_json::Value::Array(json)),
            )?;
            Ok(())
        }
        [command, name] if command == "show" => {
            let config = ResolvedConfig::load(ConfigOverrides::default())?;
            let format = resolve_query_format(format, config.query_format);
            let server = config
                .mcp_servers
                .iter()
                .find(|server| server.name == *name)
                .context(ui::explicit_text("cli-mcp-not-found", "MCP server 不存在"))?;
            let lines = mcp_server_details(server)?;
            if format == QueryOutputFormat::Text {
                for line in lines {
                    println!("{line}");
                }
            } else {
                let mut table = Table::new([
                    ui::text("cli-output-property", "Property"),
                    ui::text("cli-output-value", "Value"),
                ]);
                let mut json = serde_json::Map::new();
                for line in lines {
                    let (key, value) = line.split_once('=').context(ui::explicit_text(
                        "cli-mcp-config-invalid",
                        "MCP 配置输出无效",
                    ))?;
                    table.push_row(vec![key.to_owned(), value.to_owned()]);
                    json.insert(key.to_owned(), serde_json::Value::String(value.to_owned()));
                }
                print_query(
                    format,
                    QueryOutput::new(String::new(), table, serde_json::Value::Object(json)),
                )?;
            }
            Ok(())
        }
        [command, name] if command == "login" => {
            let config = ResolvedConfig::load(ConfigOverrides::default())?;
            let server = config
                .mcp_servers
                .iter()
                .find(|server| server.name == *name)
                .context(ui::explicit_text("cli-mcp-not-found", "MCP server 不存在"))?;
            let (url, oauth_config) = match &server.transport {
                McpTransport::StreamableHttp {
                    url,
                    auth: McpHttpAuth::OAuth(oauth_config),
                    ..
                } => (url, oauth_config),
                _ => anyhow::bail!(ui::explicit_text(
                    "cli-mcp-login-oauth-only",
                    "rivo mcp login 仅适用于配置了 --oauth 的 http server",
                )),
            };
            let store = rivo_tools::oauth::store::KeyringStore::new();
            rivo_tools::oauth::interactive_login(url, oauth_config, &store, &server.name).await?;
            println!(
                "{}",
                ui::text_with(
                    "cli-mcp-login-success",
                    &format!(
                        "MCP server {name} login succeeded; credentials stored in the system keychain"
                    ),
                    &[("name", name.clone())],
                )
            );
            Ok(())
        }
        [command, name] if matches!(command.as_str(), "test" | "inspect") => {
            let config = ResolvedConfig::load(ConfigOverrides::default())?;
            let format = if command == "inspect" {
                resolve_query_format(format, config.query_format)
            } else {
                QueryOutputFormat::Text
            };
            let server = config
                .mcp_servers
                .iter()
                .find(|server| server.name == *name)
                .context(ui::explicit_text("cli-mcp-not-found", "MCP server 不存在"))?;
            if !server.enabled {
                anyhow::bail!(ui::text_with(
                    "cli-mcp-disabled",
                    &format!("MCP server 未启用: {name}"),
                    &[("name", name.clone())],
                ));
            }
            // 交互式命令：提供 keychain 存储与浏览器登录（仅当 server 配置 auto_login 时才会拉起）。
            let store = rivo_tools::oauth::store::KeyringStore::new();
            let login = rivo_tools::oauth::BrowserLogin;
            let mut client = McpClient::connect_with_options(
                server,
                McpConnectOptions {
                    oauth_store: Some(&store),
                    oauth_login: Some(&login),
                    ..McpConnectOptions::default()
                },
            )
            .await?;
            client.initialize().await?;
            let tools = if server.allowed_capabilities.contains("tools") {
                client.list_tools().await?
            } else {
                Vec::new()
            };
            let resources = if server.allowed_capabilities.contains("resources") {
                client.list_resources().await?
            } else {
                Vec::new()
            };
            let prompts = if server.allowed_capabilities.contains("prompts") {
                client.list_prompts().await?
            } else {
                Vec::new()
            };
            if command == "test" || format == QueryOutputFormat::Text {
                println!(
                    "server={name} status=ready tools={} resources={} prompts={}",
                    tools.len(),
                    resources.len(),
                    prompts.len()
                );
                for tool in &tools {
                    println!(
                        "tool={}\t{}",
                        tool.name,
                        tool.description.as_deref().unwrap_or_default()
                    );
                }
                for resource in &resources {
                    println!(
                        "resource={}\t{}",
                        resource.uri,
                        resource.name.as_deref().unwrap_or_default()
                    );
                }
                for prompt in &prompts {
                    println!(
                        "prompt={}\t{}",
                        prompt.name,
                        prompt.description.as_deref().unwrap_or_default()
                    );
                }
            } else {
                let mut table = Table::new([
                    ui::text("cli-output-type", "Type"),
                    ui::text("cli-output-name", "Name"),
                    ui::text("cli-output-description", "Description"),
                ]);
                let mut tool_rows = Vec::new();
                let mut resource_rows = Vec::new();
                let mut prompt_rows = Vec::new();
                for tool in &tools {
                    let description =
                        query_output_summary(tool.description.as_deref().unwrap_or_default());
                    table.push_row(vec!["tool".into(), tool.name.clone(), description.clone()]);
                    tool_rows
                        .push(serde_json::json!({"name": tool.name, "description": description}));
                }
                for resource in &resources {
                    let description =
                        query_output_summary(resource.name.as_deref().unwrap_or_default());
                    table.push_row(vec![
                        "resource".into(),
                        resource.uri.clone(),
                        description.clone(),
                    ]);
                    resource_rows
                        .push(serde_json::json!({"uri": resource.uri, "name": description}));
                }
                for prompt in &prompts {
                    let description =
                        query_output_summary(prompt.description.as_deref().unwrap_or_default());
                    table.push_row(vec![
                        "prompt".into(),
                        prompt.name.clone(),
                        description.clone(),
                    ]);
                    prompt_rows
                        .push(serde_json::json!({"name": prompt.name, "description": description}));
                }
                print_query(
                    format,
                    QueryOutput::new(
                        String::new(),
                        table,
                        serde_json::json!({"server": name, "status": "ready", "tools": tool_rows, "resources": resource_rows, "prompts": prompt_rows}),
                    ),
                )?;
            }
            client.shutdown().await;
            Ok(())
        }
        [action, name] if matches!(action.as_str(), "enable" | "disable" | "remove") => {
            update_mcp_config(|file| {
                let index = file
                    .mcp
                    .servers
                    .iter()
                    .position(|server| server.name == *name)
                    .ok_or_else(|| {
                        anyhow::anyhow!(ui::text_with(
                            "cli-mcp-not-found",
                            &format!("MCP server 不存在: {name}"),
                            &[("name", name.clone())],
                        ))
                    })?;
                if action == "remove" {
                    file.mcp.servers.remove(index);
                } else {
                    file.mcp.servers[index].enabled = action == "enable";
                }
                Ok(())
            })?;
            println!(
                "{}",
                ui::text_with(
                    "cli-mcp-state-changed",
                    &format!("MCP server {name} {action}d"),
                    &[("name", name.clone()), ("action", action.clone())],
                )
            );
            Ok(())
        }
        [command, kind, name, target, rest @ ..] if command == "install" => {
            let server = parse_mcp_install(kind, name, target, rest)?;
            let server_name = server.name.clone();
            let needs_login = matches!(
                &server.transport,
                McpTransport::StreamableHttp {
                    auth: McpHttpAuth::OAuth(_),
                    ..
                }
            );
            // OAuth server 首次安装通常尚未登录：实时发现失败时先落配置，引导用户登录。
            let discovery = discover_mcp_server(&server).await;
            match discovery {
                Ok((tools, resources, prompts)) => {
                    persist_mcp_server(server)?;
                    println!(
                        "{}",
                        ui::text_with(
                            "cli-mcp-install-ready",
                            &format!("installed MCP server {server_name}; status=ready tools={} resources={} prompts={}", tools.len(), resources, prompts),
                            &[("name", server_name.clone()), ("tools", tools.len().to_string()), ("resources", resources.to_string()), ("prompts", prompts.to_string())],
                        )
                    );
                }
                Err(_) if needs_login => {
                    persist_mcp_server(server)?;
                    println!(
                        "{}",
                        ui::text_with(
                            "cli-mcp-install-oauth-pending",
                            &format!("installed MCP server {server_name}（OAuth 未登录，已跳过实时发现）；请运行 `rivo mcp login {server_name}`，随后 `rivo mcp inspect {server_name}` 验证"),
                            &[("name", server_name.clone())],
                        )
                    );
                }
                Err(error) => return Err(error),
            }
            Ok(())
        }
        _ => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-mcp-usage",
                "用法: rivo mcp list|show|inspect <server>|install|enable|disable|remove",
            )
        ),
    }
}

pub(super) fn print_mcp_help(args: &[String]) -> bool {
    let help = match args {
        [help] if matches!(help.as_str(), "--help" | "-h") => "管理已配置的 MCP server。\n\nUsage: rivo mcp <COMMAND>\n\nCommands:\n  list      列出 MCP server\n  show      显示脱敏配置\n  inspect   连接并发现远程能力\n  login     执行 OAuth 交互式登录\n  install   安装并验证 MCP server\n  enable    启用 MCP server\n  disable   禁用 MCP server\n  remove    删除 MCP server\n\nOptions:\n  -h, --help  显示帮助",
        [command, help] if matches!(help.as_str(), "--help" | "-h") => match command.as_str() {
            "list" => "列出已配置的 MCP server。\n\nUsage:\n  rivo mcp list",
            "show" => "显示 MCP server 的脱敏配置。\n\nUsage:\n  rivo mcp show <NAME>",
            "inspect" => "连接 MCP server 并发现 tools、resources 和 prompts。\n\nUsage:\n  rivo mcp inspect <NAME>",
            "login" => "为 HTTP MCP server 执行 OAuth 登录。\n\nUsage:\n  rivo mcp login <NAME>",
            "enable" => "启用 MCP server。\n\nUsage:\n  rivo mcp enable <NAME>",
            "disable" => "禁用 MCP server。\n\nUsage:\n  rivo mcp disable <NAME>",
            "remove" => "删除 MCP server。\n\nUsage:\n  rivo mcp remove <NAME>",
            "install" => "安装并验证 MCP server。\n\nUsage:\n  rivo mcp install <http|stdio> <NAME> <TARGET> [OPTIONS]\n\nCommands:\n  http   安装 Streamable HTTP server\n  stdio  安装本机 stdio server",
            _ => return false,
        },
        [install, kind, help]
            if install == "install" && matches!(help.as_str(), "--help" | "-h") =>
        {
            match kind.as_str() {
                "http" => "安装 Streamable HTTP MCP server。\n\nUsage:\n  rivo mcp install http <NAME> <HTTPS_URL> [OPTIONS]\n\nOptions:\n  --capability <LIST>     允许的能力\n  --toolset <SPEC>        命名 toolset；可重复\n  --header-env <H>=<ENV>  从环境变量读取 HTTP header\n  --bearer-env <ENV>      从环境变量读取 Bearer token\n  --oauth                 启用 OAuth\n  --allow-loopback        允许 loopback URL\n  --allow-sampling        允许受控 sampling",
                "stdio" => "安装本机 stdio MCP server。\n\nUsage:\n  rivo mcp install stdio <NAME> <PROGRAM> [OPTIONS]\n\nOptions:\n  --arg <ARG>           进程参数；可重复\n  --cwd <PATH>          进程工作目录\n  --env <KEY>=<ENV>     从环境变量传入进程环境\n  --capability <LIST>   允许的能力\n  --toolset <SPEC>      命名 toolset；可重复\n  --allow-sampling      允许受控 sampling",
                _ => return false,
            }
        }
        _ => return false,
    };
    let id = match args {
        [help] if matches!(help.as_str(), "--help" | "-h") => "cli-mcp-root-help",
        [command, help] if matches!(help.as_str(), "--help" | "-h") => match &command[..] {
            "list" => "cli-mcp-list-help",
            "show" => "cli-mcp-show-help",
            "inspect" => "cli-mcp-inspect-help",
            "login" => "cli-mcp-login-help",
            "enable" => "cli-mcp-enable-help",
            "disable" => "cli-mcp-disable-help",
            "remove" => "cli-mcp-remove-help",
            "install" => "cli-mcp-install-help",
            _ => return false,
        },
        [install, kind, help]
            if install == "install" && matches!(help.as_str(), "--help" | "-h") =>
        {
            match &kind[..] {
                "http" => "cli-mcp-install-http-help",
                "stdio" => "cli-mcp-install-stdio-help",
                _ => return false,
            }
        }
        _ => return false,
    };
    println!("{}", ui::text(id, help));
    true
}

/// Produces the safe, credential-reference-only representation used by
/// `rivo mcp show`; keeping it pure makes every transport/auth combination
/// testable without connecting to an MCP server or OS keychain.
pub(super) fn mcp_server_details(server: &McpServerConfig) -> anyhow::Result<Vec<String>> {
    let mut lines = vec![
        format!("name={}", server.name),
        format!("enabled={}", server.enabled),
        format!("allow_sampling={}", server.allow_sampling),
        format!(
            "capabilities={}",
            server
                .allowed_capabilities
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(",")
        ),
    ];
    for (name, toolset) in &server.toolsets {
        lines.push(format!(
            "toolset.{name}=risk:{},tools:{}",
            serde_json::to_value(toolset.risk)?
                .as_str()
                .unwrap_or("unknown"),
            toolset.tools.iter().cloned().collect::<Vec<_>>().join(",")
        ));
    }
    match &server.transport {
        McpTransport::Stdio { program, env, .. } => {
            lines.push(format!("transport=stdio program={program}"));
            if !env.is_empty() {
                lines.push(format!(
                    "env={}",
                    env.iter()
                        .map(|(key, source)| format!("{key}<-{source}"))
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
        }
        McpTransport::StreamableHttp {
            url,
            auth,
            allow_loopback,
            ..
        } => {
            lines.push(format!(
                "transport=http url={url} allow_loopback={allow_loopback}"
            ));
            lines.push(match auth {
                McpHttpAuth::None => "auth=none".into(),
                McpHttpAuth::Bearer { token_env } => format!("auth=bearer token_env={token_env}"),
                McpHttpAuth::OAuth(config) => format!(
                    "auth=oauth client_id={} token_env={} scopes={} auto_login={}",
                    config.client_id.as_deref().unwrap_or("<dynamic>"),
                    config.token_env.as_deref().unwrap_or("<unset>"),
                    config.scopes.join(","),
                    config.auto_login
                ),
            });
        }
    }
    Ok(lines)
}

pub(super) fn query_output_summary(value: &str) -> String {
    const LIMIT: usize = 160;
    let normalized = value.replace(['\n', '\r', '\t'], " ");
    if normalized.chars().count() <= LIMIT {
        normalized
    } else {
        format!("{}...", normalized.chars().take(LIMIT).collect::<String>())
    }
}

pub(super) fn persist_mcp_server(server: McpServerConfig) -> anyhow::Result<()> {
    update_mcp_config(|file| {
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
        Ok(())
    })
}

pub(super) async fn discover_mcp_server(
    server: &McpServerConfig,
) -> anyhow::Result<(Vec<String>, usize, usize)> {
    // 复用 keychain 中已有的 OAuth 会话（若有）；不在发现阶段强制拉起浏览器登录。
    let store = rivo_tools::oauth::store::KeyringStore::new();
    let mut client = McpClient::connect_with_options(
        server,
        McpConnectOptions {
            oauth_store: Some(&store),
            ..McpConnectOptions::default()
        },
    )
    .await?;
    client.initialize().await?;
    let tools = if server.allowed_capabilities.contains("tools") {
        client.list_tools().await?
    } else {
        Vec::new()
    };
    let resources = if server.allowed_capabilities.contains("resources") {
        client.list_resources().await?.len()
    } else {
        0
    };
    let prompts = if server.allowed_capabilities.contains("prompts") {
        client.list_prompts().await?.len()
    } else {
        0
    };
    let names = tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<BTreeSet<_>>();
    for (toolset_name, toolset) in &server.toolsets {
        if let Some(missing) = toolset.tools.iter().find(|name| !names.contains(*name)) {
            client.shutdown().await;
            anyhow::bail!(
                "{}",
                ui::text_with(
                    "cli-mcp-toolset-missing-tool",
                    &format!(
                        "MCP server {} 的 toolset {} 引用了未发现的工具 {}",
                        server.name, toolset_name, missing
                    ),
                    &[
                        ("server", server.name.clone()),
                        ("toolset", toolset_name.clone()),
                        ("tool", missing.clone())
                    ]
                )
            );
        }
    }
    client.shutdown().await;
    Ok((
        tools.into_iter().map(|tool| tool.name).collect(),
        resources,
        prompts,
    ))
}

pub(super) fn update_mcp_config(
    update: impl FnOnce(&mut FileConfig) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let path = std::env::var_os("RIVO_CONFIG")
        .map(PathBuf::from)
        .or_else(config_file_path)
        .ok_or_else(|| {
            anyhow::anyhow!(ui::explicit_text(
                "cli-config-path-unresolved",
                "无法确定配置文件路径"
            ))
        })?;
    let draft = read_model_routing_draft(&path)?;
    let mut file = draft.config;
    update(&mut file)?;
    commit_model_routing_draft(&path, &draft.revision, &file)?;
    Ok(())
}

pub(super) fn parse_mcp_install(
    kind: &str,
    name: &str,
    target: &str,
    values: &[String],
) -> anyhow::Result<McpServerConfig> {
    if name.trim().is_empty() || name.chars().any(char::is_whitespace) {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-mcp-name-invalid",
                "MCP server 名称不能为空且不能包含空白字符"
            )
        );
    }
    let mut capabilities = BTreeSet::new();
    let mut toolsets = BTreeMap::new();
    let mut header_env = BTreeMap::new();
    let mut stdio_args = Vec::new();
    let mut stdio_env = BTreeMap::new();
    let mut cwd = None;
    let mut bearer_env: Option<String> = None;
    let mut oauth_enabled = false;
    let mut oauth_client_id: Option<String> = None;
    let mut oauth_client_name: Option<String> = None;
    let mut oauth_token_env: Option<String> = None;
    let mut oauth_scopes: Vec<String> = Vec::new();
    let mut oauth_redirect_port: u16 = 0;
    let mut oauth_auto_login = false;
    let mut allow_loopback = false;
    let mut allow_sampling = false;
    let mut index = 0;
    while index < values.len() {
        let flag = values[index].as_str();
        // 无值布尔 flag 先行处理。
        if flag == "--oauth" {
            if kind != "http" {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text("cli-mcp-oauth-http-only", "--oauth 仅适用于 http MCP")
                );
            }
            oauth_enabled = true;
            index += 1;
            continue;
        }
        if flag == "--allow-loopback" {
            if kind != "http" {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-mcp-loopback-http-only",
                        "--allow-loopback 仅适用于 http MCP"
                    )
                );
            }
            allow_loopback = true;
            index += 1;
            continue;
        }
        if flag == "--auto-login" {
            if kind != "http" {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-mcp-auto-login-http-only",
                        "--auto-login 仅适用于 http MCP"
                    )
                );
            }
            oauth_enabled = true;
            oauth_auto_login = true;
            index += 1;
            continue;
        }
        if flag == "--allow-sampling" {
            allow_sampling = true;
            index += 1;
            continue;
        }
        let value = values.get(index + 1).ok_or_else(|| {
            anyhow::anyhow!(ui::text_with(
                "cli-mcp-flag-value-missing",
                &format!("{flag} 缺少值"),
                &[("flag", flag.to_owned())]
            ))
        })?;
        match flag {
            "--capability" => {
                for capability in value.split(',').filter(|value| !value.is_empty()) {
                    if !matches!(capability, "tools" | "resources" | "prompts") {
                        anyhow::bail!(
                            "{}",
                            ui::text_with(
                                "cli-mcp-capability-unknown",
                                &format!("未知 MCP capability: {capability}"),
                                &[("capability", capability.to_owned())]
                            )
                        );
                    }
                    capabilities.insert(capability.to_owned());
                }
            }
            "--toolset" => {
                let mut fields = value.splitn(3, ':');
                let toolset_name = fields.next().unwrap_or_default();
                let risk = match fields.next().unwrap_or_default() {
                    "read_only" => McpToolRisk::ReadOnly,
                    "action" => McpToolRisk::Action,
                    "unknown" => McpToolRisk::Unknown,
                    _ => anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-mcp-toolset-risk-invalid",
                            "toolset 风险必须是 read_only、action 或 unknown"
                        )
                    ),
                };
                let tools = fields
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter(|tool| !tool.trim().is_empty())
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>();
                if toolset_name.trim().is_empty() || tools.is_empty() {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-mcp-toolset-format-invalid",
                            "toolset 格式为 <name>:<risk>:<tool,tool>"
                        )
                    );
                }
                toolsets.insert(toolset_name.to_owned(), McpToolsetConfig { tools, risk });
            }
            "--header-env" => {
                let (header, env) = value.split_once('=').ok_or_else(|| {
                    anyhow::anyhow!(ui::explicit_text(
                        "cli-mcp-header-env-format-invalid",
                        "--header-env 格式为 <Header>=<ENV>"
                    ))
                })?;
                if header.trim().is_empty() || env.trim().is_empty() {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-mcp-header-env-format-invalid",
                            "--header-env 格式为 <Header>=<ENV>"
                        )
                    );
                }
                header_env.insert(header.to_owned(), env.to_owned());
            }
            "--arg" if kind == "stdio" => stdio_args.push(value.clone()),
            "--cwd" if kind == "stdio" => cwd = Some(PathBuf::from(value)),
            "--env" if kind == "stdio" => {
                let (key, source) = value.split_once('=').ok_or_else(|| {
                    anyhow::anyhow!(ui::explicit_text(
                        "cli-mcp-env-format-invalid",
                        "--env 格式为 <KEY>=<ENV>"
                    ))
                })?;
                if key.trim().is_empty() || source.trim().is_empty() {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text("cli-mcp-env-format-invalid", "--env 格式为 <KEY>=<ENV>")
                    );
                }
                stdio_env.insert(key.to_owned(), source.to_owned());
            }
            "--bearer-env" if kind == "http" => {
                if value.trim().is_empty() {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-mcp-bearer-env-missing",
                            "--bearer-env 需要环境变量名"
                        )
                    );
                }
                bearer_env = Some(value.clone());
            }
            "--oauth-client-id" if kind == "http" => {
                oauth_enabled = true;
                oauth_client_id = Some(value.clone());
            }
            "--oauth-client-name" if kind == "http" => {
                oauth_enabled = true;
                oauth_client_name = Some(value.clone());
            }
            "--oauth-token-env" if kind == "http" => {
                oauth_enabled = true;
                if value.trim().is_empty() {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-mcp-oauth-token-env-missing",
                            "--oauth-token-env 需要环境变量名"
                        )
                    );
                }
                oauth_token_env = Some(value.clone());
            }
            "--oauth-scope" if kind == "http" => {
                oauth_enabled = true;
                for scope in value.split(',').filter(|scope| !scope.trim().is_empty()) {
                    oauth_scopes.push(scope.to_owned());
                }
            }
            "--oauth-redirect-port" if kind == "http" => {
                oauth_enabled = true;
                oauth_redirect_port = value.parse().map_err(|_| {
                    anyhow::anyhow!(ui::explicit_text(
                        "cli-mcp-oauth-port-invalid",
                        "--oauth-redirect-port 必须是端口号"
                    ))
                })?;
            }
            _ => anyhow::bail!(
                "{}",
                ui::text_with(
                    "cli-mcp-install-flag-unsupported",
                    &format!("不支持的 MCP install 参数: {flag}"),
                    &[("flag", flag.to_owned())]
                )
            ),
        }
        index += 2;
    }
    if capabilities.is_empty() {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-mcp-capability-required",
                "必须至少声明一个 --capability"
            )
        );
    }
    if capabilities.contains("tools") && toolsets.is_empty() {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-mcp-toolset-required",
                "声明 tools capability 时必须配置至少一个精确 --toolset"
            )
        );
    }
    let http_auth = if bearer_env.is_some() && oauth_enabled {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-mcp-auth-conflict",
                "--bearer-env 与 --oauth 不能同时使用"
            )
        );
    } else if let Some(token_env) = bearer_env {
        McpHttpAuth::Bearer { token_env }
    } else if oauth_enabled {
        McpHttpAuth::OAuth(OAuthConfig {
            client_id: oauth_client_id,
            scopes: oauth_scopes,
            client_name: oauth_client_name,
            redirect_port: oauth_redirect_port,
            token_env: oauth_token_env,
            auto_login: oauth_auto_login,
        })
    } else {
        McpHttpAuth::None
    };
    let transport = match kind {
        "http" => McpTransport::StreamableHttp {
            url: target.to_owned(),
            header_env,
            auth: http_auth,
            allow_loopback,
        },
        "stdio" => {
            if !header_env.is_empty() {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-mcp-stdio-header-env-unsupported",
                        "stdio MCP 不支持 --header-env；请由进程环境提供凭据"
                    )
                );
            }
            McpTransport::Stdio {
                program: target.to_owned(),
                args: stdio_args,
                cwd,
                env: stdio_env,
            }
        }
        _ => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-mcp-transport-invalid",
                "MCP install transport 必须是 http 或 stdio"
            )
        ),
    };
    Ok(McpServerConfig {
        name: name.to_owned(),
        enabled: true,
        transport,
        allowed_capabilities: capabilities,
        toolsets,
        allow_sampling,
    })
}
