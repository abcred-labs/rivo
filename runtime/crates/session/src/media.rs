use super::*;

pub(super) static MEDIA_ASSET_SEQUENCE: AtomicU64 = AtomicU64::new(1);
pub(super) const MEDIA_ASSET_TTL_MS: u128 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct MediaAssetRecord {
    pub(super) asset: MediaRef,
    pub(super) relative_path: String,
    pub(super) created_at_ms: u128,
    pub(super) expires_at_ms: u128,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct MediaAssetIndex {
    pub(super) assets: BTreeMap<String, MediaAssetRecord>,
}

pub(super) fn media_capability_for_route(config: &ResolvedConfig) -> MediaCapability {
    let Some(route) = config.route.as_ref() else {
        return MediaCapability::default();
    };
    // This is an exact, reviewable capability table. New model IDs must be
    // added with provider evidence; the runtime never infers support from a
    // vendor prefix or silently switches to another model.
    let responses_models = ["gpt-6-astra"];
    let images_models = [
        "gpt-image-1",
        "gpt-image-2.5-flare",
        "gpt-image-2.5-sunburst",
    ];
    let official_openai_endpoint = matches!(
        route.base_url.trim_end_matches('/'),
        "https://api.openai.com" | "https://api.openai.com/v1"
    );
    let input_supported = (route.vendor == "openai"
        && official_openai_endpoint
        && matches!(
            route.protocol,
            ProviderKind::OpenAiResponses | ProviderKind::OpenAiChatCompletions
        ))
        || (route.vendor == "anthropic"
            && matches!(route.protocol, ProviderKind::ClaudeMessages)
            && matches!(
                route.base_url.trim_end_matches('/'),
                "https://api.anthropic.com" | "https://api.anthropic.com/v1"
            ));
    let supported = (route.vendor == "openai"
        && official_openai_endpoint
        && route.protocol == ProviderKind::OpenAiResponses
        && responses_models.contains(&route.model.as_str()))
        || (route.vendor == "openai"
            && official_openai_endpoint
            && route.protocol == ProviderKind::OpenAiChatCompletions
            && images_models.contains(&route.model.as_str()));
    if supported {
        return MediaCapability {
            input: input_supported,
            generate: true,
            edit: true,
            ..MediaCapability::default()
        };
    }
    MediaCapability {
        input: input_supported,
        ..MediaCapability::default()
    }
}

pub(super) struct SessionMediaExecutor {
    pub(super) client: Arc<dyn MediaClient>,
    pub(super) model: String,
    pub(super) session_id: String,
    pub(super) capability: MediaCapability,
}

pub(super) struct UnsupportedMediaExecutor;

#[async_trait::async_trait]
impl rivo_agent::MediaExecutor for UnsupportedMediaExecutor {
    async fn execute(&self, _request: MediaRequest) -> Result<MediaResult, rivo_agent::AgentError> {
        Err(rivo_agent::AgentError::Tool(
            "unsupported_capability: 当前 Provider 未启用媒体 adapter".into(),
        ))
    }
}

pub(super) fn media_root(session_id: &str) -> PathBuf {
    media_root_at(
        &data_root_dir().unwrap_or_else(std::env::temp_dir),
        session_id,
    )
}

pub(super) fn media_root_at(data_root: &Path, session_id: &str) -> PathBuf {
    data_root.join("tmp").join("media").join(session_id)
}

pub(super) fn media_index_path(session_id: &str) -> PathBuf {
    media_root(session_id).join("index.json")
}

pub(super) fn valid_media_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id.len() <= 200
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn valid_media_asset_id(asset_id: &str) -> bool {
    !asset_id.is_empty()
        && asset_id.len() <= 200
        && asset_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn read_media_index(session_id: &str) -> Result<MediaAssetIndex, String> {
    if !valid_media_session_id(session_id) {
        return Err("媒体 Session ID 无效".into());
    }
    let path = media_index_path(session_id);
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|error| format!("媒体资产索引损坏: {error}"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(MediaAssetIndex::default())
        }
        Err(error) => Err(format!("读取媒体资产索引失败: {error}")),
    }
}

pub(super) fn write_media_index(session_id: &str, index: &MediaAssetIndex) -> Result<(), String> {
    let root = media_root(session_id);
    std::fs::create_dir_all(&root).map_err(|error| format!("创建媒体目录失败: {error}"))?;
    let path = media_index_path(session_id);
    let temporary = root.join(format!(".index-{}.tmp", std::process::id()));
    let bytes =
        serde_json::to_vec(index).map_err(|error| format!("序列化媒体索引失败: {error}"))?;
    std::fs::write(&temporary, bytes).map_err(|error| format!("写入媒体索引失败: {error}"))?;
    #[cfg(not(windows))]
    {
        std::fs::rename(&temporary, &path).map_err(|error| format!("提交媒体索引失败: {error}"))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let source = temporary
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let destination = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        unsafe {
            if windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                    | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
            ) == 0
            {
                let _ = std::fs::remove_file(&temporary);
                return Err(format!(
                    "提交媒体索引失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn prune_media_index(
    session_id: &str,
    index: &mut MediaAssetIndex,
) -> Result<bool, String> {
    prune_media_index_at(&media_root(session_id), session_id, index)
}

pub(super) fn prune_media_index_at(
    root: &Path,
    session_id: &str,
    index: &mut MediaAssetIndex,
) -> Result<bool, String> {
    let now = utc_timestamp_ms();
    let mut changed = false;
    let expired = index
        .assets
        .iter()
        .filter_map(|(asset_id, record)| {
            let safe_file = Path::new(&record.relative_path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == record.relative_path);
            if !valid_media_asset_id(asset_id)
                || record.asset.asset_id != *asset_id
                || record.asset.session_id != session_id
                || !safe_file
                || record.expires_at_ms <= now
                || !root.join(&record.relative_path).is_file()
            {
                Some((
                    asset_id.clone(),
                    safe_file.then(|| root.join(&record.relative_path)),
                ))
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    for (asset_id, path) in expired {
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
        index.assets.remove(&asset_id);
        changed = true;
    }
    Ok(changed)
}

/// Removes all media bytes and references owned by a closed Session.
pub fn remove_media_assets(session_id: &str) {
    if valid_media_session_id(session_id) {
        let root = data_root_dir().unwrap_or_else(std::env::temp_dir);
        remove_media_assets_at(&root, session_id);
    }
}

pub(super) fn remove_media_assets_at(data_root: &Path, session_id: &str) {
    if valid_media_session_id(session_id) {
        let _ = std::fs::remove_dir_all(media_root_at(data_root, session_id));
    }
}

/// Removes all local media directories. Used together with history deletion;
/// TTL cleanup remains the fallback for assets left by an interrupted process.
pub fn remove_all_media_assets() {
    let Some(root) = data_root_dir().map(|root| root.join("tmp").join("media")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            let session_id = entry.file_name().to_string_lossy().into_owned();
            remove_media_assets(&session_id);
        }
    }
}

/// Performs bounded best-effort TTL cleanup for local media indexes.
pub fn prune_expired_media_assets() {
    let Some(root) = data_root_dir().map(|root| root.join("tmp").join("media")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            let session_id = entry.file_name().to_string_lossy().into_owned();
            if valid_media_session_id(&session_id) {
                if let Ok(mut index) = read_media_index(&session_id) {
                    if prune_media_index(&session_id, &mut index).unwrap_or(false) {
                        let _ = write_media_index(&session_id, &index);
                    }
                }
            }
        }
    }
}

pub(super) fn media_type_extension(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

pub const MAX_INPUT_MEDIA_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_INPUT_MEDIA_COUNT: usize = 8;
pub const MAX_INPUT_MEDIA_DIMENSION: u32 = 16_384;

/// Imports a user-selected local image into the current Session's private
/// media directory. The source path is transient and is never stored in the
/// index, history, events, or logs.
pub fn import_media_asset(session_id: &str, source_path: &Path) -> Result<MediaRef, String> {
    if !valid_media_session_id(session_id) {
        return Err("invalid_media: session id is invalid".into());
    }
    let metadata = std::fs::symlink_metadata(source_path)
        .map_err(|_| "invalid_media: source file is not readable".to_owned())?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("invalid_media: source must be a regular file".into());
    }
    if metadata.len() > MAX_INPUT_MEDIA_BYTES as u64 {
        return Err("media_too_large: image exceeds 20 MiB".into());
    }
    let data = std::fs::read(source_path)
        .map_err(|_| "invalid_media: source file is not readable".to_owned())?;
    let (media_type, width, height) = detect_image_metadata(&data)
        .ok_or_else(|| "invalid_media: unsupported or corrupt image".to_owned())?;
    if width > MAX_INPUT_MEDIA_DIMENSION || height > MAX_INPUT_MEDIA_DIMENSION {
        return Err("media_too_large: image dimensions exceed 16384 pixels".into());
    }
    let mut digest = Sha256::new();
    digest.update(&data);
    let digest = hex::encode(digest.finalize());
    let sequence = MEDIA_ASSET_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let asset_id = format!("input-{sequence}-{}", &digest[..16]);
    let extension = media_type_extension(media_type).expect("detected media type has extension");
    let root = media_root(session_id);
    std::fs::create_dir_all(&root).map_err(|error| format!("media_import_failed: {error}"))?;
    let relative_path = format!("{asset_id}.{extension}");
    let destination = root.join(&relative_path);
    std::fs::write(&destination, &data).map_err(|error| format!("media_import_failed: {error}"))?;
    let now = utc_timestamp_ms();
    let asset = MediaRef {
        asset_id: asset_id.clone(),
        session_id: session_id.to_owned(),
        media_type: media_type.to_owned(),
        width: Some(width),
        height: Some(height),
    };
    let mut index = read_media_index(session_id)?;
    index.assets.insert(
        asset_id,
        MediaAssetRecord {
            asset: asset.clone(),
            relative_path,
            created_at_ms: now,
            expires_at_ms: now + MEDIA_ASSET_TTL_MS,
        },
    );
    if let Err(error) = write_media_index(session_id, &index) {
        let _ = std::fs::remove_file(destination);
        return Err(format!("media_import_failed: {error}"));
    }
    Ok(asset)
}

pub(super) fn detect_image_metadata(data: &[u8]) -> Option<(&'static str, u32, u32)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() >= 24 {
        let width = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(data[20..24].try_into().ok()?);
        return (width > 0 && height > 0).then_some(("image/png", width, height));
    }
    if data.starts_with(b"RIFF") && data.len() >= 30 && &data[8..12] == b"WEBP" {
        let chunk = &data[12..16];
        if chunk == b"VP8X" && data.len() >= 30 {
            let width = 1 + u32::from_le_bytes([data[24], data[25], data[26], 0]);
            let height = 1 + u32::from_le_bytes([data[27], data[28], data[29], 0]);
            return Some(("image/webp", width, height));
        }
        // VP8/VP8L dimensions are not needed for routing; accept the valid
        // WebP container and leave dimensions unknown to the caller.
        if chunk == b"VP8 " || chunk == b"VP8L" {
            return Some(("image/webp", 1, 1));
        }
    }
    if data.starts_with(&[0xff, 0xd8]) {
        let mut offset = 2usize;
        while offset + 9 < data.len() {
            if data[offset] != 0xff {
                offset += 1;
                continue;
            }
            let marker = data[offset + 1];
            offset += 2;
            if marker == 0xd9 || marker == 0xda {
                break;
            }
            if offset + 2 > data.len() {
                break;
            }
            let length = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
            if length < 2 || offset + length > data.len() {
                break;
            }
            if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf)
                && length >= 7
            {
                let height = u16::from_be_bytes([data[offset + 3], data[offset + 4]]) as u32;
                let width = u16::from_be_bytes([data[offset + 5], data[offset + 6]]) as u32;
                if width > 0 && height > 0 {
                    return Some(("image/jpeg", width, height));
                }
            }
            offset += length;
        }
    }
    None
}

pub(super) fn load_media_asset(
    session_id: &str,
    asset_id: &str,
) -> Result<(String, Vec<u8>), String> {
    if !valid_media_asset_id(asset_id) {
        return Err("输入资产 ID 无效".into());
    }
    let mut index = read_media_index(session_id)?;
    if prune_media_index(session_id, &mut index)? {
        write_media_index(session_id, &index)?;
    }
    let record = index
        .assets
        .get(asset_id)
        .ok_or_else(|| format!("当前 Session 不存在媒体资产: {asset_id}"))?;
    let path = media_root(session_id).join(&record.relative_path);
    let media_type = record.asset.media_type.clone();
    let data = std::fs::read(path).map_err(|error| format!("读取媒体资产失败: {error}"))?;
    Ok((media_type, data))
}

pub(super) fn user_message_with_media(
    session_id: &str,
    text: &str,
    media_refs: &[MediaRef],
) -> Result<Message, String> {
    if media_refs.len() > MAX_INPUT_MEDIA_COUNT {
        return Err("invalid_media: too many image attachments".into());
    }
    let mut content = vec![ContentPart::Text {
        text: text.to_owned(),
    }];
    use base64::Engine as _;
    for media in media_refs {
        if media.session_id != session_id
            || !matches!(
                media.media_type.as_str(),
                "image/png" | "image/jpeg" | "image/webp"
            )
            || media
                .width
                .is_some_and(|value| value > MAX_INPUT_MEDIA_DIMENSION)
            || media
                .height
                .is_some_and(|value| value > MAX_INPUT_MEDIA_DIMENSION)
        {
            return Err(
                "invalid_media: image reference is invalid or belongs to another session".into(),
            );
        }
        let (media_type, bytes) = load_media_asset(session_id, &media.asset_id)
            .map_err(|error| format!("media_expired: {error}"))?;
        content.push(ContentPart::Image {
            source: ImageSource::Base64 {
                media_type,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            },
        });
    }
    Ok(Message {
        role: Role::User,
        content,
    })
}

#[async_trait::async_trait]
impl rivo_agent::MediaExecutor for SessionMediaExecutor {
    async fn execute(&self, request: MediaRequest) -> Result<MediaResult, rivo_agent::AgentError> {
        let supported = match request.operation {
            MediaOperation::Generate => self.capability.generate,
            MediaOperation::Edit => self.capability.edit,
        };
        if !supported {
            return Err(rivo_agent::AgentError::Tool(format!(
                "当前模型不支持图片{}，未发送 Provider 请求",
                match request.operation {
                    MediaOperation::Generate => "生成",
                    MediaOperation::Edit => "编辑",
                }
            )));
        }
        if request.prompt.trim().is_empty() {
            return Err(rivo_agent::AgentError::Tool("图片提示词不能为空".into()));
        }
        if request.prompt.chars().count() > 16_384 {
            return Err(rivo_agent::AgentError::Tool("图片提示词过长".into()));
        }
        if request
            .size
            .as_deref()
            .is_some_and(|size| !matches!(size, "1024x1024" | "1536x1024" | "1024x1536"))
        {
            return Err(rivo_agent::AgentError::Tool("图片尺寸不受支持".into()));
        }
        if request
            .output_media_type
            .as_deref()
            .is_some_and(|media_type| {
                !matches!(media_type, "image/png" | "image/jpeg" | "image/webp")
            })
        {
            return Err(rivo_agent::AgentError::Tool("图片格式不受支持".into()));
        }
        if matches!(request.operation, MediaOperation::Generate) && !request.input_assets.is_empty()
        {
            return Err(rivo_agent::AgentError::Tool("文生图不接受输入资产".into()));
        }
        if matches!(request.operation, MediaOperation::Edit) && request.input_assets.len() != 1 {
            return Err(rivo_agent::AgentError::Tool(
                "图像编辑必须提供一个当前 Session 资产".into(),
            ));
        }
        let inputs = request
            .input_assets
            .iter()
            .map(|asset| load_media_asset(&self.session_id, &asset.asset_id))
            .collect::<Result<Vec<_>, _>>()
            .map_err(rivo_agent::AgentError::Tool)?;
        let input_bytes = inputs
            .iter()
            .map(|(_, data)| data.len() as u64)
            .sum::<u64>();
        if input_bytes > self.capability.max_input_bytes {
            return Err(rivo_agent::AgentError::Tool("输入媒体超过大小限制".into()));
        }
        let response = self
            .client
            .execute_media(MediaProviderRequest {
                model: self.model.clone(),
                operation: request.operation,
                prompt: request.prompt,
                inputs: inputs
                    .into_iter()
                    .map(|(media_type, data)| MediaInput { media_type, data })
                    .collect(),
                size: request.size,
                output_media_type: request.output_media_type,
            })
            .await
            .map_err(|error| rivo_agent::AgentError::Tool(error.to_string()))?;
        if response.data.is_empty() || response.data.len() as u64 > self.capability.max_output_bytes
        {
            return Err(rivo_agent::AgentError::Tool(
                "Provider 图片输出超过限制或为空".into(),
            ));
        }
        let extension = media_type_extension(&response.media_type).ok_or_else(|| {
            rivo_agent::AgentError::Tool("Provider 返回了不支持的图片格式".into())
        })?;
        let asset_id = format!(
            "asset-{}-{}",
            utc_timestamp_ms(),
            MEDIA_ASSET_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let root = media_root(&self.session_id);
        std::fs::create_dir_all(&root)
            .map_err(|error| rivo_agent::AgentError::Tool(format!("创建媒体目录失败: {error}")))?;
        let path = root.join(format!("{asset_id}.{extension}"));
        std::fs::write(&path, &response.data)
            .map_err(|error| rivo_agent::AgentError::Tool(format!("写入媒体结果失败: {error}")))?;
        let relative_path = format!("{asset_id}.{extension}");
        let mut index = read_media_index(&self.session_id).map_err(rivo_agent::AgentError::Tool)?;
        let created_at_ms = utc_timestamp_ms();
        index.assets.insert(
            asset_id.clone(),
            MediaAssetRecord {
                asset: MediaRef {
                    asset_id: asset_id.clone(),
                    session_id: self.session_id.clone(),
                    media_type: response.media_type.clone(),
                    width: None,
                    height: None,
                },
                relative_path: relative_path.clone(),
                created_at_ms,
                expires_at_ms: created_at_ms.saturating_add(MEDIA_ASSET_TTL_MS),
            },
        );
        write_media_index(&self.session_id, &index).map_err(rivo_agent::AgentError::Tool)?;
        Ok(MediaResult {
            asset: MediaRef {
                asset_id,
                session_id: self.session_id.clone(),
                media_type: response.media_type,
                width: None,
                height: None,
            },
            delivery: MediaDelivery::LocalPath {
                path: root.join(relative_path).to_string_lossy().into_owned(),
            },
        })
    }
}
