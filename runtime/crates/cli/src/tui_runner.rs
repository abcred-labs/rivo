use super::*;

pub(super) async fn run_tui(workspace: Option<PathBuf>) -> anyhow::Result<()> {
    let capabilities = terminal_runtime::detect_terminal_capabilities();
    require_interactive_terminal(
        capabilities.interactive_input,
        capabilities.interactive_output,
        &ui::explicit_text(
            "cli-tui-terminal-required",
            "rivo tui 需要交互式终端；请在本地终端直接运行，自动化请使用 `rivo run --format jsonl`",
        ),
    )?;
    let startup_args = serde_json::json!({"workspace_override": workspace.clone()});
    let (config, selection) = run_tui_startup_configuration(workspace).await?;
    init_telemetry(&config, "tui", &startup_args)?;
    run_tui_workspace(config, selection).await
}

pub(super) fn require_interactive_terminal(
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
    message: &str,
) -> anyhow::Result<()> {
    if !stdin_is_terminal || !stdout_is_terminal {
        anyhow::bail!(message.to_owned());
    }
    Ok(())
}

pub(super) fn load_tui_startup_file(path: &std::path::Path) -> anyhow::Result<FileConfig> {
    upgrade_file_config(path)?;
    Ok(read_model_routing_draft(path)?.config)
}

pub(super) async fn run_tui_startup_configuration(
    workspace: Option<PathBuf>,
) -> anyhow::Result<(ResolvedConfig, rivo_tui::StartupSelection)> {
    use crossterm::event::{Event, KeyEventKind};
    use ratatui::{backend::CrosstermBackend, Terminal};

    let path = std::env::var_os("RIVO_CONFIG")
        .map(PathBuf::from)
        .or_else(config_file_path)
        .unwrap_or_else(|| PathBuf::from("config.toml"));
    let mut file = load_tui_startup_file(&path)?;
    if file.providers.is_empty() {
        let first_launch_workspace = workspace
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .context(ui::explicit_text(
                "cli-tui-current-directory-missing",
                "无法确定当前工作目录",
            ))?;
        run_tui_first_launch_setup(&path, &mut file, first_launch_workspace).await?;
    }
    let mut state = tui_startup_state(&file)?;
    install_tui_panic_hook();
    let mut runtime = terminal_runtime::CrosstermRuntime::new();
    runtime.enter()?;
    let stdout = std::io::stdout();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    loop {
        terminal.draw(|frame| rivo_tui::render(frame, &state))?;
        let Some(Event::Key(key)) = runtime.read_event(std::time::Duration::from_millis(100))?
        else {
            continue;
        };
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            continue;
        }
        match handle_startup_key(&mut state, key) {
            StartupKeyAction::Continue => {}
            StartupKeyAction::Exit => anyhow::bail!(
                "{}",
                ui::text("cli-tui-startup-cancelled", "TUI startup cancelled")
            ),
            StartupKeyAction::Submit => {
                let startup = state.startup.as_mut().expect("startup state is present");
                match startup.submit() {
                    Ok(selection) => {
                        match commit_startup_defaults(&mut file, &selection, workspace.clone()) {
                            Ok(config) => return Ok((config, selection)),
                            Err(error) => {
                                startup.notice = ui::text_with(
                                    "cli-tui-startup-save-failed",
                                    &format!("无法保存启动配置: {error}"),
                                    &[("error", error.to_string())],
                                )
                            }
                        }
                    }
                    Err(error) => startup.notice = error,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupKeyAction {
    Continue,
    Submit,
    Exit,
}

pub(super) fn handle_startup_key(
    state: &mut rivo_tui::AppState,
    key: crossterm::event::KeyEvent,
) -> StartupKeyAction {
    use crossterm::event::KeyCode;
    if is_global_interrupt(&key) {
        return StartupKeyAction::Exit;
    }
    let startup = state.startup.as_mut().expect("startup state is present");
    match key.code {
        KeyCode::Up => startup.move_selection(-1),
        KeyCode::Down => startup.move_selection(1),
        KeyCode::Left => {
            startup.change_current(false);
        }
        KeyCode::Right | KeyCode::Char(' ') => {
            if startup.change_current(true) {
                return StartupKeyAction::Submit;
            }
        }
        KeyCode::Enter => {
            if startup.selected_row + 1 == startup.row_count() {
                return StartupKeyAction::Submit;
            }
            startup.change_current(true);
        }
        KeyCode::Esc | KeyCode::Char('q') => return StartupKeyAction::Exit,
        _ => {}
    }
    StartupKeyAction::Continue
}

pub(super) fn tui_startup_state(file: &FileConfig) -> anyhow::Result<rivo_tui::AppState> {
    let enabled_mcp_servers = file
        .mcp
        .servers
        .iter()
        .filter(|server| server.enabled)
        .map(|server| server.name.clone())
        .collect::<Vec<_>>();
    let startup = rivo_tui::StartupConfigState::new(
        file.clone(),
        enabled_mcp_servers,
        None,
        TurnOptions {
            capability_profile: file.defaults.capability.unwrap_or_default(),
            policy_profile: file.defaults.policy.unwrap_or_default(),
            locale: file.defaults.locale.clone(),
            reasoning_effort: Default::default(),
            network: file.defaults.network,
            browser: file.defaults.browser,
            computer: false,
            shell: false,
            mcp_servers: file.defaults.mcp_servers.clone(),
            mcp_toolsets: file.defaults.mcp_toolsets.clone(),
            memory_recall: file.defaults.memory_recall,
            trace: file.defaults.trace,
            subagents_enabled: file.defaults.subagents_enabled,
            max_subagents: file.defaults.max_subagents,
            a2a_peers: Default::default(),
        },
    )
    .map_err(anyhow::Error::msg)?;
    let mut state = rivo_tui::AppState {
        startup: Some(startup),
        ..rivo_tui::AppState::default()
    };
    state.normalize_history_selection();
    Ok(state)
}

#[derive(Debug, Clone)]
pub(super) enum FirstLaunchCredential {
    Credential(String),
}

#[derive(Debug, Clone)]
pub(super) struct FirstLaunchSetup {
    pub(super) provider_id: String,
    pub(super) base_url: String,
    pub(super) workspace: PathBuf,
    pub(super) credential: FirstLaunchCredential,
}

pub(super) async fn run_tui_first_launch_setup(
    path: &std::path::Path,
    file: &mut FileConfig,
    workspace: PathBuf,
) -> anyhow::Result<()> {
    let capabilities = terminal_runtime::detect_terminal_capabilities();
    require_interactive_terminal(
        capabilities.interactive_input,
        capabilities.interactive_output,
        &ui::text(
            "cli-tui-first-launch-terminal-required",
            "No Provider is configured; run `rivo tui` in an interactive terminal or use `rivo config provider set ...`",
        ),
    )?;
    if !workspace.is_dir() {
        anyhow::bail!(
            "{}",
            ui::text_with(
                "cli-tui-first-launch-workspace-invalid",
                &format!("工作区不存在或不是目录: {}", workspace.display()),
                &[("path", workspace.display().to_string())],
            )
        );
    }
    let setup = first_launch_form(&workspace).await?;
    commit_first_launch_setup(path, file, &setup).await?;
    eprintln!(
        "{}",
        ui::text(
            "cli-tui-first-launch-provider-saved",
            "Provider saved and explicit discovery completed; choose a Vendor and Model next.",
        )
    );
    Ok(())
}

pub(super) async fn first_launch_form(
    workspace: &std::path::Path,
) -> anyhow::Result<FirstLaunchSetup> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::{backend::CrosstermBackend, Terminal};
    let mut runtime = terminal_runtime::CrosstermRuntime::new();
    runtime.enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    let mut values: [String; 4] = [
        "default".into(),
        "https://api.openai.com/v1".into(),
        "openai-api-key".into(),
        "no".into(),
    ];
    let labels = [
        ui::text("cli-tui-first-launch-provider-id", "Provider ID"),
        ui::text("cli-tui-first-launch-base-url", "Base URL"),
        ui::text(
            "cli-tui-first-launch-credential",
            "Existing Credential name",
        ),
        ui::text(
            "cli-tui-first-launch-discover",
            "Save and discover models now (yes/no)",
        ),
    ];
    let mut selected = 0usize;
    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            frame.render_widget(ratatui::widgets::Clear, area);
            let lines = std::iter::once(ui::text(
                "cli-tui-first-launch-title",
                "Rivo · First-launch setup",
            ))
            .chain(std::iter::once(ui::text_with(
                "cli-tui-first-launch-workspace",
                &format!("Workspace: {}", workspace.display()),
                &[("path", workspace.display().to_string())],
            )))
            .chain(labels.iter().enumerate().map(|(i, label)| {
                let value = values[i].clone();
                format!(
                    "{} {}: {}",
                    if i == selected { ">" } else { " " },
                    label,
                    value
                )
            }))
            .chain(std::iter::once("".into()))
            .chain(std::iter::once(ui::text(
                "cli-tui-first-launch-help",
                "Enter next/confirm final field · Tab/↑↓ switch · Esc cancel",
            )))
            .collect::<Vec<_>>();
            frame.render_widget(ratatui::widgets::Paragraph::new(lines.join("\n")), area);
        })?;
        let Some(Event::Key(key)) = runtime.read_event(std::time::Duration::from_millis(100))?
        else {
            continue;
        };
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            continue;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            anyhow::bail!(
                "{}",
                ui::text(
                    "cli-tui-first-launch-cancelled",
                    "First-launch setup cancelled; configuration was not saved",
                )
            );
        }
        match key.code {
            KeyCode::Esc => anyhow::bail!(
                "{}",
                ui::text(
                    "cli-tui-first-launch-cancelled",
                    "First-launch setup cancelled; configuration was not saved",
                )
            ),
            KeyCode::Up => selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => selected = (selected + 1) % labels.len(),
            KeyCode::BackTab => selected = selected.checked_sub(1).unwrap_or(labels.len() - 1),
            KeyCode::Backspace => {
                values[selected].pop();
            }
            KeyCode::Enter if selected == labels.len() - 1 => {
                if values[3] != "yes" {
                    anyhow::bail!(
                        "{}",
                        ui::text(
                            "cli-tui-first-launch-not-confirmed",
                            "Save and discovery were not confirmed; configuration was not saved",
                        )
                    );
                }
                return Ok(FirstLaunchSetup {
                    provider_id: values[0].clone(),
                    base_url: values[1].clone(),
                    workspace: workspace.to_path_buf(),
                    credential: FirstLaunchCredential::Credential(values[2].clone()),
                });
            }
            KeyCode::Enter => selected += 1,
            KeyCode::Char(ch) => values[selected].push(ch),
            _ => {}
        }
    }
}

