use super::*;
use clap::CommandFactory;
use rivo_llm::{MockLlm, ProviderError, ProviderResponse, StopReason, Usage};

fn fixture_config(model: &str) -> FileConfig {
    let mut file = FileConfig::default();
    file.vendors.insert(
        "fixture".into(),
        VendorCatalogEntry {
            display_name: "Fixture".into(),
        },
    );
    file.models.insert(
        model.into(),
        ModelCatalogEntry {
            vendor: "fixture".into(),
            display_name: model.into(),
            supported_protocols: Vec::from([ProviderKind::OpenAiChatCompletions]),
            supported_reasoning_efforts: BTreeSet::new(),
            enabled: true,
            priority: 0,
        },
    );
    let mut provider = RoutingProviderConfig {
        base_url: "https://example.test/v1".into(),
        auth: AuthConfig::default(),
        enabled: true,
        priority: 0,
        discovery: ModelDiscoveryCache::default(),
    };
    provider.discovery = ModelDiscoveryCache {
        config_fingerprint: Some(rivo_session::provider_connection_fingerprint(
            "primary", &provider,
        )),
        supported: Some(true),
        models: vec![model.into()],
        last_checked_at: Some(1),
        last_error: None,
    };
    file.providers.insert("primary".into(), provider);
    file.defaults.vendor = Some("fixture".into());
    file.defaults.model = Some(model.into());
    file
}

#[test]
fn tui_startup_load_upgrades_nested_schema3_config_before_reading() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let mut source = toml::to_string_pretty(&fixture_config("fixture-model")).unwrap();
    source = source.replacen("version = 6", "version = 3", 1);
    source.push_str("\n[supervision]\nenabled = false\n");
    std::fs::write(&path, source).unwrap();

    let config = load_tui_startup_file(&path).unwrap();
    assert_eq!(config.version, rivo_session::CONFIG_VERSION);
    let persisted = std::fs::read_to_string(&path).unwrap();
    assert!(persisted.contains("version = 6"));
    assert!(!persisted.contains("[supervision]"));
}

#[test]
fn config_remove_confirmation_defaults_to_no() {
    for answer in ["", "\n", "n", "N", "no", "anything else"] {
        assert!(!is_affirmative_confirmation(answer), "{answer:?}");
    }
    for answer in ["y", "Y", "yes", "YES", " Yes \n"] {
        assert!(is_affirmative_confirmation(answer), "{answer:?}");
    }
}

#[test]
fn missing_task_is_a_usage_error() {
    let error = RunCli::command()
        .try_get_matches_from(["rivo"])
        .unwrap_err();
    assert_eq!(error.exit_code(), 2);
}

#[test]
fn route_help_documents_provider_override() {
    let help = config_route_help_text();
    assert!(help.contains("--provider-id <PROVIDER>"));
}

#[test]
fn tui_workspace_option_is_parsed_without_accepting_other_arguments() {
    assert_eq!(
        parse_tui_workspace(&["rivo".into(), "tui".into()]).unwrap(),
        None
    );
    assert_eq!(
        parse_tui_workspace(&[
            "rivo".into(),
            "tui".into(),
            "--workspace".into(),
            "C:\\repo".into(),
        ])
        .unwrap(),
        Some(PathBuf::from("C:\\repo"))
    );
    assert_eq!(
        parse_tui_workspace(&["rivo".into(), "tui".into(), "--workspace=C:\\repo".into(),])
            .unwrap(),
        Some(PathBuf::from("C:\\repo"))
    );
    assert!(
        parse_tui_workspace(&["rivo".into(), "tui".into(), "--workspace".into(),]).is_err()
    );
    assert!(parse_tui_workspace(&["rivo".into(), "tui".into(), "--unknown".into(),]).is_err());
}

#[tokio::test]
async fn management_dispatch_help_paths_are_deterministic() {
    for args in [
        vec!["rivo".into(), "--help".into()],
        vec!["rivo".into(), "tui".into(), "--help".into()],
        vec!["rivo".into(), "config".into(), "--help".into()],
        vec!["rivo".into(), "mcp".into(), "--help".into()],
        vec!["rivo".into(), "a2a".into(), "--help".into()],
        vec!["rivo".into(), "sessions".into(), "--help".into()],
    ] {
        assert_eq!(run_program_with_args(args).await.unwrap(), 0);
    }
    run_config_command(vec!["--help".into()]).await.unwrap();
    run_mcp_command(vec!["--help".into()]).await.unwrap();
    run_a2a_command_at(std::path::Path::new("unused"), vec!["--help".into()])
        .await
        .unwrap();
    run_sessions_command_at(std::path::Path::new("unused"), vec!["--help".into()])
        .await
        .unwrap();
    assert!(diagnostics::run(vec!["--help".into()]).await.is_ok());
}

#[test]
fn structured_options_are_parsed() {
    let cli = RunCli::try_parse_from([
        "rivo",
        "--provider-id",
        "claude-connection",
        "--model",
        "claude",
        "--profile",
        "research",
        "--policy",
        "workspace",
        "--network",
        "--shell",
        "--a2a-peer",
        "peer-1",
        "--a2a-peer",
        "peer-1",
        "--prompt",
        "question",
        "--image",
        "error.png",
    ])
    .unwrap();
    assert_eq!(cli.provider_id.as_deref(), Some("claude-connection"));
    assert_eq!(cli.profile, Some(CapabilityProfile::Research));
    assert_eq!(cli.prompt.as_deref(), Some("question"));
    assert_eq!(cli.image, vec![PathBuf::from("error.png")]);
    assert!(cli.network);
    assert!(cli.shell);
    assert!(cli.mcp_servers.is_empty());
    assert_eq!(cli.a2a_peers, vec!["peer-1", "peer-1"]);
    assert!(!cli.trace);
    assert!(!cli.no_memory_recall);
}

