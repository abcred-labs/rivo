use super::interaction::elicitation_content;
use super::*;
use rivo_core::Message;
use rivo_llm::{MockLlm, ProviderResponse};

#[test]
fn query_format_is_optional_strict_and_round_trips() {
    for source in ["version = 6", "version = 6\n[defaults]"] {
        let file: FileConfig = toml::from_str(source).unwrap();
        assert_eq!(file.defaults.query_format, None);
        assert!(!toml::to_string(&file).unwrap().contains("query_format"));
    }
    for (name, expected) in [
        ("text", QueryFormat::Text),
        ("table", QueryFormat::Table),
        ("json", QueryFormat::Json),
    ] {
        let source = format!("version = 6\n[defaults]\nquery_format = {name:?}");
        let file: FileConfig = toml::from_str(&source).unwrap();
        assert_eq!(file.defaults.query_format, Some(expected));
        let saved = toml::to_string(&file).unwrap();
        let restored: FileConfig = toml::from_str(&saved).unwrap();
        assert_eq!(restored.defaults.query_format, Some(expected));
        let resolved = ResolvedConfig::resolve_at(
            file,
            &BTreeMap::new(),
            ConfigOverrides::default(),
            PathBuf::from("config.toml"),
        )
        .unwrap();
        assert_eq!(resolved.query_format, Some(expected));
    }
    for invalid in ["", "jsonl", "JSON", "unknown"] {
        let source = format!("version = 6\n[defaults]\nquery_format = {invalid:?}");
        assert!(toml::from_str::<FileConfig>(&source).is_err());
    }
}

fn base_config() -> ResolvedConfig {
    ResolvedConfig::resolve_at(
        fixture_file(),
        &BTreeMap::new(),
        ConfigOverrides {
            workspace: Some(PathBuf::from(".")),
            capability_profile: Some(CapabilityProfile::Research),
            policy_profile: Some(PolicyProfile::Workspace),
            ..ConfigOverrides::default()
        },
        PathBuf::from("config.toml"),
    )
    .unwrap()
}

fn fixture_file() -> FileConfig {
    let mut file = FileConfig::default();
    for model in ["mock", "first-model", "second-model"] {
        file.models.insert(
            model.into(),
            ModelCatalogEntry {
                vendor: "openai".into(),
                display_name: model.into(),
                supported_protocols: Vec::from([
                    ProviderKind::OpenAiChatCompletions,
                    ProviderKind::OpenAiResponses,
                ]),
                supported_reasoning_efforts: BTreeSet::new(),
                enabled: true,
                priority: 0,
            },
        );
    }
    file.providers.insert(
        "primary".into(),
        ProviderConfig {
            base_url: "https://example.invalid".into(),
            auth: AuthConfig::default(),
            enabled: true,
            priority: 0,
            discovery: ModelDiscoveryCache::default(),
        },
    );
    let fingerprint = provider_config_fingerprint(&file, "primary");
    file.providers.get_mut("primary").unwrap().discovery = ModelDiscoveryCache {
        config_fingerprint: fingerprint,
        supported: Some(true),
        models: vec!["mock".into(), "first-model".into(), "second-model".into()],
        last_checked_at: Some(1),
        last_error: None,
    };
    file.defaults.vendor = Some("openai".into());
    file.defaults.model = Some("mock".into());
    file
}

#[test]
fn media_capability_is_exactly_bound_to_verified_route_identity() {
    let mut config = base_config();
    config.route = Some(ResolvedRoute {
        vendor: "openai".into(),
        model: "gpt-6-astra".into(),
        provider_id: "openai-responses".into(),
        protocol: ProviderKind::OpenAiResponses,
        base_url: "https://api.openai.com/v1".into(),
        priority: 0,
    });
    assert!(media_capability_for_route(&config).generate);
    config.route.as_mut().unwrap().model = "gpt-5.5".into();
    let capability = media_capability_for_route(&config);
    assert!(capability.input);
    assert!(!capability.generate);
    assert!(!capability.edit);
    config.route.as_mut().unwrap().vendor = "openai".into();
    config.route.as_mut().unwrap().base_url = "https://gateway.example/v1".into();
    assert_eq!(
        media_capability_for_route(&config),
        MediaCapability::default()
    );
}

#[test]
fn media_index_ttl_cleanup_is_session_scoped_and_removes_missing_files() {
    let directory = tempfile::tempdir().unwrap();
    let root = media_root_at(directory.path(), "session-1");
    std::fs::create_dir_all(&root).unwrap();
    let valid_path = root.join("asset-valid.png");
    let expired_path = root.join("asset-expired.png");
    std::fs::write(&valid_path, b"valid").unwrap();
    std::fs::write(&expired_path, b"expired").unwrap();
    let now = utc_timestamp_ms();
    let reference = |asset_id: &str| MediaRef {
        asset_id: asset_id.into(),
        session_id: "session-1".into(),
        media_type: "image/png".into(),
        width: None,
        height: None,
    };
    let mut index = MediaAssetIndex {
        assets: BTreeMap::from([
            (
                "asset-valid".into(),
                MediaAssetRecord {
                    asset: reference("asset-valid"),
                    relative_path: "asset-valid.png".into(),
                    created_at_ms: now,
                    expires_at_ms: now.saturating_add(60_000),
                },
            ),
            (
                "asset-expired".into(),
                MediaAssetRecord {
                    asset: reference("asset-expired"),
                    relative_path: "asset-expired.png".into(),
                    created_at_ms: now.saturating_sub(60_000),
                    expires_at_ms: now.saturating_sub(1),
                },
            ),
            (
                "asset-missing".into(),
                MediaAssetRecord {
                    asset: reference("asset-missing"),
                    relative_path: "asset-missing.png".into(),
                    created_at_ms: now,
                    expires_at_ms: now.saturating_add(60_000),
                },
            ),
        ]),
    };
    assert!(prune_media_index_at(&root, "session-1", &mut index).unwrap());
    assert!(index.assets.contains_key("asset-valid"));
    assert!(!index.assets.contains_key("asset-expired"));
    assert!(!index.assets.contains_key("asset-missing"));
    assert!(valid_path.is_file());
    assert!(!expired_path.exists());
}

#[test]
fn image_magic_validation_rejects_text_and_reads_png_dimensions() {
    assert!(detect_image_metadata(b"not an image").is_none());
    let mut png = vec![0u8; 24];
    png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    png[16..20].copy_from_slice(&640u32.to_be_bytes());
    png[20..24].copy_from_slice(&480u32.to_be_bytes());
    assert_eq!(detect_image_metadata(&png), Some(("image/png", 640, 480)));
}

#[test]
fn deleting_one_session_media_directory_does_not_delete_another() {
    let directory = tempfile::tempdir().unwrap();
    let first = media_root_at(directory.path(), "session-1");
    let second = media_root_at(directory.path(), "session-2");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::write(first.join("asset.png"), b"first").unwrap();
    std::fs::write(second.join("asset.png"), b"second").unwrap();
    remove_media_assets_at(directory.path(), "session-1");
    assert!(!first.exists());
    assert!(second.join("asset.png").is_file());
}

fn selection(model: &str) -> ModelSelection {
    ModelSelection {
        vendor: "openai".into(),
        model: model.into(),
        provider: ProviderSelection::Auto,
    }
}

#[test]
fn newly_allocated_session_identity_preserves_auto_selection_and_route() {
    let mut config = base_config();
    config.selection = Some(selection("mock"));
    let store = rivo_storage::Store::open_memory().unwrap();
    persist_session_identity(&store, "app-server-start", &config).unwrap();
    assert!(store.has_session("app-server-start").unwrap());
    assert_eq!(
        store
            .model_route("app-server-start")
            .unwrap()
            .unwrap()
            .selection
            .provider,
        ProviderSelection::Auto
    );
    assert_eq!(
        store.list_sessions().unwrap()[0].workspace_root.as_deref(),
        Some(".")
    );
}

#[test]
fn active_catalog_model_is_valid_but_unknown_model_is_rejected() {
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()));
    session.validate_model_selection("mock").unwrap();
    assert!(matches!(
        session.validate_model_selection("different-model"),
        Err(SessionError::InvalidConfig(_))
    ));
}

#[test]
fn selecting_catalog_model_does_not_mutate_source() {
    let config = base_config();
    let selected = config
        .with_selection_from_file(&fixture_file(), selection("second-model"))
        .unwrap();
    assert_eq!(selected.model.as_deref(), Some("second-model"));
    assert_eq!(config.model.as_deref(), Some("mock"));
    let bad = ModelSelection {
        provider: ProviderSelection::Explicit {
            provider_id: "missing".into(),
        },
        ..selection("mock")
    };
    assert!(config
        .with_selection_from_file(&fixture_file(), bad)
        .is_err());
}

#[test]
fn one_shot_turn_rejects_missing_active_provider_or_model_before_streaming() {
    let no_provider = Session::with_client(base_config(), Arc::new(MockLlm::default()));
    *no_provider
        .active_llm
        .lock()
        .expect("session LLM lock poisoned") = None;
    assert!(matches!(
        no_provider.legacy_handle(Intent::SubmitTask {
            text: "fixture".into()
        }),
        Err(SessionError::MissingRoute)
    ));

    let mut config = base_config();
    config.model = None;
    let no_model = Session::with_client(config, Arc::new(MockLlm::default()));
    assert!(matches!(
        no_model.legacy_handle(Intent::SubmitTask {
            text: "fixture".into()
        }),
        Err(SessionError::MissingModel)
    ));
}

#[test]
fn mode_registry_hides_coding_tools_outside_coding_mode() {
    let config = base_config();
    let plan = build_agent_for_turn(
        &config,
        Arc::new(MockLlm::default()),
        PolicyProfile::Workspace,
        CapabilityProfile::Plan,
        None,
        "",
    )
    .unwrap();
    let coding = build_agent_for_turn(
        &config,
        Arc::new(MockLlm::default()),
        PolicyProfile::Workspace,
        CapabilityProfile::Coding,
        None,
        "",
    )
    .unwrap();
    assert_eq!(plan.capability_profile(), CapabilityProfile::Plan);
    assert!(!plan.tool_catalog().descriptors.contains_key("apply_patch"));
    assert!(!plan.tool_catalog().descriptors.contains_key("run_process"));
    assert!(!plan
        .tool_catalog()
        .descriptors
        .contains_key("generate_image"));
    assert!(!plan.tool_catalog().descriptors.contains_key("edit_image"));
    assert!(!plan
        .tool_catalog()
        .descriptors
        .contains_key("delegate_task"));
    assert!(!plan
        .tool_catalog()
        .descriptors
        .keys()
        .any(|name| name.starts_with("browser_") || name == "computer"));
    assert!(coding
        .tool_catalog()
        .descriptors
        .contains_key("apply_patch"));
    assert!(coding
        .tool_catalog()
        .descriptors
        .contains_key("run_process"));
}

#[test]
fn plan_capability_defaults_to_strict_policy_without_an_explicit_ceiling() {
    let mut file = fixture_file();
    file.defaults.capability = Some(CapabilityProfile::Plan);
    file.defaults.policy = None;
    let resolved =
        ResolvedConfig::resolve(file, &BTreeMap::new(), ConfigOverrides::default()).unwrap();
    assert_eq!(resolved.capability_profile, CapabilityProfile::Plan);
    assert_eq!(resolved.policy_profile, PolicyProfile::Strict);
}