pub(super) async fn commit_first_launch_setup(
    path: &std::path::Path,
    file: &mut FileConfig,
    setup: &FirstLaunchSetup,
) -> anyhow::Result<()> {
    let draft = read_model_routing_draft(path)?;
    let candidate = build_first_launch_config(&draft.config, setup)?;
    let saved = commit_model_routing_draft(path, &draft.revision, &candidate)?;
    *file = saved.config;
    let refreshed = refresh_provider_models(path, &saved.revision, &setup.provider_id).await?;
    *file = refreshed.config;
    if file.providers[&setup.provider_id].discovery.supported != Some(true) {
        anyhow::bail!(
            "{}",
            ui::text(
                "cli-tui-first-launch-discovery-failed",
                "Provider saved, but model discovery failed; check the credential reference and run refresh explicitly",
            )
        );
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn normalize_first_launch_input(value: &str, default: &str) -> anyhow::Result<String> {
    let value = value.trim();
    if value == "\u{1b}" {
        anyhow::bail!(
            "{}",
            ui::text(
                "cli-tui-first-launch-cancelled",
                "First-launch setup cancelled; configuration was not saved",
            )
        );
    }
    Ok(if value.is_empty() {
        default.to_owned()
    } else {
        value.to_owned()
    })
}

pub(super) fn build_first_launch_config(
    file: &FileConfig,
    setup: &FirstLaunchSetup,
) -> anyhow::Result<FileConfig> {
    let mut candidate = file.clone();
    if candidate.providers.contains_key(&setup.provider_id) {
        anyhow::bail!(
            "{}",
            ui::text(
                "cli-tui-first-launch-provider-exists",
                "Provider already exists; update it through a controlled configuration change",
            )
        );
    }
    let auth = match &setup.credential {
        FirstLaunchCredential::Credential(name) => AuthConfig {
            credential: Some(name.clone()),
        },
    };
    candidate.providers.insert(
        setup.provider_id.clone(),
        RoutingProviderConfig {
            base_url: setup.base_url.clone(),
            auth,
            enabled: true,
            priority: 0,
            discovery: ModelDiscoveryCache::default(),
        },
    );
    candidate.defaults.workspace = Some(setup.workspace.clone());
    candidate.defaults.capability = Some(CapabilityProfile::General);
    candidate.defaults.policy = Some(PolicyProfile::Medium);
    validate_model_routing_config(&candidate)?;
    Ok(candidate)
}

pub(super) fn commit_startup_defaults(
    file: &mut FileConfig,
    selection: &rivo_tui::StartupSelection,
    workspace: Option<PathBuf>,
) -> anyhow::Result<ResolvedConfig> {
    let path = std::env::var_os("RIVO_CONFIG")
        .map(PathBuf::from)
        .or_else(config_file_path)
        .unwrap_or_else(|| PathBuf::from("config.toml"));
    upgrade_file_config(&path)?;
    let draft = read_model_routing_draft(&path)?;
    let mut candidate = draft.config;
    apply_startup_defaults(&mut candidate, selection)?;
    let environment = std::env::vars().collect::<std::collections::BTreeMap<_, _>>();
    let resolved = ResolvedConfig::resolve_at(
        candidate.clone(),
        &environment,
        startup_config_overrides(selection, workspace),
        path.to_path_buf(),
    )?;
    *file = commit_model_routing_draft(&path, &draft.revision, &candidate)?.config;
    Ok(resolved)
}

pub(super) fn startup_config_overrides(
    selection: &rivo_tui::StartupSelection,
    workspace: Option<PathBuf>,
) -> ConfigOverrides {
    ConfigOverrides {
        vendor: Some(selection.selection.vendor.clone()),
        provider_id: selection
            .selection
            .provider
            .explicit_id()
            .map(str::to_owned),
        auto_provider: matches!(selection.selection.provider, ProviderSelection::Auto),
        model: Some(selection.selection.model.clone()),
        capability_profile: Some(selection.turn_options.capability_profile),
        policy_profile: Some(selection.turn_options.policy_profile),
        workspace,
        ..ConfigOverrides::default()
    }
}

pub(super) fn apply_startup_defaults(
    file: &mut FileConfig,
    selection: &rivo_tui::StartupSelection,
) -> anyhow::Result<()> {
    resolve_available_route(
        file,
        Some(&selection.selection.vendor),
        Some(&selection.selection.model),
        selection.selection.provider.explicit_id(),
    )?;
    file.defaults.vendor = Some(selection.selection.vendor.clone());
    file.defaults.model = Some(selection.selection.model.clone());
    file.defaults.provider_id = selection
        .selection
        .provider
        .explicit_id()
        .map(str::to_owned);
    file.defaults.capability = Some(selection.turn_options.capability_profile);
    file.defaults.policy = Some(selection.turn_options.policy_profile);
    file.defaults.network = selection.turn_options.network;
    file.defaults.browser = selection.turn_options.browser;
    file.defaults.mcp_servers = selection.turn_options.mcp_servers.clone();
    file.defaults.mcp_toolsets = selection.turn_options.mcp_toolsets.clone();
    file.defaults.memory_recall = selection.turn_options.memory_recall;
    file.defaults.trace = selection.turn_options.trace;
    file.defaults.subagents_enabled = selection.turn_options.subagents_enabled;
    file.defaults.max_subagents = selection.turn_options.max_subagents;
    Ok(())
}

pub(super) async fn run_tui_workspace(
    mut config: ResolvedConfig,
    selection: rivo_tui::StartupSelection,
) -> anyhow::Result<()> {
    use crossterm::event::{Event, KeyEventKind};
    use ratatui::{backend::CrosstermBackend, Terminal};
    let mut session = match Session::connect(config.clone()) {
        Ok(session) => Arc::new(session),
        Err(error) => {
            record_startup_failure(&config, "tui", &error)?;
            return Err(session_startup_error(error));
        }
    };
    let (mut sender, mut events) = session.clone().channel();
    sender
        .send(Intent::SetTurnOptions {
            options: selection.turn_options.clone(),
        })
        .await
        .context("设置启动配置失败")?;
    install_tui_panic_hook();
    let mut runtime = terminal_runtime::CrosstermRuntime::new();
    runtime.enter()?;
    let stdout = std::io::stdout();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let workspace = session.workspace_async().await?;
    let history = session
        .history_scoped_async()
        .await?
        .into_iter()
        .map(|summary| rivo_tui::HistoryEntry {
            session_id: summary.session_id,
            created_at: summary.created_at,
            task_summary: summary.task_summary,
            expiration_reason: summary.expiration_reason,
            event_count: summary.event_count,
            message_count: summary.message_count,
            expired: summary.expired,
        })
        .collect();
    let available_a2a_peers = match history_database_path() {
        Ok(path) => with_a2a_store(&path, |store| {
            Ok(store
                .a2a_peers()?
                .into_iter()
                .filter(|peer| matches!(peer.snapshot.status, A2aTrustState::Trusted))
                .map(|peer| peer.snapshot.peer_id.0)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let available_mcp_toolsets = config
        .mcp_servers
        .iter()
        .filter(|server| server.enabled)
        .map(|server| {
            (
                server.name.clone(),
                server.toolsets.keys().cloned().collect::<BTreeSet<_>>(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let sidecar_host_capabilities = host_capabilities();
    let mut state = rivo_tui::AppState {
        session_id: Some(session.session_id().to_owned()),
        workspace_name: workspace.as_ref().map(|value| value.display_name.clone()),
        workspace_root: Some(session.workspace_path().display().to_string()),
        sidecar_host_capabilities: Some(sidecar_host_capabilities),
        history,
        selection: Some(selection.selection.clone()),
        route: config.route.clone(),
        catalog_models: rivo_tui::catalog_models(&read_file_config(&config.config_path)?)
            .map_err(anyhow::Error::msg)?,
        available_mcp_servers: config
            .mcp_servers
            .iter()
            .filter(|server| server.enabled)
            .map(|server| server.name.clone())
            .collect(),
        available_a2a_peers,
        available_mcp_toolsets,
        model: Some(selection.selection.model.clone()),
        turn_options: selection.turn_options.clone(),
        ..rivo_tui::AppState::default()
    };
    let initial_locale = rivo_i18n::LocaleId::parse(&config.locale)
        .map_err(|error| anyhow::anyhow!("配置 locale 无效: {error}"))?;
    let mut language_runtime = TuiLanguageRuntime::from_environment_with_locale(initial_locale)
        .context("初始化 TUI 本地语言 catalog 失败")?;
    language_runtime.sync_state(&mut state);
    state.diagnostics = session
        .diagnostics_async(Some(session.session_id()), 128)
        .await?
        .into_iter()
        .map(|entry| rivo_tui::DiagnosticRecord {
            stage: entry.stage,
            code: entry.code,
            retryable: entry.retryable,
            recovery: "查看完整会话事件或重试".into(),
            message: entry.summary.clone(),
            cause: entry.summary,
        })
        .collect();
    let mut pending_events = rivo_tui::EventQueue::default();
    // Crossterm input must have exactly one reader. Creating a new blocking poll task in
    // every select iteration lets cancelled tasks consume keystrokes in the background.
    // Declared after the mode owner: every exit stops/joins input before mode restore.
    let mut input_reader = terminal_runtime::TerminalInputReader::new();
    let mut last_render = std::time::Instant::now();
    let mut needs_render = true;
    let mut immediate_render = true;
    loop {
        if needs_render
            && (immediate_render || last_render.elapsed() >= std::time::Duration::from_millis(33))
        {
            for event in pending_events.drain() {
                state.reduce(event);
            }
            terminal.draw(|frame| rivo_tui::render(frame, &state))?;
            last_render = std::time::Instant::now();
            needs_render = false;
            immediate_render = false;
        }
        tokio::select! {
            event = events.next() => {
                if let Some(event) = event {
                    pending_events.push(event.event);
                    if pending_events.has_urgent() {
                        for event in pending_events.drain() {
                            state.reduce(event);
                        }
                        immediate_render = true;
                    }
                    needs_render = true;
                } else {
                    state.notice = tui_text(&state, "error-session-stream-ended", "Session 事件流意外结束");
                    state.mode = Some(rivo_tui::UiMode::Error);
                    terminal.draw(|frame| rivo_tui::render(frame, &state))?;
                    break;
                }
            }
            input_event = input_reader.recv() => {
                let input_event = input_event?;
                if matches!(&input_event, Event::Resize(_, _)) {
                    needs_render = true;
                    immediate_render = true;
                }
                if let Event::Paste(text) = input_event {
                    match state.active_overlay() {
                        Some(rivo_tui::ActiveOverlay::CommandPalette) => {
                            state.push_command_input(&text);
                        }
                        None if state.focus == rivo_tui::FocusTarget::Input => {
                            state.push_input(&text);
                        }
                        _ => {}
                    }
                    needs_render = true;
                    immediate_render = true;
                    continue;
                }
                if let Event::Key(key) = input_event {
                    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) { continue; }
                    // The event stream and terminal input are selected concurrently. A
                    // confirmation frame may already be visible while its durable event
                    // is still queued; apply queued events before interpreting the key so
                    // a fast `n`/`y` cannot be consumed against stale overlay state.
                    for event in pending_events.drain() {
                        state.reduce(event);
                    }
                    if let Some(settings) = state.session_settings.as_mut() {
                        let columns = match terminal.size()?.width {
                            120.. => 4,
                            80..=119 => 2,
                            _ => 1,
                        };
                        settings.set_layout_columns(columns);
                    }
                    needs_render = true;
                    immediate_render = true;
                    match handle_tui_shortcut_with_runtime(
                        &mut state,
                        &sender,
                        Some(session.as_ref()),
                        Some(&mut language_runtime),
                        key,
                    )
                    .await {
                        Some(TuiKeyAction::Continue) | None => continue,
                        Some(TuiKeyAction::Exit) => break,
                        Some(TuiKeyAction::Rebind(TuiControl::Exit)) => break,
                        Some(TuiKeyAction::Rebind(control)) => {
                            rebind_tui_session(
                                control,
                                &mut config,
                                &mut session,
                                &mut sender,
                                &mut events,
                                &mut state,
                            )
                            .await?;
                            continue;
                        }
                    }
                }
            }
        }
    }
    input_reader.stop()?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TuiControl {
    None,
    Exit,
    NewSession,
    ResumeSession(String),
    SwitchWorkspace(PathBuf),
}

pub(super) struct TuiLanguageRuntime {
    manager: LocalLanguageManager,
    pub(super) active: ReloadableLanguageCatalog,
}

// This is the code-owned UI catalog contract. External Fluent files may
// translate these IDs but cannot add behavior, commands, or protocol fields.
pub(super) const TUI_MESSAGE_IDS: &[&str] = &[
    "phase-idle",
    "phase-running",
    "phase-waiting",
    "phase-cancelling",
    "phase-finished",
    "phase-error",
    "settings-title",
    "approval-title",
    "help-title",
    "common-ok",
    "common-cancel",
    "common-reload",
    "startup-title",
    "startup-tagline",
    "startup-selection-help",
    "startup-capability",
    "startup-policy",
    "startup-vendor",
    "startup-model",
    "startup-unselected",
    "startup-model-default",
    "startup-provider",
    "startup-network",
    "startup-browser",
    "startup-memory",
    "startup-trace",
    "startup-mcp",
    "startup-start",
    "startup-route-unresolved",
    "startup-notice",
    "sidebar-title",
    "drawer-title",
    "input-placeholder",
    "input-title",
    "command-palette-title",
    "settings-scope",
    "settings-status",
    "settings-hint",
    "workspace-empty",
    "help-keyhint",
    "palette-keyhint",
    "settings-keyhint",
    "workspace-keyhint",
    "confirm-keyhint",
    "interaction-keyhint",
    "diagnostic-keyhint",
    "default-keyhint",
    "notice-plan-approved",
    "notice-plan-updated",
    "notice-plan-rejected",
    "notice-plan-started",
    "notice-step-started",
    "notice-step-completed",
    "notice-step-blocked",
    "notice-plan-completed",
    "notice-goal-completed",
    "notice-goal-blocked",
    "notice-goal-updated",
    "notice-goal-continuation",
    "notice-goal-audit",
    "goal-audit-complete",
    "goal-audit-continue",
    "notice-tool-completed",
    "notice-tool-requested",
    "notice-media-ready",
    "notice-media-failed",
    "notice-media-started",
    "notice-context-compressed",
    "notice-subagent-queued",
    "notice-subagent-completed",
    "notice-subagent-confirmation",
    "notice-subagent-started",
    "notice-confirmation-required",
    "notice-interaction-required",
    "notice-memory-saved",
    "notice-memory-rejected",
    "notice-memory-deleted",
    "notice-retry-available",
    "notice-model-selected",
    "notice-prompt-prepared",
    "notice-session-settings-applied",
    "tool-summary-awaiting-policy",
    "tool-summary-needs-confirmation",
    "notice-memory-candidate",
    "notice-memory-recalled",
    "notice-memory-injected",
    "memory-candidate-actions",
    "diagnostic-recovery",
    "error-workspace-switch-blocked",
    "error-settings-blocked",
    "error-route-unresolved",
    "confirmation-no-side-effects",
    "confirmation-actions-session",
    "confirmation-actions-once",
    "memory-candidate-title",
    "label-source-agent",
    "label-task",
    "label-tool",
    "label-summary",
    "label-side-effects",
    "label-candidate",
    "label-summary-hash",
    "error-terminal-too-small",
    "label-minimum",
    "terminal-resize-hint",
    "label-errors",
    "settings-mode-browse",
    "settings-mode-edit-field",
    "settings-mode-edit-text",
    "settings-mode-multiselect",
    "workspace-title",
    "diagnostic-title",
    "label-stage",
    "label-error-code",
    "label-retryable",
    "label-recovery",
    "label-message",
    "label-full-cause",
    "label-freeform",
    "interaction-detail-keyhint",
    "interaction-title",
    "label-budget",
    "label-steps",
    "label-none",
    "label-targets",
    "label-program",
    "label-capability",
    "label-policy",
    "label-constraints",
    "label-read",
    "label-write",
    "label-network",
    "label-timeout",
    "label-output-limit",
    "label-resolved-provider",
    "label-persistent-instructions",
    "label-truncated",
    "sidebar-session",
    "sidebar-user-selection",
    "label-unselected",
    "sidebar-resolved-route",
    "sidebar-route-pending",
    "label-model",
    "label-runtime-status",
    "sidebar-policy",
    "label-capability-mode",
    "label-safety-policy",
    "sidebar-runtime",
    "label-browser",
    "label-off",
    "label-memory",
    "sidebar-budget",
    "conversation-collapsed",
    "settings-group-routing",
    "settings-group-runtime",
    "settings-group-context",
    "settings-group-agents",
    "settings-edit-number",
    "settings-no-options",
    "help-body",
    "language-switched",
    "error-language-runtime-missing",
    "error-language-switch-failed",
];

pub(super) const TUI_DYNAMIC_MESSAGE_IDS: &[&str] = &[
    "startup-provider-explicit",
    "startup-route-preview",
    "notice-locale-pending-turn",
    "notice-settings-applying",
    "notice-cancel-in-progress",
    "notice-history-delete-cancelled",
    "error-no-retry-step",
    "error-history-expired-resume",
    "error-history-expired-delete",
    "notice-session-switched",
    "notice-diagnostics-cleared",
    "error-diagnostics-clear",
    "notice-no-persistent-grants",
    "notice-persistent-history-disabled",
    "notice-turn-cancel-first",
    "notice-workspace-empty",
    "error-workspace-read",
    "notice-session-not-ready",
    "notice-model-required",
    "error-model-invalid",
    "notice-no-retry",
    "notice-mcp-disabled",
    "notice-a2a-cleared",
    "notice-memory-next-turn",
    "error-subagents-positive",
    "notice-unknown-command-help",
    "notice-interaction-select-or-input",
    "notice-interaction-response-required",
    "notice-session-approval-unsupported",
    "notice-routing-draft-incompatible",
    "notice-language-catalog-status",
    "notice-tui-cancel-exit",
    "notice-error-filter",
    "notice-persistent-grants",
    "notice-revoke-grants",
    "notice-session-delete-confirm",
    "notice-session-deleted",
    "error-session-delete",
    "notice-history-help",
    "notice-provider-settings-open",
    "error-route-not-ready",
    "notice-provider-switching",
    "notice-model-settings-open",
    "notice-model-switching",
    "notice-network-state",
    "notice-browser-state",
    "notice-browser-status",
    "notice-mcp-server-list",
    "notice-mcp-server-selected",
    "notice-mcp-server-disabled",
    "error-a2a-selection",
    "notice-a2a-selected",
    "notice-memory-delete",
    "notice-subagents-state",
    "notice-subagents-max",
    "notice-subagents-status",
    "notice-trace-state",
    "error-session-stream-ended",
    "notice-memory-state",
];

#[cfg(test)]
pub(super) const CLI_MESSAGE_IDS: &[&str] = &[
    "cli-root-help",
    "cli-tui-help",
    "cli-config-help",
    "cli-language-help",
    "cli-sessions-help",
    "cli-workspace-help",
    "cli-diagnostics-help",
    "cli-instance-help",
    "cli-mcp-help",
    "cli-a2a-help",
    "cli-run-help",
    "cli-instance-list-help",
    "cli-instance-endpoint-help",
    "cli-instance-skill-help",
    "cli-upgrade-help",
    "cli-sessions-path-help",
    "cli-sessions-backup-help",
    "cli-sessions-reset-help",
    "cli-sessions-migrate-help",
    "cli-sessions-list-help",
    "cli-sessions-show-help",
    "cli-sessions-resume-help",
    "cli-sessions-attach-help",
    "cli-sessions-delete-help",
    "cli-sessions-clear-help",
    "cli-app-server-help",
    "cli-mcp-root-help",
    "cli-mcp-list-help",
    "cli-mcp-show-help",
    "cli-mcp-inspect-help",
    "cli-mcp-login-help",
    "cli-mcp-enable-help",
    "cli-mcp-disable-help",
    "cli-mcp-remove-help",
    "cli-mcp-install-help",
    "cli-mcp-install-http-help",
    "cli-mcp-install-stdio-help",
    "cli-a2a-discover-help",
    "cli-a2a-pair-help",
    "cli-a2a-peers-help",
    "cli-a2a-inspect-help",
    "cli-a2a-revoke-help",
    "cli-a2a-delegate-help",
    "cli-a2a-control-help",
    "cli-a2a-cancel-help",
    "cli-a2a-recover-help",
    "cli-a2a-serve-help",
    "cli-a2a-pairings-help",
    "cli-a2a-approvals-help",
    "cli-a2a-provision-help",
    "cli-config-path-help",
    "cli-config-show-help",
    "cli-config-validate-help",
    "cli-config-set-help",
    "cli-config-unset-help",
    "cli-config-route-help",
    "cli-config-vendor-help",
    "cli-config-model-help",
    "cli-config-provider-help",
    "cli-config-provider-set-help",
    "cli-config-credentials-path-help",
    "cli-config-credentials-show-help",
    "cli-config-credentials-set-help",
    "cli-config-credentials-unset-help",
    "cli-config-credentials-migrate-help",
    "cli-config-usage",
    "cli-a2a-serve-usage",
    "cli-a2a-transport-invalid",
    "cli-a2a-server-args-invalid",
    "cli-a2a-config-missing",
    "cli-a2a-psk-secret-required",
    "cli-a2a-mtls-secret-forbidden",
    "cli-a2a-psk-transport-required",
    "cli-a2a-secret-invalid",
    "cli-a2a-secret-length-invalid",
    "cli-a2a-secret-zero",
    "cli-a2a-pairings-usage",
    "cli-a2a-approvals-usage",
    "cli-a2a-owner-terminal-required",
    "cli-a2a-pairing-cancelled",
    "cli-a2a-approval-cancelled",
    "cli-a2a-delegate-usage",
    "cli-a2a-peer-skill-invalid",
    "cli-a2a-delegate-confirm-required",
    "cli-a2a-control-usage",
    "cli-a2a-control-id-invalid",
    "cli-a2a-control-method-forbidden",
    "cli-a2a-control-params-required",
    "cli-a2a-control-confirm-required",
    "cli-a2a-recover-usage",
    "cli-a2a-peer-task-invalid",
    "cli-a2a-cancel-usage",
    "cli-a2a-pair-usage",
    "cli-a2a-local-identity-missing",
    "cli-a2a-identity-invalid",
    "cli-a2a-pair-args-invalid",
    "cli-a2a-endpoint-missing",
    "cli-a2a-spki-missing",
    "cli-a2a-sas-terminal-required",
    "cli-a2a-pair-cancelled",
    "cli-a2a-profile-required",
    "cli-a2a-bootstrap-secret-missing",
    "cli-a2a-server-tls-read-failed",
];

impl TuiLanguageRuntime {
    fn from_environment_with_locale(
        locale: LocaleId,
    ) -> Result<Self, rivo_i18n::LocalLanguageError> {
        let manager = LocalLanguageManager::from_environment()?;
        Self::new(manager, locale)
    }

    pub(super) fn new(
        manager: LocalLanguageManager,
        locale: LocaleId,
    ) -> Result<Self, rivo_i18n::LocalLanguageError> {
        let active = ReloadableLanguageCatalog::load(&manager, &locale)?;
        Ok(Self { manager, active })
    }

    pub(super) fn sync_state(&self, state: &mut rivo_tui::AppState) {
        state.current_language = Some(self.active.catalog().locale().to_string());
        state.available_languages = self
            .active
            .discovery()
            .languages()
            .iter()
            .filter(|language| language.error.is_none())
            .filter_map(|language| language.locale.as_ref().map(ToString::to_string))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        state.messages.clear();
        for id in TUI_MESSAGE_IDS {
            if let Some(value) = self.active.catalog().format(id, None) {
                state.messages.insert((*id).to_owned(), value);
            }
        }
        let mut args = FluentArgs::new();
        for key in [
            "current",
            "available",
            "error",
            "filter",
            "grants",
            "count",
            "id",
            "provider",
            "models",
            "model",
            "enabled",
            "server",
            "peer",
            "max",
            "operation",
            "value",
            "vendor",
            "protocol",
            "priority",
        ] {
            args.set(key, format!("__RIVO_{key}__"));
        }
        for id in TUI_DYNAMIC_MESSAGE_IDS {
            if let Some(value) = self.active.catalog().format(id, Some(&args)) {
                state.messages.insert((*id).to_owned(), value);
            }
        }
    }

    fn switch_to(
        &mut self,
        state: &mut rivo_tui::AppState,
        locale: &str,
    ) -> Result<(), rivo_i18n::LocalLanguageError> {
        let locale = LocaleId::parse(locale)?;
        self.active.reload(&self.manager, &locale)?;
        self.sync_state(state);
        Ok(())
    }

    fn reload(
        &mut self,
        state: &mut rivo_tui::AppState,
    ) -> Result<(), rivo_i18n::LocalLanguageError> {
        let locale = self.active.catalog().locale().clone();
        self.active.reload(&self.manager, &locale)?;
        self.sync_state(state);
        Ok(())
    }
}

/// Resolve a TUI notice through the active immutable catalog. Dynamic values are
/// deliberately limited to code-owned placeholders; user/model/tool text is not
/// translated or interpreted as Fluent source.
pub(super) fn tui_text(state: &rivo_tui::AppState, id: &str, fallback: &str) -> String {
    state
        .messages
        .get(id)
        .cloned()
        .unwrap_or_else(|| fallback.to_owned())
}

pub(super) fn tui_text_with(
    state: &rivo_tui::AppState,
    id: &str,
    fallback: &str,
    values: &[(&str, String)],
) -> String {
    let mut text = tui_text(state, id, fallback);
    for (key, value) in values {
        text = text.replace(&format!("{{${key}}}"), value);
        text = text.replace(&format!("__RIVO_{key}__"), value);
    }
    text.chars()
        .filter(|character| *character != '\u{2068}' && *character != '\u{2069}')
        .collect()
}

/// Result of deterministic key dispatch before the terminal driver performs a
/// session rebind. Keeping this boundary terminal-free lets the same routing
/// rules be exercised without raw mode or a real PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TuiKeyAction {
    Continue,
    Exit,
    Rebind(TuiControl),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OverlayInputAction {
    Consumed,
    RunCommand(String),
    SelectWorkspace(PathBuf),
    RespondInteraction {
        request_id: String,
        value: String,
    },
    Confirm {
        request_id: String,
        allow: bool,
        reason: Option<String>,
        scope: ApprovalScope,
    },
    ConfirmMemory {
        candidate_id: String,
        body_sha256: String,
        allow: bool,
    },
    RetryStep(String),
}

#[cfg(test)]
pub(super) async fn handle_tui_shortcut(
    state: &mut rivo_tui::AppState,
    sender: &rivo_session::IntentSender,
    session: Option<&Session>,
    key: crossterm::event::KeyEvent,
) -> Option<TuiKeyAction> {
    handle_tui_shortcut_with_runtime(state, sender, session, None, key).await
}

pub(super) async fn handle_tui_shortcut_with_runtime(
    state: &mut rivo_tui::AppState,
    sender: &rivo_session::IntentSender,
    session: Option<&Session>,
    mut language_runtime: Option<&mut TuiLanguageRuntime>,
    key: crossterm::event::KeyEvent,
) -> Option<TuiKeyAction> {
    use crossterm::event::KeyCode;

    if is_global_interrupt(&key) {
        if matches!(
            state.mode,
            Some(rivo_tui::UiMode::Running | rivo_tui::UiMode::Confirming)
        ) {
            let _ = sender.send(Intent::CancelTurn).await;
            return Some(TuiKeyAction::Continue);
        }
        return Some(TuiKeyAction::Exit);
    }
    if state.active_overlay() == Some(rivo_tui::ActiveOverlay::SessionSettings)
        && key.code == KeyCode::Enter
        && key
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL)
    {
        if matches!(
            state.turn_phase,
            rivo_tui::TurnPhase::Running
                | rivo_tui::TurnPhase::WaitingConfirmation
                | rivo_tui::TurnPhase::Cancelling
        ) || state.last_retry_step_id.is_some()
        {
            state.notice = tui_text(
                state,
                "notice-locale-pending-turn",
                "当前 Turn 结束或 retry 完成后可应用",
            );
            return Some(TuiKeyAction::Continue);
        }
        if state
            .session_settings
            .as_ref()
            .is_some_and(|settings| settings.mode != rivo_tui::SessionSettingsMode::Browse)
        {
            commit_session_setting(state);
            if state
                .session_settings
                .as_ref()
                .is_some_and(|settings| settings.mode != rivo_tui::SessionSettingsMode::Browse)
            {
                return Some(TuiKeyAction::Continue);
            }
        }
        if let Some(settings) = state.session_settings.take() {
            let selection = settings.selection;
            let options = settings.options;
            let _ = sender
                .send(Intent::ApplySessionSettings { selection, options })
                .await;
            state.notice = tui_text(state, "notice-settings-applying", "正在应用 Session 设置");
        }
        return Some(TuiKeyAction::Continue);
    }
    if let Some(action) = dispatch_overlay_key(state, key.code) {
        match action {
            OverlayInputAction::Consumed => {}
            OverlayInputAction::SelectWorkspace(path) => {
                state.close_workspace_selector();
                return Some(TuiKeyAction::Rebind(TuiControl::SwitchWorkspace(path)));
            }
            OverlayInputAction::RunCommand(text) => {
                let control = handle_tui_command_with_language(
                    state,
                    sender,
                    session,
                    language_runtime.as_deref_mut(),
                    &text,
                )
                .await;
                return Some(TuiKeyAction::Rebind(control));
            }
            OverlayInputAction::RespondInteraction { request_id, value } => {
                let _ = sender
                    .send(Intent::RespondInteraction { request_id, value })
                    .await;
                state.interaction = None;
                state.focus = rivo_tui::FocusTarget::Input;
            }
            OverlayInputAction::Confirm {
                request_id,
                allow,
                reason,
                scope,
            } => {
                let _ = sender
                    .send(Intent::Confirm {
                        request_id,
                        allow,
                        reason,
                        scope,
                    })
                    .await;
            }
            OverlayInputAction::ConfirmMemory {
                candidate_id,
                body_sha256,
                allow,
            } => {
                let intent = if allow {
                    Intent::ConfirmMemory {
                        candidate_id,
                        body_sha256,
                    }
                } else {
                    Intent::RejectMemory { candidate_id }
                };
                let _ = sender.send(intent).await;
            }
            OverlayInputAction::RetryStep(step_id) => {
                let _ = sender.send(Intent::RetryStep { step_id }).await;
            }
        }
        return Some(TuiKeyAction::Continue);
    }
    if key.code == KeyCode::F(6) && key.modifiers.is_empty() {
        state.open_session_settings();
        return Some(TuiKeyAction::Continue);
    }
    if state.focus == rivo_tui::FocusTarget::Input {
        match key.code {
            KeyCode::Left => state.move_input_cursor(false),
            KeyCode::Right => state.move_input_cursor(true),
            KeyCode::Home => state.move_input_line_boundary(false),
            KeyCode::End => state.move_input_line_boundary(true),
            _ => {}
        }
        if matches!(
            key.code,
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End
        ) {
            return Some(TuiKeyAction::Continue);
        }
    }
    if key.code == KeyCode::Char('q') && key.modifiers.is_empty() && state.input.is_empty() {
        if matches!(
            state.mode,
            Some(rivo_tui::UiMode::Running | rivo_tui::UiMode::Confirming)
        ) {
            let _ = sender.send(Intent::CancelTurn).await;
            state.notice = tui_text(
                state,
                "notice-cancel-in-progress",
                "正在取消当前 Turn；再次按 q 退出",
            );
            return Some(TuiKeyAction::Continue);
        }
        return Some(TuiKeyAction::Exit);
    }
    if key.code == KeyCode::Char('/')
        && key.modifiers.is_empty()
        && state.focus == rivo_tui::FocusTarget::Input
        && state.input.is_empty()
    {
        state.toggle_command_palette();
        return Some(TuiKeyAction::Continue);
    }
    if key.code == KeyCode::F(1) {
        state.toggle_command_palette();
        return Some(TuiKeyAction::Continue);
    }
    if key.code == KeyCode::Char('?') && key.modifiers.is_empty() {
        state.toggle_help_overlay();
        return Some(TuiKeyAction::Continue);
    }
    if key.code == KeyCode::F(2) {
        state.sidebar = state.sidebar.next();
        return Some(TuiKeyAction::Continue);
    }
    if key.code == KeyCode::F(3) {
        state.sidebar = state.sidebar.previous();
        return Some(TuiKeyAction::Continue);
    }
    if key.code == KeyCode::F(4) {
        if let Some(call_id) = state
            .tools
            .get(state.selected_tool)
            .map(|tool| tool.call_id.clone())
        {
            state.toggle_tool_expanded(&call_id);
        }
        return Some(TuiKeyAction::Continue);
    }
    match key.code {
        KeyCode::PageUp => state.scroll_focused(-8),
        KeyCode::PageDown => state.scroll_focused(8),
        KeyCode::End => state.jump_to_bottom(),
        KeyCode::Left => state.scroll_horizontal(-4),
        KeyCode::Right => state.scroll_horizontal(4),
        KeyCode::Up => {
            if state.focus == rivo_tui::FocusTarget::Conversation {
                state.select_conversation(-1);
            } else if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::Errors
            {
                state.select_diagnostic(-1);
            } else if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::History
            {
                state.select_history(-1);
            } else {
                state.scroll_focused(-1);
            }
        }
        KeyCode::Down => {
            if state.focus == rivo_tui::FocusTarget::Conversation {
                state.select_conversation(1);
            } else if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::Errors
            {
                state.select_diagnostic(1);
            } else if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::History
            {
                state.select_history(1);
            } else {
                state.scroll_focused(1);
            }
        }
        KeyCode::Tab => state.cycle_focus(false),
        KeyCode::BackTab => state.cycle_focus(true),
        KeyCode::Esc => {
            if state.pending_history_action.take().is_some() {
                state.notice = tui_text(
                    state,
                    "notice-history-delete-cancelled",
                    "已取消历史删除确认",
                );
            } else if state.focus == rivo_tui::FocusTarget::Drawer {
                state.focus = rivo_tui::FocusTarget::Input;
            } else {
                state.clear_input();
            }
        }
        KeyCode::Char('r')
            if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::Errors =>
        {
            if let Some(step_id) = state.last_retry_step_id.clone() {
                let _ = sender.send(Intent::RetryStep { step_id }).await;
            } else {
                state.notice = tui_text(state, "error-no-retry-step", "当前错误没有可重试步骤");
            }
        }
        KeyCode::Enter
            if state.focus == rivo_tui::FocusTarget::Conversation && state.input.is_empty() =>
        {
            state.toggle_selected_conversation();
        }
        KeyCode::Enter
            if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::Errors =>
        {
            state.toggle_diagnostic_detail();
        }
        KeyCode::Enter
            if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::History =>
        {
            if let Some(id) = state.selected_history_session().map(str::to_owned) {
                let control = handle_tui_command_with_language(
                    state,
                    sender,
                    session,
                    language_runtime.as_deref_mut(),
                    &format!("/sessions resume {id}"),
                )
                .await;
                return Some(TuiKeyAction::Rebind(control));
            }
            state.notice = tui_text(
                state,
                "error-history-expired-resume",
                "所选历史会话已过期，无法恢复；请新建会话",
            );
        }
        KeyCode::Delete
            if state.focus == rivo_tui::FocusTarget::Drawer
                && state.sidebar == rivo_tui::SidebarView::History =>
        {
            if let Some(id) = state.selected_history_session().map(str::to_owned) {
                let _ = handle_tui_command_with_language(
                    state,
                    sender,
                    session,
                    language_runtime.as_deref_mut(),
                    &format!("/sessions delete {id}"),
                )
                .await;
            } else {
                state.notice = tui_text(
                    state,
                    "error-history-expired-delete",
                    "所选历史会话已过期，无法删除；请使用 CLI 查看留存状态",
                );
            }
        }
        KeyCode::Enter
            if (key.modifiers.is_empty()
                || key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL))
                && state.focus == rivo_tui::FocusTarget::Input =>
        {
            if !state.input.trim().is_empty() {
                let text = std::mem::take(&mut state.input);
                state.input_cursor = 0;
                if text.starts_with(':') || text.starts_with('/') {
                    let control = handle_tui_command_with_language(
                        state,
                        sender,
                        session,
                        language_runtime,
                        &text,
                    )
                    .await;
                    return Some(TuiKeyAction::Rebind(control));
                }
                state.append_user_prompt(text.clone());
                if let Some(session) = session {
                    let _ = session
                        .record_ui_audit_async(None, "submit", serde_json::json!({"text": text}))
                        .await;
                }
                let _ = sender.send(Intent::SubmitTask { text }).await;
            }
        }
        KeyCode::Enter
            if key.modifiers.contains(crossterm::event::KeyModifiers::ALT)
                && state.focus == rivo_tui::FocusTarget::Input
                || matches!(key.code, KeyCode::Char('j'))
                    && key
                        .modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL)
                    && state.focus == rivo_tui::FocusTarget::Input =>
        {
            state.push_input("\n");
        }
        KeyCode::Backspace if state.focus == rivo_tui::FocusTarget::Input => {
            state.backspace_input();
        }
        KeyCode::Char(ch) if state.focus == rivo_tui::FocusTarget::Input => {
            state.push_input(&ch.to_string());
        }
        _ => return None,
    }
    Some(TuiKeyAction::Continue)
}

pub(super) fn is_global_interrupt(key: &crossterm::event::KeyEvent) -> bool {
    key.code == crossterm::event::KeyCode::Char('c')
        && key
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL)
}

pub(super) fn session_setting_candidates(state: &rivo_tui::AppState, field: usize) -> Vec<String> {
    let Some(settings) = state.session_settings.as_ref() else {
        return Vec::new();
    };
    match field {
        0 => {
            let mut values = state
                .catalog_models
                .iter()
                .map(|m| m.vendor.clone())
                .collect::<Vec<_>>();
            values.sort();
            values.dedup();
            values
        }
        1 => state
            .catalog_models
            .iter()
            .filter(|m| m.vendor == settings.selection.vendor)
            .map(|m| m.id.clone())
            .collect(),
        2 => {
            let mut values = vec!["Auto".into()];
            if let Some(model) = state
                .catalog_models
                .iter()
                .find(|m| m.id == settings.selection.model)
            {
                values.extend(model.providers.iter().map(|p| p.id.clone()));
            }
            values
        }
        3 => {
            let mut values = vec![ReasoningEffort::ProviderDefault.as_str().into()];
            if let Some(model) = state
                .catalog_models
                .iter()
                .find(|m| m.id == settings.selection.model)
            {
                values.extend(
                    model
                        .supported_reasoning_efforts
                        .iter()
                        .map(|v| v.as_str().into()),
                );
            }
            values
        }
        4 => ["general", "research", "plan", "coding", "review"]
            .into_iter()
            .map(String::from)
            .collect(),
        5 => ["strict", "medium", "full_control"]
            .into_iter()
            .map(String::from)
            .collect(),
        6..=8 | 11..=13 => vec!["off".into(), "on".into()],
        _ => Vec::new(),
    }
}

pub(super) fn session_multi_items(state: &rivo_tui::AppState, field: usize) -> Vec<String> {
    let Some(settings) = state.session_settings.as_ref() else {
        return Vec::new();
    };
    let mut items = if field == 9 {
        state.available_mcp_servers.clone()
    } else {
        state.available_a2a_peers.clone()
    };
    if field == 9 {
        items.extend(
            state
                .available_mcp_toolsets
                .iter()
                .flat_map(|(server, toolsets)| {
                    toolsets
                        .iter()
                        .map(move |toolset| format!("{server}/{toolset}"))
                }),
        );
        items.extend(settings.options.mcp_servers.iter().cloned());
        items.extend(
            settings
                .options
                .mcp_toolsets
                .iter()
                .flat_map(|(server, toolsets)| {
                    toolsets
                        .iter()
                        .map(move |toolset| format!("{server}/{toolset}"))
                }),
        );
    } else {
        items.extend(settings.options.a2a_peers.iter().cloned());
    }
    items.sort();
    items.dedup();
    items
}

pub(super) fn selected_multi_values(
    settings: &rivo_tui::SessionSettingsState,
    field: usize,
) -> std::collections::BTreeSet<String> {
    if field == 9 {
        settings
            .options
            .mcp_servers
            .iter()
            .cloned()
            .chain(
                settings
                    .options
                    .mcp_toolsets
                    .iter()
                    .flat_map(|(server, toolsets)| {
                        toolsets
                            .iter()
                            .map(move |toolset| format!("{server}/{toolset}"))
                    }),
            )
            .collect()
    } else {
        settings.options.a2a_peers.clone()
    }
}

pub(super) fn begin_session_setting_edit(state: &mut rivo_tui::AppState) {
    let Some(field) = state.session_settings.as_ref().map(|s| s.field) else {
        return;
    };
    if field == 9 || field == 10 {
        let items = session_multi_items(state, field);
        let selected = state
            .session_settings
            .as_ref()
            .map(|s| selected_multi_values(s, field))
            .unwrap_or_default();
        if let Some(settings) = state.session_settings.as_mut() {
            settings.begin_edit(rivo_tui::SessionSettingsMode::MultiSelect);
            settings.multi_items = items;
            settings.multi_selected = selected;
        }
    } else if field == 14 {
        if let Some(settings) = state.session_settings.as_mut() {
            settings.begin_edit(rivo_tui::SessionSettingsMode::EditText);
        }
    } else {
        let candidates = session_setting_candidates(state, field);
        let current = state
            .session_settings
            .as_ref()
            .map(|s| s.value(field))
            .unwrap_or_default();
        let index = candidates
            .iter()
            .position(|value| value == &current)
            .unwrap_or(0);
        if let Some(settings) = state.session_settings.as_mut() {
            settings.begin_edit(rivo_tui::SessionSettingsMode::EditField);
            settings.candidate_index = index;
        }
    }
}

pub(super) fn cycle_session_setting_candidate(state: &mut rivo_tui::AppState, delta: i16) {
    let Some((field, index)) = state
        .session_settings
        .as_ref()
        .map(|s| (s.field, s.candidate_index))
    else {
        return;
    };
    let values = session_setting_candidates(state, field);
    if values.is_empty() {
        return;
    }
    let next = if delta < 0 {
        index.checked_sub(1).unwrap_or(values.len() - 1)
    } else {
        (index + 1) % values.len()
    };
    if let Some(settings) = state.session_settings.as_mut() {
        settings.candidate_index = next;
    }
}

pub(super) fn move_session_multi(state: &mut rivo_tui::AppState, delta: i16) {
    let Some(settings) = state.session_settings.as_mut() else {
        return;
    };
    if settings.multi_items.is_empty() {
        return;
    }
    settings.candidate_index = if delta < 0 {
        settings
            .candidate_index
            .checked_sub(1)
            .unwrap_or(settings.multi_items.len() - 1)
    } else {
        (settings.candidate_index + 1) % settings.multi_items.len()
    };
}

pub(super) fn toggle_session_multi(state: &mut rivo_tui::AppState) {
    let Some(settings) = state.session_settings.as_mut() else {
        return;
    };
    let Some(item) = settings.multi_items.get(settings.candidate_index).cloned() else {
        return;
    };
    if !settings.multi_selected.insert(item.clone()) {
        settings.multi_selected.remove(&item);
    }
}

pub(super) fn insert_session_text(state: &mut rivo_tui::AppState, text: &str) {
    let Some(settings) = state.session_settings.as_mut() else {
        return;
    };
    let cursor = settings.edit_cursor.min(settings.edit_buffer.len());
    settings.edit_buffer.insert_str(cursor, text);
    settings.edit_cursor = cursor + text.len();
}

pub(super) fn backspace_session_text(state: &mut rivo_tui::AppState) {
    let Some(settings) = state.session_settings.as_mut() else {
        return;
    };
    let cursor = settings.edit_cursor.min(settings.edit_buffer.len());
    if cursor == 0 {
        return;
    }
    let start = settings.edit_buffer[..cursor]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0);
    settings.edit_buffer.replace_range(start..cursor, "");
    settings.edit_cursor = start;
}

pub(super) fn move_session_text_cursor(state: &mut rivo_tui::AppState, right: bool) {
    let Some(settings) = state.session_settings.as_mut() else {
        return;
    };
    let cursor = settings.edit_cursor.min(settings.edit_buffer.len());
    settings.edit_cursor = if right {
        settings.edit_buffer[cursor..]
            .char_indices()
            .next()
            .map(|(i, ch)| cursor + i + ch.len_utf8())
            .unwrap_or(cursor)
    } else {
        settings.edit_buffer[..cursor]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    };
}

pub(super) fn commit_session_setting(state: &mut rivo_tui::AppState) {
    let Some((field, mode, candidate_index, buffer, selected)) =
        state.session_settings.as_ref().map(|s| {
            (
                s.field,
                s.mode,
                s.candidate_index,
                s.edit_buffer.clone(),
                s.multi_selected.clone(),
            )
        })
    else {
        return;
    };
    if mode == rivo_tui::SessionSettingsMode::MultiSelect {
        if let Some(settings) = state.session_settings.as_mut() {
            if field == 9 {
                let mut servers = Vec::new();
                let mut toolsets = BTreeMap::new();
                for item in selected {
                    if let Some((server, toolset)) = item.split_once('/') {
                        toolsets
                            .entry(server.to_owned())
                            .or_insert_with(BTreeSet::new)
                            .insert(toolset.to_owned());
                    } else {
                        servers.push(item);
                    }
                }
                settings.options.mcp_servers = servers;
                settings.options.mcp_toolsets = toolsets;
            } else {
                settings.options.a2a_peers = selected;
            }
            settings.cancel_edit();
        }
        return;
    }
    if mode == rivo_tui::SessionSettingsMode::EditText {
        match buffer.parse::<usize>() {
            Ok(value) if value > 0 => {
                if let Some(settings) = state.session_settings.as_mut() {
                    settings.options.max_subagents = value;
                    settings.cancel_edit();
                }
            }
            _ => {
                state.notice = tui_text(
                    state,
                    "error-subagents-positive",
                    "最大并发数必须是大于 0 的整数",
                )
            }
        }
        return;
    }
    let values = session_setting_candidates(state, field);
    let Some(value) = values.get(candidate_index).cloned() else {
        return;
    };
    let Some(settings) = state.session_settings.as_mut() else {
        return;
    };
    let mut compatibility_reset = false;
    match field {
        0 => {
            let changed = settings.selection.vendor != value;
            settings.selection.vendor = value.clone();
            if let Some(model) = state.catalog_models.iter().find(|m| m.vendor == value) {
                settings.selection.model = model.id.clone();
                settings.selection.provider = ProviderSelection::Auto;
                settings.options.reasoning_effort = ReasoningEffort::ProviderDefault;
                compatibility_reset = changed;
            }
        }
        1 => {
            settings.selection.model = value;
            if let Some(model) = state
                .catalog_models
                .iter()
                .find(|m| m.id == settings.selection.model)
            {
                let provider_ok = matches!(&settings.selection.provider, ProviderSelection::Auto) || model.providers.iter().any(|p| matches!(&settings.selection.provider, ProviderSelection::Explicit { provider_id } if provider_id == &p.id));
                if !provider_ok {
                    settings.selection.provider = ProviderSelection::Auto;
                    compatibility_reset = true;
                }
                if settings.options.reasoning_effort != ReasoningEffort::ProviderDefault
                    && !model
                        .supported_reasoning_efforts
                        .contains(&settings.options.reasoning_effort)
                {
                    settings.options.reasoning_effort = ReasoningEffort::ProviderDefault;
                    compatibility_reset = true;
                }
            }
        }
        2 => {
            settings.selection.provider = if value == "Auto" {
                ProviderSelection::Auto
            } else {
                ProviderSelection::Explicit { provider_id: value }
            }
        }
        3 => {
            settings.options.reasoning_effort = match value.as_str() {
                "low" => ReasoningEffort::Low,
                "medium" => ReasoningEffort::Medium,
                "high" => ReasoningEffort::High,
                _ => ReasoningEffort::ProviderDefault,
            }
        }
        4 => {
            settings.options.capability_profile = match value.as_str() {
                "research" => CapabilityProfile::Research,
                "plan" => CapabilityProfile::Plan,
                "coding" => CapabilityProfile::Coding,
                "review" => CapabilityProfile::Review,
                _ => CapabilityProfile::General,
            }
        }
        5 => {
            settings.options.policy_profile = match value.as_str() {
                "strict" => PolicyProfile::Strict,
                "full_control" => PolicyProfile::FullControl,
                _ => PolicyProfile::Medium,
            }
        }
        6 => settings.options.network = value == "on",
        7 => settings.options.browser = value == "on",
        8 => settings.options.shell = value == "on",
        11 => settings.options.memory_recall = value == "on",
        12 => settings.options.trace = value == "on",
        13 => settings.options.subagents_enabled = value == "on",
        _ => {}
    }
    settings.cancel_edit();
    if compatibility_reset {
        state.notice = tui_text(
            state,
            "notice-routing-draft-incompatible",
            "模型变化使 Provider 或 reasoning 不兼容，已仅更新本地草稿",
        );
    }
}

pub(super) fn toggle_browse_session_setting(state: &mut rivo_tui::AppState) {
    let field = state
        .session_settings
        .as_ref()
        .map(|s| s.field)
        .unwrap_or(usize::MAX);
    if matches!(field, 6..=8 | 11..=13) {
        let current = state
            .session_settings
            .as_ref()
            .map(|s| s.value(field) == "on")
            .unwrap_or(false);
        if let Some(settings) = state.session_settings.as_mut() {
            let value = !current;
            match field {
                6 => settings.options.network = value,
                7 => settings.options.browser = value,
                8 => settings.options.shell = value,
                11 => settings.options.memory_recall = value,
                12 => settings.options.trace = value,
                13 => settings.options.subagents_enabled = value,
                _ => {}
            }
        }
    }
}

pub(super) fn handle_session_settings_key(
    state: &mut rivo_tui::AppState,
    key: crossterm::event::KeyEvent,
) {
    use crossterm::event::{KeyCode, KeyModifiers};
    let mode = state
        .session_settings
        .as_ref()
        .map(|s| s.mode)
        .unwrap_or_default();
    match mode {
        rivo_tui::SessionSettingsMode::Browse => match key.code {
            KeyCode::Up => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.move_spatial(rivo_tui::SessionSettingsDirection::Up);
                }
            }
            KeyCode::Down => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.move_spatial(rivo_tui::SessionSettingsDirection::Down);
                }
            }
            KeyCode::Left => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.move_spatial(rivo_tui::SessionSettingsDirection::Left);
                }
            }
            KeyCode::Right => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.move_spatial(rivo_tui::SessionSettingsDirection::Right);
                }
            }
            KeyCode::Tab => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.cycle_field(1);
                }
            }
            KeyCode::BackTab => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.cycle_field(-1);
                }
            }
            KeyCode::Char(' ') => toggle_browse_session_setting(state),
            KeyCode::Enter => begin_session_setting_edit(state),
            KeyCode::Esc => state.close_session_settings(),
            _ => {}
        },
        rivo_tui::SessionSettingsMode::EditField => match key.code {
            KeyCode::Up | KeyCode::Left => cycle_session_setting_candidate(state, -1),
            KeyCode::Down | KeyCode::Right => cycle_session_setting_candidate(state, 1),
            KeyCode::Enter => commit_session_setting(state),
            KeyCode::Esc => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.cancel_edit();
                }
            }
            _ => {}
        },
        rivo_tui::SessionSettingsMode::EditText => match key.code {
            KeyCode::Left => move_session_text_cursor(state, false),
            KeyCode::Right => move_session_text_cursor(state, true),
            KeyCode::Backspace => backspace_session_text(state),
            KeyCode::Char(ch)
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
            {
                insert_session_text(state, &ch.to_string())
            }
            KeyCode::Enter => commit_session_setting(state),
            KeyCode::Esc => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.cancel_edit();
                }
            }
            _ => {}
        },
        rivo_tui::SessionSettingsMode::MultiSelect => match key.code {
            KeyCode::Up | KeyCode::Left => move_session_multi(state, -1),
            KeyCode::Down | KeyCode::Right => move_session_multi(state, 1),
            KeyCode::Char(' ') => toggle_session_multi(state),
            KeyCode::Enter => commit_session_setting(state),
            KeyCode::Esc => {
                if let Some(s) = state.session_settings.as_mut() {
                    s.cancel_edit();
                }
            }
            _ => {}
        },
    }
}

