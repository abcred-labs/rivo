use super::*;

pub(super) async fn run_a2a_command(args: Vec<String>) -> anyhow::Result<()> {
    if print_a2a_help(&args) {
        return Ok(());
    }
    let path = history_database_path()?;
    run_a2a_command_at(&path, args).await
}

pub(super) async fn with_a2a_store<T, F>(path: &std::path::Path, operation: F) -> anyhow::Result<T>
where
    T: Send + 'static,
    F: FnOnce(&rivo_storage::Store) -> anyhow::Result<T> + Send + 'static,
{
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = rivo_storage::Store::open(path)?;
        operation(&store)
    })
    .await
    .context(ui::explicit_text(
        "cli-a2a-storage-worker-interrupted",
        "A2A 本地存储 worker 已中断",
    ))?
}

pub(super) fn provision_a2a_test_materials(args: &[String]) -> anyhow::Result<()> {
    let yes = args.iter().any(|value| value == "--yes");
    let bind = args.windows(2).find(|pair| pair[0] == "--bind").map(|pair| pair[1].clone())
        .context(ui::explicit_text("cli-a2a-provision-usage", "用法: rivo a2a provision --yes --bind <private-ip:port> --server-identity-ref a2a-test-... --issuer-ref a2a-test-..."))?;
    let server_ref = args
        .windows(2)
        .find(|pair| pair[0] == "--server-identity-ref")
        .map(|pair| pair[1].clone())
        .context(ui::explicit_text(
            "cli-a2a-server-identity-missing",
            "缺少 --server-identity-ref",
        ))?;
    let issuer_ref = args
        .windows(2)
        .find(|pair| pair[0] == "--issuer-ref")
        .map(|pair| pair[1].clone())
        .context(ui::explicit_text(
            "cli-a2a-issuer-missing",
            "缺少 --issuer-ref",
        ))?;
    if !yes {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-provision-confirm-required",
                "provision 需要显式 --yes"
            )
        )
    }
    if !server_ref.starts_with("a2a-test-") || !issuer_ref.starts_with("a2a-test-") {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-test-identity-required",
                "provision 只允许 a2a-test- 前缀 identity"
            )
        )
    }
    let address = bind
        .rsplit_once(':')
        .map(|(ip, _)| ip)
        .context(ui::explicit_text(
            "cli-a2a-bind-format-invalid",
            "bind 必须为 IP:port",
        ))?;
    let ip: std::net::IpAddr = address.parse().context(ui::explicit_text(
        "cli-a2a-bind-format-invalid",
        "bind 必须为 IP:port",
    ))?;
    if !is_allowed_bind_address(
        ip,
        std::env::var("RIVO_A2A_LOCAL_TEST").as_deref() == Ok("1"),
    ) {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-bind-address-invalid",
                "bind 必须为 RFC1918/ULA 地址；仅 RIVO_A2A_LOCAL_TEST=1 可使用 loopback"
            )
        )
    }

    let store = KeyringServerMaterialStore;
    if store.load(&server_ref).is_ok() || store.load_client_issuer(&issuer_ref).is_ok() {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-test-identity-exists",
                "测试 identity 已存在；为避免覆盖，请换用新的引用"
            )
        )
    }
    let server_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut server_params = CertificateParams::new(vec![address.to_owned()])?;
    server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let server_cert = server_params.self_signed(&server_key)?;
    let ca_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_cert = ca_params.self_signed(&ca_key)?;
    let material = rivo_a2a_server::ServerTlsMaterial {
        certificate_chain: vec![server_cert.der().clone()],
        private_key: tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(
            server_key.serialize_der(),
        )
        .into(),
        client_ca_certificates: vec![ca_cert.der().clone()],
    };
    let spki = server_spki_sha256(&material).context(ui::explicit_text(
        "cli-a2a-spki-compute-failed",
        "无法从生成的 Server 证书计算 SPKI",
    ))?;
    store
        .save(&server_ref, &material)
        .context(ui::explicit_text(
            "cli-a2a-server-keychain-write-failed",
            "无法写入 Server TLS bundle 到 OS keychain",
        ))?;
    let issuer = rivo_a2a_server::ClientIssuerMaterial {
        certificate: ca_cert.der().clone(),
        private_key: tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(
            ca_key.serialize_der(),
        )
        .into(),
    };
    if let Err(error) = store.save_client_issuer(&issuer_ref, &issuer) {
        let _ = store.delete(&server_ref);
        return Err(anyhow::Error::new(error).context(ui::explicit_text(
            "cli-a2a-client-ca-write-failed",
            "无法写入 profile Client CA 到 OS keychain",
        )));
    }
    println!(
        "provisioned server_identity_ref={} issuer_ref={} bind={} spki_sha256={}",
        server_ref, issuer_ref, bind, spki
    );
    Ok(())
}

/// PSK transport deliberately keeps its TLS leaf and unused compatibility CA
/// in process memory. Unlike the default mTLS path, no keychain material is
/// required or written on Linux/macOS test hosts.
pub(super) fn ephemeral_psk_server_material(
    bind_ip: std::net::IpAddr,
    secret: &rivo_a2a::psk::PskSecret,
) -> anyhow::Result<(
    rivo_a2a_server::ServerTlsMaterial,
    rivo_a2a_server::ClientIssuerMaterial,
)> {
    // The leaf key is deterministically reconstructed from the in-memory PSK
    // and the private bind address. This keeps the SPKI pin stable across a
    // PSK-server restart while neither key material is persisted. A PSK holder
    // can already authenticate as either side, so this adds no new authority.
    let mut transcript = b"rivo-a2a-psk-tls-leaf-v1\0".to_vec();
    transcript.extend_from_slice(bind_ip.to_string().as_bytes());
    let seed = rivo_a2a::psk::derive_session_key(secret, &[0u8; 32], &[0u8; 32], &transcript);
    let server_secret = SecretKey::from_slice(seed.as_ref())
        .map_err(|_| anyhow::anyhow!("PSK TLS seed 无法生成 P-256 身份"))?;
    let server_key = KeyPair::try_from(server_secret.to_pkcs8_der()?.as_bytes())?;
    let mut server_params = CertificateParams::new(vec![bind_ip.to_string()])?;
    server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let server_cert = server_params.self_signed(&server_key)?;
    let issuer_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut issuer_params = CertificateParams::default();
    issuer_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    issuer_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let issuer_cert = issuer_params.self_signed(&issuer_key)?;
    Ok((
        rivo_a2a_server::ServerTlsMaterial {
            certificate_chain: vec![server_cert.der().clone()],
            private_key: tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(
                server_key.serialize_der(),
            )
            .into(),
            client_ca_certificates: vec![issuer_cert.der().clone()],
        },
        rivo_a2a_server::ClientIssuerMaterial {
            certificate: issuer_cert.der().clone(),
            private_key: tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from(
                issuer_key.serialize_der(),
            )
            .into(),
        },
    ))
}

pub(super) fn cleanup_a2a_test_materials(args: &[String]) -> anyhow::Result<()> {
    if !args.iter().any(|value| value == "--yes") {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-cleanup-confirm-required",
                "provision cleanup 需要显式 --yes"
            )
        )
    }
    let store = KeyringServerMaterialStore;
    for flag in ["--server-identity-ref", "--issuer-ref"] {
        let value = args
            .windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
            .context(ui::text_with(
                "cli-a2a-flag-missing",
                &format!("缺少 {flag}"),
                &[("flag", flag.to_owned())],
            ))?;
        if !value.starts_with("a2a-test-") {
            anyhow::bail!(
                "{}",
                ui::explicit_text(
                    "cli-a2a-cleanup-identity-required",
                    "cleanup 只允许 a2a-test- 前缀 identity"
                )
            )
        }
        if flag == "--server-identity-ref" {
            let _ = store.delete(&value);
        } else {
            let _ = store.delete_client_issuer(&value);
        }
    }
    println!(
        "{}",
        ui::text(
            "cli-a2a-test-identities-cleaned",
            "test A2A identities cleaned"
        )
    );
    Ok(())
}

