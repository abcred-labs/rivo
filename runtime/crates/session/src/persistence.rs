use futures::StreamExt;
use std::sync::Arc;

pub(super) const STORAGE_WORKER_CAPACITY: usize = 64;

pub(super) async fn worker_storage<T>(
    worker: Arc<rivo_storage::StorageWorker>,
    operation: impl FnOnce(&rivo_storage::Store) -> Result<T, rivo_storage::StorageError>
        + Send
        + 'static,
) -> Result<T, rivo_storage::StorageError>
where
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let job: Box<dyn FnOnce(&rivo_storage::Store) + Send> = Box::new(move |store| {
        let _ = tx.send(operation(store));
    });
    match worker.try_dispatch(job) {
        Ok(()) => {}
        Err(std::sync::mpsc::TrySendError::Full(job)) => {
            tokio::task::spawn_blocking(move || worker.dispatch(job))
                .await
                .map_err(|error| {
                    rivo_storage::StorageError::Unavailable(format!(
                        "历史存储 worker 已中断: {error}"
                    ))
                })??;
        }
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
            return Err(rivo_storage::StorageError::Unavailable(
                "历史存储 worker 已关闭".into(),
            ));
        }
    }
    rx.await.map_err(|_| {
        rivo_storage::StorageError::Unavailable("历史存储 worker 已关闭".into())
    })?
}

pub(super) async fn blocking_storage<T>(
    storage: Option<Arc<rivo_storage::StorageWorker>>,
    operation: impl FnOnce(&rivo_storage::Store) -> Result<T, rivo_storage::StorageError>
        + Send
        + 'static,
) -> Result<Option<T>, super::SessionError>
where
    T: Send + 'static,
{
    let Some(worker) = storage else {
        return Ok(None);
    };
    worker_storage(worker, operation)
        .await
        .map(Some)
        .map_err(super::SessionError::Storage)
}

pub(super) async fn append_message(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    session_id: &str,
    turn_id: &str,
    role: &str,
    body: &str,
    api_keys: &[String],
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Ok(());
    };
    let safe_body =
        rivo_telemetry::redact_api_keys(&serde_json::Value::String(body.to_owned()), api_keys)
            .as_str()
            .unwrap_or(body)
            .to_owned();
    let session_id = session_id.to_owned();
    let turn_id = turn_id.to_owned();
    let role = role.to_owned();
    worker_storage(worker, move |store| {
        let sequence = store.next_message_sequence(&session_id)?;
        store.append_message(&rivo_storage::StoredMessage {
            session_id,
            turn_id,
            sequence,
            role,
            body: safe_body,
        })
    })
    .await
    .map_err(|error| error.to_string())
}

pub(super) async fn recall_memories(
    worker: &Arc<rivo_storage::StorageWorker>,
    workspace: &str,
    mode: &str,
) -> Result<Vec<rivo_storage::Memory>, String> {
    let worker = worker.clone();
    let workspace = workspace.to_owned();
    let mode = mode.to_owned();
    worker_storage(worker, move |store| store.recall(&workspace, &mode, 5))
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn next_event_sequence(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    session_id: &str,
) -> Result<u64, String> {
    let Some(worker) = storage.clone() else {
        return Ok(0);
    };
    let session_id = session_id.to_owned();
    worker_storage(worker, move |store| store.next_event_sequence(&session_id))
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn last_event_sequence(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    session_id: &str,
    turn_id: &str,
) -> Result<u64, String> {
    let Some(worker) = storage.clone() else {
        return Ok(0);
    };
    let session_id = session_id.to_owned();
    let turn_id = turn_id.to_owned();
    worker_storage(worker, move |store| {
        store.last_event_sequence(&session_id, &turn_id)
    })
    .await
    .map_err(|error| error.to_string())
}

pub(super) async fn save_session_permission_grant(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    grant: rivo_storage::SessionPermissionGrant,
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Err("当前会话未配置历史存储".into());
    };
    worker_storage(worker, move |store| {
        store.save_session_permission_grant(&grant)
    })
    .await
    .map_err(|error| error.to_string())
}

pub(super) async fn save_model_selection(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    session_id: &str,
    route: Option<rivo_storage::StoredModelRoute>,
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Ok(());
    };
    let session_id = session_id.to_owned();
    worker_storage(worker, move |store| {
        store.set_model_route(&session_id, route.as_ref())
    })
    .await
    .map_err(|error| error.to_string())
}

pub(super) async fn load_a2a_peers(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    peer_ids: Vec<String>,
) -> Result<Vec<rivo_storage::StoredA2aPeer>, super::SessionError> {
    let worker = storage.clone().ok_or_else(|| {
        super::SessionError::InvalidConfig("A2A peer 选择需要本机持久化 trust store".into())
    })?;
    let peers = worker_storage(worker, move |store| {
        peer_ids
            .into_iter()
            .map(|peer_id| {
                let peer = store.a2a_peer(&rivo_a2a::A2aPeerId(peer_id.clone()))?;
                Ok((peer_id, peer))
            })
            .collect::<Result<Vec<_>, rivo_storage::StorageError>>()
    })
    .await
    .map_err(super::SessionError::Storage)?;
    peers
        .into_iter()
        .map(|(peer_id, peer)| {
            peer.ok_or_else(|| {
                super::SessionError::InvalidConfig(format!(
                    "A2A peer 未配对或不存在: {peer_id}"
                ))
            })
        })
        .collect()
}