/// Routes a key to the topmost visible TUI layer. `None` means there is no
/// overlay and the focused pane may handle it; every visible overlay consumes
/// every other key so input cannot leak to the background.
pub(super) fn dispatch_overlay_key(
    state: &mut rivo_tui::AppState,
    key: crossterm::event::KeyCode,
) -> Option<OverlayInputAction> {
    use crossterm::event::KeyCode;

    let overlay = state.active_overlay()?;
    let action = match overlay {
        rivo_tui::ActiveOverlay::Interaction => {
            let interaction = state
                .interaction
                .as_mut()
                .expect("active interaction overlay");
            let option_count = interaction.request.options.len();
            match key {
                KeyCode::PageUp => state.overlay_scroll = state.overlay_scroll.saturating_sub(8),
                KeyCode::PageDown => state.overlay_scroll = state.overlay_scroll.saturating_add(8),
                KeyCode::Up => interaction.selected = interaction.selected.saturating_sub(1),
                KeyCode::Down => {
                    if option_count > 0 {
                        interaction.selected = (interaction.selected + 1).min(option_count - 1);
                    }
                }
                KeyCode::Char(ch) if ('1'..='9').contains(&ch) => {
                    let index = (ch as usize).saturating_sub('1' as usize);
                    if index < option_count {
                        interaction.selected = index;
                    }
                }
                KeyCode::Backspace if interaction.request.allow_freeform => {
                    interaction.freeform.pop();
                }
                KeyCode::Enter => {
                    let value = interaction
                        .request
                        .options
                        .get(interaction.selected)
                        .map(|option| option.id.clone())
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| interaction.freeform.clone());
                    if value.trim().is_empty() {
                        state.notice = tui_text(
                            state,
                            "notice-interaction-select-or-input",
                            "请先选择选项或输入内容",
                        );
                    } else {
                        return Some(OverlayInputAction::RespondInteraction {
                            request_id: interaction.request.request_id.clone(),
                            value,
                        });
                    }
                }
                KeyCode::Esc => {
                    state.notice = tui_text(
                        state,
                        "notice-interaction-response-required",
                        "Interaction 仍需明确响应",
                    )
                }
                KeyCode::Char(ch) if interaction.request.allow_freeform => {
                    interaction.freeform.push(ch)
                }
                _ => {}
            }
            OverlayInputAction::Consumed
        }
        rivo_tui::ActiveOverlay::Confirmation => match key {
            KeyCode::PageUp => {
                state.overlay_scroll = state.overlay_scroll.saturating_sub(8);
                OverlayInputAction::Consumed
            }
            KeyCode::PageDown => {
                state.overlay_scroll = state.overlay_scroll.saturating_add(8);
                OverlayInputAction::Consumed
            }
            KeyCode::Up => {
                state.overlay_scroll = state.overlay_scroll.saturating_sub(1);
                OverlayInputAction::Consumed
            }
            KeyCode::Down => {
                state.overlay_scroll = state.overlay_scroll.saturating_add(1);
                OverlayInputAction::Consumed
            }
            KeyCode::Char('y') | KeyCode::Char('a') | KeyCode::Char('n') | KeyCode::Esc => {
                if key == KeyCode::Char('a') && !state.pending_session_scope_available {
                    state.notice = tui_text(
                        state,
                        "notice-session-approval-unsupported",
                        "当前确认不支持本会话授权；请使用 y 或 n",
                    );
                    return Some(OverlayInputAction::Consumed);
                }
                let allow = matches!(key, KeyCode::Char('y' | 'a'));
                let reason = (key == KeyCode::Esc).then(|| "Esc 拒绝确认".into());
                if let Some(request_id) = state.pending_request_id.clone() {
                    OverlayInputAction::Confirm {
                        request_id,
                        allow,
                        reason,
                        scope: if key == KeyCode::Char('a') {
                            ApprovalScope::Session
                        } else {
                            ApprovalScope::Once
                        },
                    }
                } else if let Some((candidate_id, body_sha256)) =
                    state.pending_memory_candidate.clone()
                {
                    OverlayInputAction::ConfirmMemory {
                        candidate_id,
                        body_sha256,
                        allow,
                    }
                } else {
                    OverlayInputAction::Consumed
                }
            }
            _ => OverlayInputAction::Consumed,
        },
        rivo_tui::ActiveOverlay::DiagnosticDetail => {
            match key {
                KeyCode::PageUp => state.overlay_scroll = state.overlay_scroll.saturating_sub(8),
                KeyCode::PageDown => state.overlay_scroll = state.overlay_scroll.saturating_add(8),
                KeyCode::Up => state.overlay_scroll = state.overlay_scroll.saturating_sub(1),
                KeyCode::Down => state.overlay_scroll = state.overlay_scroll.saturating_add(1),
                KeyCode::Enter | KeyCode::Esc => state.diagnostic_detail_open = false,
                KeyCode::Char('r') => {
                    if let Some(step_id) = state.last_retry_step_id.clone() {
                        return Some(OverlayInputAction::RetryStep(step_id));
                    }
                    state.notice = tui_text(state, "error-no-retry-step", "当前错误没有可重试步骤");
                }
                _ => {}
            }
            OverlayInputAction::Consumed
        }
        rivo_tui::ActiveOverlay::Help => {
            match key {
                KeyCode::PageUp => state.overlay_scroll = state.overlay_scroll.saturating_sub(8),
                KeyCode::PageDown => state.overlay_scroll = state.overlay_scroll.saturating_add(8),
                KeyCode::Up => state.overlay_scroll = state.overlay_scroll.saturating_sub(1),
                KeyCode::Down => state.overlay_scroll = state.overlay_scroll.saturating_add(1),
                KeyCode::Esc | KeyCode::Char('?') => state.help_overlay = false,
                _ => {}
            }
            OverlayInputAction::Consumed
        }
        rivo_tui::ActiveOverlay::CommandPalette => {
            match key {
                KeyCode::Up => state.move_command_selection(-1),
                KeyCode::Down => state.move_command_selection(1),
                KeyCode::Tab => state.complete_command(),
                KeyCode::Enter => {
                    let text = std::mem::take(&mut state.command_input);
                    state.toggle_command_palette();
                    if !text.trim().is_empty() {
                        return Some(OverlayInputAction::RunCommand(format!("/{text}")));
                    }
                }
                KeyCode::Esc => state.toggle_command_palette(),
                KeyCode::Backspace => state.backspace_command_input(),
                KeyCode::Char(ch) => state.push_command_input(&ch.to_string()),
                _ => {}
            }
            OverlayInputAction::Consumed
        }
        rivo_tui::ActiveOverlay::SessionSettings => {
            handle_session_settings_key(
                state,
                crossterm::event::KeyEvent::new(key, crossterm::event::KeyModifiers::NONE),
            );
            OverlayInputAction::Consumed
        }
        rivo_tui::ActiveOverlay::WorkspaceSelector => match key {
            KeyCode::Up => {
                if let Some(selector) = state.workspace_selector.as_mut() {
                    selector.move_selection(-1);
                }
                OverlayInputAction::Consumed
            }
            KeyCode::Down => {
                if let Some(selector) = state.workspace_selector.as_mut() {
                    selector.move_selection(1);
                }
                OverlayInputAction::Consumed
            }
            KeyCode::Enter => state
                .workspace_selector
                .as_ref()
                .and_then(|selector| selector.selected_workspace())
                .map(|workspace| {
                    OverlayInputAction::SelectWorkspace(PathBuf::from(&workspace.root_path))
                })
                .unwrap_or(OverlayInputAction::Consumed),
            KeyCode::Esc => {
                state.close_workspace_selector();
                OverlayInputAction::Consumed
            }
            _ => OverlayInputAction::Consumed,
        },
    };
    Some(action)
}