pub(super) fn check_a2a_test_materials(args: &[String]) -> anyhow::Result<()> {
    let server_ref = args
        .windows(2)
        .find(|pair| pair[0] == "--server-identity-ref")
        .map(|pair| pair[1].clone())
        .context(ui::explicit_text(
            "cli-a2a-server-identity-missing",
            "缺少 --server-identity-ref",
        ))?;
    let issuer_ref = args
        .windows(2)
        .find(|pair| pair[0] == "--issuer-ref")
        .map(|pair| pair[1].clone())
        .context(ui::explicit_text(
            "cli-a2a-issuer-missing",
            "缺少 --issuer-ref",
        ))?;
    if !server_ref.starts_with("a2a-test-") || !issuer_ref.starts_with("a2a-test-") {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-check-identity-required",
                "check 只允许 a2a-test- 前缀 identity"
            )
        )
    }
    let store = KeyringServerMaterialStore;
    let tls = store.load(&server_ref).context(ui::explicit_text(
        "cli-a2a-server-keychain-read-failed",
        "无法读取 Server v2 keychain 条目",
    ))?;
    let _issuer = store
        .load_client_issuer(&issuer_ref)
        .context(ui::explicit_text(
            "cli-a2a-client-ca-read-failed",
            "无法读取 Client CA v2 keychain 条目",
        ))?;
    let spki = server_spki_sha256(&tls).context(ui::explicit_text(
        "cli-a2a-spki-parse-failed",
        "Server 证书 SPKI 无法解析",
    ))?;
    println!(
        "keychain_ready server_identity_ref={} issuer_ref={} spki_sha256={}",
        server_ref, issuer_ref, spki
    );
    Ok(())
}