#[test]
fn run_language_option_is_exposed_and_validated_by_session() {
    let cli =
        RunCli::try_parse_from(["rivo", "--language", "zh-CN", "--prompt", "任务"]).unwrap();
    assert_eq!(cli.language.as_deref(), Some("zh-CN"));
    let invalid =
        RunCli::try_parse_from(["rivo", "--language", "not_a_locale", "--prompt", "任务"])
            .unwrap();
    let error = ResolvedConfig::resolve(
        FileConfig::default(),
        &BTreeMap::new(),
        ConfigOverrides {
            locale: invalid.language,
            ..ConfigOverrides::default()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("locale"));
}

#[test]
fn bundled_cli_catalogs_contain_help_message_ids() {
    let directory = tempfile::tempdir().unwrap();
    let manager = LocalLanguageManager::new(directory.path());
    for locale in ["en-US", "zh-CN"] {
        let locale = LocaleId::parse(locale).unwrap();
        let catalog = ReloadableLanguageCatalog::load(&manager, &locale).unwrap();
        for id in CLI_MESSAGE_IDS {
            assert!(
                catalog.catalog().format(id, None).is_some(),
                "{locale} missing {id}"
            );
        }
    }
}

#[test]
fn stdin_and_jsonl_options_are_part_of_the_stable_run_interface() {
    let cli = RunCli::try_parse_from([
        "rivo run",
        "--stdin",
        "--format",
        "jsonl",
        "--approval-mode",
        "deny",
    ])
    .unwrap();
    assert!(cli.stdin);
    assert_eq!(cli.format, OutputFormat::Jsonl);
    assert_eq!(cli.approval_mode, Some(ApprovalMode::Deny));
}

#[tokio::test]
async fn headless_jsonl_run_consumes_session_events_to_a_terminal_answer() {
    let workspace = tempfile::tempdir().unwrap();
    let config = ResolvedConfig::resolve(
        fixture_config("mock-model"),
        &BTreeMap::new(),
        ConfigOverrides {
            model: Some("mock-model".into()),
            workspace: Some(workspace.path().to_path_buf()),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    let client = MockLlm::from_responses([Ok(ProviderResponse {
        message: rivo_core::Message::text(rivo_core::Role::Assistant, "fixture answer"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage {
            input_tokens: 2,
            output_tokens: 3,
            total_tokens: 5,
            ..Usage::default()
        },
        provider_raw: None,
        request_id: Some("fixture-request".into()),
        model: "mock-model".into(),
    })]);
    let session = Arc::new(Session::with_client(config, Arc::new(client)));
    let status = execute_headless_turn(
        session,
        "answer with a fixture".into(),
        TurnOptions::default(),
        HeadlessRuntime {
            format: OutputFormat::Jsonl,
            approval_mode: ApprovalMode::Deny,
            manifest: None,
            known_api_keys: vec![],
            media_refs: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(status, 0);
}

#[tokio::test]
async fn headless_run_maps_provider_failure_to_a_nonzero_terminal_status() {
    let workspace = tempfile::tempdir().unwrap();
    let config = ResolvedConfig::resolve(
        fixture_config("mock-model"),
        &BTreeMap::new(),
        ConfigOverrides {
            model: Some("mock-model".into()),
            workspace: Some(workspace.path().to_path_buf()),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    let client = MockLlm::from_responses([Err(ProviderError::invalid_response(
        "fixture provider failure",
    ))]);
    let session = Arc::new(Session::with_client(config, Arc::new(client)));
    let status = execute_headless_turn(
        session,
        "trigger fixture failure".into(),
        TurnOptions {
            trace: true,
            ..TurnOptions::default()
        },
        HeadlessRuntime {
            format: OutputFormat::Text,
            approval_mode: ApprovalMode::Deny,
            manifest: None,
            known_api_keys: vec![],
            media_refs: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(status, 1);
}

#[test]
fn approval_hash_is_independent_of_object_key_order() {
    let left = serde_json::json!({"path":"README.md","force":false});
    let right = serde_json::json!({"force":false,"path":"README.md"});
    assert_eq!(canonical_json_sha256(&left), canonical_json_sha256(&right));
}

#[test]
fn approval_manifest_defaults_to_one_call_and_hashes_nested_arrays_canonically() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let arguments = serde_json::json!([{"z": 1, "a": [true, null]}, "tail"]);
    let manifest_path = root.path().join("approval.json");
    std::fs::write(
        &manifest_path,
        serde_json::json!({
            "version": 1,
            "workspace": workspace.display().to_string(),
            "rules": [{
                "tool_name": "read_file",
                "arguments_sha256": canonical_json_sha256(&arguments),
                "scope": "once"
            }]
        })
        .to_string(),
    )
    .unwrap();
    let mut approvals = ManifestApprovals::load(&manifest_path, &workspace).unwrap();
    assert!(approvals.allows("read_file", &arguments, ApprovalScope::Once));
    assert!(!approvals.allows("read_file", &arguments, ApprovalScope::Once));
    assert!(matches!(
        ManifestApprovals::load(&root.path().join("missing.json"), &workspace),
        Err(error) if error.to_string().contains("无法读取审批清单")
    ));
}

#[test]
fn tui_panic_hook_is_safe_to_install_before_entering_raw_mode() {
    install_tui_panic_hook();
}

#[test]
fn mcp_http_install_uses_environment_references_and_exact_read_only_tools() {
    let server = parse_mcp_install(
        "http",
        "data",
        "https://mcp.example.test/stream",
        &[
            "--capability".into(),
            "tools,resources".into(),
            "--toolset".into(),
            "query:read_only:list_projects,query_data".into(),
            "--header-env".into(),
            "Authorization=DATA_MCP_TOKEN".into(),
        ],
    )
    .unwrap();
    assert!(server.allowed_capabilities.contains("tools"));
    assert_eq!(server.toolsets["query"].risk, McpToolRisk::ReadOnly);
    assert!(server.toolsets["query"].tools.contains("query_data"));
    assert!(matches!(
        server.transport,
        McpTransport::StreamableHttp { ref header_env, .. }
            if header_env["Authorization"] == "DATA_MCP_TOKEN"
    ));
}

#[test]
fn mcp_http_install_supports_bearer_env_auth() {
    let server = parse_mcp_install(
        "http",
        "atlassian",
        "https://mcp.atlassian.com/v1/mcp",
        &[
            "--capability".into(),
            "tools".into(),
            "--toolset".into(),
            "issues:read_only:getJiraIssue".into(),
            "--bearer-env".into(),
            "ATLASSIAN_API_TOKEN".into(),
        ],
    )
    .unwrap();
    assert!(matches!(
        server.transport,
        McpTransport::StreamableHttp { ref auth, .. }
            if *auth == McpHttpAuth::Bearer { token_env: "ATLASSIAN_API_TOKEN".into() }
    ));
}

#[test]
fn mcp_show_details_are_bounded_to_safe_transport_references() {
    let stdio = parse_mcp_install(
        "stdio",
        "docs",
        "mcp-docs",
        &[
            "--env".into(),
            "TOKEN=DOCS_TOKEN".into(),
            "--capability".into(),
            "resources".into(),
        ],
    )
    .unwrap();
    let details = mcp_server_details(&stdio).unwrap();
    assert!(details
        .iter()
        .any(|line| line == "transport=stdio program=mcp-docs"));
    assert!(details.iter().any(|line| line == "env=TOKEN<-DOCS_TOKEN"));

    let oauth = parse_mcp_install(
        "http",
        "remote",
        "https://mcp.example.test/stream",
        &[
            "--capability".into(),
            "tools".into(),
            "--toolset".into(),
            "read:read_only:search".into(),
            "--oauth-client-id".into(),
            "client-1".into(),
            "--oauth-token-env".into(),
            "REMOTE_TOKEN".into(),
            "--oauth-scope".into(),
            "read,offline".into(),
            "--auto-login".into(),
        ],
    )
    .unwrap();
    let details = mcp_server_details(&oauth).unwrap();
    assert!(details.iter().any(|line| line.contains("transport=http")));
    assert!(details
        .iter()
        .any(|line| line == "auth=oauth client_id=client-1 token_env=REMOTE_TOKEN scopes=read,offline auto_login=true"));
    assert!(details
        .iter()
        .any(|line| line.contains("toolset.read=risk:read_only")));
}

#[test]
fn mcp_http_install_supports_oauth_with_dynamic_registration() {
    let server = parse_mcp_install(
        "http",
        "ado",
        "https://mcp.dev.azure.com/contoso",
        &[
            "--capability".into(),
            "tools".into(),
            "--toolset".into(),
            "work:read_only:wit_list_work_items".into(),
            "--oauth".into(),
            "--oauth-scope".into(),
            "read,write".into(),
            "--oauth-token-env".into(),
            "ADO_OAUTH_ACCESS_TOKEN".into(),
        ],
    )
    .unwrap();
    match server.transport {
        McpTransport::StreamableHttp { auth, .. } => match auth {
            McpHttpAuth::OAuth(config) => {
                assert!(config.client_id.is_none());
                assert_eq!(config.scopes, vec!["read", "write"]);
                assert_eq!(config.token_env.as_deref(), Some("ADO_OAUTH_ACCESS_TOKEN"));
            }
            other => panic!("expected OAuth auth, got {other:?}"),
        },
        other => panic!("expected StreamableHttp, got {other:?}"),
    }
}

#[test]
fn mcp_http_install_auto_login_enables_oauth_and_flag() {
    let server = parse_mcp_install(
        "http",
        "ado",
        "https://mcp.dev.azure.com/contoso",
        &[
            "--capability".into(),
            "tools".into(),
            "--toolset".into(),
            "work:read_only:wit_list_work_items".into(),
            "--auto-login".into(),
        ],
    )
    .unwrap();
    match server.transport {
        McpTransport::StreamableHttp { auth, .. } => match auth {
            McpHttpAuth::OAuth(config) => {
                assert!(config.auto_login);
                // --auto-login 亦隐式启用 OAuth。
                assert!(config.client_id.is_none());
            }
            other => panic!("expected OAuth auth, got {other:?}"),
        },
        other => panic!("expected StreamableHttp, got {other:?}"),
    }
}

#[test]
fn mcp_http_install_rejects_bearer_and_oauth_together() {
    let error = parse_mcp_install(
        "http",
        "data",
        "https://mcp.example.test/stream",
        &[
            "--capability".into(),
            "tools".into(),
            "--toolset".into(),
            "query:read_only:list".into(),
            "--bearer-env".into(),
            "TOKEN".into(),
            "--oauth".into(),
        ],
    )
    .unwrap_err();
    assert!(error.to_string().contains("cannot be used together"));
}

#[test]
fn mcp_install_rejects_tools_without_an_exact_toolset() {
    let error = parse_mcp_install(
        "stdio",
        "data",
        "mcp-data",
        &["--capability".into(), "tools".into()],
    )
    .unwrap_err();
    assert!(error.to_string().contains("--toolset"));
}

#[test]
fn mcp_install_stdio_preserves_bounded_arguments_and_rejects_cross_transport_flags() {
    let server = parse_mcp_install(
        "stdio",
        "docs",
        "mcp-docs",
        &[
            "--arg".into(),
            "--safe".into(),
            "--cwd".into(),
            "fixtures".into(),
            "--env".into(),
            "TOKEN=DOCS_TOKEN".into(),
            "--capability".into(),
            "tools,prompts".into(),
            "--toolset".into(),
            "read:read_only:search,open".into(),
            "--allow-sampling".into(),
        ],
    )
    .unwrap();
    assert!(server.allow_sampling);
    assert!(server.allowed_capabilities.contains("prompts"));
    assert_eq!(server.toolsets["read"].risk, McpToolRisk::ReadOnly);
    assert!(matches!(
        server.transport,
        McpTransport::Stdio { ref program, ref args, ref cwd, ref env }
            if program == "mcp-docs"
                && args == &["--safe"]
                && cwd.as_deref() == Some(std::path::Path::new("fixtures"))
                && env["TOKEN"] == "DOCS_TOKEN"
    ));

    for (flag, value, expected) in [
        ("--oauth", None, "only supported for HTTP"),
        ("--allow-loopback", None, "only supported for HTTP"),
        (
            "--header-env",
            Some("Authorization=TOKEN"),
            "stdio MCP does not support --header-env",
        ),
    ] {
        let mut values = vec!["--capability".into(), "resources".into(), flag.into()];
        if let Some(value) = value {
            values.push(value.into());
        }
        let error = parse_mcp_install("stdio", "docs", "mcp-docs", &values).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn mcp_install_rejects_malformed_names_values_and_http_auth_options() {
    let cases = [
        (
            "http",
            "bad name",
            "https://mcp.example.test",
            vec!["--capability", "resources"],
            "name cannot be empty",
        ),
        (
            "http",
            "data",
            "https://mcp.example.test",
            vec!["--capability", "unknown"],
            "Unknown MCP capability",
        ),
        (
            "http",
            "data",
            "https://mcp.example.test",
            vec!["--capability", "tools", "--toolset", "bad:unsafe:list"],
            "toolset risk",
        ),
        (
            "http",
            "data",
            "https://mcp.example.test",
            vec![
                "--capability",
                "resources",
                "--oauth-redirect-port",
                "invalid",
            ],
            "must be a port number",
        ),
        (
            "http",
            "data",
            "https://mcp.example.test",
            vec![
                "--capability",
                "resources",
                "--header-env",
                "missing-equals",
            ],
            "<Header>=<ENV>",
        ),
    ];
    for (kind, name, target, values, expected) in cases {
        let values = values.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let error = parse_mcp_install(kind, name, target, &values).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn mcp_install_parser_covers_complete_transport_option_matrix() {
    let http = parse_mcp_install(
        "http",
        "catalog",
        "https://mcp.example.test/v1",
        &[
            "--capability".into(),
            "tools,resources,prompts".into(),
            "--toolset".into(),
            "catalog-read:read_only:list,get".into(),
            "--header-env".into(),
            "X-Trace=TRACE_ENV".into(),
            "--bearer-env".into(),
            "MCP_TOKEN".into(),
            "--allow-loopback".into(),
            "--allow-sampling".into(),
        ],
    )
    .unwrap();
    assert!(http.allow_sampling);
    assert_eq!(http.allowed_capabilities.len(), 3);
    assert!(matches!(
        http.transport,
        McpTransport::StreamableHttp {
            auth: McpHttpAuth::Bearer { token_env },
            allow_loopback: true,
            header_env,
            ..
        } if token_env == "MCP_TOKEN" && header_env["X-Trace"] == "TRACE_ENV"
    ));

    let oauth = parse_mcp_install(
        "http",
        "oauth-catalog",
        "https://mcp.example.test/v1",
        &[
            "--capability".into(),
            "resources".into(),
            "--oauth-client-id".into(),
            "client-id".into(),
            "--oauth-client-name".into(),
            "Rivo fixture".into(),
            "--oauth-token-env".into(),
            "OAUTH_TOKEN".into(),
            "--oauth-scope".into(),
            "read,write".into(),
            "--oauth-redirect-port".into(),
            "4321".into(),
            "--auto-login".into(),
        ],
    )
    .unwrap();
    assert!(matches!(
        oauth.transport,
        McpTransport::StreamableHttp {
            auth: McpHttpAuth::OAuth(OAuthConfig {
                client_id: Some(client_id),
                client_name: Some(client_name),
                token_env: Some(token_env),
                redirect_port: 4321,
                auto_login: true,
                scopes,
            }),
            ..
        } if client_id == "client-id" && client_name == "Rivo fixture" && token_env == "OAUTH_TOKEN" && scopes == vec!["read", "write"]
    ));

    let stdio = parse_mcp_install(
        "stdio",
        "local-catalog",
        "mcp-fixture",
        &[
            "--capability".into(),
            "tools".into(),
            "--toolset".into(),
            "safe:action:write".into(),
            "--arg".into(),
            "--serve".into(),
            "--cwd".into(),
            "fixture-workspace".into(),
            "--env".into(),
            "TOKEN=TOKEN_ENV".into(),
            "--allow-sampling".into(),
        ],
    )
    .unwrap();
    assert!(matches!(
        stdio.transport,
        McpTransport::Stdio { args, cwd: Some(cwd), env, .. }
            if args == vec!["--serve"] && cwd == std::path::Path::new("fixture-workspace") && env["TOKEN"] == "TOKEN_ENV"
    ));

    for (kind, values) in [
        ("invalid", vec!["--capability".into(), "resources".into()]),
        ("http", vec!["--unknown".into(), "value".into()]),
        ("http", vec!["--capability".into()]),
        (
            "stdio",
            vec!["--oauth".into(), "--capability".into(), "resources".into()],
        ),
        (
            "stdio",
            vec![
                "--allow-loopback".into(),
                "--capability".into(),
                "resources".into(),
            ],
        ),
        (
            "stdio",
            vec![
                "--auto-login".into(),
                "--capability".into(),
                "resources".into(),
            ],
        ),
    ] {
        assert!(parse_mcp_install(kind, "fixture", "target", &values).is_err());
    }
}

#[test]
fn cli_value_parsers_and_mcp_toolset_collection_reject_ambiguous_values() {
    assert_eq!(
        parse_capability("coding").unwrap(),
        CapabilityProfile::Coding
    );
    assert_eq!(parse_policy("strict").unwrap(), PolicyProfile::Strict);
    assert_eq!(parse_mcp_toolset("docs/read").unwrap(), "docs/read");
    for value in ["docs", "/read", "docs/", "docs/read/extra"] {
        assert!(parse_mcp_toolset(value).is_err(), "{value}");
    }
    assert!(parse_capability("not-a-mode").is_err());
    assert!(parse_policy("not-a-policy").is_err());
    assert!(collect_mcp_toolsets(&[
        "docs/read".into(),
        "docs/read".into(),
        "code/search".into()
    ])
    .is_ok_and(|sets| sets["docs"] == BTreeSet::from(["read".into()])
        && sets["code"].contains("search")));
    assert!(collect_mcp_toolsets(&["missing-separator".into()]).is_err());
}

#[test]
fn approval_manifest_accepts_only_the_exact_rule_and_call_limit() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let arguments = serde_json::json!({"path":"README.md","force":false});
    let manifest_path = root.path().join("approvals.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "workspace": workspace.display().to_string(),
            "rules": [{
                "tool_name": "apply_patch",
                "arguments_sha256": canonical_json_sha256(&arguments),
                "scope": "once",
                "max_calls": 1
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut approvals = ManifestApprovals::load(&manifest_path, &workspace).unwrap();
    assert!(!approvals.allows("apply_patch", &arguments, ApprovalScope::Session));
    assert!(approvals.allows("apply_patch", &arguments, ApprovalScope::Once));
    assert!(!approvals.allows("apply_patch", &arguments, ApprovalScope::Once));
    assert!(!approvals.allows(
        "apply_patch",
        &serde_json::json!({"path":"other.md","force":false}),
        ApprovalScope::Once
    ));
}

#[test]
fn approval_manifest_rejects_invalid_or_non_once_rules() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let path = root.path().join("invalid-approvals.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "workspace": workspace,
            "rules": [{
                "tool_name": "write_file",
                "arguments_sha256": "a".repeat(64),
                "scope": "session",
                "max_calls": 1
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let error = ManifestApprovals::load(&path, &workspace).err().unwrap();
    assert!(error.to_string().contains("scope=once"));
}

#[test]
fn approval_manifest_rejects_wrong_version_workspace_and_rule_shape() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let other_workspace = root.path().join("other-workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&other_workspace).unwrap();
    let path = root.path().join("approvals.json");
    let write = |value: serde_json::Value| {
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    write(serde_json::json!({
        "version": 2,
        "workspace": workspace,
        "rules": []
    }));
    assert!(ManifestApprovals::load(&path, &workspace)
        .err()
        .unwrap()
        .to_string()
        .contains("版本"));
    write(serde_json::json!({
        "version": 1,
        "workspace": other_workspace,
        "rules": []
    }));
    assert!(ManifestApprovals::load(&path, &workspace)
        .err()
        .unwrap()
        .to_string()
        .contains("不匹配"));
    write(serde_json::json!({
        "version": 1,
        "workspace": workspace,
        "rules": [{
            "tool_name": "",
            "arguments_sha256": "not-a-hash",
            "scope": "once",
            "max_calls": 0
        }]
    }));
    assert!(ManifestApprovals::load(&path, &workspace)
        .err()
        .unwrap()
        .to_string()
        .contains("规则无效"));
    std::fs::write(&path, "not json").unwrap();
    assert!(ManifestApprovals::load(&path, &workspace)
        .err()
        .unwrap()
        .to_string()
        .contains("JSON"));
}

#[test]
fn jsonl_projection_never_contains_tool_bodies() {
    let event = AgentEvent::ToolObservation {
        call_id: "tool-1".into(),
        name: "read_file".into(),
        result: serde_json::json!({"content":"secret body", "truncated":false}),
    };
    let text = public_jsonl_event(&event).to_string();
    assert!(text.contains("tool_observation"));
    assert!(!text.contains("secret body"));
}

#[test]
fn jsonl_subagent_projection_exposes_lifecycle_without_handoff_or_summary() {
    let result = rivo_core::SubagentResult {
        agent_id: rivo_core::AgentId("agent-1".into()),
        task_id: rivo_core::AgentTaskId("task-1".into()),
        state: rivo_core::AgentTaskState::Completed,
        summary: "private child handoff and answer".into(),
        evidence: Vec::new(),
        truncated: true,
        usage: rivo_core::SubagentUsage {
            input_tokens: 5,
            output_tokens: 8,
            steps: 2,
        },
    };
    let queued = public_jsonl_event(&AgentEvent::SubagentQueued {
        agent_id: result.agent_id.clone(),
        task_id: result.task_id.clone(),
        call_id: "call-audit".into(),
        label: "audit".into(),
    });
    let activity = public_jsonl_event(&AgentEvent::SubagentActivity {
        agent_id: result.agent_id.clone(),
        task_id: result.task_id.clone(),
        activity: rivo_session::SubagentToolActivity::Observed {
            call_id: "child-call".into(),
            name: "write_file".into(),
            failed: true,
            error: Some("private child error body".into()),
        },
    });
    assert_eq!(activity["kind"], "observed");
    assert_eq!(activity["failed"], true);
    assert!(!activity.to_string().contains("private child error body"));
    let completed = public_jsonl_event(&AgentEvent::SubagentCompleted { result });
    assert_eq!(queued["type"], "subagent_queued");
    assert_eq!(completed["type"], "subagent_completed");
    assert_eq!(completed["evidence_count"], 0);
    let text = format!("{queued}{completed}");
    assert!(!text.contains("private child handoff"));
    assert!(!text.contains("answer"));
}

#[test]
fn jsonl_started_projection_preserves_frozen_selection_and_route() {
    for provider in [
        rivo_session::ProviderSelection::Auto,
        rivo_session::ProviderSelection::Explicit {
            provider_id: "b".into(),
        },
    ] {
        let selection = ModelSelection {
            vendor: "openai".into(),
            model: "gpt-5".into(),
            provider,
        };
        let route = rivo_session::ResolvedRoute {
            vendor: selection.vendor.clone(),
            model: selection.model.clone(),
            provider_id: "b".into(),
            protocol: ProviderKind::OpenAiResponses,
            base_url: "https://fixture.example/v1".into(),
            priority: 200,
        };
        let event = AgentEvent::Started {
            provider: route.protocol,
            model: route.model.clone(),
            selection: Some(selection.clone()),
            route: Some(route.clone()),
            turn_id: "turn-route".into(),
            capability_profile: CapabilityProfile::General,
            policy_profile: PolicyProfile::Strict,
        };
        let projected = public_jsonl_event(&event);
        assert_eq!(projected["type"], "started");
        assert_eq!(
            projected["selection"],
            serde_json::to_value(selection).unwrap()
        );
        assert_eq!(projected["route"], serde_json::to_value(route).unwrap());
        assert_eq!(
            serde_json::from_value::<AgentEvent>(projected).unwrap(),
            event
        );
    }
}

#[test]
fn jsonl_projection_retains_public_metadata_for_all_non_tool_events() {
    let events = [
        AgentEvent::Started {
            provider: ProviderKind::OpenAiResponses,
            model: "fixture".into(),
            selection: None,
            route: None,
            turn_id: "turn-1".into(),
            capability_profile: CapabilityProfile::Plan,
            policy_profile: PolicyProfile::Medium,
        },
        AgentEvent::BudgetUpdated {
            used_tokens: 2,
            context_limit_tokens: 8,
            steps: 1,
            max_steps: 4,
        },
        AgentEvent::ContextCompressed {
            omitted_start: 1,
            omitted_end: 2,
        },
        AgentEvent::Stopped {
            reason: "fixture stopped".into(),
        },
    ];
    for event in events {
        let projected = public_jsonl_event(&event);
        assert_eq!(projected, serde_json::to_value(event).unwrap());
    }
    let observation = public_jsonl_event(&AgentEvent::ToolObservation {
        call_id: "call-1".into(),
        name: "read_file".into(),
        result: serde_json::json!({"truncated":true,"evidence":[]}),
    });
    assert_eq!(observation["type"], "tool_observation");
    assert_eq!(observation["truncated"], true);
    assert_eq!(observation["has_evidence"], true);
}

#[test]
fn jsonl_stream_end_terminal_metadata_preserves_turn_identity_and_order() {
    let terminal = stream_end_terminal_metadata(rivo_session::EventMetadata {
        session_id: "session-1".into(),
        turn_id: "turn-1".into(),
        sequence: 42,
        timestamp_utc_ms: 1,
    });
    assert_eq!(terminal.session_id, "session-1");
    assert_eq!(terminal.turn_id, "turn-1");
    assert_eq!(terminal.sequence, 43);
    assert!(terminal.timestamp_utc_ms >= 1);
}

#[test]
fn first_launch_setup_creates_provider_and_safe_credential_reference() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let setup = FirstLaunchSetup {
        provider_id: "first-run".into(),
        base_url: "https://example.test/v1".into(),
        workspace: workspace.clone(),
        credential: FirstLaunchCredential::Credential("first-run-key".into()),
    };
    let candidate = build_first_launch_config(&FileConfig::default(), &setup).unwrap();
    assert_eq!(
        candidate.defaults.workspace.as_deref(),
        Some(workspace.as_path())
    );
    assert_eq!(
        candidate.providers["first-run"].auth.credential.as_deref(),
        Some("first-run-key")
    );
    assert!(candidate.defaults.model.is_none());
    assert_eq!(candidate.providers["first-run"].discovery.supported, None);
    let mut state = tui_startup_state(&candidate).unwrap();
    let startup = state.startup.as_ref().expect("startup state");
    assert!(startup.route.is_none());
    assert!(!startup.catalog_models.is_empty());
    assert_eq!(
        handle_startup_key(&mut state, crossterm::event::KeyCode::Down.into()),
        StartupKeyAction::Continue
    );
    let startup = state.startup.as_mut().unwrap();
    startup.selected_row = startup.row_count() - 1;
    assert_eq!(
        handle_startup_key(&mut state, crossterm::event::KeyCode::Enter.into()),
        StartupKeyAction::Submit
    );
    assert_eq!(
        handle_startup_key(&mut state, crossterm::event::KeyCode::Esc.into()),
        StartupKeyAction::Exit
    );
    assert_eq!(
        handle_startup_key(
            &mut state,
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('c'),
                crossterm::event::KeyModifiers::CONTROL,
            ),
        ),
        StartupKeyAction::Exit
    );
}

#[test]
fn first_launch_escape_cancels_without_accepting_a_value() {
    let error = normalize_first_launch_input("\u{1b}\n", "default")
        .err()
        .unwrap();
    assert!(error.to_string().contains("First-launch setup cancelled"));
    assert_eq!(
        normalize_first_launch_input("\n", "default").unwrap(),
        "default"
    );
}

#[test]
fn first_launch_draft_does_not_read_credentials_or_overwrite_provider() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let setup = FirstLaunchSetup {
        provider_id: "incomplete".into(),
        base_url: "https://example.test/v1".into(),
        workspace,
        credential: FirstLaunchCredential::Credential("incomplete-key".into()),
    };
    let file = build_first_launch_config(&FileConfig::default(), &setup).unwrap();
    assert!(file.providers["incomplete"].discovery.models.is_empty());
    assert!(build_first_launch_config(&file, &setup).is_err());
}

#[tokio::test]
async fn first_launch_explicit_discovery_preserves_credentials_and_records_failure() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let config_path = directory.path().join("config.toml");
    let server = rivo_test_support::ScriptedHttpServer::start(vec![
        rivo_test_support::HttpResponse::json(r#"{"data":[{"id":"fixture-model"}]}"#),
    ])
    .unwrap();
    let setup = FirstLaunchSetup {
        provider_id: "verified".into(),
        base_url: format!("{}/v1", server.base_url()),
        workspace: workspace.clone(),
        credential: FirstLaunchCredential::Credential("verified-key".into()),
    };
    rivo_session::set_credential(&config_path, "verified-key", "first-launch-secret").unwrap();
    let mut file = FileConfig::default();
    file.models.insert(
        "fixture-model".into(),
        ModelCatalogEntry {
            vendor: "openai".into(),
            display_name: "Fixture model".into(),
            supported_protocols: Vec::from([ProviderKind::OpenAiChatCompletions]),
            supported_reasoning_efforts: BTreeSet::new(),
            enabled: true,
            priority: 0,
        },
    );
    std::fs::write(&config_path, toml::to_string_pretty(&file).unwrap()).unwrap();
    commit_first_launch_setup(&config_path, &mut file, &setup)
        .await
        .unwrap();
    assert_eq!(
        file.providers["verified"].discovery.models,
        vec!["fixture-model"]
    );
    assert!(file.defaults.model.is_none());
    assert!(config_path.is_file());
    assert_eq!(
        rivo_session::get_credential(&config_path, "verified-key").unwrap(),
        Some("first-launch-secret".into())
    );
    assert_eq!(server.finish().len(), 1);

    let failing_server =
        rivo_test_support::ScriptedHttpServer::start(vec![rivo_test_support::HttpResponse {
            status: 401,
            content_type: "application/json".into(),
            body: r#"{"error":{"message":"invalid credential"}}"#.into(),
        }])
        .unwrap();
    let failed_path = directory.path().join("failed-config.toml");
    let failed_setup = FirstLaunchSetup {
        provider_id: "failed".into(),
        base_url: format!("{}/v1", failing_server.base_url()),
        workspace,
        credential: FirstLaunchCredential::Credential("verified-key".into()),
    };
    let mut failed_file = FileConfig::default();
    let error = commit_first_launch_setup(&failed_path, &mut failed_file, &failed_setup)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("discovery failed"));
    assert!(failed_path.exists());
    assert!(failed_file.providers["failed"]
        .discovery
        .supported
        .is_none());
    assert_eq!(
        rivo_session::get_credential(&failed_path, "verified-key").unwrap(),
        Some("first-launch-secret".into())
    );
    assert_eq!(failing_server.finish().len(), 1);
}

#[test]
fn startup_selection_persists_all_confirmed_defaults() {
    let mut file = fixture_config("new-model");
    let selection = rivo_tui::StartupSelection {
        selection: ModelSelection {
            vendor: "fixture".into(),
            model: "new-model".into(),
            provider: ProviderSelection::Auto,
        },
        turn_options: TurnOptions {
            locale: "en-US".into(),
            reasoning_effort: Default::default(),
            capability_profile: CapabilityProfile::Coding,
            policy_profile: PolicyProfile::FullControl,
            network: true,
            browser: true,
            computer: false,
            shell: false,
            mcp_servers: vec!["docs".into(), "code".into()],
            mcp_toolsets: [("docs".into(), ["read".into()].into_iter().collect())]
                .into_iter()
                .collect(),
            memory_recall: false,
            trace: true,
            subagents_enabled: false,
            max_subagents: 5,
            a2a_peers: Default::default(),
        },
    };
    apply_startup_defaults(&mut file, &selection).unwrap();
    assert_eq!(file.defaults.provider_id, None);
    assert_eq!(file.defaults.model.as_deref(), Some("new-model"));
    assert_eq!(file.defaults.capability, Some(CapabilityProfile::Coding));
    assert_eq!(file.defaults.policy, Some(PolicyProfile::FullControl));
    assert!(file.defaults.network && file.defaults.browser && file.defaults.trace);
    assert!(!file.defaults.memory_recall);
    assert_eq!(file.defaults.mcp_servers, vec!["docs", "code"]);
    assert!(file.defaults.mcp_toolsets["docs"].contains("read"));
    assert_eq!(file.defaults.workspace, None);

    let workspace = PathBuf::from("fixture-workspace");
    let overrides = startup_config_overrides(&selection, Some(workspace.clone()));
    assert_eq!(overrides.workspace, Some(workspace));
}

#[test]
fn overlay_dispatch_keeps_palette_navigation_out_of_the_background() {
    use crossterm::event::KeyCode;

    let mut state = rivo_tui::AppState {
        command_input: String::new(),
        focus: rivo_tui::FocusTarget::Input,
        ..Default::default()
    };
    state.toggle_command_palette();

    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Down),
        Some(OverlayInputAction::Consumed)
    );
    assert_eq!(state.command_index, 1);
    assert_eq!(state.focus, rivo_tui::FocusTarget::Input);

    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Tab),
        Some(OverlayInputAction::Consumed)
    );
    assert_eq!(state.command_input, "quit");
    assert_eq!(state.focus, rivo_tui::FocusTarget::Input);

    state.command_input.clear();
    state.command_index = 3;
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Tab),
        Some(OverlayInputAction::Consumed)
    );
    assert_eq!(state.command_input, "retry");

    state.toggle_help_overlay();
    let sidebar = state.sidebar;
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::F(2)),
        Some(OverlayInputAction::Consumed)
    );
    assert_eq!(state.sidebar, sidebar);
}

#[test]
fn overlay_dispatch_covers_empty_freeform_confirmation_and_detail_boundaries() {
    use crossterm::event::KeyCode;

    let mut state = rivo_tui::AppState {
        interaction: Some(rivo_tui::InteractionModalState {
            request: rivo_session::InteractionRequest {
                request_id: "freeform-request".into(),
                title: "fixture".into(),
                body: "fixture body".into(),
                options: Vec::new(),
                allow_freeform: true,
            },
            selected: 0,
            freeform: String::new(),
        }),
        ..Default::default()
    };
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Enter),
        Some(OverlayInputAction::Consumed)
    );
    assert!(state.notice.contains("请先选择"));
    dispatch_overlay_key(&mut state, KeyCode::Char('答'));
    dispatch_overlay_key(&mut state, KeyCode::Char('案'));
    dispatch_overlay_key(&mut state, KeyCode::Backspace);
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Enter),
        Some(OverlayInputAction::RespondInteraction {
            request_id: "freeform-request".into(),
            value: "答".into(),
        })
    );
    dispatch_overlay_key(&mut state, KeyCode::PageDown);
    dispatch_overlay_key(&mut state, KeyCode::Esc);
    assert!(state.notice.contains("明确响应"));

    state.interaction = None;
    state.pending_request_id = Some("confirmation-request".into());
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Char('a')),
        Some(OverlayInputAction::Consumed)
    );
    assert!(state.notice.contains("不支持本会话授权"));
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Esc),
        Some(OverlayInputAction::Confirm {
            request_id: "confirmation-request".into(),
            allow: false,
            reason: Some("Esc 拒绝确认".into()),
            scope: ApprovalScope::Once,
        })
    );
    dispatch_overlay_key(&mut state, KeyCode::PageUp);
    dispatch_overlay_key(&mut state, KeyCode::Down);

    state.pending_request_id = None;
    state.pending_memory_candidate = Some(("memory-id".into(), "body-hash".into()));
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Char('y')),
        Some(OverlayInputAction::ConfirmMemory {
            candidate_id: "memory-id".into(),
            body_sha256: "body-hash".into(),
            allow: true,
        })
    );
    state.pending_memory_candidate = None;

    state.diagnostic_detail_open = true;
    dispatch_overlay_key(&mut state, KeyCode::PageDown);
    dispatch_overlay_key(&mut state, KeyCode::Up);
    dispatch_overlay_key(&mut state, KeyCode::Char('r'));
    assert!(state.notice.contains("没有可重试步骤"));
    dispatch_overlay_key(&mut state, KeyCode::Enter);
    assert!(!state.diagnostic_detail_open);

    state.help_overlay = true;
    dispatch_overlay_key(&mut state, KeyCode::PageUp);
    dispatch_overlay_key(&mut state, KeyCode::Down);
    dispatch_overlay_key(&mut state, KeyCode::Char('?'));
    assert!(!state.help_overlay);

    state.toggle_command_palette();
    dispatch_overlay_key(&mut state, KeyCode::Up);
    dispatch_overlay_key(&mut state, KeyCode::Char('x'));
    dispatch_overlay_key(&mut state, KeyCode::Backspace);
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Enter),
        Some(OverlayInputAction::Consumed)
    );
    assert!(!matches!(
        state.active_overlay(),
        Some(rivo_tui::ActiveOverlay::CommandPalette)
    ));
}