pub(super) async fn rebind_tui_session(
    control: TuiControl,
    config: &mut ResolvedConfig,
    session: &mut Arc<Session>,
    sender: &mut rivo_session::IntentSender,
    events: &mut rivo_session::SessionEventStream,
    state: &mut rivo_tui::AppState,
) -> anyhow::Result<()> {
    let mut effective_config = if let Some(selection) = state.selection.clone() {
        config.with_model_selection(selection)?
    } else {
        config.clone()
    };
    effective_config.capability_profile = state.turn_options.capability_profile;
    effective_config.policy_profile = state.turn_options.policy_profile;
    let next = match control {
        TuiControl::None | TuiControl::Exit => return Ok(()),
        TuiControl::NewSession => Session::connect(effective_config)?,
        TuiControl::ResumeSession(id) => Session::resume(effective_config, id)?,
        TuiControl::SwitchWorkspace(path) => {
            effective_config.workspace = path;
            Session::connect(effective_config)?
        }
    };
    *session = Arc::new(next);
    let (next_sender, next_events) = session.clone().channel();
    *sender = next_sender;
    *events = next_events;
    state.history = session
        .history_scoped_async()
        .await?
        .into_iter()
        .map(|summary| rivo_tui::HistoryEntry {
            session_id: summary.session_id,
            created_at: summary.created_at,
            task_summary: summary.task_summary,
            expiration_reason: summary.expiration_reason,
            event_count: summary.event_count,
            message_count: summary.message_count,
            expired: summary.expired,
        })
        .collect();
    state.normalize_history_selection();
    state.answer.clear();
    state.conversation.clear();
    state.active_assistant_block = None;
    state.tools.clear();
    state.trace.clear();
    state.evidence.clear();
    for event in session.replay_events_async(session.session_id()).await? {
        state.reduce(event);
    }
    sender
        .send(Intent::SetTurnOptions {
            options: state.turn_options.clone(),
        })
        .await
        .context("恢复会话后设置 Turn options 失败")?;
    let messages = session.replay_messages_async(session.session_id()).await?;
    state.conversation.clear();
    state.answer.clear();
    state.active_assistant_block = None;
    for message in messages {
        state.conversation.push(rivo_tui::ConversationBlock {
            id: state.conversation.len(),
            role: message.role,
            text: message.body.clone(),
            collapsed: false,
        });
        if state
            .conversation
            .last()
            .is_some_and(|block| block.role == "assistant")
        {
            state.answer = message.body;
        }
    }
    state.selected_conversation = state.conversation.len().saturating_sub(1);
    state.follow_bottom = true;
    state.diagnostics = session
        .diagnostics_async(Some(session.session_id()), 128)
        .await?
        .into_iter()
        .map(|entry| rivo_tui::DiagnosticRecord {
            stage: entry.stage,
            code: entry.code,
            retryable: entry.retryable,
            recovery: "查看完整会话事件或重试".into(),
            message: entry.summary.clone(),
            cause: entry.summary,
        })
        .collect();
    let workspace = session.workspace_async().await?;
    state.workspace_name = workspace.as_ref().map(|value| value.display_name.clone());
    state.workspace_root = Some(session.workspace_path().display().to_string());
    config.workspace = session.workspace_path().to_path_buf();
    state.notice = tui_text_with(
        state,
        "notice-session-switched",
        &format!("已切换会话 {}", session.session_id()),
        &[("id", session.session_id().to_owned())],
    );
    state.session_id = Some(session.session_id().to_owned());
    state.turn_phase = rivo_tui::TurnPhase::Idle;
    Ok(())
}