#[test]
fn cli_model_selection_overrides_environment() {
    let file = fixture_file();
    let environment = BTreeMap::from([("RIVO_MODEL".into(), "env-model".into())]);
    let resolved = ResolvedConfig::resolve(
        file,
        &environment,
        ConfigOverrides {
            model: Some("second-model".into()),
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    assert_eq!(resolved.provider, ProviderKind::OpenAiChatCompletions);
    assert_eq!(resolved.model.as_deref(), Some("second-model"));
}

#[test]
fn schema4_rejects_unsafe_providers_and_invalid_runtime_limits() {
    fn configured_file() -> FileConfig {
        let mut file = fixture_file();
        file.defaults.vendor = None;
        file.defaults.model = None;
        file
    }
    let resolve = |file| {
        ResolvedConfig::resolve_at(
            file,
            &BTreeMap::new(),
            ConfigOverrides::default(),
            PathBuf::from("fixture.toml"),
        )
    };
    assert!(resolve(configured_file()).is_ok());

    let mut userinfo = configured_file();
    userinfo.providers.get_mut("primary").unwrap().base_url =
        "https://user:secret@gateway.example/v1".into();
    assert!(
        matches!(resolve(userinfo), Err(SessionError::InvalidConfig(message)) if message.contains("base_url"))
    );

    let invalid_environment = ResolvedConfig::resolve_at(
        configured_file(),
        &BTreeMap::new(),
        ConfigOverrides {
            api_key_env: Some("BAD-NAME".into()),
            ..ConfigOverrides::default()
        },
        PathBuf::from("fixture.toml"),
    );
    assert!(
        matches!(invalid_environment, Err(SessionError::InvalidConfig(message)) if message.contains("--api-key-env"))
    );

    let mut invalid_credential = configured_file();
    invalid_credential
        .providers
        .get_mut("primary")
        .unwrap()
        .auth
        .credential = Some("invalid credential".into());
    assert!(
        matches!(resolve(invalid_credential), Err(SessionError::InvalidConfig(message)) if message.contains("credential_name"))
    );

    let mut invalid_browser = configured_file();
    invalid_browser.browser.cdp_url = "http://example.com:9222".into();
    assert!(
        matches!(resolve(invalid_browser), Err(SessionError::InvalidConfig(message)) if message.contains("CDP"))
    );

    let mut invalid_budget = configured_file();
    invalid_budget.defaults.budget.max_steps = 0;
    assert!(
        matches!(resolve(invalid_budget), Err(SessionError::InvalidConfig(message)) if message.contains("budget"))
    );

    let mut invalid_retention = configured_file();
    invalid_retention.defaults.logging.retention_days = 0;
    assert!(matches!(
        resolve(invalid_retention),
        Err(SessionError::InvalidConfig(_))
    ));

    let mut unnamed_mcp = configured_file();
    unnamed_mcp.mcp.servers.push(McpServerConfig {
        name: " ".into(),
        enabled: true,
        transport: rivo_tools::mcp::McpTransport::Stdio {
            program: "fixture-mcp".into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        },
        allowed_capabilities: ["tools".into()].into_iter().collect(),
        toolsets: BTreeMap::new(),
        allow_sampling: false,
    });
    assert!(
        matches!(resolve(unnamed_mcp), Err(SessionError::InvalidConfig(message)) if message.contains("name"))
    );

    let mut unbounded_mcp = configured_file();
    unbounded_mcp.mcp.servers.push(McpServerConfig {
        name: "fixture".into(),
        enabled: true,
        transport: rivo_tools::mcp::McpTransport::Stdio {
            program: "fixture-mcp".into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        },
        allowed_capabilities: BTreeSet::new(),
        toolsets: BTreeMap::new(),
        allow_sampling: false,
    });
    assert!(
        matches!(resolve(unbounded_mcp), Err(SessionError::InvalidConfig(message)) if message.contains("allowed_capabilities"))
    );
}

#[test]
fn current_schema_keeps_non_model_turn_option_defaults() {
    assert!(FileConfig::default().defaults.memory_recall);
    assert!(FileConfig::default().defaults.subagents_enabled);
    assert_eq!(FileConfig::default().defaults.max_subagents, 5);
    let file: FileConfig = toml::from_str(
        r#"
version = 6

[defaults]
vendor = "openai"
"#,
    )
    .unwrap();
    assert!(!file.defaults.network);
    assert!(!file.defaults.browser);
    assert!(file.defaults.mcp_servers.is_empty());
    assert!(file.defaults.memory_recall);
    assert!(!file.defaults.trace);
    assert!(file.defaults.subagents_enabled);
    assert_eq!(file.defaults.max_subagents, 5);
}

#[test]
fn provider_auth_reference_and_default_selection_are_preserved() {
    let mut file = fixture_file();
    file.providers.get_mut("primary").unwrap().auth = AuthConfig {
        credential: Some("fixture-reference".into()),
    };
    let fingerprint = provider_config_fingerprint(&file, "primary");
    file.providers
        .get_mut("primary")
        .unwrap()
        .discovery
        .config_fingerprint = fingerprint;
    file.defaults.provider_id = Some("primary".into());
    let resolved =
        ResolvedConfig::resolve(file.clone(), &BTreeMap::new(), ConfigOverrides::default())
            .unwrap();
    assert_eq!(
        resolved.auth.credential.as_deref(),
        Some("fixture-reference")
    );
    assert_eq!(
        resolved.selection.unwrap().provider.explicit_id(),
        Some("primary")
    );
    let auto = ResolvedConfig::resolve(
        file,
        &BTreeMap::new(),
        ConfigOverrides {
            auto_provider: true,
            ..ConfigOverrides::default()
        },
    )
    .unwrap();
    assert_eq!(auto.selection.unwrap().provider, ProviderSelection::Auto);
}

#[test]
fn config_file_lifecycle_rejects_old_documents_without_writing() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing.toml");
    let missing_config = read_file_config(&missing).unwrap();
    assert_eq!(missing_config.version, CONFIG_VERSION);
    assert!(missing_config.providers.is_empty());
    assert!(!missing.exists());
    for content in [
        "",
        "version = 2",
        "version = 99",
        "version = 3\n[profiles]",
        "version = 3\n[endpoints]",
        "version = 3\n[bindings]",
        "version = 3\n[defaults]\nprofile = 'old'",
        "version = 3\nsecret = 'do-not-print-this'",
    ] {
        std::fs::write(&missing, content).unwrap();
        let error = read_file_config(&missing).unwrap_err();
        assert!(!error.to_string().contains("do-not-print-this"));
        assert_eq!(std::fs::read_to_string(&missing).unwrap(), content);
    }
}

#[test]
fn provider_fingerprint_changes_with_identity_auth_or_address() {
    let config = fixture_file();
    let p = config.providers["primary"].clone();
    let first = provider_connection_fingerprint("primary", &p);
    assert_ne!(first, provider_connection_fingerprint("other", &p));
    for changed in [
        ProviderConfig {
            auth: AuthConfig {
                credential: Some("KEY_B".into()),
            },
            ..p.clone()
        },
        ProviderConfig {
            base_url: "https://other.example/v1".into(),
            ..p
        },
    ] {
        assert_ne!(first, provider_connection_fingerprint("primary", &changed));
    }
}

#[test]
fn known_api_keys_collects_active_and_all_providers() {
    std::env::set_var("RIVO_TEST_BASE_KEY", "base-secret-123456");
    std::env::set_var("RIVO_TEST_ALT_KEY", "alt-secret-abcdef");
    let mut config = base_config();
    config.api_key_env = Some("RIVO_TEST_BASE_KEY".into());
    let keys = config.known_api_keys();
    assert!(keys.iter().any(|key| key == "base-secret-123456"));
    std::env::remove_var("RIVO_TEST_BASE_KEY");
    std::env::remove_var("RIVO_TEST_ALT_KEY");
}

#[test]
fn workspace_policy_is_the_default() {
    let resolved = ResolvedConfig::resolve(
        FileConfig::default(),
        &BTreeMap::new(),
        ConfigOverrides::default(),
    )
    .unwrap();
    assert_eq!(resolved.policy_profile, PolicyProfile::Workspace);
}

#[test]
fn invalid_environment_values_fail_explicitly() {
    let environment = BTreeMap::from([("RIVO_PROFILE".into(), "not-a-mode".into())]);
    let error = ResolvedConfig::resolve(
        FileConfig::default(),
        &environment,
        ConfigOverrides::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, SessionError::InvalidEnvironment { ref key, .. } if key == "RIVO_PROFILE")
    );
}