/// A2A 管理只作用于 Server/Client 所在的本机 SQLite 与 OS keychain。它不接受
/// endpoint、证书或 token 的远端覆盖输入；发现和配对另有显式流程。
pub(super) async fn run_a2a_command_at(
    path: &std::path::Path,
    args: Vec<String>,
) -> anyhow::Result<()> {
    if print_a2a_help(&args) {
        return Ok(());
    }
    match args.first().map(String::as_str).unwrap_or("peers") {
        "provision" => {
            if args.get(1).map(String::as_str) == Some("cleanup") {
                cleanup_a2a_test_materials(&args)?;
            } else if args.get(1).map(String::as_str) == Some("check") {
                check_a2a_test_materials(&args)?;
            } else {
                provision_a2a_test_materials(&args)?;
            }
        }
        "discover" => {
            let timeout_seconds = parse_a2a_discovery_timeout(&args)?;
            let candidates = tokio::task::spawn_blocking(move || {
                discover_lan_candidates(std::time::Duration::from_secs(timeout_seconds))
            })
            .await
            .context(ui::explicit_text(
                "cli-a2a-discovery-interrupted",
                "A2A discovery task 已中断",
            ))??;
            for candidate in candidates {
                println!(
                    "{}	name={}	endpoint={}	card={}	spki_sha256={}	expires_unix={}",
                    candidate.candidate_id,
                    candidate.instance_name,
                    candidate.interface_url,
                    candidate.card_url,
                    candidate.spki_sha256,
                    candidate.expires_unix,
                );
            }
        }
        "pair" => {
            let psk_mode = parse_a2a_psk_flags(&args)?;
            let (identity_label, endpoint, spki_sha256) = parse_a2a_pair_args(&args)?;
            if psk_mode {
                let secret = read_a2a_psk_secret()?;
                let card = fetch_agent_card(&endpoint, &spki_sha256).await?;
                let peer_id = psk_peer_id(&endpoint, &card.canonical_sha256)?;
                eprintln!("PSK candidate peer_id={}", peer_id.0);
                let trust = A2aTrustSnapshot {
                    peer_id: peer_id.clone(), interface_url: endpoint.clone(), protocol_binding: "PSK".into(),
                    tenant: None, spki_sha256: spki_sha256.clone(), agent_card_id: card.id.clone(),
                    agent_card_jcs_sha256: card.canonical_sha256.clone(), allowed_skills: card.skills.clone(),
                    spec_revision: SPEC_REVISION.into(), wire_protocol_version: WIRE_PROTOCOL_VERSION.into(),
                    status: A2aTrustState::Trusted, approved_at: utc_now_rfc3339(),
                };
                let transport = PskTransport::new(&trust, secret)?;
                transport.request(&trust, JsonRpcRequest {
                    jsonrpc: "2.0".into(), id: "psk-bootstrap".into(), method: "tasks/get".into(),
                    params: serde_json::json!({"id": "psk-bootstrap"}),
                }).await.map_err(|error| anyhow::anyhow!("PSK bootstrap 被拒绝: {error}"))?;
                with_a2a_store(path, move |store| {
                    Ok(store.save_a2a_peer(&rivo_storage::StoredA2aPeer {
                        snapshot: trust,
                        identity_ref: None,
                    })?)
                })
                .await?;
                println!("paired peer_id={} transport=psk identity_label={identity_label}", peer_id.0);
                return Ok(());
            }
            // Server 在 claim 后才分配不透明 peer ID；此处的 label 仅命名本机
            // keychain identity，绝不能被当成远端身份或写入 trust snapshot。
            let identity_ref = format!("a2a-client-{identity_label}");
            let identities = KeyringA2aIdentityStore;
            let identity = create_client_pairing_identity(&identities, &identity_ref)?;
            let result = async {
                let card = fetch_agent_card(&endpoint, &spki_sha256).await?;
                let pairing = begin_pairing(&endpoint, &spki_sha256, &identity).await?;
                eprintln!(
                    "A2A 配对 request_id={} endpoint={} spki_sha256={} card_sha256={}\nSAS（请与对端本机显示内容逐词比对）：{}",
                    pairing.request_id.0,
                    endpoint,
                    spki_sha256,
                    card.canonical_sha256,
                    pairing.sas_words.join(" "),
                );
                confirm_a2a_sas()?;
                let claim = claim_pairing(&endpoint, &identities, &identity, &pairing).await?;
                let peer_id = claim.peer_id.clone();
                let stored_peer = rivo_storage::StoredA2aPeer {
                    snapshot: A2aTrustSnapshot {
                        peer_id: claim.peer_id, interface_url: endpoint, protocol_binding: "JSONRPC".into(),
                        tenant: None, spki_sha256, agent_card_id: card.id,
                        agent_card_jcs_sha256: card.canonical_sha256, allowed_skills: card.skills,
                        spec_revision: SPEC_REVISION.into(), wire_protocol_version: WIRE_PROTOCOL_VERSION.into(),
                        status: A2aTrustState::Trusted, approved_at: utc_now_rfc3339(),
                    }, identity_ref: Some(identity_ref),
                };
                with_a2a_store(path, move |store| Ok(store.save_a2a_peer(&stored_peer)?)).await?;
                Ok::<A2aPeerId, anyhow::Error>(peer_id)
            }.await;
            if result.is_err() { let _ = identities.delete(&identity.identity_ref); }
            let remote_peer_id = result?;
            println!("paired peer_id={} identity_label={identity_label}", remote_peer_id.0);
        }
        "peers" => {
            if !path.exists() {
                return Ok(());
            }
            let peers = with_a2a_store(path, |store| Ok(store.a2a_peers()?)).await?;
            for peer in peers {
                println!(
                    "{}\tstatus={:?}\tinterface_url={}\tspki_sha256={}\tcard_sha256={}\tskills={}\tidentity_present={}",
                    peer.snapshot.peer_id.0,
                    peer.snapshot.status,
                    peer.snapshot.interface_url,
                    peer.snapshot.spki_sha256,
                    peer.snapshot.agent_card_jcs_sha256,
                    peer.snapshot.allowed_skills.into_iter().collect::<Vec<_>>().join(","),
                    peer.identity_ref.is_some(),
                );
            }
        }
        "inspect" => {
            let peer_id = args
                .get(1)
                .context(ui::explicit_text(
                    "cli-a2a-inspect-usage",
                    "用法: rivo a2a inspect <peer-id>",
                ))?
                .clone();
            let peer = with_a2a_store(path, move |store| {
                Ok(store.a2a_peer(&A2aPeerId(peer_id))?)
            })
            .await?
                .context(ui::explicit_text(
                    "cli-a2a-peer-not-found",
                    "A2A peer 不存在",
                ))?;
            println!("peer_id={}", peer.snapshot.peer_id.0);
            println!("status={:?}", peer.snapshot.status);
            println!("interface_url={}", peer.snapshot.interface_url);
            println!("spki_sha256={}", peer.snapshot.spki_sha256);
            println!("agent_card_jcs_sha256={}", peer.snapshot.agent_card_jcs_sha256);
            println!("protocol_binding={}", peer.snapshot.protocol_binding);
            println!("spec_revision={}", peer.snapshot.spec_revision);
            println!("wire_protocol_version={}", peer.snapshot.wire_protocol_version);
            println!(
                "skills={}",
                peer.snapshot
                    .allowed_skills
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(",")
            );
            println!("identity_present={}", peer.identity_ref.is_some());
        }
        "revoke" => {
            let (peer_id, force) = match args.as_slice() {
                [_, peer_id] => (peer_id, false),
                [_, peer_id, flag] if flag == "--yes" => (peer_id, true),
                _ => anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-a2a-revoke-usage",
                        "用法: rivo a2a revoke <peer-id> [--yes]",
                    )
                ),
            };
            confirm_history_deletion(&format!("撤销本机 A2A peer {peer_id}"), force)?;
            let peer_id = peer_id.clone();
            let revoked_peer_id = peer_id.clone();
            with_a2a_store(path, move |store| {
                revoke_a2a_peer_with_identity(
                    store,
                    &A2aPeerId(revoked_peer_id),
                    &KeyringA2aIdentityStore,
                )
            })
            .await?;
            println!("{}", ui::text_with("cli-a2a-peer-revoked", &format!("revoked {peer_id}"), &[("id", peer_id.clone())]));
        }
        "serve" => {
            let psk_mode = parse_a2a_psk_flags(&args)?;
            let psk_secret = if psk_mode { Some(read_a2a_psk_secret()?) } else { None };
            let (config_path, profile_name) = parse_a2a_serve_args(&args)?;
            let config = A2aServerFileConfig::load_at(&config_path)?;
            let profile = match profile_name {
                Some(name) => config.profile(&name)?,
                None if config.profiles.len() == 1 => &config.profiles[0],
                None => anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-a2a-profile-required",
                        "配置含多个 Server profile；请显式指定 `rivo a2a serve <server-profile> --config <path>`"
                    )
                ),
            };
            let state_path = server_state_path(&config_path, &config);
            let state = ServerStateStore::open(&state_path)?;
            // 先将无法安全恢复的 active task 固定为 FAILED，再恢复 terminal 映射。
            // 不向 Session driver 提供原始输入，因此重启路径没有重放入口。
            let failed = state.recover_unfinished(&profile.profile.name, unix_now())?;
            let expired_pairings = state.expire_pending_pairings_after_restart()?;
            let restored_tasks = state.load_tasks(&profile.profile.name)?;
            let restored_grants = state.load_peer_grants(&profile.profile.name)?;
            let (tls, issuer): (_, Arc<dyn ClientCertificateIssuer>) = if psk_mode {
                let secret = psk_secret
                    .as_ref()
                    .context(ui::explicit_text(
                        "cli-a2a-bootstrap-secret-missing",
                        "PSK Server 缺少仅内存的 bootstrap secret",
                    ))?;
                let (tls, issuer) = ephemeral_psk_server_material(profile.profile.bind.ip(), secret)?;
                (
                    tls,
                    Arc::new(KeyringClientCertificateIssuer::from_material(issuer)),
                )
            } else {
                let materials = KeyringServerMaterialStore;
                (
                    materials.load(&profile.identity_ref).context(ui::explicit_text(
                        "cli-a2a-server-tls-read-failed",
                        "无法从本机 keychain 读取 A2A Server TLS 身份；配置和 SQLite 不接受私钥",
                    ))?,
                    Arc::new(materials.load_client_issuer(&profile.profile.issuer_ref).context(ui::explicit_text(
                        "cli-a2a-client-ca-read-failed",
                        "无法从本机 keychain 读取 profile Client CA；请由本机 owner provisioning",
                    ))?),
                )
            };
            let spki = server_spki_sha256(&tls)?;
            let config_base = config_path.parent().unwrap_or_else(|| std::path::Path::new("."));
            let workspace_aliases = config.workspace_aliases.iter().map(|(alias, path)| {
                let workspace = config_base.join(path).canonicalize().map_err(|_| anyhow::anyhow!(ui::text_with(
                    "cli-a2a-workspace-alias-invalid",
                    &format!("A2A workspace alias 无法解析: {alias}"),
                    &[("alias", alias.clone())],
                )))?;
                Ok::<_, anyhow::Error>((alias.clone(), workspace))
            }).collect::<anyhow::Result<BTreeMap<_, _>>>()?;
            // 普通 Rivo 配置只由 Server 所在本机 owner 读取。ServiceProfile
            // 随后会覆盖 workspace/capability/policy，并收紧 Turn options；远端
            // JSON-RPC 从未参与 ResolvedConfig 的构造。
            let session_config = ResolvedConfig::load(ConfigOverrides::default())?;
            // 使用同一台主机 state DB 的 owner-only queue；审批 CLI 必须另行在
            // 本机交互终端执行，listener 不暴露批准路由。
            let approval_queue = Arc::new(LocalApprovalQueue::open(state_path.clone())?);
            let session_driver = Arc::new(CliInboundSessionDriver::new(
                session_config,
                workspace_aliases,
                Some(approval_queue),
            ));
            let listener = if let Some(secret) = psk_secret {
                A2aHttpsListener::new_psk(
                    A2aServer::restore(profile.profile.clone(), restored_tasks)?,
                    PairingRegistry::from_peer_grants(restored_grants),
                    spki.clone(),
                    tls,
                    issuer,
                    secret,
                )?
            } else {
                A2aHttpsListener::new(
                    A2aServer::restore(profile.profile.clone(), restored_tasks)?,
                    PairingRegistry::from_peer_grants(restored_grants),
                    spki.clone(),
                    tls,
                    issuer,
                )?
            }
            .with_state_store(state)
            .with_session_driver(session_driver)
            .with_instance_control_handler(Arc::new(CliInstanceControlHandler {
                registry: InstanceRegistry::new(registry_path(
                    &std::env::var_os("RIVO_DATA_DIR")
                        .map(PathBuf::from)
                        .or_else(dirs::data_local_dir)
                        .context("无法确定实例数据目录")?,
                )),
            }));
            println!(
                "A2A Server profile={} bind={} transport={} spki_sha256={} recovered_failed_tasks={} expired_pending_pairings={}",
                profile.profile.name,
                profile.profile.bind,
                if psk_mode { "psk" } else { "mtls" },
                spki,
                failed,
                expired_pairings
            );
            Arc::new(listener).serve().await?;
        }
        "pairings" => {
            let (operation, request_id, config_path) = parse_a2a_pairings_args(&args)?;
            let config = A2aServerFileConfig::load_at(&config_path)?;
            let state = ServerStateStore::open(&server_state_path(&config_path, &config))?;
            match operation.as_str() {
                "list" => {
                    for pairing in state.pairing_summaries()? {
                        println!(
                            "request_id={} state={:?} client_public_key_sha256={} expires_unix={}",
                            pairing.request_id.0, pairing.state, pairing.client_public_key_sha256, pairing.expires_unix
                        );
                    }
                }
                "approve" | "reject" => {
                    let request_id = request_id.context("配对 request_id 不能为空")?;
                    confirm_a2a_pairing_decision(&operation, &request_id)?;
                    let next = if operation == "approve" { PairingState::Approved } else { PairingState::Rejected };
                    state.set_pairing_state(&rivo_a2a::A2aRequestId(request_id.clone()), next, unix_now())?;
                    println!("pairing {request_id} {operation}d");
                }
                "revoke" => {
                    let peer_id = request_id.context("peer_id 不能为空")?;
                    confirm_a2a_pairing_decision("revoke", &peer_id)?;
                    let profile_name = match config.profiles.as_slice() {
                        [profile] => profile.profile.name.clone(),
                        _ => anyhow::bail!("配置含多个 Server profile；无法确定 PeerGrant 所属 profile"),
                    };
                    if !state.revoke_peer_grant(&profile_name, &A2aPeerId(peer_id.clone()))? {
                        anyhow::bail!("PeerGrant 不存在或已经撤销");
                    }
                    println!("{}", ui::text_with("cli-a2a-peer-grant-revoked", &format!("peer grant {peer_id} revoked"), &[("id", peer_id.clone())]));
                }
                _ => unreachable!("argument parser only returns frozen operations"),
            }
        }
        "approvals" => {
            let (operation, approval_id, config_path) = parse_a2a_approvals_args(&args)?;
            ensure_local_a2a_owner_terminal()?;
            let config = A2aServerFileConfig::load_at(&config_path)?;
            let state = ServerStateStore::open(&server_state_path(&config_path, &config))?;
            match operation.as_str() {
                "list" => {
                    let approvals = state.pending_local_approvals(unix_now())?;
                    if approvals.is_empty() {
                        println!(
                            "{}",
                            ui::text(
                                "cli-a2a-no-pending-approvals",
                                "没有待本机裁决的 A2A 审批请求",
                            )
                        );
                    }
                    for approval in approvals {
                        println!(
                            "approval_id={} task_id={} peer_id={} skill_id={} turn_id={} request_id={} call_id={} tool={} arguments_sha256={} expires_unix={}\n  summary={}\n  targets={}\n  program={}\n  side_effects={}",
                            approval.approval_id,
                            approval.task_id.0,
                            approval.peer_id.0,
                            approval.skill_id,
                            approval.turn_id,
                            approval.request_id,
                            approval.call_id,
                            approval.tool_name,
                            approval.canonical_args_sha256,
                            approval.expires_unix,
                            approval.arguments_summary,
                            approval.targets.join(","),
                            approval.program.unwrap_or_else(|| "-".into()),
                            approval.side_effects.join(","),
                        );
                    }
                }
                "approve" | "reject" => {
                    let approval_id = approval_id.context("审批 approval_id 不能为空")?;
                    confirm_a2a_approval_decision(&operation, &approval_id)?;
                    state.decide_local_approval(&approval_id, operation == "approve", unix_now())?;
                    println!("{}", ui::text_with("cli-a2a-approval-decided", &format!("approval {approval_id} {operation}d once"), &[("id", approval_id.clone()), ("operation", operation.clone())]));
                }
                _ => unreachable!("argument parser only returns frozen operations"),
            }
        }
        "delegate" => {
            let (peer_id, skill_id, stream) = parse_a2a_delegate_args(&args)?;
            let mut message = String::new();
            std::io::stdin().read_to_string(&mut message)?;
            let psk_mode = args.windows(2).any(|pair| pair[0] == "--transport" && pair[1] == "psk");
            let psk_secret = if psk_mode {
                let (secret_text, body) = message.split_once('\n').context("PSK delegate stdin 第一行必须是 64 字符 secret")?;
                let bytes = hex::decode(secret_text.trim()).context("PSK secret 必须是 64 个 hex 字符")?;
                let secret: [u8; 32] = bytes.try_into().map_err(|_| anyhow::anyhow!("PSK secret 必须正好是 32 bytes"))?;
                message = body.to_string();
                Some(zeroize::Zeroizing::new(secret))
            } else { None };
            if message.trim().is_empty() {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-a2a-empty-message",
                        "A2A 委派标准输入不能为空",
                    )
                );
            }
            let lookup_peer_id = peer_id.clone();
            let peer = with_a2a_store(path, move |store| {
                Ok(store.a2a_peer(&A2aPeerId(lookup_peer_id))?)
            })
            .await?
                .context(ui::explicit_text(
                    "cli-a2a-peer-not-paired",
                    "A2A peer 未配对或不存在",
                ))?;
            let peer = reconcile_a2a_peer_before_request(path, &peer).await?;
            if psk_mode && peer.snapshot.protocol_binding != "PSK" {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-a2a-transport-mismatch",
                        "该 peer 不是 PSK transport",
                    )
                );
            }
            if !psk_mode && peer.snapshot.protocol_binding == "PSK" {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-a2a-transport-mismatch",
                        "PSK peer 必须使用 --transport psk --secret-stdin",
                    )
                );
            }
            let request = A2aDelegationRequest {
                peer_id: peer.snapshot.peer_id.clone(),
                skill_id,
                message,
                stream,
                artifacts: Vec::new(),
            };
            let wire = rivo_a2a::build_delegation_jsonrpc_request(&peer.snapshot, &request)?;
            eprintln!(
                "将向 peer={} skill={} 外发 {} bytes（request_sha256={}）；已由 --yes 显式确认。",
                peer.snapshot.peer_id,
                request.skill_id,
                request.message.len(),
                wire.id,
            );
            let transport: Arc<dyn A2aTransport> = if let Some(secret) = psk_secret {
                Arc::new(PskTransport::new(&peer.snapshot, secret)?)
            } else {
                let identity_ref = peer.identity_ref.clone().context(ui::explicit_text(
                    "cli-a2a-identity-missing",
                    "A2A peer 缺少本机 mTLS 身份",
                ))?;
                Arc::new(KeyringMtlsTransport::new(Arc::new(KeyringA2aIdentityStore), [(peer.snapshot.peer_id.clone(), identity_ref)].into_iter().collect()))
            };
            let task = A2aTaskClient::new(transport)
                .send_delegation(&peer.snapshot, &request)
                .await?;
            let stored_task = rivo_storage::StoredA2aTask {
                peer_id: peer.snapshot.peer_id,
                task_id: task.id.clone(),
                request_sha256: wire.id,
                state: task.state,
                revision: task.revision,
            };
            with_a2a_store(path, move |store| Ok(store.save_a2a_task(&stored_task)?)).await?;
            println!(
                "task_id={} state={:?} revision={:?}",
                task.id.0, task.state, task.revision
            );
        }
        "control" => {
            let (peer_id, target_instance_id, method, confirmation) =
                parse_a2a_control_args(&args)?;
            let psk_mode = args.windows(2).any(|pair| pair[0] == "--transport" && pair[1] == "psk");
            let mut params_text = String::new();
            std::io::stdin().read_to_string(&mut params_text)?;
            let psk_secret = if psk_mode {
                let (secret_text, body) = params_text.split_once('\n').context("PSK control stdin 第一行必须是 64 字符 secret")?;
                let bytes = hex::decode(secret_text.trim()).context("PSK secret 必须是 64 个 hex 字符")?;
                let secret: [u8; 32] = bytes.try_into().map_err(|_| anyhow::anyhow!("PSK secret 必须正好是 32 bytes"))?;
                params_text = body.to_string();
                Some(zeroize::Zeroizing::new(secret))
            } else { None };
            let params: serde_json::Value = serde_json::from_str(&params_text)
                .context(ui::explicit_text(
                    "cli-a2a-control-json-invalid",
                    "A2A control 的标准输入必须是 JSON object",
                ))?;
            if !params.is_object() {
                anyhow::bail!(
                    "{}",
                    ui::explicit_text(
                        "cli-a2a-control-json-object",
                        "A2A control 参数必须是 JSON object",
                    )
                );
            }
            let lookup_peer_id = peer_id.clone();
            let peer = with_a2a_store(path, move |store| {
                Ok(store.a2a_peer(&A2aPeerId(lookup_peer_id))?)
            })
            .await?
                .context(ui::explicit_text(
                    "cli-a2a-peer-not-paired",
                    "A2A peer 未配对或不存在",
                ))?;
            if psk_mode && peer.snapshot.protocol_binding != "PSK" { anyhow::bail!("该 peer 不是 PSK transport"); }
            if !psk_mode && peer.snapshot.protocol_binding == "PSK" { anyhow::bail!("PSK peer 必须使用 --transport psk --secret-stdin"); }
            let now_ms = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as u128 / 1_000_000;
            let sequence = CONTROL_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let seed = format!(
                "{}:{}:{}:{}:{}",
                peer_id,
                target_instance_id,
                std::process::id(),
                now_ms,
                sequence
            );
            let request_id = format!(
                "control-{}",
                &hex::encode(Sha256::digest(seed.as_bytes()))[..24]
            );
            let envelope = LanControlEnvelope {
                peer_id: peer.snapshot.peer_id.0.clone(),
                target_instance_id,
                method,
                params,
                request_id: request_id.clone(),
                nonce: format!("{}{}", request_id, "1234567890123456"),
                expires_at_unix_ms: now_ms.saturating_add(5 * 60 * 1000),
                control: ControlRequest {
                    scope: ControlScope::Lan,
                    confirmation,
                    idempotency_key: request_id.clone(),
                },
            };
            let wire = build_instance_control_jsonrpc_request(&peer.snapshot, &envelope)?;
            let transport: Box<dyn A2aTransport> = if let Some(secret) = psk_secret {
                Box::new(PskTransport::new(&peer.snapshot, secret)?)
            } else {
                let identity_ref = peer.identity_ref.clone().context(ui::explicit_text(
                    "cli-a2a-identity-missing",
                    "A2A peer 缺少本机 mTLS 身份",
                ))?;
                Box::new(KeyringMtlsTransport::new(Arc::new(KeyringA2aIdentityStore), [(peer.snapshot.peer_id.clone(), identity_ref)].into_iter().collect()))
            };
            let response = transport.request(&peer.snapshot, wire).await?.into_result()?;
            println!("{}", serde_json::to_string(&response)?);
        }
        "cancel" => {
            let (peer_id, task_id) = parse_a2a_cancel_args(&args)?;
            let psk_mode = args.windows(2).any(|pair| pair[0] == "--transport" && pair[1] == "psk");
            let task_id = A2aTaskId(task_id);
            let lookup_peer_id = peer_id.clone();
            let lookup_task_id = task_id.clone();
            let (peer, stored) = with_a2a_store(path, move |store| {
                let peer = store
                    .a2a_peer(&A2aPeerId(lookup_peer_id))?
                    .context(ui::explicit_text(
                        "cli-a2a-peer-not-paired",
                        "A2A peer 未配对或不存在",
                    ))?;
                let stored = store
                    .a2a_task(&peer.snapshot.peer_id, &lookup_task_id)?
                    .context("本机没有该 task 的持久化映射")?;
                Ok((peer, stored))
            })
            .await?;
            let peer = reconcile_a2a_peer_before_request(path, &peer).await?;
            let transport: Arc<dyn A2aTransport> = if psk_mode {
                if peer.snapshot.protocol_binding != "PSK" {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-a2a-transport-mismatch",
                            "该 peer 不是 PSK transport",
                        )
                    );
                }
                Arc::new(PskTransport::new(&peer.snapshot, read_a2a_psk_secret()?)?)
            } else {
                let identity_ref = peer.identity_ref.clone().context(ui::explicit_text(
                    "cli-a2a-identity-missing",
                    "A2A peer 缺少本机 mTLS 身份",
                ))?;
                Arc::new(KeyringMtlsTransport::new(Arc::new(KeyringA2aIdentityStore), [(peer.snapshot.peer_id.clone(), identity_ref)].into_iter().collect()))
            };
            let task = A2aTaskClient::new(transport)
                .cancel_task(&peer.snapshot, &task_id)
                .await?;
            let stored_task = rivo_storage::StoredA2aTask {
                peer_id: peer.snapshot.peer_id,
                task_id: task.id.clone(),
                request_sha256: stored.request_sha256,
                state: task.state,
                revision: task.revision,
            };
            with_a2a_store(path, move |store| Ok(store.save_a2a_task(&stored_task)?)).await?;
            println!("task_id={} state={:?} revision={:?}", task.id.0, task.state, task.revision);
        }
        "recover" => {
            let (peer_id, task_id) = parse_a2a_recover_args(&args)?;
            let psk_mode = args.windows(2).any(|pair| pair[0] == "--transport" && pair[1] == "psk");
            let lookup_peer_id = peer_id.clone();
            let lookup_task_id = A2aTaskId(task_id);
            let (peer, stored) = with_a2a_store(path, move |store| {
                let peer = store
                    .a2a_peer(&A2aPeerId(lookup_peer_id))?
                    .context(ui::explicit_text(
                        "cli-a2a-peer-not-paired",
                        "A2A peer 未配对或不存在",
                    ))?;
                let stored = store
                    .a2a_task(&peer.snapshot.peer_id, &lookup_task_id)?
                    .context(ui::explicit_text(
                        "cli-a2a-task-not-found",
                        "A2A task 映射不存在；未知提交结果不得重新委派",
                    ))?;
                Ok((peer, stored))
            })
            .await?;
            let peer = reconcile_a2a_peer_before_request(path, &peer).await?;
            let transport: Arc<dyn A2aTransport> = if psk_mode {
                if peer.snapshot.protocol_binding != "PSK" {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-a2a-transport-mismatch",
                            "该 peer 不是 PSK transport",
                        )
                    );
                }
                Arc::new(PskTransport::new(&peer.snapshot, read_a2a_psk_secret()?)?)
            } else {
                let identity_ref = peer.identity_ref.clone().context(ui::explicit_text(
                    "cli-a2a-identity-missing",
                    "A2A peer 缺少本机 mTLS 身份",
                ))?;
                Arc::new(KeyringMtlsTransport::new(Arc::new(KeyringA2aIdentityStore), [(peer.snapshot.peer_id.clone(), identity_ref)].into_iter().collect()))
            };
            let tasks = recover_a2a_task_to_storage(
                path,
                &peer,
                &stored,
                &A2aTaskClient::new(transport),
            )
            .await?;
            let last = tasks.last().context("A2A recover 未返回 task 状态")?;
            println!(
                "task_id={} state={:?} revision={:?} recovered_updates={}",
                last.task_id.0,
                last.state,
                last.revision,
                tasks.len()
            );
        }
        _ => anyhow::bail!("用法: rivo a2a discover [--timeout-seconds <1..=300>]|pair <local-identity-label> --endpoint <https-url> --spki-sha256 <sha256>|peers|inspect <peer-id>|revoke <peer-id> [--yes]|delegate <peer-id> <skill-id> --message-stdin --yes [--stream]|cancel <peer-id> <task-id> --yes|recover <peer-id> <task-id>|serve [<server-profile>] --config <owner-a2a-server.toml>|pairings list|approve|reject <request-id> --config <owner-a2a-server.toml>|approvals list|approve|reject <approval-id> --config <owner-a2a-server.toml>"),
    }
    Ok(())
}