pub(super) async fn save_memory_candidate(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    candidate: rivo_storage::MemoryCandidate,
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Err("当前会话未配置历史存储".into());
    };
    worker_storage(worker, move |store| store.save_memory_candidate(&candidate))
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn confirm_memory(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    candidate_id: String,
    body_sha256: String,
) -> Result<rivo_storage::Memory, String> {
    let Some(worker) = storage.clone() else {
        return Err("当前会话未配置历史存储".into());
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let job: Box<dyn FnOnce(&rivo_storage::Store) + Send> = Box::new(move |store| {
        let outcome = (|| -> Result<rivo_storage::Memory, String> {
            let candidate = store
                .get_memory_candidate(&candidate_id)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "记忆候选不存在或已过期".to_owned())?;
            store
                .confirm_memory(&candidate, &body_sha256)
                .map_err(|error| error.to_string())
        })();
        let _ = tx.send(outcome);
    });
    match worker.try_dispatch(job) {
        Ok(()) => {}
        Err(std::sync::mpsc::TrySendError::Full(job)) => {
            tokio::task::spawn_blocking(move || worker.dispatch(job))
                .await
                .map_err(|error| format!("历史存储 worker 已中断: {error}"))?
                .map_err(|error| error.to_string())?;
        }
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
            return Err("历史存储 worker 已关闭".into());
        }
    }
    rx.await
        .map_err(|_| "历史存储 worker 已关闭".to_owned())?
}

pub(super) async fn reject_memory(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    candidate_id: String,
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Err("当前会话未配置历史存储".into());
    };
    worker_storage(worker, move |store| store.reject_memory(&candidate_id))
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn delete_memory(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    memory_id: String,
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Err("当前会话未配置历史存储".into());
    };
    worker_storage(worker, move |store| store.delete_memory(&memory_id))
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn persist_agent_task_event(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    session_id: &str,
    turn_id: &str,
    event: &super::AgentEvent,
    api_keys: &[String],
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Ok(());
    };
    let session_id = session_id.to_owned();
    let turn_id = turn_id.to_owned();
    let event = event.clone();
    let api_keys = api_keys.to_vec();
    match event {
        super::AgentEvent::SubagentQueued {
            agent_id,
            task_id,
            label,
            ..
        } => {
            let safe_label =
                rivo_telemetry::redact_api_keys(&serde_json::Value::String(label), &api_keys)
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
            worker_storage(worker, move |store| {
                store.save_agent_task(&rivo_storage::StoredAgentTask {
                    task_id: task_id.0,
                    agent_id: agent_id.0,
                    session_id,
                    turn_id,
                    label: safe_label,
                    state: "queued".into(),
                    summary: None,
                    usage_json: None,
                    terminal_reason: None,
                })
            })
            .await
            .map_err(|error| error.to_string())
        }
        super::AgentEvent::SubagentStarted { task_id, .. } => worker_storage(worker, move |store| {
            store.update_agent_task(&task_id.0, "running", None)
        })
        .await
        .map_err(|error| error.to_string()),
        super::AgentEvent::SubagentCompleted { result } => {
            let safe_summary = rivo_telemetry::redact_api_keys(
                &serde_json::Value::String(result.summary.clone()),
                &api_keys,
            )
            .as_str()
            .unwrap_or(&result.summary)
            .to_owned();
            let usage_json =
                serde_json::to_string(&result.usage).map_err(|error| error.to_string())?;
            let state = format!("{:?}", result.state).to_lowercase();
            worker_storage(worker, move |store| {
                store.finish_agent_task(
                    &result.task_id.0,
                    &state,
                    &safe_summary,
                    &usage_json,
                    &state,
                )
            })
            .await
            .map_err(|error| error.to_string())
        }
        _ => Ok(()),
    }
}

pub(super) async fn active_agent_tasks(
    worker: &Arc<rivo_storage::StorageWorker>,
    session_id: &str,
    turn_id: &str,
) -> Result<Vec<rivo_storage::StoredAgentTask>, String> {
    let worker = worker.clone();
    let session_id = session_id.to_owned();
    let turn_id = turn_id.to_owned();
    let tasks = worker_storage(worker, move |store| store.agent_tasks(&session_id))
        .await
        .map_err(|error| error.to_string())?;
    Ok(tasks
        .into_iter()
        .filter(|task| {
            task.turn_id == turn_id && matches!(task.state.as_str(), "queued" | "running")
        })
        .collect())
}

pub(super) async fn handle_management_intent(
    session: Arc<super::Session>,
    intent: super::Intent,
) -> Result<super::AgentEvent, String> {
    tokio::task::spawn_blocking(move || {
        let mut events = session
            .legacy_handle(intent)
            .map_err(|error| error.to_string())?;
        futures::executor::block_on(events.next())
            .ok_or_else(|| "管理 Intent 未产生事件".to_owned())
    })
    .await
    .map_err(|error| format!("历史存储 worker 已中断: {error}"))?
}

pub(super) async fn persist_standalone_event(
    storage: &Option<Arc<rivo_storage::StorageWorker>>,
    session_id: &str,
    turn_id: &str,
    event: &super::AgentEvent,
) -> Result<(), String> {
    let Some(worker) = storage.clone() else {
        return Ok(());
    };
    let value = serde_json::to_value(event).map_err(|error| error.to_string())?;
    let kind = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("event")
        .to_owned();
    let body = value.to_string();
    let session_id = session_id.to_owned();
    let turn_id = turn_id.to_owned();
    worker_storage(worker, move |store| {
        let sequence = store.next_event_sequence(&session_id)?;
        store.append_event(&rivo_storage::StoredEvent {
            session_id,
            turn_id,
            sequence,
            kind,
            body,
        })
    })
    .await
    .map_err(|error| error.to_string())
}