#[test]
fn empty_model_and_invalid_api_key_environment_are_rejected() {
    let model_error = ResolvedConfig::resolve(
        fixture_file(),
        &BTreeMap::new(),
        ConfigOverrides {
            model: Some("  ".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(model_error, SessionError::InvalidConfig(_)));
    let env_error = ResolvedConfig::resolve(
        fixture_file(),
        &BTreeMap::new(),
        ConfigOverrides {
            api_key_env: Some("bad-name".into()),
            ..ConfigOverrides::default()
        },
    )
    .unwrap_err();
    assert!(env_error.to_string().contains("--api-key-env"));
}

#[test]
fn browser_cdp_endpoint_must_be_loopback_and_can_be_overridden() {
    let invalid = ResolvedConfig::resolve(
        FileConfig {
            browser: BrowserConfig {
                cdp_url: "http://example.com:9222".into(),
                ..BrowserConfig::default()
            },
            ..FileConfig::default()
        },
        &BTreeMap::new(),
        ConfigOverrides::default(),
    )
    .unwrap_err();
    assert!(invalid.to_string().contains("loopback"));

    let resolved = ResolvedConfig::resolve(
        FileConfig::default(),
        &BTreeMap::new(),
        ConfigOverrides {
            browser_cdp_url: Some("http://localhost:9333".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(resolved.browser.cdp_url, "http://localhost:9333");
}

#[test]
fn browser_extension_requires_instance_and_accepts_environment_identity() {
    let mut file = FileConfig::default();
    file.browser.extension_pipe = Some(r"\\.\pipe\rivo-browser-extension-edge".into());
    let missing =
        ResolvedConfig::resolve(file.clone(), &BTreeMap::new(), ConfigOverrides::default())
            .unwrap_err();
    assert!(missing.to_string().contains("extension_instance"));

    let instance = rivo_tools::browser_extension::BrowserInstanceRef {
        browser_family: "edge".into(),
        extension_id: "edge-extension".into(),
        installation_id: "profile-install".into(),
        profile_key: "work".into(),
        boot_id: "boot-1".into(),
    };
    let mut environment = BTreeMap::new();
    environment.insert(
        "RIVO_BROWSER_EXTENSION_INSTANCE".into(),
        serde_json::to_string(&instance).unwrap(),
    );
    let resolved =
        ResolvedConfig::resolve(file, &environment, ConfigOverrides::default()).unwrap();
    assert_eq!(resolved.browser.extension_instance, Some(instance));
}

#[tokio::test]
async fn browser_final_answer_is_not_retained_for_a_later_turn() {
    let history = Arc::new(tokio::sync::Mutex::new(vec![Message::text(
        Role::User,
        "open page",
    )]));
    retain_final_answer(&history, true, "private page detail").await;
    assert_eq!(history.lock().await.len(), 1);

    retain_final_answer(&history, false, "ordinary response").await;
    let history = history.lock().await;
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].text_content(), "ordinary response");
}

#[test]
fn unknown_config_fields_fail_validation() {
    for content in [
        "version = 6\nunknown = true",
        "version = 6\n[supervision]\nenabled = false",
        "version = 6\n[supervision]\nenabled = true",
    ] {
        let error = toml::from_str::<FileConfig>(content).unwrap_err();
        assert!(error.to_string().contains("unknown field"));
        assert!(matches!(
            parse_file_config(content),
            Err(SessionError::InvalidConfig(message)) if message.contains("schema 6")
        ));
    }
}

#[test]
fn mcp_servers_are_resolved_from_the_allowlist() {
    let file = FileConfig {
        mcp: McpFileConfig {
            servers: vec![McpServerConfig {
                name: "docs".into(),
                enabled: true,
                transport: rivo_tools::mcp::McpTransport::Stdio {
                    program: "mcp-docs".into(),
                    args: vec!["--stdio".into()],
                    cwd: None,
                    env: Default::default(),
                },
                allowed_capabilities: ["tools".into(), "resources".into()]
                    .into_iter()
                    .collect(),
                toolsets: Default::default(),
                allow_sampling: false,
            }],
        },
        ..FileConfig::default()
    };
    let resolved =
        ResolvedConfig::resolve(file, &BTreeMap::new(), ConfigOverrides::default()).unwrap();
    assert_eq!(resolved.mcp_servers[0].name, "docs");
    assert!(resolved.mcp_servers[0]
        .allowed_capabilities
        .contains("resources"));

    let invalid = FileConfig {
        mcp: McpFileConfig {
            servers: vec![McpServerConfig {
                name: "bad".into(),
                enabled: true,
                transport: rivo_tools::mcp::McpTransport::Stdio {
                    program: "mcp-bad".into(),
                    args: vec![],
                    cwd: None,
                    env: Default::default(),
                },
                allowed_capabilities: ["secrets".into()].into_iter().collect(),
                toolsets: Default::default(),
                allow_sampling: false,
            }],
        },
        ..FileConfig::default()
    };
    assert!(
        ResolvedConfig::resolve(invalid, &BTreeMap::new(), ConfigOverrides::default()).is_err()
    );
}

#[test]
fn explicit_fact_verification_only_auto_selects_read_only_mcp_toolsets() {
    let mut config = base_config();
    config.mcp_servers = vec![rivo_tools::mcp::McpServerConfig {
        name: "data".into(),
        enabled: true,
        transport: rivo_tools::mcp::McpTransport::Stdio {
            program: "fixture".into(),
            args: Vec::new(),
            cwd: None,
            env: Default::default(),
        },
        allowed_capabilities: ["tools".into()].into_iter().collect(),
        toolsets: [
            (
                "query".into(),
                rivo_tools::mcp::McpToolsetConfig {
                    tools: ["query_data".into()].into_iter().collect(),
                    risk: rivo_tools::mcp::McpToolRisk::ReadOnly,
                },
            ),
            (
                "mutate".into(),
                rivo_tools::mcp::McpToolsetConfig {
                    tools: ["write_data".into()].into_iter().collect(),
                    risk: rivo_tools::mcp::McpToolRisk::Action,
                },
            ),
        ]
        .into_iter()
        .collect(),
        allow_sampling: false,
    }];

    let mut options = TurnOptions::default();
    auto_enable_read_only_mcp(&config, &mut options, "帮我连库核验这条记录");
    assert_eq!(options.mcp_servers, vec!["data"]);
    assert_eq!(
        options.mcp_toolsets["data"],
        BTreeSet::from(["query".into()])
    );

    let mut ordinary_options = TurnOptions::default();
    auto_enable_read_only_mcp(&config, &mut ordinary_options, "解释这段代码");
    assert!(ordinary_options.mcp_servers.is_empty());
}

#[test]
fn base_url_userinfo_is_rejected() {
    let mut file = fixture_file();
    file.providers.get_mut("primary").unwrap().base_url =
        "https://user:password@example.invalid/v1".into();
    let error = ResolvedConfig::resolve(file, &BTreeMap::new(), ConfigOverrides::default())
        .unwrap_err();
    assert!(error.to_string().contains("base_url"));
}

#[test]
fn prompt_composition_and_mcp_selection_keep_runtime_choices_bounded() {
    let mut config = base_config();
    config.mcp_servers = vec![rivo_tools::mcp::McpServerConfig {
        name: "docs".into(),
        enabled: true,
        transport: rivo_tools::mcp::McpTransport::Stdio {
            program: "fixture".into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        },
        allowed_capabilities: ["tools".into()].into_iter().collect(),
        toolsets: [(
            "read".into(),
            rivo_tools::mcp::McpToolsetConfig {
                tools: ["search".into()].into_iter().collect(),
                risk: rivo_tools::mcp::McpToolRisk::ReadOnly,
            },
        )]
        .into_iter()
        .collect(),
        allow_sampling: false,
    }];
    let session = Session::with_client(config.clone(), Arc::new(MockLlm::default()));
    let options = TurnOptions {
        capability_profile: CapabilityProfile::Coding,
        policy_profile: PolicyProfile::Workspace,
        network: true,
        mcp_servers: vec!["docs".into()],
        mcp_toolsets: [("docs".into(), BTreeSet::from(["read".into()]))]
            .into_iter()
            .collect(),
        ..TurnOptions::default()
    };
    let prompt = compose_system_prompt(&config, &options).unwrap();
    assert!(prompt.system.contains("fs.write"));
    assert!(prompt.system.contains("web.read"));
    assert!(prompt.system.contains("mcp:docs"));
    session.validate_mcp_selection(&options).unwrap();

    let mut unknown_toolset = options.clone();
    unknown_toolset
        .mcp_toolsets
        .insert("docs".into(), BTreeSet::from(["unknown".into()]));
    assert!(session.validate_mcp_selection(&unknown_toolset).is_err());
    let detached_toolset = TurnOptions {
        mcp_toolsets: [("docs".into(), BTreeSet::from(["read".into()]))]
            .into_iter()
            .collect(),
        ..TurnOptions::default()
    };
    assert!(session.validate_mcp_selection(&detached_toolset).is_err());
}

#[test]
fn turn_options_only_accept_locally_trusted_a2a_peers() {
    let store = rivo_storage::Store::open_memory().unwrap();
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
    store
        .save_session_permission_grant(&SessionPermissionGrant {
            session_id: "async-frontend-session".into(),
            workspace: ".".into(),
            policy: PolicyProfile::Medium.to_string(),
            grant_key: "workspace_file_mutation".into(),
        })
        .unwrap();
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()))
        .with_storage(store, "a2a-selection");
    let options = TurnOptions {
        a2a_peers: BTreeSet::from(["peer-1".into()]),
        ..TurnOptions::default()
    };
    session.validate_a2a_selection(&options).unwrap();
    let unknown = TurnOptions {
        a2a_peers: BTreeSet::from(["missing".into()]),
        ..TurnOptions::default()
    };
    assert!(session.validate_a2a_selection(&unknown).is_err());
    session
        .storage
        .as_ref()
        .unwrap()
        .execute(|store| store.revoke_a2a_peer(&A2aPeerId("peer-1".into())))
        .unwrap();
    assert!(session.validate_a2a_selection(&options).is_err());
}

#[tokio::test]
async fn selected_a2a_peer_registers_mtls_transport_before_model_execution() {
    let store = rivo_storage::Store::open_memory().unwrap();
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
    let session = Arc::new(
        Session::with_client(base_config(), Arc::new(MockLlm::default()))
            .with_storage(store, "a2a-transport"),
    );
    let (sender, mut events) = session.channel();
    sender
        .send(Intent::SetTurnOptions {
            options: TurnOptions {
                a2a_peers: BTreeSet::from(["peer-1".into()]),
                ..TurnOptions::default()
            },
        })
        .await
        .unwrap();
    sender
        .send(Intent::SubmitTask {
            text: "delegate research".into(),
        })
        .await
        .unwrap();
    let mut saw_legacy_transport_error = false;
    let mut saw_provider_attempt = false;
    while let Some(event) = events.next().await {
        match event.event {
            AgentEvent::Error { message } => {
                saw_legacy_transport_error |= message.contains("A2A transport 尚未初始化");
            }
            AgentEvent::Stopped { reason } => {
                saw_provider_attempt = reason == "提供方失败";
                break;
            }
            _ => {}
        }
    }
    assert!(!saw_legacy_transport_error);
    assert!(saw_provider_attempt);
}

#[test]
fn model_selection_validates_catalog_and_does_not_write_config() {
    let directory = tempfile::tempdir().unwrap();
    let config_path = directory.path().join("config.toml");
    let file = fixture_file();
    let original = toml::to_string(&file).unwrap();
    std::fs::write(&config_path, &original).unwrap();
    let config = ResolvedConfig::resolve_at(
        file,
        &BTreeMap::new(),
        ConfigOverrides::default(),
        config_path.clone(),
    )
    .unwrap();
    let session = Session::with_client(config, Arc::new(MockLlm::default()));
    session.validate_model_selection("first-model").unwrap();
    session.validate_model_selection("second-model").unwrap();
    assert!(matches!(
        session.validate_model_selection("unknown-model"),
        Err(SessionError::InvalidConfig(_))
    ));
    let selected = session.select_model(&selection("second-model")).unwrap();
    assert_eq!(selected.config.model.as_deref(), Some("second-model"));
    assert_eq!(std::fs::read_to_string(&config_path).unwrap(), original);
}

#[tokio::test]
async fn bidirectional_channel_switches_model_and_rejects_unknown_mcp() {
    let config = base_config();
    let session = Arc::new(Session::with_client(config, Arc::new(MockLlm::default())));
    let (sender, mut events) = session.channel();
    sender
        .send(Intent::SelectModel {
            selection: ModelSelection {
                provider: ProviderSelection::Explicit {
                    provider_id: "primary".into(),
                },
                ..selection("first-model")
            },
        })
        .await
        .unwrap();
    assert!(matches!(
        events.next().await.map(|event| event.event),
        Some(AgentEvent::ModelSelected { ref selection, ref route })
            if selection.provider.explicit_id() == Some("primary") && route.model == "first-model"
    ));
    sender
        .send(Intent::SelectModel {
            selection: selection("second-model"),
        })
        .await
        .unwrap();
    assert!(matches!(
        events.next().await.map(|event| event.event),
        Some(AgentEvent::ModelSelected { ref selection, ref route })
            if selection.provider == ProviderSelection::Auto && route.model == "second-model"
    ));
    sender
        .send(Intent::SetTurnOptions {
            options: TurnOptions {
                mcp_servers: vec!["unknown".into()],
                ..TurnOptions::default()
            },
        })
        .await
        .unwrap();
    assert!(matches!(
        events.next().await.map(|event| event.event),
        Some(AgentEvent::Error { ref message }) if message.contains("未配置或未启用")
    ));
    drop(sender);
}

#[tokio::test]
async fn strict_shell_run_stops_before_provider_or_tool_execution() {
    let workspace = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    let agent = rivo_agent::Agent::new(
        Arc::new(MockLlm::from_responses([])),
        rivo_agent::ToolRegistry::default(),
        rivo_policy::PolicyEvaluator::new(workspace.path()).unwrap(),
        PolicyProfile::Medium,
        CapabilityProfile::General,
    );
    let session = Arc::new(Session::with_agent(config, Arc::new(agent)));
    let (sender, mut events) = session.legacy_channel();
    sender
        .send(Intent::SetTurnOptions {
            options: TurnOptions {
                capability_profile: CapabilityProfile::Coding,
                policy_profile: PolicyProfile::Strict,
                shell: true,
                ..TurnOptions::default()
            },
        })
        .await
        .unwrap();
    sender
        .send(Intent::SubmitTask {
            text: "this must not reach the provider".into(),
        })
        .await
        .unwrap();
    let observed = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let mut observed = Vec::new();
        while let Some(event) = events.next().await {
            let terminal = matches!(event, AgentEvent::Stopped { .. });
            observed.push(event);
            if terminal {
                break;
            }
        }
        observed
    })
    .await
    .expect("strict shell turn did not terminate");
    assert!(
        observed.iter().any(|event| matches!(
            event,
            AgentEvent::Error { message } if message.contains("strict")
        )),
        "unexpected events: {observed:?}"
    );
    assert!(observed.iter().any(|event| matches!(
        event,
        AgentEvent::Stopped { reason } if reason == "Shell 能力初始化失败"
    )));
    assert!(!observed.iter().any(|event| matches!(
        event,
        AgentEvent::Started { .. } | AgentEvent::ModelDelta { .. }
    )));
}

#[tokio::test]
async fn legacy_session_api_rejects_bidirectional_intents_and_preserves_stream_failure_order() {
    struct FailingStream;
    #[async_trait::async_trait]
    impl LlmClient for FailingStream {
        async fn complete(
            &self,
            _request: ProviderRequest,
        ) -> Result<rivo_llm::ProviderResponse, rivo_llm::ProviderError> {
            unreachable!("legacy streaming test never calls complete")
        }

        fn stream(&self, _request: ProviderRequest) -> rivo_llm::ProviderStream {
            Box::pin(async_stream::stream! {
                yield Ok(ProviderStreamEvent::BlockStarted { index: 0 });
                yield Ok(ProviderStreamEvent::TextDelta { delta: "partial".into() });
                yield Ok(ProviderStreamEvent::ToolArgumentsDelta {
                    call_id: "fixture-tool".into(),
                    name: Some("fixture".into()),
                    delta: "{}".into(),
                });
                yield Ok(ProviderStreamEvent::BlockFinished { index: 0 });
                yield Err(rivo_llm::ProviderError::invalid_response("fixture failure"));
            })
        }
    }

    let session = Session::with_client(base_config(), Arc::new(FailingStream));
    let unsupported = session
        .legacy_handle(Intent::SetTurnOptions {
            options: TurnOptions::default(),
        })
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(
        matches!(unsupported.as_slice(), [AgentEvent::Error { message }] if message.contains("活动双向 turn"))
    );
    let cancelled = session
        .legacy_handle(Intent::CancelTurn)
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(
        matches!(cancelled.as_slice(), [AgentEvent::Stopped { reason }] if reason == "用户取消")
    );
    let events = session
        .legacy_handle(Intent::SubmitTask {
            text: "fixture".into(),
        })
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(events.first(), Some(AgentEvent::Started { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(event, AgentEvent::ModelDelta { text } if text == "partial")));
    assert!(matches!(events[events.len() - 2], AgentEvent::Error { .. }));
    assert!(
        matches!(events.last(), Some(AgentEvent::Stopped { reason }) if reason == "提供方失败")
    );
    assert!(!events
        .iter()
        .any(|event| matches!(event, AgentEvent::FinalAnswer { .. })));
}

#[tokio::test]
async fn cli_facing_session_only_consumes_intents_and_emits_events() {
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "answer"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let session = Session::with_client(
        base_config(),
        Arc::new(MockLlm::from_responses([Ok(response)])),
    );
    let events = session
        .handle(Intent::SubmitTask {
            text: "question".into(),
        })
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(
        events.first().map(|event| &event.event),
        Some(AgentEvent::Started { .. })
    ));
    assert!(matches!(
        events.last().map(|event| &event.event),
        Some(AgentEvent::FinalAnswer { text, .. }) if text == "answer"
    ));
    assert!(events
        .iter()
        .all(|event| event.metadata.session_id == session.session_id));
}

#[tokio::test]
async fn channel_forwards_a_complete_turn_without_waiting_for_stream_close() {
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "answer"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let config = base_config();
    let session = Arc::new(Session::with_client(
        config.clone(),
        Arc::new(MockLlm::from_responses([Ok(response)])),
    ));
    let (sender, events) = session.legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "question".into(),
        })
        .await
        .unwrap();
    let events = events.take(4).collect::<Vec<_>>().await;
    assert!(matches!(
        events.first(),
        Some(AgentEvent::Started { selection, route, .. })
            if selection == &config.selection && route == &config.route
    ));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::FinalAnswer { .. })
    ));
}

#[tokio::test]
async fn metadata_channel_assigns_ordered_turn_metadata_and_one_terminal_event() {
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "answer"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let session = Arc::new(Session::with_client(
        base_config(),
        Arc::new(MockLlm::from_responses([Ok(response)])),
    ));
    let session_id = session.session_id().to_owned();
    let (sender, mut events) = session.channel();
    sender
        .send(Intent::SubmitTask {
            text: "question".into(),
        })
        .await
        .unwrap();
    let mut collected = Vec::new();
    while let Some(event) = events.next().await {
        let terminal = matches!(
            &event.event,
            AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
        );
        collected.push(event);
        if terminal {
            break;
        }
    }
    assert!(!collected.is_empty());
    assert!(collected
        .iter()
        .all(|event| event.metadata.session_id == session_id));
    assert!(collected
        .iter()
        .all(|event| !event.metadata.turn_id.is_empty()));
    assert_eq!(
        collected
            .iter()
            .map(|event| event.metadata.sequence)
            .collect::<Vec<_>>(),
        (1..=collected.len() as u64).collect::<Vec<_>>()
    );
    assert!(collected.windows(2).all(
        |events| events[0].metadata.timestamp_utc_ms <= events[1].metadata.timestamp_utc_ms
    ));
    assert_eq!(
        collected
            .iter()
            .filter(|event| matches!(
                &event.event,
                AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
            ))
            .count(),
        1
    );
}