pub(super) fn print_a2a_help(args: &[String]) -> bool {
    let help_requested = args
        .last()
        .is_some_and(|value| matches!(value.as_str(), "--help" | "-h"));
    if !help_requested {
        return false;
    }
    let (id, help) = match args.first().map(String::as_str) {
        Some("--help" | "-h") => ("cli-a2a-help", "Manage A2A peers, delegation and the local A2A server.\n\nUsage: rivo a2a <COMMAND>\n\nCommands: discover, pair, peers, inspect, revoke, delegate, control, cancel, recover, serve, pairings, approvals, provision\n\nOptions: -h, --help  Show help"),
        Some("discover") => ("cli-a2a-discover-help", "Discover local A2A candidates.\n\nUsage:\n  rivo a2a discover [--timeout-seconds <1..=300>]"),
        Some("pair") => ("cli-a2a-pair-help", "Pair an A2A peer.\n\nUsage:\n  rivo a2a pair <LOCAL_IDENTITY_LABEL> --endpoint <HTTPS_URL> --spki-sha256 <SHA256> [--transport <mtls|psk>] [--secret-stdin]"),
        Some("peers") => ("cli-a2a-peers-help", "List paired A2A peers.\n\nUsage:\n  rivo a2a peers"),
        Some("inspect") => ("cli-a2a-inspect-help", "Show A2A peer details.\n\nUsage:\n  rivo a2a inspect <PEER_ID>"),
        Some("revoke") => ("cli-a2a-revoke-help", "Revoke an A2A peer.\n\nUsage:\n  rivo a2a revoke <PEER_ID> [--yes]"),
        Some("delegate") => ("cli-a2a-delegate-help", "Delegate a task to an A2A peer; the body is read only from stdin.\n\nUsage:\n  rivo a2a delegate <PEER_ID> <SKILL_ID> --message-stdin --yes [--stream] [--transport psk --secret-stdin]"),
        Some("control") => ("cli-a2a-control-help", "Call an approved instance-control operation on a peer.\n\nUsage:\n  rivo a2a control <PEER_ID> <TARGET_INSTANCE_ID> <METHOD> --params-stdin [--yes]"),
        Some("cancel") => ("cli-a2a-cancel-help", "Cancel a remote A2A task.\n\nUsage:\n  rivo a2a cancel <PEER_ID> <TASK_ID> --yes [--transport psk --secret-stdin]"),
        Some("recover") => ("cli-a2a-recover-help", "Recover a remote A2A task.\n\nUsage:\n  rivo a2a recover <PEER_ID> <TASK_ID> [--transport psk --secret-stdin]"),
        Some("serve") => ("cli-a2a-serve-help", "Start the local A2A server.\n\nUsage:\n  rivo a2a serve [<SERVER_PROFILE>] --config <OWNER_A2A_SERVER_TOML>"),
        Some("pairings") => ("cli-a2a-pairings-help", "Manage local A2A pairing requests.\n\nUsage:\n  rivo a2a pairings list --config <OWNER_A2A_SERVER_TOML>\n  rivo a2a pairings <approve|reject> <REQUEST_ID> --config <OWNER_A2A_SERVER_TOML>"),
        Some("approvals") => ("cli-a2a-approvals-help", "Manage local A2A approvals.\n\nUsage:\n  rivo a2a approvals list --config <OWNER_A2A_SERVER_TOML>\n  rivo a2a approvals <approve|reject> <APPROVAL_ID> --config <OWNER_A2A_SERVER_TOML>"),
        Some("provision") => ("cli-a2a-provision-help", "Manage local A2A test identity material.\n\nUsage:\n  rivo a2a provision --yes --bind <PRIVATE_IP:PORT> --server-identity-ref <REF> --issuer-ref <REF>\n  rivo a2a provision <check|cleanup> --server-identity-ref <REF> --issuer-ref <REF> [--yes]"),
        _ => return false,
    };
    println!("{}", ui::text(id, help));
    true
}