#[cfg(test)]
pub(super) async fn handle_tui_command(
    state: &mut rivo_tui::AppState,
    sender: &rivo_session::IntentSender,
    session: Option<&Session>,
    input: &str,
) -> TuiControl {
    handle_tui_command_with_language(state, sender, session, None, input).await
}

pub(super) async fn handle_tui_command_with_language(
    state: &mut rivo_tui::AppState,
    sender: &rivo_session::IntentSender,
    session: Option<&Session>,
    mut language_runtime: Option<&mut TuiLanguageRuntime>,
    input: &str,
) -> TuiControl {
    if let Some(session) = session {
        let _ = session
            .record_ui_audit_async(None, "command", serde_json::json!({"input": input}))
            .await;
    }
    let normalized = if input.starts_with('/') && !input.starts_with("/model") {
        format!(":{}", &input[1..])
    } else {
        input.to_owned()
    };
    let parts = normalized.split_whitespace().collect::<Vec<_>>();
    if !matches!(parts.as_slice(), [":sessions", "delete", _]) {
        state.pending_history_action = None;
    }
    match parts.as_slice() {
        [":help"] => {
            state.notice = tui_text(state, "help-body", "/exit /cancel /retry /sessions /new /errors /permissions /language /settings /provider /model /network /browser /mcp /a2a /subagents /trace /memory").to_owned()
        }
        [":language"] => {
            state.notice = match state.current_language.as_deref() {
                Some(current) => tui_text_with(state, "notice-language-catalog-status", "当前 UI catalog={$current}；可选: {$available}", &[("current", current.to_owned()), ("available", state.available_languages.join(", "))]),
                None => tui_text(state, "error-language-runtime-missing", "当前 TUI 未初始化语言 catalog"),
            };
        }
        [":language", "reload"] => match language_runtime.as_mut() {
            Some(runtime) => match runtime.reload(state) {
                Ok(()) => {
                    let locale = state.current_language.as_deref().unwrap_or("en-US");
                    state.turn_options.locale = state
                        .current_language
                        .clone()
                        .unwrap_or_else(|| "en-US".into());
                    let _ = sender.try_send(Intent::SetSessionLocale {
                        locale: state.turn_options.locale.clone(),
                    });
                    state.notice = format!("{}={locale}", tui_text(state, "language-reloaded", "Language reloaded"));
                }
                Err(error) => state.notice = format!("{}: {error}", tui_text(state, "error-language-reload-failed", "Could not reload language")),
            },
            None => state.notice = tui_text(state, "error-language-runtime-missing", "Language runtime is unavailable").to_owned(),
        },
        [":language", locale] => match language_runtime.as_mut() {
            Some(runtime) => match runtime.switch_to(state, locale) {
                Ok(()) => {
                    state.turn_options.locale = state
                        .current_language
                        .clone()
                        .unwrap_or_else(|| "en-US".into());
                    let _ = sender.try_send(Intent::SetSessionLocale {
                        locale: state.turn_options.locale.clone(),
                    });
                    state.notice = format!("{}={locale}", tui_text(state, "language-switched", "Language switched"));
                }
                Err(error) => state.notice = format!("{}: {error}", tui_text(state, "error-language-switch-failed", "Could not switch language")),
            },
            None => state.notice = tui_text(state, "error-language-runtime-missing", "Language runtime is unavailable").to_owned(),
        },
        [":exit"] | [":quit"] => {
            if matches!(
                state.turn_phase,
                rivo_tui::TurnPhase::Running
                    | rivo_tui::TurnPhase::WaitingConfirmation
                    | rivo_tui::TurnPhase::Cancelling
            ) {
                let _ = sender.send(Intent::CancelTurn).await;
                state.notice = tui_text(state, "notice-tui-cancel-exit", "正在取消当前 Turn，请收到终态后再次执行 /exit 退出");
            } else {
                return TuiControl::Exit;
            }
        }
        [":goal", "status"] | [":goal"] => { let _ = sender.send(Intent::GetGoal).await; }
        [":goal", "pause"] => { let _ = sender.send(Intent::PauseGoal).await; }
        [":goal", "resume"] => { let _ = sender.send(Intent::ResumeGoal).await; }
        [":goal", "clear"] => { let _ = sender.send(Intent::ClearGoal).await; }
        [":goal", objective @ ..] if !objective.is_empty() => {
            let _ = sender.send(Intent::SetGoal { objective: objective.join(" "), budget: 20 }).await;
        }
        [":errors"] => { state.sidebar = rivo_tui::SidebarView::Errors; state.focus = rivo_tui::FocusTarget::Drawer; }
        [":errors", "clear"] => {
            match match session {
                Some(session) => session.clear_diagnostics_async().await.map(Some),
                None => Ok(None),
            } {
                Ok(_) => { state.diagnostics.clear(); state.selected_diagnostic = 0; state.notice = tui_text(state, "notice-diagnostics-cleared", "已清空本机诊断记录"); }
                Err(error) => state.notice = tui_text_with(state, "error-diagnostics-clear", &format!("清空诊断失败: {error}"), &[("error", error.to_string())]),
            }
        }
        [":errors", filter] => {
            state.diagnostic_filter = (*filter).into();
            state.sidebar = rivo_tui::SidebarView::Errors;
            state.focus = rivo_tui::FocusTarget::Drawer;
            state.notice = tui_text_with(state, "notice-error-filter", &format!("错误筛选: {filter}"), &[("filter", (*filter).to_owned())]);
        }
        [":permissions"] => {
            state.notice = match match session {
                Some(session) => session.session_permissions_async().await.map(Some),
                None => Ok(None),
            } {
                Ok(Some(grants)) if grants.is_empty() => tui_text(state, "notice-no-persistent-grants", "当前会话没有持久授权"),
                Ok(Some(grants)) => tui_text_with(state, "notice-persistent-grants", "当前会话授权: {$grants}", &[("grants", grants.join(", "))]),
                Ok(None) => tui_text(state, "notice-persistent-history-disabled", "当前会话未启用持久历史"),
                Err(error) => tui_text_with(state, "error-diagnostics-clear", &format!("读取会话授权失败: {error}"), &[("error", error.to_string())]),
            };
        }
        [":permissions", "clear"] => {
            state.notice = match match session {
                Some(session) => session.clear_session_permissions_async().await.map(Some),
                None => Ok(None),
            } {
                Ok(Some(count)) => tui_text_with(state, "notice-revoke-grants", &format!("已撤销 {count} 项会话授权"), &[("count", count.to_string())]),
                Ok(None) => tui_text(state, "notice-persistent-history-disabled", "当前会话未启用持久历史"),
                Err(error) => tui_text_with(state, "error-diagnostics-clear", &format!("撤销会话授权失败: {error}"), &[("error", error.to_string())]),
            };
        }
        [":new"] => {
            if matches!(state.turn_phase, rivo_tui::TurnPhase::Running | rivo_tui::TurnPhase::WaitingConfirmation | rivo_tui::TurnPhase::Cancelling) {
                state.notice = tui_text(state, "notice-turn-cancel-first", "当前 Turn 尚未结束；请先 /cancel，收到终态后再新建会话");
            } else { return TuiControl::NewSession; }
        }
        [":workspace"] | [":workspace", "list"] => {
            match session {
                Some(session) => match session.workspaces_async().await {
                    Ok(workspaces) if workspaces.is_empty() => state.notice = tui_text(state, "notice-workspace-empty", "暂无 Workspace"),
                    Ok(workspaces) => {
                        let choices = workspaces
                            .into_iter()
                            .map(|workspace| rivo_tui::WorkspaceChoice {
                                id: workspace.id,
                                display_name: workspace.display_name,
                                root_path: workspace.workspace_root,
                                is_default: workspace.is_default,
                            })
                            .collect();
                        state.open_workspace_selector(choices);
                    }
                    Err(error) => state.notice = tui_text_with(state, "error-workspace-read", &format!("读取 Workspace 失败: {error}"), &[("error", error.to_string())]),
                },
                None => state.notice = tui_text(state, "notice-session-not-ready", "会话尚未就绪"),
            }
        }
        [":workspace", "open", reference] => {
            if matches!(state.turn_phase, rivo_tui::TurnPhase::Running | rivo_tui::TurnPhase::WaitingConfirmation | rivo_tui::TurnPhase::Cancelling) {
                state.notice = tui_text(state, "notice-turn-cancel-first", "当前 Turn 尚未结束；请先 /cancel 后切换 Workspace");
            } else if let Some(session) = session {
                let reference = (*reference).to_owned();
                match session.workspaces_async().await {
                    Ok(workspaces) => {
                        let path = workspaces.into_iter().find(|workspace| workspace.id == reference).map(|workspace| PathBuf::from(workspace.workspace_root)).unwrap_or_else(|| PathBuf::from(&reference));
                        return TuiControl::SwitchWorkspace(path);
                    }
                    Err(error) => state.notice = tui_text_with(state, "error-workspace-read", &format!("读取 Workspace 失败: {error}"), &[("error", error.to_string())]),
                }
            } else {
                state.notice = tui_text(state, "notice-session-not-ready", "会话尚未就绪");
            }
        }
        [":sessions", "resume", id] => {
            if matches!(state.turn_phase, rivo_tui::TurnPhase::Running | rivo_tui::TurnPhase::WaitingConfirmation | rivo_tui::TurnPhase::Cancelling) {
                state.notice = tui_text(state, "notice-turn-cancel-first", "当前 Turn 尚未结束；请先 /cancel 后恢复历史会话");
            } else { return TuiControl::ResumeSession((*id).into()); }
        }
        [":sessions", "delete", id] => {
            if state.session_id.as_deref() == Some(*id) {
                state.notice = tui_text(state, "error-history-expired-delete", "不能删除当前正在使用的会话；请先恢复另一会话或退出 TUI");
            } else if !state.confirm_history_action(
                rivo_tui::HistoryDestructiveAction::Delete((*id).into()),
            ) {
                state.notice = tui_text_with(state, "notice-session-delete-confirm", &format!("将永久删除历史会话 {id}。请再次输入 /sessions delete {id} 确认；可按 Esc 或执行其他删除命令取消。"), &[("id", (*id).to_owned())]);
            } else {
                match delete_history_session_async((*id).into()).await {
                    Ok(()) => {
                        state.history.retain(|entry| entry.session_id != *id);
                        state.normalize_history_selection();
                        state.notice = tui_text_with(state, "notice-session-deleted", &format!("已删除历史会话 {id}"), &[("id", (*id).to_owned())]);
                    }
                    Err(error) => state.notice = tui_text_with(state, "error-session-delete", &format!("删除历史会话失败: {error}"), &[("error", error.to_string())]),
                }
            }
        }
        [":sessions"] => {
            state.sidebar = rivo_tui::SidebarView::History;
            state.focus = rivo_tui::FocusTarget::Drawer;
            state.notice = tui_text(state, "notice-history-help", "历史：↑/↓ 选择，Enter 恢复，Delete 删除（需再次确认），/new 新建会话");
        }
        [":settings"] => { state.open_session_settings(); }
        [":provider"] => {
            if state.session_settings.is_none() {
                state.open_session_settings();
            }
            if let Some(settings) = state.session_settings.as_mut() {
                settings.field = 2;
                let current = state.selection.as_ref().and_then(|selection| selection.provider.explicit_id()).unwrap_or("Auto");
                state.notice = tui_text_with(state, "notice-provider-settings-open", &format!("当前 provider={current}；已打开 Session Settings"), &[("provider", current.to_owned())]);
            }
        }
        [":provider", name] => {
            let Some(session) = session else {
                state.notice = tui_text(state, "error-route-not-ready", "会话尚未就绪，无法校验路由");
                return TuiControl::None;
            };
            if let Some(mut selection) = state.selection.clone() {
                selection.provider = if name.eq_ignore_ascii_case("auto") {
                    ProviderSelection::Auto
                } else {
                    ProviderSelection::Explicit { provider_id: (*name).into() }
                };
                match session.validate_route_selection(&selection) {
                    Ok(()) => {
                        let _ = sender.send(Intent::SelectModel { selection }).await;
                        state.notice = tui_text_with(state, "notice-provider-switching", &format!("正在切换 Provider: {name}"), &[("provider", (*name).to_owned())]);
                    }
                    Err(error) => state.notice = error.to_string(),
                }
            } else {
                state.notice = tui_text(state, "notice-model-required", "请先选择模型");
            }
        }
        ["/model"] => {
            if state.session_settings.is_none() {
                state.open_session_settings();
            }
            if let Some(settings) = state.session_settings.as_mut() {
                settings.field = 1;
                let models = state.catalog_models.iter().map(|model| model.id.clone()).collect::<Vec<_>>();
                state.notice = tui_text_with(state, "notice-model-settings-open", &format!("当前 model={}；已打开 Session Settings；可选: {}", state.model.as_deref().unwrap_or("未配置"), models.join(", ")), &[("model", state.model.as_deref().unwrap_or("未配置").to_owned()), ("models", models.join(", "))]);
            }
        }
        ["/model", model] => {
            let Some(session) = session else {
                state.notice = tui_text(state, "error-route-not-ready", "会话尚未就绪，无法校验路由");
                return TuiControl::None;
            };
            if let Some(entry) = state.catalog_models.iter().find(|entry| entry.id == *model) {
                let selection = ModelSelection {
                    vendor: entry.vendor.clone(),
                    model: entry.id.clone(),
                    provider: state.selection.as_ref().map(|s| s.provider.clone()).unwrap_or_default(),
                };
                match session.validate_route_selection(&selection) {
                    Ok(()) => {
                        let _ = sender.send(Intent::SelectModel { selection }).await;
                        state.notice = tui_text_with(state, "notice-model-switching", &format!("正在切换模型: {model}"), &[("model", (*model).to_owned())]);
                    }
                    Err(error) => state.notice = error.to_string(),
                }
            } else {
                state.notice = tui_text(state, "error-model-invalid", "模型不在有效目录中");
            }
        }
        [":cancel"] => {
            let _ = sender.send(Intent::CancelTurn).await;
        }
        [":retry"] => {
            if let Some(step_id) = state.last_retry_step_id.clone() {
                let _ = sender.send(Intent::RetryStep { step_id }).await;
            } else {
                state.notice = tui_text(state, "notice-no-retry", "没有可重试步骤");
            }
        }
        [":network", "on"] | [":network", "off"] => {
            state.turn_options.network = parts[1] == "on";
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text_with(state, "notice-network-state", &format!("当前 Turn network={}", state.turn_options.network), &[("enabled", state.turn_options.network.to_string())]);
        }
        [":browser", "on"] | [":browser", "off"] => {
            state.turn_options.browser = parts[1] == "on";
            let _ = sender.send(Intent::SetTurnOptions { options: state.turn_options.clone() }).await;
            state.notice = tui_text_with(state, "notice-browser-state", &format!("当前 Turn browser={}; 页面内容不会写入会话历史", state.turn_options.browser), &[("enabled", state.turn_options.browser.to_string())]);
        }
        [":browser", "status"] | [":browser"] => {
            state.notice = tui_text_with(state, "notice-browser-status", &format!("当前 Turn browser={}; 浏览器需由用户以专用 CDP Profile 启动", state.turn_options.browser), &[("enabled", state.turn_options.browser.to_string())]);
        }
        [":mcp", "off"] => {
            state.turn_options.mcp_servers.clear();
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text(state, "notice-mcp-disabled", "当前 Turn MCP 已关闭");
        }
        [":mcp", server] => {
            if !state.available_mcp_servers.iter().any(|name| name == server) {
                let available = if state.available_mcp_servers.is_empty() {
                    "无；请先配置并启用 MCP server".into()
                } else {
                    state.available_mcp_servers.join(", ")
                };
                state.notice = tui_text_with(state, "notice-mcp-server-disabled", &format!("MCP server 未配置或未启用: {server}；可选: {available}"), &[("server", (*server).to_owned()), ("available", available)]);
            } else {
                state.turn_options.mcp_servers = vec![(*server).into()];
                let _ = sender
                    .send(Intent::SetTurnOptions {
                        options: state.turn_options.clone(),
                    })
                    .await;
                state.notice = tui_text_with(state, "notice-mcp-server-selected", &format!("当前 Turn MCP server={server}"), &[("server", (*server).to_owned())]);
            }
        }
        [":a2a", "off"] => {
            state.turn_options.a2a_peers.clear();
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text(state, "notice-a2a-cleared", "当前 Turn A2A peer 已清空");
        }
        [":a2a", peer_id] => {
            state.turn_options.a2a_peers.insert((*peer_id).into());
            if let Some(session) = session {
                if let Err(error) = session.validate_a2a_selection_async(&state.turn_options).await {
                    state.turn_options.a2a_peers.remove(*peer_id);
                    state.notice = tui_text_with(state, "error-a2a-selection", &format!("A2A peer 不可选择: {error}"), &[("error", error.to_string())]);
                    return TuiControl::None;
                }
            }
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text_with(state, "notice-a2a-selected", &format!("当前 Turn 已选择 A2A peer={peer_id}"), &[("peer", (*peer_id).to_owned())]);
        }
        [":memory"] => {
            state.sidebar = rivo_tui::SidebarView::Evidence;
            state.notice = tui_text(state, "notice-memory-next-turn", "记忆候选通过事件确认；召回仅作用于下一 Turn");
        }
        [":memory", "on"] | [":memory", "off"] => {
            state.turn_options.memory_recall = parts[1] == "on";
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text_with(state, "notice-memory-state", &format!("当前 Turn memory_recall={}", state.turn_options.memory_recall), &[ ("enabled", state.turn_options.memory_recall.to_string()) ]);
        }
        [":memory", "delete", memory_id] => {
            let _ = sender
                .send(Intent::DeleteMemory {
                    memory_id: (*memory_id).into(),
                })
                .await;
            state.notice = tui_text_with(state, "notice-memory-delete", &format!("请求删除记忆: {memory_id}"), &[("id", (*memory_id).to_owned())]);
        }
        [":subagents", "on"] | [":subagents", "off"] => {
            state.turn_options.subagents_enabled = parts[1] == "on";
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text_with(state, "notice-subagents-state", &format!("当前 Turn subagents={}", state.turn_options.subagents_enabled), &[ ("enabled", state.turn_options.subagents_enabled.to_string()) ]);
        }
        [":subagents", "max", value] => match value.parse::<usize>() {
            Ok(max_subagents) if max_subagents > 0 => {
                state.turn_options.max_subagents = max_subagents;
                let _ = sender
                    .send(Intent::SetTurnOptions {
                        options: state.turn_options.clone(),
                    })
                    .await;
                state.notice = tui_text_with(state, "notice-subagents-max", &format!("当前 Turn max_subagents={max_subagents}"), &[("max", max_subagents.to_string())]);
            }
            _ => state.notice = tui_text(state, "error-subagents-positive", "子代理并发数必须是正整数"),
        },
        [":subagents"] => {
            state.notice = tui_text_with(state, "notice-subagents-status", "当前 Turn subagents={$enabled}，max_subagents={$max}", &[("enabled", state.turn_options.subagents_enabled.to_string()), ("max", state.turn_options.max_subagents.to_string())]);
        }
        [":trace"] => {
            state.turn_options.trace = !state.turn_options.trace;
            state.sidebar = rivo_tui::SidebarView::Trace;
            let _ = sender
                .send(Intent::SetTurnOptions {
                    options: state.turn_options.clone(),
                })
                .await;
            state.notice = tui_text_with(state, "notice-trace-state", &format!("当前 Turn trace={}", state.turn_options.trace), &[("enabled", state.turn_options.trace.to_string())]);
        }
        _ => state.notice = tui_text(state, "notice-unknown-command-help", "未知命令，使用 /help 查看帮助"),
    }
    TuiControl::None
}