#[tokio::test]
async fn preflight_failure_path_starts_with_identified_turn() {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    let options = TurnOptions::default();
    let turn_id = "turn-preflight";
    emit_preflight_started(
        &sender,
        &None,
        "session-preflight",
        turn_id,
        &base_config(),
        &options,
    )
    .await;
    let event = receiver.recv().await.expect("started event");
    assert!(matches!(
        event,
        AgentEvent::Started {
            turn_id: started_turn_id,
            selection: None,
            route: None,
            ..
        } if started_turn_id == turn_id
    ));
}

#[tokio::test]
async fn cancel_stops_a_live_provider_stream_before_final_answer() {
    struct SlowStreamClient {
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl LlmClient for SlowStreamClient {
        async fn complete(
            &self,
            _request: ProviderRequest,
        ) -> Result<rivo_llm::ProviderResponse, rivo_llm::ProviderError> {
            Err(rivo_llm::ProviderError::invalid("complete not used"))
        }

        fn stream(&self, _request: ProviderRequest) -> rivo_llm::ProviderStream {
            let release = self.release.clone();
            Box::pin(async_stream::stream! {
                yield Ok(ProviderStreamEvent::TextDelta { delta: "partial".into() });
                release.notified().await;
                yield Ok(ProviderStreamEvent::Done { stop_reason: StopReason::Final, usage: Usage::default() });
            })
        }
    }

    let release = Arc::new(tokio::sync::Notify::new());
    let session = Arc::new(
        Session::with_client(
            base_config(),
            Arc::new(SlowStreamClient {
                release: release.clone(),
            }),
        )
        .with_storage(
            rivo_storage::Store::open_memory().unwrap(),
            "cancel-history",
        ),
    );
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "cancel me".into(),
        })
        .await
        .unwrap();
    let mut saw_delta = false;
    while let Some(event) =
        tokio::time::timeout(std::time::Duration::from_secs(1), events.next())
            .await
            .unwrap()
    {
        if matches!(event, AgentEvent::ModelDelta { .. }) {
            saw_delta = true;
            break;
        }
    }
    assert!(saw_delta);
    sender.send(Intent::CancelTurn).await.unwrap();
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while let Some(event) = events.next().await {
            if matches!(event, AgentEvent::Stopped { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap();
    assert!(stopped);
    let persisted = session.replay_events(session.session_id()).unwrap();
    assert!(persisted
        .iter()
        .any(|event| matches!(event, AgentEvent::Stopped { .. })));
    release.notify_one();
}

#[tokio::test]
async fn configured_storage_persists_ordered_turn_events() {
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "stored"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("rivo.db");
    let session = Arc::new(
        Session::with_client(
            base_config(),
            Arc::new(MockLlm::from_responses([Ok(response)])),
        )
        .with_storage(rivo_storage::Store::open(&database).unwrap(), "history"),
    );
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "persist me".into(),
        })
        .await
        .unwrap();
    let mut observed = Vec::new();
    while let Some(event) = events.next().await {
        let terminal = matches!(
            event,
            AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
        );
        observed.push(event);
        if terminal {
            break;
        }
    }
    assert!(observed.len() >= 2);
    drop(events);
    drop(sender);
    drop(session);
    let replay = rivo_storage::Store::open(&database)
        .unwrap()
        .replay("history")
        .unwrap();
    assert_eq!(replay.len(), observed.len());
    assert!(replay
        .windows(2)
        .all(|pair| pair[0].sequence < pair[1].sequence));
    assert_eq!(replay.last().unwrap().kind, "final_answer");
}

#[tokio::test]
async fn multi_turn_storage_assigns_session_wide_message_sequences() {
    let responses = ["first stored", "second stored"].into_iter().map(|text| {
        Ok(ProviderResponse {
            message: Message::text(Role::Assistant, text),
            structured_output: None,
            stop_reason: StopReason::Final,
            usage: Usage::default(),
            provider_raw: None,
            request_id: None,
            model: "mock".into(),
        })
    });
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("multi-turn.db");
    let session = Arc::new(
        Session::with_client(base_config(), Arc::new(MockLlm::from_responses(responses)))
            .with_storage(rivo_storage::Store::open(&database).unwrap(), "history"),
    );
    let (sender, mut events) = session.clone().legacy_channel();
    for (intent, expected) in [
        (Intent::SubmitTask { text: "one".into() }, "first stored"),
        (
            Intent::AppendMessage { text: "two".into() },
            "second stored",
        ),
    ] {
        sender.send(intent).await.unwrap();
        let mut answer = None;
        while let Some(event) =
            tokio::time::timeout(std::time::Duration::from_secs(2), events.next())
                .await
                .expect("session did not produce the next event")
        {
            if let AgentEvent::FinalAnswer { text, .. } = event {
                answer = Some(text);
                break;
            }
        }
        assert_eq!(answer.as_deref(), Some(expected));
    }
    let messages = rivo_storage::Store::open(&database)
        .unwrap()
        .replay_messages("history")
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message.sequence)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        messages
            .iter()
            .map(|message| message.body.as_str())
            .collect::<Vec<_>>(),
        vec!["one", "first stored", "two", "second stored"]
    );
}

#[test]
fn session_history_is_exposed_without_database_access_in_the_tui() {
    let store = rivo_storage::Store::open_memory().unwrap();
    store
        .append_event(&rivo_storage::StoredEvent {
            session_id: "history-session".into(),
            turn_id: "turn-1".into(),
            sequence: 1,
            kind: "started".into(),
            body: "{}".into(),
        })
        .unwrap();
    let session = Session::with_client(base_config(), Arc::new(MockLlm::from_responses([])))
        .with_storage(store, "current");
    let history = session.history().unwrap();
    assert_eq!(history[0].session_id, "history-session");
    assert_eq!(history[0].event_count, 1);
    assert_eq!(history[0].workspace_root, None);
}

#[tokio::test]
async fn retry_step_reuses_session_context_after_provider_failure() {
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "retried"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let session = Arc::new(Session::with_client(
        base_config(),
        Arc::new(MockLlm::from_responses([
            Err(rivo_llm::ProviderError::invalid_response("temporary")),
            Ok(response),
        ])),
    ));
    let (sender, mut events) = session.legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "retry".into(),
        })
        .await
        .unwrap();
    let mut retry_id = None;
    while let Some(event) = events.next().await {
        if let AgentEvent::RetryAvailable { step_id } = event {
            retry_id = Some(step_id);
            break;
        }
    }
    let retry_id = retry_id.expect("retry event");
    sender
        .send(Intent::RetryStep { step_id: retry_id })
        .await
        .unwrap();
    let mut final_seen = false;
    while let Some(event) = events.next().await {
        if matches!(event, AgentEvent::FinalAnswer { ref text, .. } if text == "retried") {
            final_seen = true;
            break;
        }
    }
    assert!(final_seen);
}

#[tokio::test]
async fn memory_intents_confirm_recall_and_delete_with_disclosure_events() {
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "memory answer"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let directory = tempfile::tempdir().unwrap();
    let session = Arc::new(
        Session::with_client(
            base_config(),
            Arc::new(MockLlm::from_responses([Ok(response)])),
        )
        .with_storage(
            rivo_storage::Store::open(directory.path().join("memory.db")).unwrap(),
            directory.path().to_string_lossy().to_string(),
        ),
    );
    let candidate = MemoryCandidate {
        id: "memory-1".into(),
        workspace: ".".into(),
        mode: "research".into(),
        body: "stable fact".into(),
        source: "session/turn/event".into(),
        body_sha256: rivo_storage::sha256_text("stable fact"),
    };
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::ProposeMemory {
            candidate: candidate.clone(),
        })
        .await
        .unwrap();
    assert!(
        matches!(events.next().await, Some(AgentEvent::MemoryCandidate { candidate_id, .. }) if candidate_id == "memory-1")
    );
    sender
        .send(Intent::ConfirmMemory {
            candidate_id: candidate.id.clone(),
            body_sha256: candidate.body_sha256.clone(),
        })
        .await
        .unwrap();
    assert!(
        matches!(events.next().await, Some(AgentEvent::MemoryConfirmed { memory_id }) if memory_id == "memory-1")
    );
    sender
        .send(Intent::SubmitTask {
            text: "use memory".into(),
        })
        .await
        .unwrap();
    let mut turn_events = Vec::new();
    while let Some(event) = events.next().await {
        let terminal = matches!(
            event,
            AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
        );
        turn_events.push(event);
        if terminal {
            break;
        }
    }
    assert!(turn_events.iter().any(|event| matches!(event, AgentEvent::MemoryRecalled { memory_ids } if memory_ids == &["memory-1"])));
    assert!(turn_events.iter().any(|event| matches!(event, AgentEvent::MemoryInjected { memory_ids } if memory_ids == &["memory-1"])),);
    sender
        .send(Intent::DeleteMemory {
            memory_id: candidate.id,
        })
        .await
        .unwrap();
    assert!(
        matches!(events.next().await, Some(AgentEvent::MemoryDeleted { memory_id }) if memory_id == "memory-1")
    );
}

#[tokio::test]
async fn matching_confirmation_resumes_a_pending_agent_request() {
    use async_trait::async_trait;
    use rivo_core::{ContentPart, ToolDefinition};
    use rivo_policy::{Operation, ToolRequest};
    use serde_json::json;

    struct WriteProbe;
    #[async_trait]
    impl rivo_agent::RegisteredTool for WriteProbe {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "write_probe".into(),
                description: "test".into(),
                parameters: json!({"type":"object"}),
            }
        }
        fn request(&self, _arguments: &serde_json::Value) -> rivo_policy::ToolRequest {
            ToolRequest {
                tool_name: "write_probe".into(),
                operation: Operation::Write,
                targets: vec![PathBuf::from("note.txt")],
                program: None,
                args: vec![],
                arguments_summary: "write".into(),
                binary: false,
                item_count: 1,
                network: false,
            }
        }
        async fn execute(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, rivo_agent::AgentError> {
            Ok(json!({"ok":true}))
        }
    }
    let tool_message = ProviderResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentPart::ToolUse {
                id: "write-1".into(),
                name: "write_probe".into(),
                arguments: json!({"x":1}),
            }],
        },
        structured_output: None,
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let final_message = ProviderResponse {
        message: Message::text(Role::Assistant, "approved"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let mut registry = rivo_agent::ToolRegistry::default();
    registry.register(Arc::new(WriteProbe)).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let policy = rivo_policy::PolicyEvaluator::new(workspace.path()).unwrap();
    let agent = Arc::new(rivo_agent::Agent::new(
        Arc::new(MockLlm::from_responses([
            Ok(tool_message.clone()),
            Ok(final_message),
            Ok(tool_message),
        ])),
        registry,
        policy,
        PolicyProfile::Workspace,
        CapabilityProfile::Coding,
    ));
    let session = Arc::new(Session::with_agent(base_config(), agent).with_storage(
        rivo_storage::Store::open(workspace.path().join("session.db")).unwrap(),
        "confirm-session",
    ));
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "write".into(),
        })
        .await
        .unwrap();
    let mut first = Vec::new();
    for _ in 0..8 {
        if let Some(event) = events.next().await {
            let confirmation = matches!(event, AgentEvent::ConfirmationRequired { .. });
            first.push(event);
            if confirmation {
                break;
            }
        }
    }
    let request_id = first
        .iter()
        .find_map(|event| {
            if let AgentEvent::ConfirmationRequired { request_id, .. } = event {
                Some(request_id.clone())
            } else {
                None
            }
        })
        .expect("confirmation event");
    assert!(first.iter().any(|event| matches!(
        event,
        AgentEvent::ConfirmationRequired {
            session_scope_available: true,
            session_scope_category: Some(category),
            ..
        } if category == "workspace_file_mutation"
    )));
    sender
        .send(Intent::AppendMessage {
            text: "must not start while confirmation is pending".into(),
        })
        .await
        .unwrap();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::Error { message }) if message.contains("等待确认")
    ));
    sender
        .send(Intent::Confirm {
            request_id,
            allow: true,
            reason: None,
            scope: ApprovalScope::Once,
        })
        .await
        .unwrap();
    let mut second = Vec::new();
    for _ in 0..8 {
        if let Some(event) = events.next().await {
            let terminal = matches!(
                event,
                AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
            );
            second.push(event);
            if terminal {
                break;
            }
        }
    }
    assert!(second
        .iter()
        .any(|event| matches!(event, AgentEvent::ToolObservation { .. })));
    assert!(!second
        .iter()
        .any(|event| matches!(event, AgentEvent::Error { .. })));
    assert!(second.iter().any(
        |event| matches!(event, AgentEvent::FinalAnswer { text, .. } if text == "approved")
    ));
    sender
        .send(Intent::SubmitTask {
            text: "write then cancel".into(),
        })
        .await
        .unwrap();
    let confirmation = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if let Some(event) = events.next().await {
                if matches!(event, AgentEvent::ConfirmationRequired { .. }) {
                    return true;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(confirmation);
    sender.send(Intent::CancelTurn).await.unwrap();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::Stopped { reason }) if reason == "用户取消等待确认的 turn"
    ));
    let replay = session.replay_events("confirm-session").unwrap();
    assert_eq!(
        replay
            .iter()
            .filter(|event| matches!(event, AgentEvent::Stopped { reason } if reason == "用户取消等待确认的 turn"))
            .count(),
        1
    );
}