/// 将恢复快照及 SSE 的每个单调更新写回本机 SQLite。它绝不调用
/// `send_delegation`：持久映射是查询远端 task 的唯一授权依据。
pub(super) async fn reconcile_a2a_peer_before_request(
    path: &std::path::Path,
    peer: &rivo_storage::StoredA2aPeer,
) -> anyhow::Result<rivo_storage::StoredA2aPeer> {
    let card =
        match fetch_agent_card(&peer.snapshot.interface_url, &peer.snapshot.spki_sha256).await {
            Ok(card) => card,
            Err(error) => {
                let peer_id = peer.snapshot.peer_id.clone();
                with_a2a_store(path, move |store| Ok(store.suspend_a2a_peer(&peer_id)?)).await?;
                return Err(anyhow::anyhow!("a2a_peer_suspended: {error}"));
            }
        };
    let peer_id = peer.snapshot.peer_id.clone();
    let protocol_binding = peer.snapshot.protocol_binding.clone();
    let tenant = peer.snapshot.tenant.clone();
    let spki_sha256 = peer.snapshot.spki_sha256.clone();
    let reconciled = with_a2a_store(path, move |store| {
        store
            .reconcile_a2a_peer(
                &peer_id,
                &card.url,
                // Reconciliation verifies the card and TLS pin, but must not rewrite
                // an explicitly paired PSK transport into the mTLS binding.
                &protocol_binding,
                tenant,
                &spki_sha256,
                &card.id,
                &card.canonical_sha256,
                card.skills,
                SPEC_REVISION,
                WIRE_PROTOCOL_VERSION,
            )
            .map_err(Into::into)
    })
    .await?;
    if reconciled.snapshot.status != A2aTrustState::Trusted {
        return Err(anyhow::anyhow!("a2a_agent_card_changed"));
    }
    Ok(reconciled)
}