#[tokio::test]
async fn command_palette_completion_executes_a_slash_command() {
    use crossterm::event::KeyCode;

    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    let mut state = rivo_tui::AppState::default();
    state.toggle_command_palette();
    state.push_command_input("network");
    state.complete_command();
    let action = dispatch_overlay_key(&mut state, KeyCode::Enter);
    assert_eq!(
        action,
        Some(OverlayInputAction::RunCommand("/network on".into()))
    );
    let Some(OverlayInputAction::RunCommand(command)) = action else {
        panic!("command palette should return a command");
    };
    handle_tui_command(&mut state, &sender, None, &command).await;
    assert!(state.turn_options.network);
    assert!(
        matches!(receiver.recv().await, Some(Intent::SetTurnOptions { options }) if options.network)
    );
}

#[tokio::test]
async fn command_palette_key_dispatch_preserves_single_slash() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    let mut state = rivo_tui::AppState::default();
    for (command, expected) in [
        ("network on", TuiControl::None),
        ("sessions", TuiControl::None),
        ("exit", TuiControl::Exit),
    ] {
        state.focus = rivo_tui::FocusTarget::Input;
        for code in
            std::iter::once(KeyCode::Char('/')).chain(command.chars().map(KeyCode::Char))
        {
            handle_tui_shortcut(
                &mut state,
                &sender,
                None,
                KeyEvent::new(code, KeyModifiers::NONE),
            )
            .await;
        }
        assert_eq!(
            handle_tui_shortcut(
                &mut state,
                &sender,
                None,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            )
            .await,
            Some(TuiKeyAction::Rebind(expected))
        );
        assert!(state.active_overlay().is_none());
        assert!(state.input.is_empty());
        if command == "sessions" {
            assert_eq!(state.sidebar, rivo_tui::SidebarView::History);
            assert_eq!(state.focus, rivo_tui::FocusTarget::Drawer);
        }
    }
    assert!(state.turn_options.network);
    assert!(matches!(
        receiver.try_recv(),
        Ok(Intent::SetTurnOptions { options }) if options.network
    ));
    assert!(receiver.is_empty());
}