#[tokio::test]
async fn subagent_lifecycle_is_persisted_without_task_or_credential_leaks() {
    let workspace = tempfile::tempdir().unwrap();
    let secret = "subagent-session-secret-987654";
    let key_name = "RIVO_SUBAGENT_SESSION_TEST_KEY";
    std::env::set_var(key_name, secret);
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    config.api_key_env = Some(key_name.into());

    let delegate = ProviderResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![rivo_core::ContentPart::ToolUse {
                id: "delegate-1".into(),
                name: "delegate_task".into(),
                arguments: serde_json::json!({
                    "task": "这是完整的子任务正文，不能成为持久化标签",
                    "label": format!("label-{secret}"),
                }),
            }],
        },
        structured_output: None,
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let child_final = ProviderResponse {
        message: Message::text(Role::Assistant, format!("child summary {secret}")),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let root_final = ProviderResponse {
        message: Message::text(Role::Assistant, "root complete"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let agent = Arc::new(rivo_agent::Agent::new(
        Arc::new(MockLlm::from_responses([
            Ok(delegate),
            Ok(child_final),
            Ok(root_final),
        ])),
        rivo_agent::ToolRegistry::default(),
        rivo_policy::PolicyEvaluator::new(workspace.path()).unwrap(),
        PolicyProfile::Medium,
        CapabilityProfile::General,
    ));
    let session = Arc::new(Session::with_agent(config, agent).with_storage(
        rivo_storage::Store::open_memory().unwrap(),
        "subagent-session",
    ));
    let (sender, mut receiver) = session.clone().channel();
    sender
        .send(Intent::SubmitTask {
            text: "root task".into(),
        })
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = receiver.next().await {
        let terminal = matches!(
            &event.event,
            AgentEvent::FinalAnswer { .. } | AgentEvent::Stopped { .. }
        );
        events.push(event);
        if terminal {
            break;
        }
    }

    assert!(events
        .iter()
        .any(|event| matches!(&event.event, AgentEvent::SubagentQueued { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(&event.event, AgentEvent::SubagentStarted { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(&event.event, AgentEvent::SubagentCompleted { .. })));
    let tasks = session
        .storage
        .as_ref()
        .unwrap()
        .execute(|store| store.agent_tasks("subagent-session"))
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].state, "completed");
    assert_eq!(tasks[0].terminal_reason.as_deref(), Some("completed"));
    assert!(tasks[0].usage_json.is_some());
    assert!(!tasks[0].label.contains(secret));
    assert!(!tasks[0]
        .summary
        .as_deref()
        .unwrap_or_default()
        .contains(secret));
    assert!(!tasks[0].label.contains("完整的子任务正文"));
    std::env::remove_var(key_name);
}

#[tokio::test]
async fn root_confirmation_resumes_the_waiting_subagent_task() {
    use async_trait::async_trait;
    use rivo_core::{ContentPart, ToolDefinition};
    use rivo_policy::{Operation, ToolRequest};
    use serde_json::json;

    struct WriteProbe;
    #[async_trait]
    impl rivo_agent::RegisteredTool for WriteProbe {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "write_probe".into(),
                description: "test-only write".into(),
                parameters: json!({"type":"object"}),
            }
        }
        fn request(&self, _arguments: &serde_json::Value) -> ToolRequest {
            ToolRequest {
                tool_name: "write_probe".into(),
                operation: Operation::Write,
                targets: vec![PathBuf::from("child-note.txt")],
                program: None,
                args: vec![],
                arguments_summary: "child write".into(),
                binary: false,
                item_count: 1,
                network: false,
            }
        }
        async fn execute(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, rivo_agent::AgentError> {
            Ok(json!({"ok":true}))
        }
    }

    let tool = |id: &str, name: &str, arguments| ProviderResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentPart::ToolUse {
                id: id.into(),
                name: name.into(),
                arguments,
            }],
        },
        structured_output: None,
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let workspace = tempfile::tempdir().unwrap();
    let delegate = tool(
        "delegate-1",
        "delegate_task",
        json!({"task":"write a child note","label":"child write"}),
    );
    let child_write = tool("child-write-1", "write_probe", json!({}));
    let child_write_after_session_grant = tool("child-write-2", "write_probe", json!({}));
    let child_final = ProviderResponse {
        message: Message::text(Role::Assistant, "child wrote the note"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let root_final = ProviderResponse {
        message: Message::text(Role::Assistant, "root complete"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let mut registry = rivo_agent::ToolRegistry::default();
    registry.register(Arc::new(WriteProbe)).unwrap();
    let agent = Arc::new(rivo_agent::Agent::new(
        Arc::new(MockLlm::from_responses([
            Ok(delegate),
            Ok(child_write),
            Ok(child_write_after_session_grant),
            Ok(child_final),
            Ok(root_final),
        ])),
        registry,
        rivo_policy::PolicyEvaluator::new(workspace.path()).unwrap(),
        PolicyProfile::Medium,
        CapabilityProfile::Coding,
    ));
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    config.capability_profile = CapabilityProfile::Coding;
    config.policy_profile = PolicyProfile::Medium;
    let session = Arc::new(Session::with_agent(config, agent).with_storage(
        rivo_storage::Store::open_memory().unwrap(),
        "child-confirm-session",
    ));
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "delegate a write".into(),
        })
        .await
        .unwrap();

    let request_id = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            match events.next().await {
                Some(AgentEvent::SubagentConfirmationRequired {
                    request_id,
                    agent_id,
                    task_id,
                    ..
                }) => {
                    assert!(agent_id.0.starts_with("agent-"));
                    assert!(task_id.0.starts_with("task-"));
                    return request_id;
                }
                Some(_) => {}
                None => panic!("session event stream ended before child confirmation"),
            }
        }
    })
    .await
    .expect("child confirmation timed out");
    sender
        .send(Intent::Confirm {
            request_id,
            allow: true,
            reason: None,
            scope: ApprovalScope::Session,
        })
        .await
        .unwrap();

    let mut completed = false;
    while let Some(event) = events.next().await {
        match event {
            AgentEvent::SubagentCompleted { result } => {
                assert_eq!(result.state, rivo_core::AgentTaskState::Completed);
                completed = true;
            }
            AgentEvent::SubagentConfirmationRequired { .. } => {
                panic!("session-scoped approval must be reused by the running subagent")
            }
            AgentEvent::FinalAnswer { text, .. } => {
                assert_eq!(text, "root complete");
                break;
            }
            AgentEvent::Stopped { reason } => panic!("unexpected stop: {reason}"),
            _ => {}
        }
    }
    assert!(completed);
    assert_eq!(session.session_permissions().unwrap().len(), 1);
}

#[tokio::test]
async fn parallel_subagents_with_identical_requests_get_independent_confirmations() {
    use async_trait::async_trait;
    use rivo_core::{ContentPart, ToolDefinition};
    use rivo_policy::{Operation, ToolRequest};
    use serde_json::json;

    struct WriteProbe;
    #[async_trait]
    impl rivo_agent::RegisteredTool for WriteProbe {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "write_probe".into(),
                description: "test-only write".into(),
                parameters: json!({"type":"object"}),
            }
        }
        fn request(&self, _arguments: &serde_json::Value) -> ToolRequest {
            ToolRequest {
                tool_name: "write_probe".into(),
                operation: Operation::Write,
                targets: vec![PathBuf::from("shared-note.txt")],
                program: None,
                args: vec![],
                arguments_summary: "shared write".into(),
                binary: false,
                item_count: 1,
                network: false,
            }
        }
        async fn execute(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, rivo_agent::AgentError> {
            Ok(json!({"ok":true}))
        }
    }

    let response = |content: Vec<ContentPart>, stop_reason| ProviderResponse {
        message: Message {
            role: Role::Assistant,
            content,
        },
        structured_output: None,
        stop_reason,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let delegate = |id: &str| ContentPart::ToolUse {
        id: id.into(),
        name: "delegate_task".into(),
        arguments: json!({"task":"write the shared note","label":id}),
    };
    let child_write = || {
        response(
            vec![ContentPart::ToolUse {
                id: "call_0".into(),
                name: "write_probe".into(),
                arguments: json!({}),
            }],
            StopReason::ToolUse,
        )
    };
    let text = |value: &str| {
        response(
            vec![ContentPart::Text { text: value.into() }],
            StopReason::Final,
        )
    };
    let workspace = tempfile::tempdir().unwrap();
    let mut registry = rivo_agent::ToolRegistry::default();
    registry.register(Arc::new(WriteProbe)).unwrap();
    let agent = Arc::new(rivo_agent::Agent::new(
        Arc::new(MockLlm::from_responses([
            Ok(response(
                vec![delegate("first"), delegate("second")],
                StopReason::ToolUse,
            )),
            Ok(child_write()),
            Ok(child_write()),
            Ok(text("child wrote the note")),
            Ok(text("root complete")),
        ])),
        registry,
        rivo_policy::PolicyEvaluator::new(workspace.path()).unwrap(),
        PolicyProfile::Medium,
        CapabilityProfile::Coding,
    ));
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    config.capability_profile = CapabilityProfile::Coding;
    config.policy_profile = PolicyProfile::Medium;
    let session = Arc::new(Session::with_agent(config, agent).with_storage(
        rivo_storage::Store::open_memory().unwrap(),
        "parallel-confirm-session",
    ));
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "delegate two writes".into(),
        })
        .await
        .unwrap();

    let mut confirmations = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while confirmations.len() < 2 {
            match events.next().await {
                Some(AgentEvent::SubagentConfirmationRequired {
                    request_id,
                    task_id,
                    ..
                }) => confirmations.push((request_id, task_id)),
                Some(_) => {}
                None => panic!("session event stream ended before child confirmations"),
            }
        }
    })
    .await
    .expect("child confirmations timed out");
    assert_ne!(confirmations[0].0, confirmations[1].0);
    for (request_id, task_id) in &confirmations {
        assert!(request_id.starts_with(&format!("{}:", task_id.0)));
    }
    let (approved_id, approved_task) = confirmations[0].clone();
    let (denied_id, denied_task) = confirmations[1].clone();
    for (request_id, allow) in [(approved_id, true), (denied_id, false)] {
        sender
            .send(Intent::Confirm {
                request_id,
                allow,
                reason: None,
                scope: ApprovalScope::Once,
            })
            .await
            .unwrap();
    }

    let mut states = HashMap::new();
    while let Some(event) = events.next().await {
        match event {
            AgentEvent::SubagentCompleted { result } => {
                states.insert(result.task_id.0, result.state);
            }
            AgentEvent::FinalAnswer { text, .. } => {
                assert_eq!(text, "root complete");
                break;
            }
            AgentEvent::Stopped { reason } => panic!("unexpected stop: {reason}"),
            _ => {}
        }
    }
    assert_eq!(
        states.get(&approved_task.0),
        Some(&rivo_core::AgentTaskState::Completed)
    );
    assert_eq!(
        states.get(&denied_task.0),
        Some(&rivo_core::AgentTaskState::Failed),
        "a denied task must not be reported as cancelled"
    );
}

#[tokio::test]
async fn cancelling_a_waiting_subagent_marks_its_task_cancelled_immediately() {
    use async_trait::async_trait;
    use rivo_core::{ContentPart, ToolDefinition};
    use rivo_policy::{Operation, ToolRequest};
    use serde_json::json;

    struct WriteProbe;
    #[async_trait]
    impl rivo_agent::RegisteredTool for WriteProbe {
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: "write_probe_cancel".into(),
                description: "test-only write".into(),
                parameters: json!({"type":"object"}),
            }
        }

        fn request(&self, _arguments: &serde_json::Value) -> ToolRequest {
            ToolRequest {
                tool_name: "write_probe_cancel".into(),
                operation: Operation::Write,
                targets: vec![PathBuf::from("child-note.txt")],
                program: None,
                args: vec![],
                arguments_summary: "child write".into(),
                binary: false,
                item_count: 1,
                network: false,
            }
        }

        async fn execute(
            &self,
            _arguments: serde_json::Value,
        ) -> Result<serde_json::Value, rivo_agent::AgentError> {
            Ok(json!({"ok":true}))
        }
    }

    let tool = |id: &str, name: &str, arguments| ProviderResponse {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentPart::ToolUse {
                id: id.into(),
                name: name.into(),
                arguments,
            }],
        },
        structured_output: None,
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let workspace = tempfile::tempdir().unwrap();
    let mut registry = rivo_agent::ToolRegistry::default();
    registry.register(Arc::new(WriteProbe)).unwrap();
    let agent = Arc::new(rivo_agent::Agent::new(
        Arc::new(MockLlm::from_responses([
            Ok(tool(
                "delegate-1",
                "delegate_task",
                json!({"task":"write a child note","label":"child write"}),
            )),
            Ok(tool("child-write-1", "write_probe_cancel", json!({}))),
        ])),
        registry,
        rivo_policy::PolicyEvaluator::new(workspace.path()).unwrap(),
        PolicyProfile::Medium,
        CapabilityProfile::Coding,
    ));
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    config.capability_profile = CapabilityProfile::Coding;
    config.policy_profile = PolicyProfile::Medium;
    let session = Arc::new(Session::with_agent(config, agent).with_storage(
        rivo_storage::Store::open_memory().unwrap(),
        "cancel-waiting-subagent",
    ));
    let (sender, mut events) = session.clone().legacy_channel();
    sender
        .send(Intent::SubmitTask {
            text: "delegate a write".into(),
        })
        .await
        .unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            match events.next().await {
                Some(AgentEvent::SubagentConfirmationRequired { .. }) => return,
                Some(_) => {}
                None => panic!("session event stream ended before child confirmation"),
            }
        }
    })
    .await
    .expect("child confirmation timed out");
    sender.send(Intent::CancelTurn).await.unwrap();

    let mut saw_cancelled_task = false;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(event) = events.next().await {
            match event {
                AgentEvent::SubagentCompleted { result } => {
                    assert_eq!(result.state, AgentTaskState::Cancelled);
                    saw_cancelled_task = true;
                }
                AgentEvent::Stopped { reason } => {
                    assert_eq!(reason, "用户取消");
                    return;
                }
                _ => {}
            }
        }
        panic!("session event stream ended before cancellation terminal event");
    })
    .await
    .expect("cancellation did not complete");
    assert!(saw_cancelled_task);
    let tasks = session
        .storage
        .as_ref()
        .unwrap()
        .execute(|store| store.agent_tasks("cancel-waiting-subagent"))
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].state, "cancelled");
    assert_eq!(tasks[0].terminal_reason.as_deref(), Some("cancelled"));
}