pub(super) async fn recover_a2a_task_to_storage(
    path: &std::path::Path,
    peer: &rivo_storage::StoredA2aPeer,
    stored: &rivo_storage::StoredA2aTask,
    client: &A2aTaskClient,
) -> anyhow::Result<Vec<rivo_storage::StoredA2aTask>> {
    if stored.peer_id != peer.snapshot.peer_id {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-task-peer-mismatch", "A2A task 映射 peer 不匹配",)
        );
    }
    if stored.state.terminal() {
        return Ok(vec![stored.clone()]);
    }
    let updates = client
        .recover_task(&peer.snapshot, &stored.task_id)
        .await
        .context(ui::explicit_text(
            "cli-a2a-recover-failed",
            "A2A task 恢复失败；未重发业务委派",
        ))?;
    let mut saved = Vec::with_capacity(updates.len());
    for task in updates {
        // A stale GetTask snapshot may race an already-persisted SSE update. Keep the
        // durable revision as the authority, but continue consuming later SSE events
        // instead of treating that harmless replay as a reason to resend business work.
        if matches!((stored.revision, task.revision), (Some(previous), Some(next)) if next < previous)
        {
            continue;
        }
        let next = rivo_storage::StoredA2aTask {
            peer_id: stored.peer_id.clone(),
            task_id: task.id,
            request_sha256: stored.request_sha256.clone(),
            state: task.state,
            revision: task.revision,
        };
        let saved_task = with_a2a_store(path, move |store| {
            store.save_a2a_task(&next)?;
            Ok(next)
        })
        .await?;
        saved.push(saved_task);
    }
    Ok(saved)
}

pub(super) fn server_state_path(
    config_path: &std::path::Path,
    config: &A2aServerFileConfig,
) -> PathBuf {
    if config.state_db.is_absolute() {
        config.state_db.clone()
    } else {
        config_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(&config.state_db)
    }
}

pub(super) fn parse_a2a_serve_args(args: &[String]) -> anyhow::Result<(PathBuf, Option<String>)> {
    if args.first().map(String::as_str) != Some("serve") {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-serve-usage",
                "用法: rivo a2a serve [<server-profile>] --config <owner-a2a-server.toml>",
            )
        );
    }
    let mut profile = None;
    let mut config = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--config" => {
                index += 1;
                config = args.get(index).filter(|value| !value.is_empty()).cloned();
            }
            "--transport" => {
                index += 1;
                if !matches!(
                    args.get(index).map(String::as_str),
                    Some("mTLS" | "mtls" | "psk")
                ) {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-a2a-transport-invalid",
                            "A2A transport 必须是 mtls 或 psk"
                        )
                    );
                }
            }
            "--secret-stdin" => {}
            value if !value.starts_with('-') && profile.is_none() => {
                profile = Some(value.to_string())
            }
            _ => anyhow::bail!(
                "{}",
                ui::explicit_text("cli-a2a-server-args-invalid", "A2A Server 参数无效")
            ),
        }
        index += 1;
    }
    let config = config.context(ui::explicit_text(
        "cli-a2a-config-missing",
        "A2A Server 配置路径不能为空",
    ))?;
    Ok((PathBuf::from(config), profile))
}

pub(super) fn parse_a2a_psk_flags(args: &[String]) -> anyhow::Result<bool> {
    let transport = args
        .windows(2)
        .find(|pair| pair[0] == "--transport")
        .map(|pair| pair[1].as_str());
    let secret_stdin = args.iter().any(|value| value == "--secret-stdin");
    match transport {
        Some("psk") if secret_stdin => Ok(true),
        Some("psk") => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-psk-secret-required",
                "PSK transport 必须使用 --secret-stdin"
            )
        ),
        Some("mtls" | "mTLS") if secret_stdin => {
            anyhow::bail!(
                "{}",
                ui::explicit_text(
                    "cli-a2a-mtls-secret-forbidden",
                    "mTLS transport 不接受 --secret-stdin"
                )
            )
        }
        Some("mtls" | "mTLS") | None if !secret_stdin => Ok(false),
        Some(_) => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-transport-invalid",
                "A2A transport 必须是 mtls 或 psk"
            )
        ),
        None => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-psk-transport-required",
                "--secret-stdin 必须与 --transport psk 一起使用"
            )
        ),
    }
}

pub(super) fn read_a2a_psk_secret() -> anyhow::Result<rivo_a2a::psk::PskSecret> {
    let mut encoded = String::new();
    std::io::stdin().read_to_string(&mut encoded)?;
    let bytes = hex::decode(encoded.trim()).context(ui::explicit_text(
        "cli-a2a-secret-invalid",
        "PSK secret 必须是 64 个 hex 字符",
    ))?;
    let secret: [u8; 32] = bytes.try_into().map_err(|_| {
        anyhow::anyhow!(ui::explicit_text(
            "cli-a2a-secret-length-invalid",
            "PSK secret 必须正好是 32 bytes"
        ))
    })?;
    if secret.iter().all(|byte| *byte == 0) {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-secret-zero", "PSK secret 不能全为零")
        );
    }
    Ok(zeroize::Zeroizing::new(secret))
}

pub(super) fn parse_a2a_pairings_args(
    args: &[String],
) -> anyhow::Result<(String, Option<String>, PathBuf)> {
    match args {
        [command, operation, flag, path]
            if command == "pairings" && operation == "list" && flag == "--config" && !path.is_empty() =>
                Ok((operation.clone(), None, PathBuf::from(path))),
        [command, operation, request_id, flag, path]
            if command == "pairings" && matches!(operation.as_str(), "approve" | "reject" | "revoke")
                && !request_id.is_empty() && request_id.len() <= 256 && flag == "--config" && !path.is_empty() =>
                Ok((operation.clone(), Some(request_id.clone()), PathBuf::from(path))),
        _ => anyhow::bail!("{}", ui::explicit_text("cli-a2a-pairings-usage", "用法: rivo a2a pairings list --config <owner-a2a-server.toml>|pairings approve|reject <request-id>|revoke <peer-id> --config <owner-a2a-server.toml>")),
    }
}

pub(super) fn parse_a2a_approvals_args(
    args: &[String],
) -> anyhow::Result<(String, Option<String>, PathBuf)> {
    match args {
        [command, operation, flag, path]
            if command == "approvals" && operation == "list" && flag == "--config" && !path.is_empty() =>
                Ok((operation.clone(), None, PathBuf::from(path))),
        [command, operation, approval_id, flag, path]
            if command == "approvals" && matches!(operation.as_str(), "approve" | "reject")
                && approval_id.len() == 73 && approval_id.starts_with("approval-")
                && approval_id[9..].bytes().all(|byte| byte.is_ascii_hexdigit())
                && flag == "--config" && !path.is_empty() =>
                Ok((operation.clone(), Some(approval_id.clone()), PathBuf::from(path))),
        _ => anyhow::bail!("{}", ui::explicit_text("cli-a2a-approvals-usage", "用法: rivo a2a approvals list --config <owner-a2a-server.toml>|approvals approve|reject <approval-id> --config <owner-a2a-server.toml>")),
    }
}