#[tokio::test]
async fn command_palette_exit_command_returns_exit_action() {
    use crossterm::event::KeyCode;

    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let mut state = rivo_tui::AppState::default();
    state.toggle_command_palette();
    state.push_command_input("exit");
    state.complete_command();
    let Some(OverlayInputAction::RunCommand(command)) =
        dispatch_overlay_key(&mut state, KeyCode::Enter)
    else {
        panic!("command palette should return the exit command");
    };
    assert_eq!(command, "/exit");
    assert_eq!(
        handle_tui_command(&mut state, &sender, None, &command).await,
        TuiControl::Exit
    );
    assert!(receiver.is_empty());
}

#[test]
fn blocking_overlay_has_priority_and_global_interrupt_is_detectable() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut state = rivo_tui::AppState {
        help_overlay: true,
        pending_request_id: Some("request-1".into()),
        ..Default::default()
    };
    assert_eq!(
        dispatch_overlay_key(&mut state, KeyCode::Down),
        Some(OverlayInputAction::Consumed)
    );
    assert_eq!(state.overlay_scroll, 1);
    assert!(state.help_overlay);
    assert!(matches!(
        dispatch_overlay_key(&mut state, KeyCode::Char('n')),
        Some(OverlayInputAction::Confirm { allow: false, .. })
    ));
    assert!(is_global_interrupt(&KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL
    )));
}

#[tokio::test]
async fn terminal_shortcuts_are_deterministic_without_raw_mode() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, mut intents) = tokio::sync::mpsc::channel(8);
    let mut state = rivo_tui::AppState {
        input: "abc".into(),
        input_cursor: 3,
        ..rivo_tui::AppState::default()
    };
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Left, KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert_eq!(state.input_cursor, 2);

    state.clear_input();
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert!(matches!(
        state.active_overlay(),
        Some(rivo_tui::ActiveOverlay::CommandPalette)
    ));
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert_eq!(state.command_input, "m");
    state.toggle_command_palette();

    let initial_sidebar = state.sidebar;
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert_ne!(state.sidebar, initial_sidebar);

    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        )
        .await,
        Some(TuiKeyAction::Exit)
    );

    state.mode = Some(rivo_tui::UiMode::Running);
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert!(matches!(intents.try_recv(), Ok(Intent::CancelTurn)));
    assert!(state.notice.contains("正在取消"));
}

#[tokio::test]
async fn terminal_shortcuts_cover_global_navigation_without_a_pty() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, _) = tokio::sync::mpsc::channel(8);
    let mut state = rivo_tui::AppState {
        tools: vec![rivo_tui::ToolActivity {
            call_id: "tool-1".into(),
            name: "read_file".into(),
            status: rivo_tui::ToolStatus::Completed,
            summary: "fixture".into(),
        }],
        ..Default::default()
    };
    for key in [
        KeyCode::F(2),
        KeyCode::F(3),
        KeyCode::F(4),
        KeyCode::PageDown,
        KeyCode::PageUp,
        KeyCode::End,
        KeyCode::Tab,
        KeyCode::BackTab,
    ] {
        assert_eq!(
            handle_tui_shortcut(
                &mut state,
                &sender,
                None,
                KeyEvent::new(key, KeyModifiers::NONE),
            )
            .await,
            Some(TuiKeyAction::Continue)
        );
    }
    assert!(state.expanded_tools.contains("tool-1"));

    state.input = "discard me".into();
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await;
    assert!(state.input.is_empty());
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
    )
    .await;
    assert!(state.help_overlay);
}

#[tokio::test]
async fn f6_opens_session_settings_and_preserves_draft() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, _) = tokio::sync::mpsc::channel(2);
    let mut state = rivo_tui::AppState {
        selection: Some(ModelSelection {
            vendor: "fixture".into(),
            model: "fixture-model".into(),
            provider: ProviderSelection::Auto,
        }),
        ..Default::default()
    };

    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert_eq!(
        state.active_overlay(),
        Some(rivo_tui::ActiveOverlay::SessionSettings)
    );

    let settings = state.session_settings.as_mut().expect("settings opened");
    settings.search = "draft".into();
    settings.options.network = true;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE),
    )
    .await;
    let settings = state.session_settings.as_ref().expect("settings retained");
    assert_eq!(settings.search, "draft");
    assert!(settings.options.network);
}

#[tokio::test]
async fn f6_does_not_break_through_blocking_overlays() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, _) = tokio::sync::mpsc::channel(2);
    let mut state = rivo_tui::AppState {
        selection: Some(ModelSelection {
            vendor: "fixture".into(),
            model: "fixture-model".into(),
            provider: ProviderSelection::Auto,
        }),
        pending_request_id: Some("request-1".into()),
        ..Default::default()
    };
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.active_overlay(),
        Some(rivo_tui::ActiveOverlay::Confirmation)
    );

    state.pending_request_id = None;
    state.toggle_command_palette();
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.active_overlay(),
        Some(rivo_tui::ActiveOverlay::CommandPalette)
    );
}