#[test]
fn storage_backed_session_management_and_diagnostics_are_safe_for_frontends() {
    let store = rivo_storage::Store::open_memory().unwrap();
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()))
        .with_storage(store, "frontend-session");

    assert!(session.history().unwrap().is_empty());
    assert!(session.diagnostics(None, 10).unwrap().is_empty());
    assert!(session
        .replay_events("frontend-session")
        .unwrap()
        .is_empty());
    assert!(session
        .replay_messages("frontend-session")
        .unwrap()
        .is_empty());
    assert!(session.session_permissions().unwrap().is_empty());
    assert_eq!(session.clear_session_permissions().unwrap(), 0);

    let event = AgentEvent::Failure {
        message: "provider request failed".into(),
        details: FailureDetails {
            stage: FailureStage::Stream,
            code: "provider_failure".into(),
            retryable: true,
            recovery: "retry".into(),
            cause: "fixture-cause".into(),
        },
    };
    let event_json = serde_json::to_string(&event).unwrap();
    session
        .storage
        .as_ref()
        .unwrap()
        .execute(move |store| {
            store.append_event(&rivo_storage::StoredEvent {
                session_id: "frontend-session".into(),
                turn_id: "turn-1".into(),
                sequence: 1,
                kind: "failure".into(),
                body: event_json,
            })?;
            store.save_session_permission_grant(&SessionPermissionGrant {
                session_id: "frontend-session".into(),
                workspace: ".".into(),
                policy: PolicyProfile::Medium.to_string(),
                grant_key: "workspace_file_mutation".into(),
            })
        })
        .unwrap();

    assert_eq!(
        session.replay_events("frontend-session").unwrap(),
        vec![event]
    );
    assert_eq!(
        session.session_permissions().unwrap(),
        vec!["workspace_file_mutation"]
    );
    assert_eq!(session.clear_session_permissions().unwrap(), 1);
    assert!(session.session_permissions().unwrap().is_empty());

    let audit_id = session
        .record_ui_audit(
            Some("turn-1"),
            "failure",
            serde_json::json!({
                "cause": "fixture-cause",
                "api_key": "secret-value-that-must-not-be-persisted"
            }),
        )
        .unwrap();
    assert!(audit_id > 0);
    assert_eq!(
        session
            .diagnostics(Some("frontend-session"), 10)
            .unwrap()
            .len(),
        2
    );
    session.clear_diagnostics().unwrap();
    assert!(session.diagnostics(None, 10).unwrap().is_empty());
}

#[tokio::test]
async fn async_frontend_storage_facades_preserve_history_replay_and_audit_behavior() {
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()))
        .with_storage(
            rivo_storage::Store::open_memory().unwrap(),
            "async-frontend-session",
        );
    let event = AgentEvent::Failure {
        message: "provider request failed".into(),
        details: FailureDetails {
            stage: FailureStage::Stream,
            code: "provider_failure".into(),
            retryable: true,
            recovery: "retry".into(),
            cause: "fixture-cause".into(),
        },
    };
    {
        let event_json = serde_json::to_string(&event).unwrap();
        let workspace = session.config.workspace.to_string_lossy().to_string();
        session
            .storage
            .as_ref()
            .unwrap()
            .execute(move |store| {
                store.append_event(&rivo_storage::StoredEvent {
                    session_id: "async-frontend-session".into(),
                    turn_id: "turn-1".into(),
                    sequence: 1,
                    kind: "failure".into(),
                    body: event_json,
                })?;
                store.append_message(&rivo_storage::StoredMessage {
                    session_id: "async-frontend-session".into(),
                    turn_id: "turn-1".into(),
                    sequence: 1,
                    role: "user".into(),
                    body: "history fixture".into(),
                })?;
                store.save_session_permission_grant(&SessionPermissionGrant {
                    session_id: "async-frontend-session".into(),
                    workspace,
                    policy: PolicyProfile::Medium.to_string(),
                    grant_key: "workspace_file_mutation".into(),
                })
            })
            .unwrap();
    }

    assert_eq!(session.history_async().await.unwrap().len(), 1);
    assert_eq!(
        session.session_permissions_async().await.unwrap(),
        vec!["workspace_file_mutation"]
    );
    assert_eq!(session.clear_session_permissions_async().await.unwrap(), 1);
    assert!(session
        .session_permissions_async()
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        session
            .replay_events_async("async-frontend-session")
            .await
            .unwrap(),
        vec![event]
    );
    assert_eq!(
        session
            .replay_messages_async("async-frontend-session")
            .await
            .unwrap()[0]
            .body,
        "history fixture"
    );
    let audit_id = session
        .record_ui_audit_async(
            Some("turn-1"),
            "command",
            serde_json::json!({"api_key": "secret-value-that-must-not-be-persisted"}),
        )
        .await
        .unwrap();
    assert!(audit_id > 0);
    assert!(!session
        .diagnostics_async(Some("async-frontend-session"), 10)
        .await
        .unwrap()
        .is_empty());
    session.clear_diagnostics_async().await.unwrap();
    assert!(session
        .diagnostics_async(None, 10)
        .await
        .unwrap()
        .is_empty());
}

#[test]
fn poisoned_storage_lock_is_reported_as_a_structured_storage_error() {
    let store = Arc::new(Mutex::new(rivo_storage::Store::open_memory().unwrap()));
    let clone = Arc::clone(&store);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = clone.lock().unwrap();
        panic!("fixture poisons the storage mutex");
    }));

    assert!(matches!(
        storage_lock(&store),
        Err(rivo_storage::StorageError::Unavailable(message))
            if message.contains("历史存储锁")
    ));
}

#[test]
fn poisoned_active_llm_lock_is_reported_as_a_structured_session_error() {
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()));
    let active_llm = Arc::clone(&session.active_llm);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = active_llm.lock().unwrap();
        panic!("fixture poisons the active LLM mutex");
    }));

    assert!(matches!(
        session.validate_model_selection("fixture-model"),
        Err(SessionError::RuntimeUnavailable("LLM"))
    ));
}

#[tokio::test]
async fn poisoned_active_llm_lock_stops_the_channel_without_panicking() {
    let session = Arc::new(Session::with_client(
        base_config(),
        Arc::new(MockLlm::default()),
    ));
    let active_llm = Arc::clone(&session.active_llm);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = active_llm.lock().unwrap();
        panic!("fixture poisons the active LLM mutex");
    }));

    let (_sender, mut events) = session.legacy_channel();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::Error { message }) if message.contains("会话运行时锁已失效: LLM")
    ));
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::Stopped { reason }) if reason == "会话运行时状态失效"
    ));
    assert!(events.next().await.is_none());
}

#[test]
fn explicit_shutdown_closes_unique_storage() {
    let session = Arc::new(
        Session::with_client(base_config(), Arc::new(MockLlm::default()))
            .with_storage(rivo_storage::Store::open_memory().unwrap(), "shutdown"),
    );
    assert!(session.shutdown().is_ok());
}

#[tokio::test]
async fn explicit_shutdown_rejects_active_channel_reference() {
    let session = Arc::new(
        Session::with_client(base_config(), Arc::new(MockLlm::default())).with_storage(
            rivo_storage::Store::open_memory().unwrap(),
            "shutdown-active",
        ),
    );
    let (_sender, events) = session.clone().legacy_channel();
    let error = session.shutdown().unwrap_err();
    assert!(matches!(
        error,
        SessionError::Storage(rivo_storage::StorageError::Unavailable(message))
            if message.contains("活动引用")
    ));
    drop(events);
}

#[test]
fn storage_lock_contention_is_serialized_until_the_guard_is_released() {
    let store = Arc::new(Mutex::new(rivo_storage::Store::open_memory().unwrap()));
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_store = Arc::clone(&store);
    let worker_barrier = Arc::clone(&barrier);
    let worker_acquired = Arc::clone(&acquired);
    let worker = std::thread::spawn(move || {
        worker_barrier.wait();
        let _guard = worker_store.lock().unwrap();
        worker_acquired.store(true, Ordering::SeqCst);
    });

    let guard = store.lock().unwrap();
    barrier.wait();
    assert!(!acquired.load(Ordering::SeqCst));
    drop(guard);
    worker.join().unwrap();
    assert!(acquired.load(Ordering::SeqCst));
}

#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokio_scheduler_observes_sync_storage_lock_blocking_without_wall_clock_thresholds() {
    let store = Arc::new(Mutex::new(rivo_storage::Store::open_memory().unwrap()));
    let guard = store.lock().unwrap();
    let blocked_store = Arc::clone(&store);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let blocked = tokio::spawn(async move {
        started_tx.send(()).unwrap();
        let _guard = blocked_store.lock().unwrap();
    });

    started_rx.await.unwrap();
    let (marker_tx, marker_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        marker_tx.send(()).unwrap();
    });
    // The marker must run on the other Tokio worker while the first worker
    // is synchronously blocked on SQLite's mutex.
    marker_rx.await.unwrap();
    drop(guard);
    blocked.await.unwrap();
}

#[test]
fn redacted_config_and_atomic_write_keep_configuration_references_intact() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("nested").join("config.toml");
    let mut config = base_config();
    config.config_path = path.clone();
    config.auth.credential = Some("fixture-key".into());
    config.mcp_servers.push(McpServerConfig {
        name: "docs".into(),
        enabled: true,
        transport: rivo_tools::mcp::McpTransport::Stdio {
            program: "mcp-docs".into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        },
        allowed_capabilities: BTreeSet::from(["tools".into()]),
        toolsets: BTreeMap::new(),
        allow_sampling: false,
    });
    let values = redacted_config(&config);
    assert_eq!(values["provider_id"], "primary");
    assert_eq!(values["providers"], "primary");
    assert_eq!(values["mcp_servers"], "docs(enabled)");
    assert!(!values.values().any(|value| value.contains("secret-value")));

    let file = FileConfig::default();
    let revision = read_model_routing_draft(&path).unwrap().revision;
    commit_model_routing_draft(&path, &revision, &file).unwrap();
    assert_eq!(read_file_config(&path).unwrap().version, CONFIG_VERSION);
}