pub(super) fn ensure_local_a2a_owner_terminal() -> anyhow::Result<()> {
    if local_a2a_test_confirmation_enabled(
        std::env::var("RIVO_A2A_LOCAL_TEST").as_deref() == Ok("1"),
        std::env::var("RIVO_A2A_LOCAL_TEST_CONFIRM").as_deref() == Ok("1"),
    ) {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-owner-terminal-required",
                "A2A 审批只能在 Server 所在本机的交互式 owner 用户会话执行"
            )
        );
    }
    Ok(())
}

pub(super) fn confirm_a2a_pairing_decision(
    operation: &str,
    request_id: &str,
) -> anyhow::Result<()> {
    ensure_local_a2a_owner_terminal()?;
    if local_a2a_test_confirmation_enabled(
        std::env::var("RIVO_A2A_LOCAL_TEST").as_deref() == Ok("1"),
        std::env::var("RIVO_A2A_LOCAL_TEST_CONFIRM").as_deref() == Ok("1"),
    ) {
        return Ok(());
    }
    eprint!("确认本机 {operation} 配对请求 {request_id}？输入 yes: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-pairing-cancelled", "已取消 A2A 配对裁决")
        );
    }
    Ok(())
}

pub(super) fn confirm_a2a_approval_decision(
    operation: &str,
    approval_id: &str,
) -> anyhow::Result<()> {
    eprint!("确认本机 {operation} 一次性审批 {approval_id}？输入 yes: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-approval-cancelled", "已取消 A2A 本机审批裁决")
        );
    }
    Ok(())
}

pub(super) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn parse_a2a_delegate_args(args: &[String]) -> anyhow::Result<(String, String, bool)> {
    let (peer_id, skill_id, flags) = match args {
        [command, peer_id, skill_id, flags @ ..] if command == "delegate" => {
            (peer_id, skill_id, flags)
        }
        _ => anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-delegate-usage",
                "用法: rivo a2a delegate <peer-id> <skill-id> --message-stdin --yes [--stream]",
            )
        ),
    };
    if peer_id.is_empty()
        || skill_id.is_empty()
        || peer_id.len() > 96
        || skill_id.len() > 128
        || !peer_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-peer-skill-invalid", "A2A peer_id 或 skill_id 无效")
        );
    }
    let mut seen = BTreeSet::<String>::new();
    let mut stream = false;
    let mut index = 0;
    while index < flags.len() {
        let flag = &flags[index];
        if !seen.insert(flag.clone()) {
            anyhow::bail!(
                "{}",
                ui::text_with(
                    "cli-a2a-duplicate-flag",
                    &format!("重复的 A2A delegate 参数: {flag}"),
                    &[("flag", flag.clone())]
                )
            );
        }
        match flag.as_str() {
            "--message-stdin" | "--yes" => {}
            "--stream" => stream = true,
            "--secret-stdin" => {}
            "--transport" => {
                index += 1;
                if !matches!(
                    flags.get(index).map(|value| value.as_str()),
                    Some("psk" | "mtls" | "mTLS")
                ) {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-a2a-transport-invalid",
                            "A2A transport 必须是 mtls 或 psk"
                        )
                    );
                }
            }
            _ => anyhow::bail!(
                "{}",
                ui::text_with(
                    "cli-a2a-unknown-flag",
                    &format!("未知的 A2A delegate 参数: {flag}"),
                    &[("flag", flag.clone())]
                )
            ),
        }
        index += 1;
    }
    if !seen.contains("--message-stdin") || !seen.contains("--yes") {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-delegate-confirm-required",
                "A2A 委派必须使用 --message-stdin 从标准输入读取正文，并以 --yes 显式确认数据外发"
            )
        );
    }
    Ok((peer_id.clone(), skill_id.clone(), stream))
}

pub(super) fn parse_a2a_control_args(
    args: &[String],
) -> anyhow::Result<(String, String, String, bool)> {
    let (peer_id, target_instance_id, method, flags) = match args {
        [command, peer_id, target_instance_id, method, flags @ ..] if command == "control" => {
            (peer_id, target_instance_id, method, flags)
        }
        _ => anyhow::bail!("{}", ui::explicit_text("cli-a2a-control-usage", "用法: rivo a2a control <peer-id> <target-instance-id> <method> --params-stdin [--yes]")),
    };
    let valid_id = |value: &str, max: usize| {
        !value.is_empty()
            && value.len() <= max
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if !valid_id(peer_id, 96) || !valid_id(target_instance_id, 96) || method.len() > 64 {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-control-id-invalid",
                "A2A control 标识或 method 无效"
            )
        );
    }
    let allowed = SkillRegistry::load_defaults();
    let skill = allowed.get("process-control").unwrap();
    if !skill
        .read_operations
        .iter()
        .chain(skill.mutating_operations.iter())
        .any(|operation| operation == method)
    {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-control-method-forbidden",
                "process-control 不允许该 method"
            )
        );
    }
    let mut params_stdin = false;
    let mut confirmation = false;
    let mut seen = BTreeSet::<String>::new();
    let mut index = 0;
    while index < flags.len() {
        let flag = &flags[index];
        if !seen.insert(flag.clone()) {
            anyhow::bail!(
                "{}",
                ui::text_with(
                    "cli-a2a-duplicate-flag",
                    &format!("重复的 A2A control 参数: {flag}"),
                    &[("flag", flag.clone())]
                )
            );
        }
        match flag.as_str() {
            "--params-stdin" => params_stdin = true,
            "--yes" => confirmation = true,
            "--secret-stdin" => {}
            "--transport" => {
                index += 1;
                if !matches!(
                    flags.get(index).map(|value| value.as_str()),
                    Some("psk" | "mtls" | "mTLS")
                ) {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-a2a-transport-invalid",
                            "A2A transport 必须是 mtls 或 psk"
                        )
                    );
                }
            }
            _ => anyhow::bail!(
                "{}",
                ui::text_with(
                    "cli-a2a-unknown-flag",
                    &format!("未知的 A2A control 参数: {flag}"),
                    &[("flag", flag.clone())]
                )
            ),
        }
        index += 1;
    }
    if !params_stdin {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-control-params-required",
                "A2A control 必须使用 --params-stdin"
            )
        );
    }
    if skill
        .mutating_operations
        .iter()
        .any(|operation| operation == method)
        && !confirmation
    {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-control-confirm-required",
                "变更型 A2A control 必须使用 --yes"
            )
        );
    }
    Ok((
        peer_id.clone(),
        target_instance_id.clone(),
        method.clone(),
        confirmation,
    ))
}

pub(super) fn parse_a2a_recover_args(args: &[String]) -> anyhow::Result<(String, String)> {
    if args.len() < 3 || args.first().map(String::as_str) != Some("recover") {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-recover-usage",
                "用法: rivo a2a recover <peer-id> <task-id> [--transport psk --secret-stdin]"
            )
        );
    }
    let valid = |value: &str, max: usize| {
        !value.is_empty()
            && value.len() <= max
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if !valid(&args[1], 96) || !valid(&args[2], 128) {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-peer-task-invalid", "A2A peer_id 或 task_id 无效")
        );
    }
    let _ = parse_a2a_psk_flags(args)?;
    Ok((args[1].clone(), args[2].clone()))
}

pub(super) fn parse_a2a_cancel_args(args: &[String]) -> anyhow::Result<(String, String)> {
    if args.len() < 4 || args.first().map(String::as_str) != Some("cancel") || args[3] != "--yes" {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-cancel-usage",
                "用法: rivo a2a cancel <peer-id> <task-id> --yes [--transport psk --secret-stdin]"
            )
        );
    }
    let valid = |value: &str, max: usize| {
        !value.is_empty()
            && value.len() <= max
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if !valid(&args[1], 96) || !valid(&args[2], 128) {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-peer-task-invalid", "A2A peer_id 或 task_id 无效")
        );
    }
    let _ = parse_a2a_psk_flags(args)?;
    Ok((args[1].clone(), args[2].clone()))
}