#[tokio::test]
async fn session_settings_uses_browse_and_single_field_edit_modes() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, _) = tokio::sync::mpsc::channel(8);
    let mut state = rivo_tui::AppState {
        selection: Some(ModelSelection {
            vendor: "vendor-a".into(),
            model: "model-a".into(),
            provider: ProviderSelection::Auto,
        }),
        catalog_models: vec![
            rivo_tui::CatalogModel {
                id: "model-a".into(),
                vendor: "vendor-a".into(),
                display_name: "Model A".into(),
                providers: vec![],
                supported_reasoning_efforts: BTreeSet::new(),
            },
            rivo_tui::CatalogModel {
                id: "model-b".into(),
                vendor: "vendor-a".into(),
                display_name: "Model B".into(),
                providers: vec![],
                supported_reasoning_efforts: BTreeSet::new(),
            },
        ],
        ..Default::default()
    };
    state.open_session_settings();

    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().mode,
        rivo_tui::SessionSettingsMode::EditField
    );
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().mode,
        rivo_tui::SessionSettingsMode::Browse
    );

    let settings = state.session_settings.as_mut().unwrap();
    settings.field = 1;
    let original_model = settings.selection.model.clone();
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().selection.model,
        original_model
    );
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().selection.model,
        "model-b"
    );
}

#[tokio::test]
async fn session_settings_text_and_multiselect_cancel_without_leaking_draft() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, _) = tokio::sync::mpsc::channel(8);
    let mut state = rivo_tui::AppState {
        selection: Some(ModelSelection {
            vendor: "vendor-a".into(),
            model: "model-a".into(),
            provider: ProviderSelection::Auto,
        }),
        available_mcp_servers: vec!["docs".into(), "code".into()],
        ..Default::default()
    };
    state.open_session_settings();

    state.session_settings.as_mut().unwrap().field = 14;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().mode,
        rivo_tui::SessionSettingsMode::EditText
    );
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
    )
    .await;
    assert!(state
        .session_settings
        .as_ref()
        .unwrap()
        .edit_buffer
        .ends_with(' '));
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().mode,
        rivo_tui::SessionSettingsMode::Browse
    );

    state.session_settings.as_mut().unwrap().field = 9;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(
        state.session_settings.as_ref().unwrap().mode,
        rivo_tui::SessionSettingsMode::MultiSelect
    );
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
    )
    .await;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .await;
    assert!(state
        .session_settings
        .as_ref()
        .unwrap()
        .options
        .mcp_servers
        .is_empty());
}

#[tokio::test]
async fn tui_key_dispatch_covers_navigation_drawers_and_submission() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, mut intents) = tokio::sync::mpsc::channel(16);
    let mut state = rivo_tui::AppState {
        conversation: vec![
            rivo_tui::ConversationBlock {
                id: 1,
                role: "assistant".into(),
                text: "one".into(),
                collapsed: false,
            },
            rivo_tui::ConversationBlock {
                id: 2,
                role: "assistant".into(),
                text: "two".into(),
                collapsed: false,
            },
        ],
        diagnostics: vec![
            rivo_tui::DiagnosticRecord {
                stage: "stream".into(),
                code: "one".into(),
                retryable: true,
                recovery: "retry".into(),
                message: "first".into(),
                cause: "first".into(),
            },
            rivo_tui::DiagnosticRecord {
                stage: "stream".into(),
                code: "two".into(),
                retryable: true,
                recovery: "retry".into(),
                message: "second".into(),
                cause: "second".into(),
            },
        ],
        history: vec![rivo_tui::HistoryEntry {
            session_id: "saved-session".into(),
            created_at: "2026-07-31T00:00:00Z".into(),
            task_summary: Some("saved".into()),
            expiration_reason: None,
            event_count: 1,
            message_count: 1,
            expired: false,
        }],
        ..Default::default()
    };

    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
    )
    .await;
    state.focus = rivo_tui::FocusTarget::Conversation;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(state.selected_conversation, 1);
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    assert!(state.conversation[1].collapsed);

    state.focus = rivo_tui::FocusTarget::Drawer;
    state.sidebar = rivo_tui::SidebarView::Errors;
    state.last_retry_step_id = Some("step-1".into());
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(state.selected_diagnostic, 1);
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .await;
    assert!(state.diagnostic_detail_open);
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
    )
    .await;
    assert!(
        matches!(intents.recv().await, Some(Intent::RetryStep { step_id }) if step_id == "step-1")
    );

    state.diagnostic_detail_open = false;
    state.sidebar = rivo_tui::SidebarView::History;
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Rebind(TuiControl::ResumeSession(
            "saved-session".into()
        )))
    );

    state.focus = rivo_tui::FocusTarget::Input;
    state.input = "hello".into();
    state.input_cursor = 5;
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert!(state.input.is_empty());
    assert!(
        matches!(intents.recv().await, Some(Intent::SubmitTask { text }) if text == "hello")
    );
    assert_eq!(
        state.conversation.last().map(|block| block.text.as_str()),
        Some("hello")
    );

    state.input = ":network on".into();
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Rebind(TuiControl::None))
    );
    assert!(state.turn_options.network);
    assert!(
        matches!(intents.recv().await, Some(Intent::SetTurnOptions { options }) if options.network)
    );

    state.input = "x".into();
    state.input_cursor = 1;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
    )
    .await;
    assert_eq!(state.input, "x\n");
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
    )
    .await;
    assert_eq!(state.input, "x");
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE),
    )
    .await;
    assert_eq!(state.input, "x!");
}

#[tokio::test]
async fn tui_overlays_forward_only_explicit_responses() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (sender, mut intents) = tokio::sync::mpsc::channel(8);
    let mut state = rivo_tui::AppState {
        interaction: Some(rivo_tui::InteractionModalState {
            request: rivo_session::InteractionRequest {
                request_id: "interaction-1".into(),
                title: "choose".into(),
                body: "choose one".into(),
                options: vec![rivo_session::InteractionOption {
                    id: "continue".into(),
                    label: "continue".into(),
                    description: "continue the run".into(),
                }],
                allow_freeform: false,
            },
            selected: 0,
            freeform: String::new(),
        }),
        ..rivo_tui::AppState::default()
    };
    assert_eq!(
        handle_tui_shortcut(
            &mut state,
            &sender,
            None,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await,
        Some(TuiKeyAction::Continue)
    );
    assert!(state.interaction.is_none());
    assert!(matches!(
        intents.recv().await,
        Some(Intent::RespondInteraction { request_id, value }) if request_id == "interaction-1" && value == "continue"
    ));

    state.pending_request_id = Some("confirmation-1".into());
    state.pending_session_scope_available = true;
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
    )
    .await;
    assert!(matches!(
        intents.recv().await,
        Some(Intent::Confirm { request_id, allow: true, scope: ApprovalScope::Session, .. }) if request_id == "confirmation-1"
    ));

    state.pending_request_id = None;
    state.pending_memory_candidate = Some(("memory-1".into(), "body-sha".into()));
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    )
    .await;
    assert!(matches!(
        intents.recv().await,
        Some(Intent::RejectMemory { candidate_id }) if candidate_id == "memory-1"
    ));

    state.pending_memory_candidate = None;
    state.diagnostic_detail_open = true;
    state.last_retry_step_id = Some("retry-1".into());
    handle_tui_shortcut(
        &mut state,
        &sender,
        None,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
    )
    .await;
    assert!(matches!(
        intents.recv().await,
        Some(Intent::RetryStep { step_id }) if step_id == "retry-1"
    ));
}

#[tokio::test]
async fn tui_commands_update_turn_options_without_submitting_text() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    let mut state = rivo_tui::AppState::default();
    handle_tui_command(&mut state, &sender, None, ":network on").await;
    assert!(state.turn_options.network);
    assert!(
        matches!(receiver.recv().await, Some(Intent::SetTurnOptions { options }) if options.network)
    );

    handle_tui_command(&mut state, &sender, None, ":memory off").await;
    assert!(!state.turn_options.memory_recall);
    assert!(matches!(
        receiver.recv().await,
        Some(Intent::SetTurnOptions { options }) if !options.memory_recall
    ));

    handle_tui_command(&mut state, &sender, None, ":trace").await;
    assert!(state.turn_options.trace);
    assert!(matches!(
        receiver.recv().await,
        Some(Intent::SetTurnOptions { options }) if options.trace
    ));

    handle_tui_command(&mut state, &sender, None, "/browser on").await;
    assert!(state.turn_options.browser);
    assert!(matches!(
        receiver.recv().await,
        Some(Intent::SetTurnOptions { options }) if options.browser
    ));

    handle_tui_command(&mut state, &sender, None, ":a2a peer-1").await;
    assert!(state.turn_options.a2a_peers.contains("peer-1"));
    assert!(matches!(
        receiver.recv().await,
        Some(Intent::SetTurnOptions { options }) if options.a2a_peers.contains("peer-1")
    ));
    handle_tui_command(&mut state, &sender, None, ":a2a off").await;
    assert!(state.turn_options.a2a_peers.is_empty());
}