#[test]
fn no_storage_management_queries_are_safe_noops() {
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()));
    assert!(session.history().unwrap().is_empty());
    assert!(session.diagnostics(None, 10).unwrap().is_empty());
    assert!(session.replay_events("missing").unwrap().is_empty());
    assert!(session.replay_messages("missing").unwrap().is_empty());
    session.clear_diagnostics().unwrap();
    assert!(session.session_permissions().unwrap().is_empty());
    assert_eq!(session.clear_session_permissions().unwrap(), 0);
    assert_eq!(
        session
            .record_ui_audit(Some("turn"), "test", serde_json::json!({"ok": true}))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn channel_reports_invalid_management_intents_without_storage() {
    let session = Arc::new(Session::with_client(
        base_config(),
        Arc::new(MockLlm::default()),
    ));
    let (sender, mut events) = session.channel();
    macro_rules! expect_error {
        ($text:expr) => {{
            let event =
                tokio::time::timeout(std::time::Duration::from_secs(1), events.next())
                    .await
                    .expect("channel should emit an error")
                    .expect("channel should remain open");
            assert!(matches!(event.event, AgentEvent::Error { message } if message.contains($text)));
        }};
    }

    sender.send(Intent::CancelTurn).await.unwrap();
    let event = events.next().await.unwrap();
    assert!(matches!(event.event, AgentEvent::Stopped { reason } if reason == "没有活动 turn"));

    sender
        .send(Intent::Confirm {
            request_id: "stale".into(),
            allow: true,
            reason: None,
            scope: ApprovalScope::Once,
        })
        .await
        .unwrap();
    expect_error!("过期或不匹配");

    sender
        .send(Intent::SetTurnOptions {
            options: TurnOptions {
                mcp_servers: vec!["unknown".into()],
                ..TurnOptions::default()
            },
        })
        .await
        .unwrap();
    expect_error!("MCP server 未配置或未启用: unknown");

    sender
        .send(Intent::SelectModel {
            selection: ModelSelection {
                provider: ProviderSelection::Explicit {
                    provider_id: "missing".into(),
                },
                ..selection("mock")
            },
        })
        .await
        .unwrap();
    expect_error!("显式 Provider missing 不可用");

    sender
        .send(Intent::SelectModel {
            selection: selection("other"),
        })
        .await
        .unwrap();
    expect_error!("Model 不属于所选 Vendor");

    let candidate = MemoryCandidate {
        id: "candidate".into(),
        workspace: ".".into(),
        mode: "general".into(),
        body: "fixture".into(),
        source: "test".into(),
        body_sha256: rivo_storage::sha256_text("fixture"),
    };
    sender
        .send(Intent::ProposeMemory { candidate })
        .await
        .unwrap();
    expect_error!("未配置历史存储");
    sender
        .send(Intent::ConfirmMemory {
            candidate_id: "missing".into(),
            body_sha256: "hash".into(),
        })
        .await
        .unwrap();
    expect_error!("未配置历史存储");
    sender
        .send(Intent::RejectMemory {
            candidate_id: "missing".into(),
        })
        .await
        .unwrap();
    expect_error!("未配置历史存储");
    sender
        .send(Intent::DeleteMemory {
            memory_id: "missing".into(),
        })
        .await
        .unwrap();
    expect_error!("未配置历史存储");
    sender
        .send(Intent::RespondInteraction {
            request_id: "missing".into(),
            value: "answer".into(),
        })
        .await
        .unwrap();
    expect_error!("未找到待处理的 Interaction missing");
}

#[tokio::test]
async fn rejected_confirmation_terminal_event_is_persisted() {
    let worker = Arc::new(
        rivo_storage::StorageWorker::start(rivo_storage::Store::open_memory().unwrap(), 8)
            .unwrap(),
    );
    let event = AgentEvent::Stopped {
        reason: "用户拒绝确认".into(),
    };
    persist_standalone_event(&Some(worker.clone()), "session", "turn", &event)
        .await
        .unwrap();
    let events = worker.replay("session").unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].turn_id, "turn");
    assert_eq!(events[0].kind, "stopped");
}

#[test]
fn elicitation_content_passes_through_json_object() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": { "name": { "type": "string" } }
    });
    let content = elicitation_content("{\"name\":\"Ada\",\"age\":36}", &schema);
    assert_eq!(content, serde_json::json!({ "name": "Ada", "age": 36 }));
}

#[test]
fn elicitation_content_coerces_single_field_by_type() {
    let integer_schema = serde_json::json!({
        "type": "object",
        "properties": { "count": { "type": "integer" } }
    });
    assert_eq!(
        elicitation_content("42", &integer_schema),
        serde_json::json!({ "count": 42 })
    );
    let bool_schema = serde_json::json!({
        "type": "object",
        "properties": { "confirmed": { "type": "boolean" } }
    });
    assert_eq!(
        elicitation_content("yes", &bool_schema),
        serde_json::json!({ "confirmed": true })
    );
    let string_schema = serde_json::json!({
        "type": "object",
        "properties": { "note": { "type": "string" } }
    });
    assert_eq!(
        elicitation_content("hello world", &string_schema),
        serde_json::json!({ "note": "hello world" })
    );
}

#[test]
fn elicitation_content_falls_back_to_value_wrapper() {
    // 多字段 schema 且用户未输入 JSON 对象 → 回退到 {"value": <原文>}。
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "first": { "type": "string" },
            "second": { "type": "string" }
        }
    });
    assert_eq!(
        elicitation_content("freeform", &schema),
        serde_json::json!({ "value": "freeform" })
    );
}

#[test]
fn interaction_outcome_maps_decline_cancel_and_accept() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": { "note": { "type": "string" } }
    });
    assert!(matches!(
        interaction_outcome(ELICIT_DECLINE_ID.to_owned(), &schema),
        rivo_agent::ElicitationOutcome::Decline
    ));
    assert!(matches!(
        interaction_outcome("   ".to_owned(), &schema),
        rivo_agent::ElicitationOutcome::Cancel
    ));
    match interaction_outcome("hi".to_owned(), &schema) {
        rivo_agent::ElicitationOutcome::Accept(content) => {
            assert_eq!(content, serde_json::json!({ "note": "hi" }));
        }
        other => panic!("expected accept, got {other:?}"),
    }
}

#[test]
fn elicitation_to_interaction_lists_required_fields() {
    let (responder, _receiver) = oneshot::channel();
    let pending = rivo_agent::PendingElicitation {
        server: "docs".into(),
        request_id: "elicit-docs-1".into(),
        message: "需要补充查询参数".into(),
        requested_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "keyword": { "type": "string", "description": "搜索关键词" },
                "limit": { "type": "integer" }
            },
            "required": ["keyword"]
        }),
        responder,
    };
    let request = elicitation_to_interaction(&pending);
    assert_eq!(request.request_id, "elicit-docs-1");
    assert!(request.allow_freeform);
    assert_eq!(request.options.len(), 1);
    assert_eq!(request.options[0].id, ELICIT_DECLINE_ID);
    assert!(request.body.contains("需要补充查询参数"));
    assert!(request.body.contains("keyword"));
    assert!(request.body.contains("必填"));
    assert!(request.body.contains("limit"));
    assert!(request.body.contains("可选"));
}

#[tokio::test]
async fn goal_lifecycle_persists_and_increments_revision() {
    let store = rivo_storage::Store::open_memory().unwrap();
    let session = Session::with_client(base_config(), Arc::new(MockLlm::default()))
        .with_storage(store, "goal-session");
    let mut events = session
        .legacy_handle(Intent::SetGoal {
            objective: "完成基准测试".into(),
            budget: 3,
        })
        .unwrap();
    assert!(
        matches!(events.next().await, Some(AgentEvent::GoalUpdated { goal }) if goal.revision == 1 && goal.status == GoalStatus::Active)
    );
    let mut events = session.legacy_handle(Intent::PauseGoal).unwrap();
    assert!(
        matches!(events.next().await, Some(AgentEvent::GoalUpdated { goal }) if goal.revision == 2 && goal.status == GoalStatus::Paused)
    );
    let goal = session.goal().unwrap().unwrap();
    assert_eq!(goal.objective, "完成基准测试");
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.revision, 2);
}

#[test]
fn routing_keeps_explicit_model_and_uses_provider_priority_with_stable_ties() {
    let mut file = FileConfig::default();
    for (name, address) in [
        ("provider-a", "https://first.example/v1"),
        ("provider-b", "https://second.example/v1"),
    ] {
        file.providers.insert(
            name.into(),
            ProviderConfig {
                base_url: address.into(),
                auth: AuthConfig::default(),
                enabled: true,
                priority: 10,
                discovery: ModelDiscoveryCache::default(),
            },
        );
        let fingerprint = provider_config_fingerprint(&file, name);
        file.providers.get_mut(name).unwrap().discovery = ModelDiscoveryCache {
            config_fingerprint: fingerprint,
            supported: Some(true),
            models: vec!["gpt-5".into()],
            last_checked_at: Some(1),
            last_error: None,
        };
    }
    let route = resolve_available_route(&file, Some("openai"), Some("gpt-5"), None).unwrap();
    assert_eq!(route.provider_id, "provider-a");
    assert_eq!(route.model, "gpt-5");
    file.providers.get_mut("provider-b").unwrap().priority = 11;
    assert_eq!(
        resolve_available_route(&file, Some("openai"), Some("gpt-5"), None)
            .unwrap()
            .provider_id,
        "provider-b"
    );
    assert_eq!(route.provider_id, "provider-a");
}

#[test]
fn routing_uses_model_priority_only_when_model_is_omitted() {
    let mut file = FileConfig::default();
    file.providers.insert(
        "gateway".into(),
        ProviderConfig {
            base_url: "https://gateway.example/v1".into(),
            auth: AuthConfig::default(),
            enabled: true,
            priority: 9,
            discovery: ModelDiscoveryCache::default(),
        },
    );
    file.models.insert(
        "local-fast".into(),
        ModelCatalogEntry {
            vendor: "openai".into(),
            display_name: "Local Fast".into(),
            supported_protocols: Vec::from([ProviderKind::OpenAiResponses]),
            supported_reasoning_efforts: BTreeSet::new(),
            enabled: true,
            priority: 2,
        },
    );
    file.models.insert(
        "local-best".into(),
        ModelCatalogEntry {
            vendor: "openai".into(),
            display_name: "Local Best".into(),
            supported_protocols: Vec::from([ProviderKind::OpenAiResponses]),
            supported_reasoning_efforts: BTreeSet::new(),
            enabled: true,
            priority: 3,
        },
    );
    let fingerprint = provider_config_fingerprint(&file, "gateway");
    file.providers.get_mut("gateway").unwrap().discovery = ModelDiscoveryCache {
        config_fingerprint: fingerprint,
        supported: Some(true),
        models: vec!["local-fast".into(), "local-best".into()],
        last_checked_at: Some(1),
        last_error: None,
    };
    let route = resolve_available_route(&file, Some("openai"), None, None).unwrap();
    assert_eq!(route.model, "local-best");
    assert_eq!(route.priority, 9);
    assert!(resolve_available_route(&file, Some("openai"), Some("missing"), None).is_err());
    file.providers.get_mut("gateway").unwrap().discovery.models = vec!["local-fast".into()];
    assert!(resolve_available_route(&file, Some("openai"), None, None).is_err());
}

#[test]
fn available_route_requires_exact_fresh_provider_discovery_and_stable_priority() {
    let mut file = FileConfig::default();
    file.models.insert(
        "canonical-model".into(),
        ModelCatalogEntry {
            vendor: "openai".into(),
            display_name: "Canonical".into(),
            supported_protocols: Vec::from([ProviderKind::OpenAiResponses]),
            supported_reasoning_efforts: BTreeSet::new(),
            enabled: true,
            priority: 0,
        },
    );
    for (id, priority) in [("z-provider", 10), ("a-provider", 10)] {
        file.providers.insert(
            id.into(),
            ProviderConfig {
                base_url: "https://gateway.example/v1".into(),
                auth: AuthConfig::default(),
                enabled: true,
                priority,
                discovery: ModelDiscoveryCache::default(),
            },
        );
        let fingerprint = provider_config_fingerprint(&file, id);
        file.providers.get_mut(id).unwrap().discovery = ModelDiscoveryCache {
            config_fingerprint: fingerprint,
            supported: Some(true),
            models: vec!["canonical-model".into(), "canonical-model".into()],
            last_checked_at: Some(1),
            last_error: None,
        };
    }
    let route =
        resolve_available_route(&file, Some("openai"), Some("canonical-model"), None).unwrap();
    assert_eq!(route.provider_id, "a-provider");
    assert_eq!(route.model, "canonical-model");
    assert!(resolve_available_route(
        &file,
        Some("openai"),
        Some("canonical-model-alias"),
        None
    )
    .is_err());
    file.providers.get_mut("a-provider").unwrap().base_url =
        "https://changed.example/v1".into();
    assert_eq!(
        resolve_available_route(&file, Some("openai"), Some("canonical-model"), None)
            .unwrap()
            .provider_id,
        "z-provider"
    );
    assert!(resolve_available_route(
        &file,
        Some("openai"),
        Some("canonical-model"),
        Some("a-provider")
    )
    .is_err());
    file.providers
        .get_mut("z-provider")
        .unwrap()
        .discovery
        .last_error = Some("最近刷新失败".into());
    assert!(
        resolve_available_route(&file, Some("openai"), Some("canonical-model"), None).is_err()
    );
}

#[test]
fn structured_plan_parser_requires_rivo_marker_and_supports_fenced_json() {
    let prose_json = r#"{"objective":"普通 JSON，不应创建计划"}"#;
    assert!(extract_plan_draft(prose_json, "turn-1").is_none());

    let fenced = r#"调查完成：
```json
{"rivo_plan":{"objective":"实现只读计划","steps":[{"title":"检查代码","description":"记录证据","acceptance_criteria":["测试通过"]}]}}
```"#;
    let plan = extract_plan_draft(fenced, "turn-1").expect("marked plan");
    assert_eq!(plan.plan_id, "plan-turn-1");
    assert_eq!(plan.status, TaskPlanStatus::Draft);
    assert_eq!(plan.steps[0].step_id, "step-1");
    assert_eq!(plan.steps[0].status, TaskPlanStatus::AwaitingApproval);
}

#[test]
fn structured_plan_parser_rejects_unsafe_or_oversized_drafts() {
    let invalid_id = r#"{"rivo_plan":{"plan_id":"../escape","objective":"目标"}}"#;
    assert!(extract_plan_draft(invalid_id, "turn-2").is_none());

    let oversized = "x".repeat(16 * 1024 + 1);
    let value = serde_json::json!({
        "rivo_plan": {"objective": oversized, "steps": []}
    });
    assert!(extract_plan_draft(&value.to_string(), "turn-3").is_none());

    let steps = (0..=100)
        .map(|index| serde_json::json!({"title": format!("step-{index}")}))
        .collect::<Vec<_>>();
    let value = serde_json::json!({
        "rivo_plan": {"objective": "目标", "steps": steps}
    });
    assert!(extract_plan_draft(&value.to_string(), "turn-4").is_none());
}