pub(super) fn parse_a2a_pair_args(args: &[String]) -> anyhow::Result<(String, String, String)> {
    if args.first().map(String::as_str) != Some("pair") {
        anyhow::bail!("{}", ui::explicit_text("cli-a2a-pair-usage", "用法: rivo a2a pair <local-identity-label> --endpoint <https-url> --spki-sha256 <sha256>"));
    }
    let peer_id = args
        .get(1)
        .filter(|value| !value.is_empty())
        .cloned()
        .context(ui::explicit_text(
            "cli-a2a-local-identity-missing",
            "本机 identity label 不能为空",
        ))?;
    if peer_id.len() > 96
        || !peer_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-identity-invalid", "A2A identity label 无效")
        );
    }
    let mut endpoint = None;
    let mut spki = None;
    let mut index = 2;
    while index < args.len() {
        match args[index].as_str() {
            "--endpoint" => {
                index += 1;
                endpoint = args.get(index).filter(|value| !value.is_empty()).cloned();
            }
            "--spki-sha256" => {
                index += 1;
                spki = args.get(index).filter(|value| !value.is_empty()).cloned();
            }
            "--transport" => {
                index += 1;
                if !matches!(
                    args.get(index).map(String::as_str),
                    Some("mtls" | "mTLS" | "psk")
                ) {
                    anyhow::bail!(
                        "{}",
                        ui::explicit_text(
                            "cli-a2a-transport-invalid",
                            "A2A transport 必须是 mtls 或 psk"
                        )
                    );
                }
            }
            "--secret-stdin" => {}
            _ => anyhow::bail!(
                "{}",
                ui::explicit_text("cli-a2a-pair-args-invalid", "A2A pair 参数无效")
            ),
        }
        index += 1;
    }
    Ok((
        peer_id,
        endpoint.context(ui::explicit_text(
            "cli-a2a-endpoint-missing",
            "A2A endpoint 不能为空",
        ))?,
        spki.context(ui::explicit_text(
            "cli-a2a-spki-missing",
            "A2A SPKI 不能为空",
        ))?,
    ))
}

pub(super) fn confirm_a2a_sas() -> anyhow::Result<()> {
    if local_a2a_test_confirmation_enabled(
        std::env::var("RIVO_A2A_LOCAL_TEST").as_deref() == Ok("1"),
        std::env::var("RIVO_A2A_LOCAL_TEST_CONFIRM").as_deref() == Ok("1"),
    ) {
        if let Some(milliseconds) = std::env::var("RIVO_A2A_LOCAL_TEST_CONFIRM_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|milliseconds| *milliseconds <= 10_000)
        {
            std::thread::sleep(std::time::Duration::from_millis(milliseconds));
        }
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        anyhow::bail!(
            "{}",
            ui::explicit_text(
                "cli-a2a-sas-terminal-required",
                "A2A 配对需要本机交互式 SAS 确认"
            )
        );
    }
    eprint!("确认对端显示相同六词 SAS？输入 yes 领取证书: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!(
            "{}",
            ui::explicit_text("cli-a2a-pair-cancelled", "已取消 A2A 配对")
        );
    }
    Ok(())
}

/// Automated confirmation exists only for the loopback-only integration
/// runner. Normal interactive pairings and owner decisions always retain their
/// terminal confirmation requirement.
pub(super) fn local_a2a_test_confirmation_enabled(local_test: bool, auto_confirm: bool) -> bool {
    local_test && auto_confirm
}

pub(super) fn utc_now_rfc3339() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // RFC3339 格式由 unix 时间转换：此时间仅作批准审计字段，不参与安全决策。
    time::OffsetDateTime::from_unix_timestamp(seconds as i64)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

pub(super) fn parse_a2a_discovery_timeout(args: &[String]) -> anyhow::Result<u64> {
    match args {
        [command] if command == "discover" => Ok(5),
        [command, flag, value] if command == "discover" && flag == "--timeout-seconds" => {
            let timeout = value
                .parse::<u64>()
                .context("A2A discovery timeout 必须是整数秒")?;
            if !(1..=MAX_MDNS_TTL_SECONDS).contains(&timeout) {
                anyhow::bail!("A2A discovery timeout 必须在 1..={MAX_MDNS_TTL_SECONDS} 秒内");
            }
            Ok(timeout)
        }
        _ => anyhow::bail!(
            "用法: rivo a2a discover [--timeout-seconds <1..={MAX_MDNS_TTL_SECONDS}>]"
        ),
    }
}

pub(super) fn revoke_a2a_peer_with_identity(
    store: &rivo_storage::Store,
    peer_id: &A2aPeerId,
    identities: &dyn A2aIdentityStore,
) -> anyhow::Result<()> {
    let peer = store.a2a_peer(peer_id)?.context("A2A peer 不存在")?;
    // 先撤销持久 grant 与活动 task，确保即使 keychain 清理因 OS 故障失败，
    // 本机也不会再向该 peer 发起调用。之后才尝试删除本机身份材料。
    store.revoke_a2a_peer(peer_id)?;
    if let Some(identity_ref) = peer.identity_ref {
        identities.delete(&identity_ref).map_err(|error| {
            anyhow::anyhow!(
                "peer 已撤销，但 OS keychain 身份清理失败；请在本机修复后重试 cleanup: {error}"
            )
        })?;
    }
    Ok(())
}

/// Destructive history operations must be acknowledged independently from any
/// task approval policy. `--yes` applies only to this one command; it never
/// authorizes tools or future commands.
pub(super) fn confirm_history_deletion(action: &str, force: bool) -> anyhow::Result<()> {
    confirm_history_deletion_with_terminal(
        action,
        force,
        std::io::stdin().is_terminal(),
        std::io::stderr().is_terminal(),
    )
}

pub(super) fn confirm_history_deletion_with_terminal(
    action: &str,
    force: bool,
    stdin_is_terminal: bool,
    stderr_is_terminal: bool,
) -> anyhow::Result<()> {
    if force {
        return Ok(());
    }
    if !stdin_is_terminal || !stderr_is_terminal {
        anyhow::bail!("{action} 需要交互确认；自动化调用请只为本命令显式传入 --yes");
    }
    eprint!("确认{action}？此操作不可恢复。输入 yes 继续: ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!("已取消{action}");
    }
    Ok(())
}

pub(super) fn telemetry_directory() -> Option<PathBuf> {
    rivo_session::data_root_dir().map(|root| root.join("rivo").join("logs"))
}

pub(super) fn init_telemetry(
    config: &ResolvedConfig,
    command: &str,
    startup_args: &serde_json::Value,
) -> anyhow::Result<()> {
    if let Some(directory) = telemetry_directory() {
        let policy = rivo_telemetry::LogPolicy {
            retention_days: config.logging.retention_days,
            required: config.logging.required,
        };
        let logger = rivo_telemetry::FileLogger::open(directory, policy)?;
        logger.record_at_with_keys(
            std::time::SystemTime::now(),
            &serde_json::json!({
                "event":"cli_start",
                "version":env!("RIVO_RELEASE_VERSION"),
                "command": command,
                "arguments": startup_args,
                "config": rivo_session::redacted_config(config),
                "storage": rivo_storage::inspect_database(history_database_path()?),
                "terminal": terminal_runtime::detect_terminal_capabilities(),
            }),
            &config.known_api_keys(),
        )?;
    }
    Ok(())
}

pub(super) fn record_startup_failure(
    config: &ResolvedConfig,
    command: &str,
    error: &rivo_session::SessionError,
) -> anyhow::Result<()> {
    if let Some(directory) = telemetry_directory() {
        let logger = rivo_telemetry::FileLogger::open(
            directory,
            rivo_telemetry::LogPolicy {
                retention_days: config.logging.retention_days,
                required: config.logging.required,
            },
        )?;
        logger.record_at_with_keys(
            std::time::SystemTime::now(),
            &serde_json::json!({
                "event":"startup_failure",
                "command": command,
                "error": error.to_string(),
                "storage": rivo_storage::inspect_database(history_database_path()?),
            }),
            &config.known_api_keys(),
        )?;
    }
    Ok(())
}

pub(super) fn session_startup_error(error: rivo_session::SessionError) -> anyhow::Error {
    if let rivo_session::SessionError::Storage(rivo_storage::StorageError::UnsupportedSchema(
        version,
    )) = &error
    {
        let path = history_database_path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "<unknown>".into());
        let logs = telemetry_directory()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "<unavailable>".into());
        let recovery = if *version == 17 {
            "执行 `rivo sessions migrate --yes` 自动创建并保留备份；也可先执行 `rivo sessions backup <target>`，再执行 `rivo sessions migrate --backup <target> --yes`"
        } else if *version == 14 {
            "先执行 `rivo sessions backup <target>`，再执行 `rivo sessions reset --backup <target> --yes`"
        } else {
            "先执行 `rivo sessions backup <target>`，再根据兼容手册选择受控恢复操作"
        };
        return anyhow::anyhow!(
            "不支持的 SQLite schema 版本: {version}（当前要求 {}）。数据库: {path}。日志: {logs}。{recovery}；不会自动迁移或清空。",
            rivo_storage::SCHEMA_VERSION
        );
    }
    error.into()
}
