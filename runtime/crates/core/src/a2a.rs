use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use thiserror::Error;

pub const SPEC_REVISION: &str = "v1.0.1";
pub const WIRE_PROTOCOL_VERSION: &str = "1.0";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct A2aPeerId(pub String);

impl Display for A2aPeerId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct A2aTaskId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct A2aRequestId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A2aTrustState {
    Candidate,
    Pending,
    Trusted,
    Suspended,
    Revoked,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum A2aError {
    #[error("a2a_peer_not_trusted")]
    PeerNotTrusted,
    #[error("a2a_skill_not_granted")]
    SkillNotGranted,
    #[error("a2a_protocol_version_incompatible")]
    ProtocolVersion,
    #[error("a2a_invalid_endpoint")]
    InvalidEndpoint,
    #[error("a2a_invalid_discovery")]
    InvalidDiscovery,
    #[error("a2a_discovery_unavailable")]
    DiscoveryUnavailable,
    #[error("a2a_invalid_trust_snapshot")]
    InvalidTrustSnapshot,
    #[error("a2a_invalid_agent_card")]
    InvalidAgentCard,
    #[error("a2a_invalid_task")]
    InvalidTask,
    #[error("a2a_message_too_large")]
    MessageTooLarge,
    #[error("a2a_observation_too_large")]
    ObservationTooLarge,
    #[error("a2a_invalid_artifact")]
    InvalidArtifact,
    #[error("a2a_sensitive_data_forbidden")]
    SensitiveDataForbidden,
    #[error("a2a_invalid_request")]
    InvalidRequest,
    #[error("a2a_invalid_json")]
    InvalidJson,
    #[error("a2a_protocol_fixture_invalid")]
    ProtocolFixtureInvalid,
    #[error("a2a_invalid_claim_proof")]
    InvalidClaimProof,
    #[error("a2a_invalid_pairing")]
    InvalidPairing,
    #[error("a2a_invalid_identity_ref")]
    InvalidIdentityRef,
    #[error("a2a_identity_store_failure")]
    IdentityStore,
    #[error("a2a_invalid_sse")]
    InvalidSse,
    #[error("a2a_streaming_unsupported")]
    StreamingUnsupported,
    #[error("a2a_psk_invalid_secret")]
    PskInvalidSecret,
    #[error("a2a_psk_transport")]
    PskTransport,
    #[error("a2a_psk_session_required")]
    PskSessionRequired,
    #[error("a2a_psk_replay")]
    PskReplay,
    #[error("a2a_invalid_jsonrpc")]
    InvalidJsonRpc,
    #[error("a2a_peer_certificate_rejected")]
    CertificateRejected,
    #[error("a2a_transport_failure")]
    Transport,
    #[error("a2a_remote_error:{code}")]
    Remote { code: i64, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct A2aTrustSnapshot {
    pub peer_id: A2aPeerId,
    /// Card 中唯一且经配对确认的 JSON-RPC interface URL。
    pub interface_url: String,
    /// 首期唯一允许的 binding；保留为快照字段，避免在 Card 更新后静默降级。
    pub protocol_binding: String,
    /// Card interface 明确宣布时的租户；未宣布时必须为 None。
    pub tenant: Option<String>,
    /// SHA-256(SPKI)，采用小写十六进制，不保存证书正文。
    pub spki_sha256: String,
    pub agent_card_id: String,
    pub agent_card_jcs_sha256: String,
    pub allowed_skills: BTreeSet<String>,
    /// 规范发布基线，固定为 v1.0.1；不可用 wire version 替代。
    pub spec_revision: String,
    /// Card interface 的线协议版本，固定为 1.0。
    pub wire_protocol_version: String,
    pub status: A2aTrustState,
    /// 本机 owner 完成配对批准的 UTC RFC3339 时间。
    pub approved_at: String,
}

impl A2aTrustSnapshot {
    pub fn validate_transport(&self) -> Result<(), A2aError> {
        if self.status != A2aTrustState::Trusted {
            return Err(A2aError::PeerNotTrusted);
        }
        if !is_private_a2a_interface_url(&self.interface_url) {
            return Err(A2aError::InvalidEndpoint);
        }
        if !matches!(self.protocol_binding.as_str(), "JSONRPC" | "PSK")
            || self.spec_revision != SPEC_REVISION
            || self.wire_protocol_version != WIRE_PROTOCOL_VERSION
            || self.agent_card_id.trim().is_empty()
            || !is_rfc3339_utc(&self.approved_at)
        {
            return Err(A2aError::ProtocolVersion);
        }
        if !is_lower_hex_sha256(&self.spki_sha256)
            || !is_lower_hex_sha256(&self.agent_card_jcs_sha256)
        {
            return Err(A2aError::InvalidTrustSnapshot);
        }
        Ok(())
    }

    pub fn validate_for_delegate(&self, skill_id: &str) -> Result<(), A2aError> {
        self.validate_transport()?;
        if !self.allowed_skills.contains(skill_id) {
            return Err(A2aError::SkillNotGranted);
        }
        Ok(())
    }

    /// Card、SPKI、endpoint、协议或技能声明发生变化时，一律降级为 suspended。
    /// 调用方必须持久化返回值，不能继续使用旧快照发起请求。
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile(
        &self,
        interface_url: &str,
        protocol_binding: &str,
        tenant: Option<String>,
        spki_sha256: &str,
        agent_card_id: &str,
        agent_card_jcs_sha256: &str,
        allowed_skills: BTreeSet<String>,
        spec_revision: &str,
        wire_protocol_version: &str,
    ) -> Self {
        let changed = self.interface_url != interface_url
            || self.protocol_binding != protocol_binding
            || self.tenant != tenant
            || self.spki_sha256 != spki_sha256
            || self.agent_card_id != agent_card_id
            || self.agent_card_jcs_sha256 != agent_card_jcs_sha256
            || self.allowed_skills != allowed_skills
            || self.spec_revision != spec_revision
            || self.wire_protocol_version != wire_protocol_version;
        Self {
            peer_id: self.peer_id.clone(),
            interface_url: interface_url.into(),
            protocol_binding: protocol_binding.into(),
            tenant,
            spki_sha256: spki_sha256.into(),
            agent_card_id: agent_card_id.into(),
            agent_card_jcs_sha256: agent_card_jcs_sha256.into(),
            allowed_skills,
            spec_revision: spec_revision.into(),
            wire_protocol_version: wire_protocol_version.into(),
            status: if changed {
                A2aTrustState::Suspended
            } else {
                self.status
            },
            approved_at: self.approved_at.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum A2aTaskState {
    Submitted,
    Working,
    InputRequired,
    Completed,
    Failed,
    Canceled,
    Rejected,
}

impl A2aTaskState {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Canceled | Self::Rejected
        )
    }

    pub fn parse_wire_state(value: &str) -> Option<Self> {
        match value.strip_prefix("TASK_STATE_").unwrap_or(value) {
            "SUBMITTED" => Some(Self::Submitted),
            "WORKING" => Some(Self::Working),
            "INPUT_REQUIRED" => Some(Self::InputRequired),
            "COMPLETED" => Some(Self::Completed),
            "FAILED" => Some(Self::Failed),
            "CANCELED" => Some(Self::Canceled),
            "REJECTED" => Some(Self::Rejected),
            _ => None,
        }
    }
}

fn is_lower_hex_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_rfc3339_utc(value: &str) -> bool {
    value.len() >= 20
        && value.len() <= 64
        && value.ends_with('Z')
        && value.as_bytes().get(10) == Some(&b'T')
        && value.bytes().all(|byte| byte.is_ascii_graphic())
}

fn is_private_a2a_interface_url(value: &str) -> bool {
    let Some(authority) = value
        .strip_prefix("https://")
        .and_then(|rest| rest.strip_suffix("/a2a"))
    else {
        return false;
    };
    if authority.contains('@')
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
    {
        return false;
    }
    let Ok(addr) = authority.parse::<SocketAddr>() else {
        return false;
    };
    is_allowed_client_ip(addr.ip())
}

fn is_allowed_client_ip(ip: IpAddr) -> bool {
    (std::env::var("RIVO_A2A_LOCAL_TEST").as_deref() == Ok("1") && ip.is_loopback())
        || is_private_ip(ip)
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            octets[0] == 10
                || (octets[0] == 172 && (16..=31).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 168)
        }
        IpAddr::V6(ip) => (ip.segments()[0] & 0xfe00) == 0xfc00,
    }
}