#[tokio::test]
async fn task_plan_requires_approval_and_exact_revision() {
    let store = rivo_storage::Store::open_memory().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    let session = Session::with_client(config, Arc::new(MockLlm::default()))
        .with_storage(store, "plan-session");
    let plan = TaskPlan {
        plan_id: "plan-1".into(),
        session_id: "plan-session".into(),
        objective: "实现计划工作流".into(),
        revision: 0,
        status: TaskPlanStatus::Draft,
        steps: vec![],
        dependencies: vec![],
        acceptance_criteria: vec!["测试通过".into()],
        risks: vec![],
        evidence_refs: vec![],
        created_at: String::new(),
        updated_at: String::new(),
    };
    let mut events = session.legacy_handle(Intent::CreatePlan { plan }).unwrap();
    assert!(
        matches!(events.next().await, Some(AgentEvent::PlanCreated { plan }) if plan.revision == 1 && plan.status == TaskPlanStatus::AwaitingApproval)
    );
    let mut events = session
        .legacy_handle(Intent::StartPlanExecution {
            plan_id: "plan-1".into(),
            revision: 1,
            policy_profile: None,
        })
        .unwrap();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::Error { .. })
    ));
    let document_sha256 =
        plan_document_sha256(&session.load_task_plan("plan-1", Some(1)).unwrap().unwrap())
            .unwrap();
    let mut events = session
        .legacy_handle(Intent::ApprovePlan {
            plan_id: "plan-1".into(),
            revision: 1,
            document_sha256: Some(document_sha256),
        })
        .unwrap();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::PlanApproved { revision: 1, .. })
    ));
    let mut events = session
        .legacy_handle(Intent::StartPlanExecution {
            plan_id: "plan-1".into(),
            revision: 1,
            policy_profile: None,
        })
        .unwrap();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::PlanExecutionStarted { revision: 1, .. })
    ));
}

#[tokio::test]
async fn approved_plan_starts_a_separate_coding_turn() {
    let store = rivo_storage::Store::open_memory().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    let response = ProviderResponse {
        message: Message::text(Role::Assistant, "coding complete"),
        structured_output: None,
        stop_reason: StopReason::Final,
        usage: Usage::default(),
        provider_raw: None,
        request_id: None,
        model: "mock".into(),
    };
    let session = Arc::new(
        Session::with_client(config, Arc::new(MockLlm::from_responses([Ok(response)])))
            .with_storage(store, "handoff-session"),
    );
    let plan = TaskPlan {
        plan_id: "handoff-plan".into(),
        session_id: "handoff-session".into(),
        objective: "实现 coding 交接".into(),
        revision: 0,
        status: TaskPlanStatus::Draft,
        steps: vec![TaskPlanStep {
            step_id: "step-1".into(),
            title: "实现变更".into(),
            description: "修改代码并验证".into(),
            depends_on: vec![],
            acceptance_criteria: vec!["测试通过".into()],
            status: TaskPlanStatus::AwaitingApproval,
            evidence_refs: vec![],
            failure_reason: None,
        }],
        dependencies: vec![],
        acceptance_criteria: vec!["测试通过".into()],
        risks: vec![],
        evidence_refs: vec![],
        created_at: String::new(),
        updated_at: String::new(),
    };
    let mut events = session.legacy_handle(Intent::CreatePlan { plan }).unwrap();
    let _ = events.next().await;
    let hash = match events.next().await.unwrap() {
        AgentEvent::PlanApprovalRequired {
            document_sha256, ..
        } => document_sha256,
        other => panic!("unexpected event: {other:?}"),
    };
    let _ = session
        .legacy_handle(Intent::ApprovePlan {
            plan_id: "handoff-plan".into(),
            revision: 1,
            document_sha256: Some(hash),
        })
        .unwrap()
        .next()
        .await;

    let (sender, mut event_stream) = session.legacy_channel();
    sender
        .send(Intent::StartPlanExecution {
            plan_id: "handoff-plan".into(),
            revision: 1,
            policy_profile: None,
        })
        .await
        .unwrap();
    let mut observed = Vec::new();
    while let Some(event) =
        tokio::time::timeout(std::time::Duration::from_secs(2), event_stream.next())
            .await
            .expect("handoff timed out")
    {
        let terminal = matches!(event, AgentEvent::FinalAnswer { .. });
        observed.push(event);
        if terminal {
            break;
        }
    }
    assert!(matches!(
        observed.first(),
        Some(AgentEvent::PlanExecutionStarted { revision: 1, .. })
    ));
    assert!(observed.iter().any(|event| matches!(
        event,
        AgentEvent::Started {
            capability_profile: CapabilityProfile::Coding,
            policy_profile: PolicyProfile::Medium,
            ..
        }
    )));
    assert!(observed.iter().any(|event| matches!(
        event,
        AgentEvent::FinalAnswer { text, .. } if text == "coding complete"
    )));
}

#[tokio::test]
async fn approved_plan_writes_redacted_structured_artifact_and_binds_hash() {
    let store = rivo_storage::Store::open_memory().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    config.api_key_env = Some("RIVO_PLAN_TEST_KEY".into());
    std::env::set_var("RIVO_PLAN_TEST_KEY", "plan-secret-value");
    let session = Session::with_client(config, Arc::new(MockLlm::default()))
        .with_storage(store, "plan-artifact-session");
    let plan = TaskPlan {
        plan_id: "artifact-plan".into(),
        session_id: "plan-artifact-session".into(),
        objective: "调查并实现 plan-secret-value 的替换".into(),
        revision: 0,
        status: TaskPlanStatus::Draft,
        steps: vec![TaskPlanStep {
            step_id: "inspect".into(),
            title: "调查代码".into(),
            description: "读取相关模块并记录证据".into(),
            depends_on: vec![],
            acceptance_criteria: vec!["EvidenceRef 已记录".into()],
            status: TaskPlanStatus::AwaitingApproval,
            evidence_refs: vec!["file:runtime/crates/session/src/lib.rs".into()],
            failure_reason: None,
        }],
        dependencies: vec!["只读工作区".into()],
        acceptance_criteria: vec!["测试通过".into()],
        risks: vec!["需要用户确认".into()],
        evidence_refs: vec!["local:session".into()],
        created_at: String::new(),
        updated_at: String::new(),
    };
    let mut events = session.legacy_handle(Intent::CreatePlan { plan }).unwrap();
    let _ = events.next().await;
    let approval = events.next().await.unwrap();
    let document_sha256 = match approval {
        AgentEvent::PlanApprovalRequired {
            document_sha256, ..
        } => document_sha256,
        other => panic!("unexpected event: {other:?}"),
    };
    assert!(!workspace.path().join(".rivo").exists());

    assert!(session
        .legacy_handle(Intent::ApprovePlan {
            plan_id: "artifact-plan".into(),
            revision: 1,
            document_sha256: None,
        })
        .is_err());
    assert!(!workspace.path().join(".rivo").exists());

    assert!(session
        .legacy_handle(Intent::ApprovePlan {
            plan_id: "artifact-plan".into(),
            revision: 1,
            document_sha256: Some("0".repeat(64)),
        })
        .is_err());
    assert!(!workspace.path().join(".rivo").exists());

    let mut events = session
        .legacy_handle(Intent::ApprovePlan {
            plan_id: "artifact-plan".into(),
            revision: 1,
            document_sha256: Some(document_sha256.clone()),
        })
        .unwrap();
    let approved = events.next().await.unwrap();
    let artifact_path = match approved {
        AgentEvent::PlanApproved {
            document_sha256: actual,
            artifact_path,
            ..
        } => {
            assert_eq!(actual, document_sha256);
            artifact_path
        }
        other => panic!("unexpected event: {other:?}"),
    };
    let artifact = std::fs::read_to_string(&artifact_path).unwrap();
    assert!(artifact.contains("schema: rivo-plan-v1"));
    assert!(artifact.contains("## Steps"));
    assert!(artifact.contains("## Evidence"));
    assert!(!artifact.contains("plan-secret-value"));
    assert_eq!(
        hex::encode(Sha256::digest(artifact.as_bytes())),
        document_sha256
    );
    assert!(workspace
        .path()
        .join(".rivo/plans/artifact-plan.md")
        .is_file());
    std::env::remove_var("RIVO_PLAN_TEST_KEY");
}

#[tokio::test]
async fn invalid_plan_id_is_rejected_before_artifact_write() {
    let store = rivo_storage::Store::open_memory().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    let session = Session::with_client(config, Arc::new(MockLlm::default()))
        .with_storage(store, "invalid-plan-session");
    let plan = TaskPlan {
        plan_id: "../escape".into(),
        session_id: "invalid-plan-session".into(),
        objective: "非法计划标识".into(),
        revision: 0,
        status: TaskPlanStatus::Draft,
        steps: vec![],
        dependencies: vec![],
        acceptance_criteria: vec![],
        risks: vec![],
        evidence_refs: vec![],
        created_at: String::new(),
        updated_at: String::new(),
    };
    let mut events = session.legacy_handle(Intent::CreatePlan { plan }).unwrap();
    assert!(matches!(
        events.next().await,
        Some(AgentEvent::Error { .. })
    ));
    assert!(!workspace.path().join(".rivo").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn plan_artifact_rejects_symlink_targets() {
    use std::os::unix::fs::symlink;

    let store = rivo_storage::Store::open_memory().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let mut config = base_config();
    config.workspace = workspace.path().to_path_buf();
    let session = Session::with_client(config, Arc::new(MockLlm::default()))
        .with_storage(store, "symlink-plan-session");
    let plan = TaskPlan {
        plan_id: "symlink-plan".into(),
        session_id: "symlink-plan-session".into(),
        objective: "拒绝符号链接目标".into(),
        revision: 0,
        status: TaskPlanStatus::Draft,
        steps: vec![],
        dependencies: vec![],
        acceptance_criteria: vec![],
        risks: vec![],
        evidence_refs: vec![],
        created_at: String::new(),
        updated_at: String::new(),
    };
    let mut events = session.legacy_handle(Intent::CreatePlan { plan }).unwrap();
    let _ = events.next().await;
    let hash = match events.next().await.unwrap() {
        AgentEvent::PlanApprovalRequired {
            document_sha256, ..
        } => document_sha256,
        other => panic!("unexpected event: {other:?}"),
    };
    let plans = workspace.path().join(".rivo/plans");
    std::fs::create_dir_all(&plans).unwrap();
    let outside_file = outside.path().join("outside.md");
    std::fs::write(&outside_file, "outside").unwrap();
    symlink(&outside_file, plans.join("symlink-plan.md")).unwrap();
    assert!(session
        .legacy_handle(Intent::ApprovePlan {
            plan_id: "symlink-plan".into(),
            revision: 1,
            document_sha256: Some(hash),
        })
        .is_err());
    assert_eq!(std::fs::read_to_string(outside_file).unwrap(), "outside");
}

#[test]
fn unsupported_serialized_intents_are_rejected() {
    assert!(matches!(
        serde_json::from_str::<Intent>(r#"{"type":"cancel_turn"}"#),
        Ok(Intent::CancelTurn)
    ));
    for serialized in [
        r#"{"type":"cancel"}"#,
        r#"{"type":"set_options","options":{}}"#,
    ] {
        assert!(
            serde_json::from_str::<Intent>(serialized).is_err(),
            "old serialized intent must be rejected: {serialized}"
        );
    }
}

#[test]
fn locale_is_canonicalized_and_rejects_invalid_schema_values() {
    let mut file = FileConfig::default();
    file.defaults.locale = "ZH-cn".into();
    let resolved =
        ResolvedConfig::resolve(file.clone(), &BTreeMap::new(), ConfigOverrides::default())
            .unwrap();
    assert_eq!(resolved.locale, "zh-CN");
    file.defaults.locale = "not_a_locale".into();
    assert!(
        ResolvedConfig::resolve(file, &BTreeMap::new(), ConfigOverrides::default()).is_err()
    );
}

#[test]
fn turn_options_locale_is_serialized_for_session_journal_replay() {
    let options = TurnOptions {
        locale: "zh-CN".into(),
        ..TurnOptions::default()
    };
    let value = serde_json::to_value(&options).unwrap();
    assert_eq!(value["locale"], "zh-CN");
    let replayed: TurnOptions = serde_json::from_value(value).unwrap();
    assert_eq!(replayed.locale, "zh-CN");
}

#[tokio::test]
async fn durable_locale_is_replayed_without_rewriting_other_turn_options() {
    let session = Arc::new(
        Session::with_client(base_config(), Arc::new(MockLlm::default())).with_storage(
            rivo_storage::Store::open_memory().unwrap(),
            "locale-session",
        ),
    );
    let (sender, mut events) = session.clone().channel();
    sender
        .send(Intent::SetSessionLocale {
            locale: "ZH-cn".into(),
        })
        .await
        .unwrap();
    let event = events.next().await.unwrap();
    assert!(
        matches!(event.event, AgentEvent::SessionLocaleApplied { ref locale } if locale == "zh-CN")
    );
    let defaults = TurnOptions {
        network: true,
        ..TurnOptions::default()
    };
    let (selection, restored) = restore_session_settings(&session, defaults).await.unwrap();
    assert!(selection.is_none());
    assert_eq!(restored.locale, "zh-CN");
    assert!(restored.network);
}