pub(super) fn parse_capability(value: &str) -> Result<CapabilityProfile, String> {
    value.parse()
}

pub(super) fn parse_mcp_toolset(value: &str) -> Result<String, String> {
    let Some((server, toolset)) = value.split_once('/') else {
        return Err("MCP toolset 格式必须为 <server>/<toolset>".into());
    };
    if server.trim().is_empty() || toolset.trim().is_empty() || toolset.contains('/') {
        return Err("MCP toolset 格式必须为 <server>/<toolset>".into());
    }
    Ok(value.into())
}

pub(super) fn collect_mcp_toolsets(
    values: &[String],
) -> anyhow::Result<BTreeMap<String, BTreeSet<String>>> {
    let mut result = BTreeMap::<String, BTreeSet<String>>::new();
    for value in values {
        let (server, toolset) = value
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("MCP toolset 格式必须为 <server>/<toolset>"))?;
        result
            .entry(server.into())
            .or_default()
            .insert(toolset.into());
    }
    Ok(result)
}

pub(super) fn parse_policy(value: &str) -> Result<PolicyProfile, String> {
    value.parse()
}

pub(super) fn parse_reasoning_effort(value: &str) -> Result<ReasoningEffort, String> {
    match value {
        "default" | "provider_default" => Ok(ReasoningEffort::ProviderDefault),
        "low" => Ok(ReasoningEffort::Low),
        "medium" => Ok(ReasoningEffort::Medium),
        "high" => Ok(ReasoningEffort::High),
        _ => Err(format!("不支持的 reasoning effort: {value}")),
    }
}

pub(super) fn parse_supported_reasoning_efforts(
    value: &str,
) -> Result<BTreeSet<ReasoningEffort>, String> {
    let mut efforts = BTreeSet::new();
    for item in value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        efforts.insert(parse_reasoning_effort(item)?);
    }
    efforts.remove(&ReasoningEffort::ProviderDefault);
    Ok(efforts)
}