#[tokio::test]
async fn tui_a2a_command_rejects_an_untrusted_peer_without_sending_options() {
    let workspace = tempfile::tempdir().unwrap();
    let config = ResolvedConfig::resolve(
        fixture_config("mock-model"),
        &BTreeMap::new(),
        ConfigOverrides {
            model: Some("mock-model".into()),
            workspace: Some(workspace.path().to_path_buf()),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    let session = Session::with_client(config, Arc::new(MockLlm::default()));
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    let mut state = rivo_tui::AppState::default();

    handle_tui_command(&mut state, &sender, Some(&session), ":a2a peer-1").await;

    assert!(!state.turn_options.a2a_peers.contains("peer-1"));
    assert!(state.notice.contains("A2A peer 不可选择"));
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn tui_exit_command_is_safe_and_supports_quit_alias() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    let mut state = rivo_tui::AppState::default();

    assert_eq!(
        handle_tui_command(&mut state, &sender, None, "/exit").await,
        TuiControl::Exit
    );
    assert!(receiver.try_recv().is_err());

    state.turn_phase = rivo_tui::TurnPhase::Running;
    assert_eq!(
        handle_tui_command(&mut state, &sender, None, "/quit").await,
        TuiControl::None
    );
    assert!(state.notice.contains("再次执行 /exit"));
    assert!(matches!(receiver.recv().await, Some(Intent::CancelTurn)));

    state.turn_phase = rivo_tui::TurnPhase::Finished;
    assert_eq!(
        handle_tui_command(&mut state, &sender, None, "/quit").await,
        TuiControl::Exit
    );
}

#[tokio::test]
async fn tui_mcp_command_only_accepts_the_resolved_allowlist() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    let mut state = rivo_tui::AppState {
        available_mcp_servers: vec!["docs".into()],
        ..Default::default()
    };

    handle_tui_command(&mut state, &sender, None, "/mcp unknown").await;
    assert!(state.turn_options.mcp_servers.is_empty());
    assert!(state.notice.contains("未配置或未启用: unknown"));
    assert!(receiver.try_recv().is_err());

    handle_tui_command(&mut state, &sender, None, "/mcp docs").await;
    assert_eq!(state.turn_options.mcp_servers, vec!["docs"]);
    assert!(matches!(
        receiver.recv().await,
        Some(Intent::SetTurnOptions { options }) if options.mcp_servers == vec!["docs".to_owned()]
    ));
}

#[tokio::test]
async fn tui_commands_cover_management_selection_and_runtime_toggles() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(32);
    let workspace = tempfile::tempdir().unwrap();
    let config = ResolvedConfig::resolve(
        fixture_config("model-a"),
        &BTreeMap::new(),
        ConfigOverrides {
            workspace: Some(workspace.path().to_owned()),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    let session = Session::with_client(config, Arc::new(MockLlm::default()));
    let mut state = rivo_tui::AppState {
        selection: Some(ModelSelection {
            vendor: "fixture".into(),
            model: "model-a".into(),
            provider: ProviderSelection::Explicit {
                provider_id: "primary".into(),
            },
        }),
        model: Some("model-a".into()),
        catalog_models: rivo_tui::catalog_models(&fixture_config("model-a")).unwrap(),
        available_mcp_servers: vec!["docs".into()],
        ..Default::default()
    };

    handle_tui_command(&mut state, &sender, None, "/help").await;
    assert!(state.notice.contains("/cancel"));
    handle_tui_command(&mut state, &sender, None, "/errors network").await;
    assert_eq!(state.sidebar, rivo_tui::SidebarView::Errors);
    assert_eq!(state.diagnostic_filter, "network");
    handle_tui_command(&mut state, &sender, None, "/errors clear").await;
    assert!(state.notice.contains("清空"));
    handle_tui_command(&mut state, &sender, None, "/permissions").await;
    assert!(state.notice.contains("未启用持久历史"));
    handle_tui_command(&mut state, &sender, None, "/permissions clear").await;
    assert!(state.notice.contains("未启用持久历史"));

    assert_eq!(
        handle_tui_command(&mut state, &sender, None, "/new").await,
        TuiControl::NewSession
    );
    state.turn_phase = rivo_tui::TurnPhase::Running;
    handle_tui_command(&mut state, &sender, None, "/new").await;
    assert!(state.notice.contains("尚未结束"));
    state.turn_phase = rivo_tui::TurnPhase::Idle;
    assert_eq!(
        handle_tui_command(&mut state, &sender, None, "/sessions resume session-2").await,
        TuiControl::ResumeSession("session-2".into())
    );
    handle_tui_command(&mut state, &sender, None, "/sessions").await;
    assert_eq!(state.sidebar, rivo_tui::SidebarView::History);

    handle_tui_command(&mut state, &sender, None, "/provider").await;
    assert!(state.notice.contains("当前 provider=primary"));
    handle_tui_command(&mut state, &sender, None, "/provider missing").await;
    assert!(state.notice.contains("会话尚未就绪"));
    assert!(receiver.try_recv().is_err());
    handle_tui_command(&mut state, &sender, Some(&session), "/provider missing").await;
    assert!(!state.notice.contains("正在切换"));
    assert!(receiver.try_recv().is_err());
    handle_tui_command(&mut state, &sender, Some(&session), "/provider primary").await;
    handle_tui_command(&mut state, &sender, None, "/model").await;
    assert!(state.notice.contains("model-a"));
    handle_tui_command(&mut state, &sender, Some(&session), "/model unknown").await;
    assert!(state.notice.contains("不在有效目录"));
    handle_tui_command(&mut state, &sender, Some(&session), "/model model-a").await;

    handle_tui_command(&mut state, &sender, None, "/cancel").await;
    handle_tui_command(&mut state, &sender, None, "/retry").await;
    assert!(state.notice.contains("没有可重试步骤"));
    handle_tui_command(&mut state, &sender, None, "/browser on").await;
    assert!(state.turn_options.browser);
    handle_tui_command(&mut state, &sender, None, "/browser status").await;
    assert!(state.notice.contains("CDP"));
    handle_tui_command(&mut state, &sender, None, "/mcp docs").await;
    assert_eq!(state.turn_options.mcp_servers, vec!["docs"]);
    handle_tui_command(&mut state, &sender, None, "/mcp off").await;
    assert!(state.turn_options.mcp_servers.is_empty());
    handle_tui_command(&mut state, &sender, None, "/memory").await;
    assert_eq!(state.sidebar, rivo_tui::SidebarView::Evidence);
    handle_tui_command(&mut state, &sender, None, "/memory delete memory-1").await;
    handle_tui_command(&mut state, &sender, None, "/trace").await;
    assert!(state.turn_options.trace);
    handle_tui_command(&mut state, &sender, None, "/not-a-command").await;
    assert!(state.notice.contains("未知命令"));

    let mut intents = Vec::new();
    while let Ok(intent) = receiver.try_recv() {
        intents.push(intent);
    }
    assert!(intents.iter().any(|intent| matches!(
        intent,
        Intent::SelectModel { selection } if selection.provider.explicit_id() == Some("primary")
    )));
    assert!(intents.iter().any(|intent| matches!(
        intent,
        Intent::SelectModel { selection } if selection.model == "model-a"
    )));
    assert!(intents
        .iter()
        .any(|intent| matches!(intent, Intent::CancelTurn)));
    assert!(intents.iter().any(|intent| matches!(
        intent,
        Intent::DeleteMemory { memory_id } if memory_id == "memory-1"
    )));
    assert!(
        intents
            .iter()
            .filter(|intent| matches!(intent, Intent::SetTurnOptions { .. }))
            .count()
            >= 3
    );
}

#[tokio::test]
async fn tui_language_commands_discover_switch_and_keep_the_last_valid_catalog() {
    let (sender, _receiver) = tokio::sync::mpsc::channel(1);
    let directory = tempfile::tempdir().unwrap();
    let manager = LocalLanguageManager::new(directory.path());
    let french = LocaleId::parse("fr-FR").unwrap();
    let french_path = manager.language_path(&french);
    let mut runtime =
        TuiLanguageRuntime::new(manager, LocaleId::parse("en-US").unwrap()).unwrap();
    let mut state = rivo_tui::AppState::default();
    runtime.sync_state(&mut state);
    assert_eq!(state.current_language.as_deref(), Some("en-US"));
    assert_eq!(state.available_languages, vec!["en-US", "zh-CN"]);

    std::fs::write(
        &french_path,
        "### rivo-language-schema: 1\n### locale: fr-FR\n### display-name: Français\n### revision: test.1\n\ncommon-ok = Oui\n",
    )
    .unwrap();
    assert!(!state.available_languages.contains(&"fr-FR".into()));

    handle_tui_command_with_language(
        &mut state,
        &sender,
        None,
        Some(&mut runtime),
        "/language reload",
    )
    .await;
    assert!(state.available_languages.contains(&"fr-FR".into()));

    handle_tui_command_with_language(
        &mut state,
        &sender,
        None,
        Some(&mut runtime),
        "/language fr-FR",
    )
    .await;
    assert_eq!(state.current_language.as_deref(), Some("fr-FR"));
    assert_eq!(
        runtime
            .active
            .catalog()
            .format("common-ok", None)
            .as_deref(),
        Some("Oui")
    );
    assert_eq!(
        state.messages.get("common-ok").map(String::as_str),
        Some("Oui")
    );

    std::fs::write(&french_path, "broken").unwrap();
    handle_tui_command_with_language(
        &mut state,
        &sender,
        None,
        Some(&mut runtime),
        "/language reload",
    )
    .await;
    assert!(state.notice.contains("Could not reload language"));
    assert_eq!(state.current_language.as_deref(), Some("fr-FR"));
    assert_eq!(
        runtime
            .active
            .catalog()
            .format("common-ok", None)
            .as_deref(),
        Some("Oui")
    );

    handle_tui_command_with_language(
        &mut state,
        &sender,
        None,
        Some(&mut runtime),
        "/language de-DE",
    )
    .await;
    assert!(state.notice.contains("not installed"));
    assert_eq!(state.current_language.as_deref(), Some("fr-FR"));
}

#[test]
fn bundled_tui_catalogs_contain_every_code_owned_message_id() {
    for locale in ["en-US", "zh-CN"] {
        let manager = LocalLanguageManager::new(tempfile::tempdir().unwrap().path());
        let runtime =
            TuiLanguageRuntime::new(manager, LocaleId::parse(locale).unwrap()).unwrap();
        let mut state = rivo_tui::AppState::default();
        runtime.sync_state(&mut state);
        for id in TUI_MESSAGE_IDS {
            assert!(state.messages.contains_key(*id), "{locale} missing {id}");
        }
        for id in TUI_DYNAMIC_MESSAGE_IDS {
            assert!(
                state.messages.contains_key(*id),
                "{locale} missing dynamic {id}"
            );
        }
    }
}

#[tokio::test]
async fn provider_commands_keep_same_url_independent_and_require_delete_confirmation() {
    const CHILD_ENV: &str = "RIVO_TEST_ISOLATED_PROVIDER_COMMANDS";
    if std::env::var(CHILD_ENV).as_deref() != Ok("1") {
        // libtest output capture does not make inherited standard handles
        // non-TTY. Isolate the test instead of changing the runner's handles.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::provider_commands_keep_same_url_independent_and_require_delete_confirmation",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated provider test failed: {}\n{stdout}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    assert!(!std::io::stdin().is_terminal());
    assert!(!std::io::stderr().is_terminal());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    rivo_session::set_credential(&path, "fixture-credential", "test-only-value").unwrap();

    run_model_routing_config_command(
        &path,
        "provider",
        &[
            "set".into(),
            "primary".into(),
            "--base-url".into(),
            "https://api.example.test/v1".into(),
            "--credential-name".into(),
            "fixture-credential".into(),
        ],
    )
    .await
    .unwrap();
    run_model_routing_config_command(
        &path,
        "provider",
        &[
            "set".into(),
            "secondary".into(),
            "--base-url".into(),
            "https://api.example.test/v1".into(),
        ],
    )
    .await
    .unwrap();
    let file = read_file_config(&path).unwrap();
    assert_eq!(file.providers.len(), 2);
    assert_eq!(
        file.providers["primary"].auth.credential.as_deref(),
        Some("fixture-credential")
    );
    assert_eq!(
        file.providers["primary"].base_url,
        file.providers["secondary"].base_url
    );
    run_model_routing_config_command(&path, "provider", &["list".into()])
        .await
        .unwrap();
    run_model_routing_config_command(&path, "provider", &["show".into(), "primary".into()])
        .await
        .unwrap();

    let before_delete = std::fs::read(&path).unwrap();
    let error = run_model_routing_config_command(
        &path,
        "provider",
        &["remove".into(), "primary".into()],
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("删除需要交互确认"));
    assert!(error.to_string().contains("--yes"));
    assert_eq!(std::fs::read(&path).unwrap(), before_delete);
    for provider in ["primary", "secondary"] {
        run_model_routing_config_command(
            &path,
            "provider",
            &["remove".into(), provider.into(), "--yes".into()],
        )
        .await
        .unwrap();
    }
    assert!(read_file_config(&path).unwrap().providers.is_empty());
}

#[tokio::test]
async fn provider_management_lists_updates_and_rejects_invalid_forms() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    commit_model_routing_draft(&path, "missing", &FileConfig::default()).unwrap();
    run_model_routing_config_command(
        &path,
        "provider",
        &[
            "set".into(),
            "standalone".into(),
            "--base-url".into(),
            "https://api.example.test/v1".into(),
        ],
    )
    .await
    .unwrap();
    run_model_routing_config_command(&path, "provider", &["list".into()])
        .await
        .unwrap();
    assert_eq!(
        read_file_config(&path).unwrap().providers["standalone"].base_url,
        "https://api.example.test/v1"
    );
    assert!(run_model_routing_config_command(
        &path,
        "provider",
        &["set".into(), "missing-url".into()]
    )
    .await
    .is_err());
    assert!(
        run_model_routing_config_command(&path, "provider", &["unknown".into()])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn model_protocols_can_be_enabled_disabled_or_replaced_on_builtin_models() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    commit_model_routing_draft(&path, "missing", &FileConfig::default()).unwrap();
    let protocols = |path: &std::path::Path| {
        merged_model_catalog(&read_file_config(path).unwrap()).unwrap()["glm-5.3"]
            .supported_protocols
            .clone()
    };
    let set = |args: &[&str]| {
        let mut command = vec!["set".to_string(), "glm-5.3".to_string()];
        command.extend(args.iter().map(|arg| (*arg).to_string()));
        command
    };
    let builtin = protocols(&path);
    assert!(builtin.len() > 1);

    run_model_routing_config_command(
        &path,
        "model",
        &set(&["--disable-protocol", "openai_responses,claude_messages"]),
    )
    .await
    .unwrap();
    assert_eq!(protocols(&path), vec![ProviderKind::OpenAiChatCompletions]);
    let local = &read_file_config(&path).unwrap().models["glm-5.3"];
    assert_eq!(local.vendor, "zhipu");
    assert_eq!(local.display_name, "glm-5.3");

    run_model_routing_config_command(
        &path,
        "model",
        &set(&["--enable-protocol", "claude_messages"]),
    )
    .await
    .unwrap();
    assert_eq!(
        protocols(&path),
        vec![
            ProviderKind::OpenAiChatCompletions,
            ProviderKind::ClaudeMessages
        ]
    );

    run_model_routing_config_command(
        &path,
        "model",
        &set(&["--protocols", "claude_messages,openai_chat_completions"]),
    )
    .await
    .unwrap();
    assert_eq!(
        protocols(&path),
        vec![
            ProviderKind::ClaudeMessages,
            ProviderKind::OpenAiChatCompletions
        ]
    );

    let before = std::fs::read(&path).unwrap();
    for args in [
        set(&[
            "--disable-protocol",
            "claude_messages,openai_chat_completions",
        ]),
        set(&["--protocols", "claude_messages,claude_messages"]),
        set(&["--enable-protocol", "not-a-protocol"]),
    ] {
        assert!(run_model_routing_config_command(&path, "model", &args)
            .await
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[tokio::test]
async fn explicit_config_path_updates_all_scalar_defaults_without_global_environment() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    commit_model_routing_draft(&path, "missing", &FileConfig::default()).unwrap();
    let workspace = directory.path().to_string_lossy().into_owned();
    for (key, value) in [
        ("profile", "coding"),
        ("policy", "strict"),
        ("workspace", workspace.as_str()),
        ("budget.max_steps", "17"),
        ("budget.max_retries", "4"),
        ("budget.max_duration_seconds", "90"),
        ("budget.context_limit_tokens", "4096"),
        ("budget.max_observation_bytes", "2048"),
        ("logging.required", "true"),
        ("logging.retention_days", "3"),
    ] {
        run_config_command_at(&path, vec!["set".into(), key.into(), value.into()])
            .await
            .unwrap();
    }
    run_model_routing_config_command(
        &path,
        "provider",
        &[
            "set".into(),
            "primary".into(),
            "--base-url".into(),
            "https://api.example.test/v1".into(),
        ],
    )
    .await
    .unwrap();
    run_config_command_at(
        &path,
        vec!["set".into(), "provider_id".into(), "primary".into()],
    )
    .await
    .unwrap();
    assert_eq!(
        read_file_config(&path)
            .unwrap()
            .defaults
            .provider_id
            .as_deref(),
        Some("primary")
    );
    run_config_command_at(&path, vec!["path".into()])
        .await
        .unwrap();
    run_config_command_at(&path, vec!["show".into()])
        .await
        .unwrap();
    run_config_command_at(&path, vec!["validate".into()])
        .await
        .unwrap();
    let server = parse_mcp_install(
        "stdio",
        "docs",
        "mcp-docs",
        &["--capability".into(), "resources".into()],
    )
    .unwrap();
    run_config_command_at(
        &path,
        vec![
            "set".into(),
            "mcp.server".into(),
            serde_json::to_string(&server).unwrap(),
        ],
    )
    .await
    .unwrap();
    let file = read_file_config(&path).unwrap();
    assert_eq!(file.defaults.provider_id.as_deref(), Some("primary"));
    assert_eq!(file.mcp.servers.len(), 1);
    assert_eq!(file.defaults.capability, Some(CapabilityProfile::Coding));
    assert_eq!(file.defaults.policy, Some(PolicyProfile::Strict));
    assert_eq!(
        file.defaults.workspace,
        Some(directory.path().to_path_buf())
    );
    assert_eq!(file.defaults.budget.max_steps, 17);
    assert_eq!(file.defaults.budget.max_retries, 4);
    assert_eq!(file.defaults.budget.max_duration_seconds, 90);
    assert_eq!(file.defaults.budget.context_limit_tokens, 4096);
    assert_eq!(file.defaults.budget.max_observation_bytes, 2048);
    assert!(file.defaults.logging.required);
    assert_eq!(file.defaults.logging.retention_days, 3);

    for key in [
        "provider_id",
        "profile",
        "policy",
        "workspace",
        "budget.max_steps",
        "budget.max_retries",
        "budget.max_duration_seconds",
        "budget.context_limit_tokens",
        "budget.max_observation_bytes",
        "logging.required",
        "logging.retention_days",
    ] {
        run_config_command_at(&path, vec!["unset".into(), key.into()])
            .await
            .unwrap();
    }
    run_config_command_at(
        &path,
        vec!["unset".into(), "mcp.server".into(), "docs".into()],
    )
    .await
    .unwrap();
    let file = read_file_config(&path).unwrap();
    assert!(file.defaults.provider_id.is_none());
    assert!(file.mcp.servers.is_empty());
    assert_eq!(file.defaults.capability, None);
    assert_eq!(file.defaults.policy, None);
    assert_eq!(file.defaults.workspace, None);
    assert_eq!(file.defaults.budget, rivo_session::BudgetConfig::default());
    assert_eq!(
        file.defaults.logging,
        rivo_session::LoggingConfig::default()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_session_database_supports_safe_listing_showing_and_deletion() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.db");
    let store = rivo_storage::Store::open(&path).unwrap();
    store
        .append_event(&rivo_storage::StoredEvent {
            session_id: "session-one".into(),
            turn_id: "turn-one".into(),
            sequence: 1,
            kind: "started".into(),
            body: "{}".into(),
        })
        .unwrap();
    store
        .append_message(&rivo_storage::StoredMessage {
            session_id: "session-one".into(),
            turn_id: "turn-one".into(),
            sequence: 1,
            role: "user".into(),
            body: "fixture task".into(),
        })
        .unwrap();
    drop(store);

    run_sessions_command_at(&path, vec!["path".into()])
        .await
        .unwrap();
    run_sessions_command_at(&path, vec!["list".into()])
        .await
        .unwrap();
    run_sessions_command_at(&path, vec!["show".into(), "session-one".into()])
        .await
        .unwrap();
    let refusal = run_sessions_command_at_with_terminal(
        &path,
        vec!["delete".into(), "session-one".into()],
        false,
        false,
    )
    .await
    .unwrap_err();
    assert!(refusal.to_string().contains("需要交互确认"));
    run_sessions_command_at(
        &path,
        vec!["delete".into(), "session-one".into(), "--yes".into()],
    )
    .await
    .unwrap();
    assert!(!rivo_storage::Store::open(&path)
        .unwrap()
        .has_session("session-one")
        .unwrap());

    let store = rivo_storage::Store::open(&path).unwrap();
    store
        .append_event(&rivo_storage::StoredEvent {
            session_id: "session-two".into(),
            turn_id: "turn-two".into(),
            sequence: 1,
            kind: "started".into(),
            body: "{}".into(),
        })
        .unwrap();
    drop(store);
    run_sessions_command_at(&path, vec!["clear".into(), "--yes".into()])
        .await
        .unwrap();
    assert!(rivo_storage::Store::open(&path)
        .unwrap()
        .list_sessions()
        .unwrap()
        .is_empty());
    assert!(run_sessions_command_at(&path, vec!["unknown".into()])
        .await
        .is_err());

    // A clean install has neither the database nor its parent data files;
    // maintenance commands remain safe and idempotent in that state.
    let missing = directory.path().join("missing-history.db");
    run_sessions_command_at(&missing, vec!["--help".into()])
        .await
        .unwrap();
    run_sessions_command_at(&missing, vec!["list".into()])
        .await
        .unwrap();
    run_sessions_command_at(&missing, vec!["clear".into(), "--yes".into()])
        .await
        .unwrap();
    assert!(!missing.exists());
}

#[test]
fn credential_management_migrates_plaintext_only_through_the_explicit_command() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.toml");
    let credentials = rivo_session::credentials_file_path(&config);
    std::fs::write(
        &credentials,
        "format_version = 1\n[credentials]\nfixture_key = \"plaintext-fixture\"\n",
    )
    .unwrap();
    run_credentials_command(&config, &["show".into()]).unwrap();
    assert!(matches!(
        rivo_session::credential_names(&config).unwrap().as_slice(),
        [(name, rivo_session::CredentialStatus::Plaintext)] if name == "fixture_key"
    ));
    run_credentials_command(&config, &["migrate".into()]).unwrap();
    assert_eq!(
        rivo_session::get_credential(&config, "fixture_key")
            .unwrap()
            .as_deref(),
        Some("plaintext-fixture")
    );
    run_credentials_command(&config, &["unset".into(), "fixture_key".into()]).unwrap();
    assert!(rivo_session::credential_names(&config).unwrap().is_empty());
}

#[test]
fn credential_set_rejects_masked_prompt_when_stdin_is_not_a_terminal() {
    if std::io::stdin().is_terminal() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.toml");
    let error =
        run_credentials_command(&config, &["set".into(), "fixture_key".into()]).unwrap_err();
    assert!(error.to_string().contains("--from-env"));
    assert!(rivo_session::credential_names(&config).unwrap().is_empty());
}

#[tokio::test]
async fn cli_rejects_invalid_turn_options_before_loading_configuration() {
    let zero = run_cli(vec![
        "rivo run".into(),
        "--max-subagents".into(),
        "0".into(),
        "--prompt".into(),
        "task".into(),
    ])
    .await
    .unwrap_err();
    assert!(zero.to_string().contains("max-subagents"));

    let missing_manifest = run_cli(vec![
        "rivo run".into(),
        "--approval-mode".into(),
        "manifest".into(),
        "--prompt".into(),
        "task".into(),
    ])
    .await
    .unwrap_err();
    assert!(missing_manifest.to_string().contains("approval-manifest"));

    let incompatible_manifest = RunCli::try_parse_from([
        "rivo run",
        "--approval-manifest",
        "approvals.json",
        "--prompt",
        "task",
    ])
    .unwrap_err();
    assert_eq!(incompatible_manifest.exit_code(), 2);
}

#[test]
fn interactive_tui_entry_points_fail_closed_without_a_terminal() {
    let tui = require_interactive_terminal(
        false,
        false,
        "rivo tui 需要交互式终端；请在本地终端直接运行，自动化请使用 `rivo run --format jsonl`",
    )
    .unwrap_err();
    assert!(tui.to_string().contains("交互式终端"));

    let first_launch = require_interactive_terminal(
        false,
        false,
        "尚未配置 Provider；请在交互终端运行 `rivo tui`，或使用 `rivo config provider set ...`",
    )
    .unwrap_err();
    assert!(first_launch.to_string().contains("交互终端"));
}

#[tokio::test(flavor = "current_thread")]
async fn command_help_and_noninteractive_destructive_guards_are_explicit() {
    run_mcp_command(vec!["--help".into()]).await.unwrap();
    run_config_command(vec!["--help".into()]).await.unwrap();
    assert!(ConfigCli::try_parse_from(["rivo config", "provider-profile", "--help"]).is_err());
    run_sessions_command(vec!["--help".into()]).await.unwrap();
    diagnostics::run(vec!["--help".into()]).await.unwrap();

    let deletion =
        confirm_history_deletion_with_terminal("fixture history", false, false, false)
            .unwrap_err();
    assert!(deletion.to_string().contains("需要交互确认"));
    assert!(confirm_history_deletion("fixture history", true).is_ok());
    for args in [
        vec!["wrong".into()],
        vec!["create".into()],
        vec!["create".into(), "out.zip".into(), "--invalid".into()],
    ] {
        assert!(diagnostics::run(args).await.is_err());
    }
}

#[test]
fn removed_model_objects_and_flags_are_rejected() {
    for command in [
        "endpoint",
        "binding",
        "provider-profile",
        "migrate",
        "routing",
    ] {
        assert!(ConfigCli::try_parse_from(["rivo config", command]).is_err());
    }
    for flag in [
        "--provider",
        "--provider-profile",
        "--base-url",
        "--credential-name",
    ] {
        assert!(RunCli::try_parse_from(["rivo run", flag, "old", "--prompt", "task"]).is_err());
    }
    let cli = RunCli::try_parse_from([
        "rivo run",
        "--api-key-env",
        "FIXTURE_KEY",
        "--prompt",
        "task",
    ])
    .unwrap();
    assert_eq!(cli.api_key_env.as_deref(), Some("FIXTURE_KEY"));
    for old in ["profiles", "endpoints", "bindings", "provider_profiles"] {
        assert!(rivo_session::parse_file_config(&format!("version = 3\n[{old}]\n")).is_err());
    }
}

#[derive(Default)]
struct RecordingA2aIdentityStore(std::sync::Mutex<Vec<String>>);

impl A2aIdentityStore for RecordingA2aIdentityStore {
    fn delete(&self, identity_ref: &str) -> Result<(), rivo_a2a::A2aError> {
        self.0.lock().unwrap().push(identity_ref.into());
        Ok(())
    }
}

#[tokio::test]
async fn a2a_peer_commands_only_show_safe_metadata_and_revoke_local_identity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("a2a.db");
    let store = rivo_storage::Store::open(&path).unwrap();
    store
        .save_a2a_peer(&rivo_storage::StoredA2aPeer {
            snapshot: rivo_a2a::A2aTrustSnapshot {
                peer_id: A2aPeerId("peer-1".into()),
                interface_url: "https://10.0.0.3:8443/a2a".into(),
                protocol_binding: "JSONRPC".into(),
                tenant: None,
                spki_sha256: "a".repeat(64),
                agent_card_id: "card-1".into(),
                agent_card_jcs_sha256: "b".repeat(64),
                allowed_skills: ["research".into()].into_iter().collect(),
                spec_revision: rivo_a2a::SPEC_REVISION.into(),
                wire_protocol_version: "1.0".into(),
                status: rivo_a2a::A2aTrustState::Trusted,
                approved_at: "2026-07-31T00:00:00Z".into(),
            },
            identity_ref: Some("a2a-peer-1".into()),
        })
        .unwrap();
    let identities = RecordingA2aIdentityStore::default();
    revoke_a2a_peer_with_identity(&store, &A2aPeerId("peer-1".into()), &identities).unwrap();
    assert_eq!(
        identities.0.lock().unwrap().as_slice(),
        ["a2a-peer-1".to_owned()]
    );
    assert_eq!(
        store
            .a2a_peer(&A2aPeerId("peer-1".into()))
            .unwrap()
            .unwrap()
            .snapshot
            .status,
        rivo_a2a::A2aTrustState::Revoked
    );
    assert!(
        run_a2a_command_at(&path, vec!["inspect".into(), "missing".into()])
            .await
            .is_err()
    );
}

#[test]
fn psk_tls_spki_is_stable_only_for_the_same_in_memory_secret() {
    let bind = "192.168.8.11".parse().unwrap();
    let first_secret = zeroize::Zeroizing::new([7u8; 32]);
    let second_secret = zeroize::Zeroizing::new([8u8; 32]);
    let (first, _) = ephemeral_psk_server_material(bind, &first_secret).unwrap();
    let (restarted, _) = ephemeral_psk_server_material(bind, &first_secret).unwrap();
    let (different, _) = ephemeral_psk_server_material(bind, &second_secret).unwrap();
    assert_eq!(
        server_spki_sha256(&first).unwrap(),
        server_spki_sha256(&restarted).unwrap()
    );
    assert_ne!(
        server_spki_sha256(&first).unwrap(),
        server_spki_sha256(&different).unwrap()
    );
}

#[test]
fn a2a_discovery_timeout_is_bounded_and_does_not_accept_extra_arguments() {
    assert_eq!(
        parse_a2a_discovery_timeout(&["discover".into()]).unwrap(),
        5
    );
    assert_eq!(
        parse_a2a_discovery_timeout(&[
            "discover".into(),
            "--timeout-seconds".into(),
            "30".into(),
        ])
        .unwrap(),
        30
    );
    assert!(parse_a2a_discovery_timeout(&[
        "discover".into(),
        "--timeout-seconds".into(),
        "0".into(),
    ])
    .is_err());
    assert!(parse_a2a_discovery_timeout(&[
        "discover".into(),
        "--unexpected".into(),
        "1".into(),
    ])
    .is_err());
}

#[test]
fn a2a_delegate_requires_stdin_and_explicit_external_data_confirmation() {
    assert_eq!(
        parse_a2a_delegate_args(&[
            "delegate".into(),
            "peer-01".into(),
            "research".into(),
            "--message-stdin".into(),
            "--yes".into(),
            "--stream".into(),
        ])
        .unwrap(),
        ("peer-01".into(), "research".into(), true)
    );
    assert!(parse_a2a_delegate_args(&[
        "delegate".into(),
        "peer-01".into(),
        "research".into(),
        "--message-stdin".into(),
    ])
    .is_err());
    assert!(parse_a2a_delegate_args(&[
        "delegate".into(),
        "peer-01".into(),
        "research".into(),
        "--yes".into(),
    ])
    .is_err());
}

#[test]
fn a2a_control_requires_allowed_method_stdin_and_confirmation() {
    assert_eq!(
        parse_a2a_control_args(&[
            "control".into(),
            "peer-01".into(),
            "instance-01".into(),
            "health/read".into(),
            "--params-stdin".into(),
        ])
        .unwrap(),
        (
            "peer-01".into(),
            "instance-01".into(),
            "health/read".into(),
            false
        )
    );
    assert!(parse_a2a_control_args(&[
        "control".into(),
        "peer-01".into(),
        "instance-01".into(),
        "instance/stop".into(),
        "--params-stdin".into(),
    ])
    .is_err());
    assert!(
        parse_a2a_control_args(&[
            "control".into(),
            "peer-01".into(),
            "instance-01".into(),
            "instance/stop".into(),
            "--params-stdin".into(),
            "--yes".into(),
        ])
        .unwrap()
        .3
    );
    assert!(parse_a2a_control_args(&[
        "control".into(),
        "peer/unsafe".into(),
        "instance-01".into(),
        "health/read".into(),
        "--params-stdin".into(),
    ])
    .is_err());
    assert!(parse_a2a_control_args(&[
        "control".into(),
        "peer-01".into(),
        "instance-01".into(),
        "unknown/method".into(),
        "--params-stdin".into(),
    ])
    .is_err());
    assert!(parse_a2a_control_args(&[
        "control".into(),
        "peer-01".into(),
        "instance-01".into(),
        "health/read".into(),
        "--params-stdin".into(),
        "--params-stdin".into(),
    ])
    .is_err());
}

#[test]
fn a2a_pair_requires_explicit_peer_endpoint_and_spki() {
    assert_eq!(
        parse_a2a_pair_args(&[
            "pair".into(),
            "peer-01".into(),
            "--endpoint".into(),
            "https://10.0.0.3:8443/a2a".into(),
            "--spki-sha256".into(),
            "a".repeat(64),
        ])
        .unwrap()
        .0,
        "peer-01"
    );
    assert!(parse_a2a_pair_args(&["pair".into(), "peer/unsafe".into()]).is_err());
}

#[test]
fn local_a2a_automation_needs_both_explicit_test_switches() {
    assert!(!local_a2a_test_confirmation_enabled(false, false));
    assert!(!local_a2a_test_confirmation_enabled(true, false));
    assert!(!local_a2a_test_confirmation_enabled(false, true));
    assert!(local_a2a_test_confirmation_enabled(true, true));
}

#[test]
fn a2a_server_commands_require_owner_config_and_exact_forms() {
    assert_eq!(
        parse_a2a_serve_args(&[
            "serve".into(),
            "research-lan".into(),
            "--config".into(),
            "owner-a2a-server.toml".into(),
        ])
        .unwrap()
        .1,
        Some("research-lan".into())
    );
    assert!(parse_a2a_serve_args(&["serve".into(), "--config".into()]).is_err());
    assert_eq!(
        parse_a2a_pairings_args(&[
            "pairings".into(),
            "list".into(),
            "--config".into(),
            "owner-a2a-server.toml".into(),
        ])
        .unwrap()
        .0,
        "list"
    );
    assert!(parse_a2a_pairings_args(&[
        "pairings".into(),
        "approve".into(),
        "pair-1".into(),
        "--wrong".into(),
        "owner-a2a-server.toml".into(),
    ])
    .is_err());
    let approval_id = format!("approval-{}", "a".repeat(64));
    assert_eq!(
        parse_a2a_approvals_args(&[
            "approvals".into(),
            "approve".into(),
            approval_id.clone(),
            "--config".into(),
            "owner-a2a-server.toml".into(),
        ])
        .unwrap()
        .1,
        Some(approval_id)
    );
    assert!(parse_a2a_approvals_args(&[
        "approvals".into(),
        "approve".into(),
        "approval-not-a-hash".into(),
        "--config".into(),
        "owner-a2a-server.toml".into(),
    ])
    .is_err());
}

struct RecoveringA2aTransport(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl rivo_a2a::A2aTransport for RecoveringA2aTransport {
    async fn request(
        &self,
        _trust: &rivo_a2a::A2aTrustSnapshot,
        request: rivo_a2a::JsonRpcRequest,
    ) -> Result<rivo_a2a::JsonRpcResponse, rivo_a2a::A2aError> {
        self.0.lock().unwrap().push(request.method.clone());
        if request.method != "tasks/get" {
            return Err(rivo_a2a::A2aError::Transport);
        }
        Ok(rivo_a2a::JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: serde_json::Value::String(request.id),
            result: Some(serde_json::json!({
                "id":"task-1", "status":{"state":"WORKING"},
                "metadata":{"io.rivo.a2a.v1":{"revision":2}}
            })),
            error: None,
        })
    }

    async fn subscribe_sse(
        &self,
        _trust: &rivo_a2a::A2aTrustSnapshot,
        task_id: &rivo_a2a::A2aTaskId,
    ) -> Result<Vec<rivo_a2a::SseEvent>, rivo_a2a::A2aError> {
        self.0.lock().unwrap().push("tasks/resubscribe:sse".into());
        Ok(vec![rivo_a2a::SseEvent {
            id: Some("event-3".into()),
            event: Some("task".into()),
            data: format!(
                r#"{{"id":"{}","status":{{"state":"COMPLETED"}},"metadata":{{"io.rivo.a2a.v1":{{"revision":3}}}}}}"#,
                task_id.0
            ),
        }])
    }
}

#[tokio::test]
async fn a2a_recovery_persists_snapshot_and_sse_terminal_without_resending_delegation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("a2a.db");
    let store = rivo_storage::Store::open(&path).unwrap();
    let peer = rivo_storage::StoredA2aPeer {
        snapshot: rivo_a2a::A2aTrustSnapshot {
            peer_id: A2aPeerId("peer-1".into()),
            interface_url: "https://10.0.0.3:8443/a2a".into(),
            protocol_binding: "JSONRPC".into(),
            tenant: None,
            spki_sha256: "a".repeat(64),
            agent_card_id: "card-1".into(),
            agent_card_jcs_sha256: "b".repeat(64),
            allowed_skills: ["research".into()].into_iter().collect(),
            spec_revision: rivo_a2a::SPEC_REVISION.into(),
            wire_protocol_version: rivo_a2a::WIRE_PROTOCOL_VERSION.into(),
            status: rivo_a2a::A2aTrustState::Trusted,
            approved_at: "2026-07-31T00:00:00Z".into(),
        },
        identity_ref: Some("a2a-peer-1".into()),
    };
    store.save_a2a_peer(&peer).unwrap();
    let initial = rivo_storage::StoredA2aTask {
        peer_id: peer.snapshot.peer_id.clone(),
        task_id: rivo_a2a::A2aTaskId("task-1".into()),
        request_sha256: "c".repeat(64),
        state: rivo_a2a::A2aTaskState::Submitted,
        revision: Some(1),
    };
    store.save_a2a_task(&initial).unwrap();
    let transport = Arc::new(RecoveringA2aTransport(std::sync::Mutex::new(Vec::new())));
    let saved = recover_a2a_task_to_storage(
        &path,
        &peer,
        &initial,
        &A2aTaskClient::new(transport.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        saved.iter().map(|task| task.state).collect::<Vec<_>>(),
        vec![
            rivo_a2a::A2aTaskState::Working,
            rivo_a2a::A2aTaskState::Completed
        ]
    );
    assert_eq!(
        *transport.0.lock().unwrap(),
        vec!["tasks/get", "tasks/resubscribe:sse"]
    );
    let persisted = store
        .a2a_task(&peer.snapshot.peer_id, &initial.task_id)
        .unwrap()
        .unwrap();
    assert_eq!(persisted.state, rivo_a2a::A2aTaskState::Completed);
    assert_eq!(persisted.revision, Some(3));
    assert!(store
        .save_a2a_task(&rivo_storage::StoredA2aTask {
            state: rivo_a2a::A2aTaskState::Working,
            revision: Some(2),
            ..persisted
        })
        .is_err());
}

#[test]
fn a2a_recover_requires_stable_peer_and_task_identifiers() {
    assert_eq!(
        parse_a2a_recover_args(&["recover".into(), "peer-1".into(), "task-1".into()]).unwrap(),
        ("peer-1".into(), "task-1".into())
    );
    assert!(
        parse_a2a_recover_args(&["recover".into(), "peer/unsafe".into(), "task-1".into()])
            .is_err()
    );
}

#[test]
fn a2a_cancel_requires_explicit_confirmation_and_stable_identifiers() {
    assert_eq!(
        parse_a2a_cancel_args(&[
            "cancel".into(),
            "peer-1".into(),
            "task-1".into(),
            "--yes".into(),
        ])
        .unwrap(),
        ("peer-1".into(), "task-1".into())
    );
    assert!(
        parse_a2a_cancel_args(&["cancel".into(), "peer-1".into(), "task-1".into(),]).is_err()
    );
    assert!(parse_a2a_cancel_args(&[
        "cancel".into(),
        "peer/unsafe".into(),
        "task-1".into(),
        "--yes".into(),
    ])
    .is_err());
}
