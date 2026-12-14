//! iLink wire types (§Protocol). Responses are parsed tolerantly: unknown
//! fields are preserved via `#[serde(flatten)]` so raw upstream payloads can
//! be journaled verbatim, and errors are checked across `ret|errcode|code`.

use serde::{Deserialize, Serialize};

use crate::net::headers::CHANNEL_VERSION;

/// `base_info` carried on every POST body (§Headers).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BaseInfo {
    pub channel_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_agent: Option<String>,
}

impl BaseInfo {
    /// Default base_info with the configured channel_version ("2.2.0").
    pub fn new() -> Self {
        Self {
            channel_version: CHANNEL_VERSION.to_string(),
            bot_agent: None,
        }
    }
}

impl Default for BaseInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// 64-bit server message id, accepted on the wire as a JSON number or a
/// decimal string (openclaw parses it losslessly as a string because JS loses
/// u64 precision; serde_json parses u64 exactly).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageId(pub u64);

impl Serialize for MessageId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> Deserialize<'de> for MessageId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = MessageId;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("u64 number or decimal string")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<MessageId, E> {
                Ok(MessageId(v))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<MessageId, E> {
                u64::try_from(v)
                    .map(MessageId)
                    .map_err(|_| E::invalid_value(serde::de::Unexpected::Signed(v), &"u64"))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<MessageId, E> {
                v.parse::<u64>()
                    .map(MessageId)
                    .map_err(|_| E::invalid_value(serde::de::Unexpected::Str(v), &"u64"))
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl std::fmt::Display for MessageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Response of `GET ilink/bot/get_bot_qrcode?bot_type=3` (live spike: both
/// fields may be present; `qrcode_img_content` may be a liteapp URL).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QrStartResp {
    pub qrcode: String,
    #[serde(default)]
    pub qrcode_img_content: Option<String>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Response of `GET ilink/bot/get_qrcode_status?qrcode=<id>`. Status
/// spellings are exact: `wait`, `scaned`, `scaned_but_redirect`,
/// `need_verifycode`, `confirmed_but_need_verifycode`, `verify_code_blocked`,
/// `binded_redirect`, `confirmed`, `expired`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct QrStatusResp {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ilink_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ilink_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseurl: Option<String>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errmsg: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Request of `POST ilink/bot/getupdates` (empty buf on the first call).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpdatesReq {
    pub get_updates_buf: String,
    pub base_info: BaseInfo,
}

/// Response of `POST ilink/bot/getupdates`. The error field varies by server
/// deployment: check `ret`, `errcode` and `code` (muse sees `code`).
///
/// One malformed entry in `msgs` must not poison the whole round: entries
/// are parsed individually and unparsable ones are skipped with a warning
/// (a strict parse would fail every round on the same buf and livelock the
/// poller).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct UpdatesResp {
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errmsg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msgs: Option<Vec<Message>>,
    /// New poll cursor; an empty long poll echoes the buf that was sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub get_updates_buf: Option<String>,
    /// Server-suggested long-poll hold; adopted for the next client timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longpolling_timeout_ms: Option<u64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl<'de> Deserialize<'de> for UpdatesResp {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        struct Raw {
            #[serde(default)]
            ret: Option<i64>,
            #[serde(default)]
            errcode: Option<i64>,
            #[serde(default)]
            code: Option<i64>,
            #[serde(default)]
            errmsg: Option<String>,
            #[serde(default)]
            msgs: Option<Vec<serde_json::Value>>,
            #[serde(default)]
            get_updates_buf: Option<String>,
            #[serde(default)]
            longpolling_timeout_ms: Option<u64>,
            #[serde(flatten)]
            extra: serde_json::Map<String, serde_json::Value>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let msgs = raw.msgs.map(|list| {
            list.into_iter()
                .filter_map(|v| match serde_json::from_value::<Message>(v.clone()) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        log::warn!(
                            "skipping malformed getupdates message (seq {:?}, message_id {:?}): {e}",
                            v.get("seq").and_then(serde_json::Value::as_u64),
                            v.get("message_id").unwrap_or(&serde_json::Value::Null),
                        );
                        None
                    }
                })
                .collect::<Vec<_>>()
        });
        Ok(Self {
            ret: raw.ret,
            errcode: raw.errcode,
            code: raw.code,
            errmsg: raw.errmsg,
            msgs,
            get_updates_buf: raw.get_updates_buf,
            longpolling_timeout_ms: raw.longpolling_timeout_ms,
            extra: raw.extra,
        })
    }
}

/// One upstream message. `context_token` sits at message top level and is
/// echoed verbatim outbound; it is omitted (never null) when absent.
/// `message_id` / `from_user_id` are tolerated absent (the poller skips
/// id-less messages with a warning instead of failing the batch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct Message {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_time_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// 1 = user message (fan out), 2 = our own bot echo (never inbound).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_type: Option<i64>,
    /// 0 NEW / 1 GENERATING / 2 FINISH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_state: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_list: Option<Vec<Item>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Message {
    /// True when this is a user message (the only kind we fan out inbound).
    pub fn is_user_message(&self) -> bool {
        self.message_type.unwrap_or(0) == 1
    }
}

/// Message item type enums (§sendmessage): TEXT=1 IMAGE=2 VOICE=3 FILE=4
/// VIDEO=5. TOOL_CALL 11/12 exist upstream but are never rendered/sent.
pub mod item_type {
    pub const TEXT: i64 = 1;
    pub const IMAGE: i64 = 2;
    pub const VOICE: i64 = 3;
    pub const FILE: i64 = 4;
    pub const VIDEO: i64 = 5;
}

/// Message type / state / typing enums.
pub mod message_type {
    pub const NONE: i64 = 0;
    pub const USER: i64 = 1;
    pub const BOT: i64 = 2;
}

pub mod message_state {
    pub const NEW: i64 = 0;
    pub const GENERATING: i64 = 1;
    pub const FINISH: i64 = 2;
}

pub mod typing_status {
    pub const START: i64 = 1;
    pub const STOP: i64 = 2;
}

/// One `item_list` entry. `type` selects which *_item carries the payload;
/// unknown fields are preserved verbatim (journal fidelity).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct Item {
    /// 0 = unspecified (absence tolerated on inbound); outbound always sets
    /// the item_type constant.
    #[serde(rename = "type", default)]
    pub r#type: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_item: Option<TextItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_item: Option<ImageItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_item: Option<VideoItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_item: Option<FileItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_item: Option<VoiceItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_msg: Option<RefMsg>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Item {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            r#type: item_type::TEXT,
            text_item: Some(TextItem {
                text: Some(text.into()),
            }),
            image_item: None,
            video_item: None,
            file_item: None,
            voice_item: None,
            ref_msg: None,
            extra: Default::default(),
        }
    }

    /// Joined text across text items (inbound text extraction).
    pub fn text_content(&self) -> Option<&str> {
        self.text_item.as_ref().and_then(|t| t.text.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct TextItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// CDN media reference. Inbound `aes_key` may be base64(raw 16 bytes) or
/// base64(hex-string); images often carry `image_item.aeskey` as plain hex —
/// prefer the latter when present (§Media download).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct CdnMedia {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypt_query_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aes_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypt_type: Option<i64>,
    /// Full download URL when the server provides one (preferred).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct ImageItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_media: Option<CdnMedia>,
    /// Raw AES-128 key as plain hex string; preferred over media.aes_key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aeskey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Ciphertext size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct VideoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_media: Option<CdnMedia>,
    /// Ciphertext size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_size: Option<u64>,
    /// Playback length in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_length: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct FileItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    /// Plaintext size as a STRING on the wire (upstream quirk); numbers are
    /// tolerated and stringified — one canonical type in code.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "len_as_string"
    )]
    pub len: Option<String>,
}

/// `file_item.len`: string on the wire, numbers accepted (stringified).
fn len_as_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    struct V;
    impl serde::de::Visitor<'_> for V {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("string or number length")
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Option<String>, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Option<String>, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Option<String>, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Option<String>, E> {
            Ok(Some(v.to_string()))
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Option<String>, E> {
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct VoiceItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<CdnMedia>,
    /// Tencent STT transcript delivered alongside the .silk payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Voice length in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playtime: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode_type: Option<i64>,
    /// yuuouu outbound parity (§send_voice): 16-bit / 8 kHz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits_per_sample: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i64>,
}

/// Inbound quote/reference (outbound quotes are not possible upstream).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct RefMsg {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_item: Option<Box<Item>>,
    /// Summary line the server renders for the quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Server message id of the quoted message (u64 as number or string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub svr_id: Option<String>,
    /// Optional metadata describing a selected substring of the quoted
    /// message (openclaw PartialText, api/types.ts:155-161).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_text: Option<PartialText>,
}

/// Substring selection inside a quoted message's original text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct PartialText {
    /// Exact opening fragment of the selected span.
    #[serde(default)]
    pub start: String,
    /// Exact closing fragment of the selected span.
    #[serde(default)]
    pub end: String,
    /// Which occurrence of `start` (0-based) the span begins at.
    #[serde(default)]
    pub startindex: u64,
    /// Which occurrence of `end` (0-based) the span ends at.
    #[serde(default)]
    pub endindex: u64,
    /// md5 of the resolved span (hex) — disambiguates the two observed
    /// `endindex` interpretations.
    #[serde(default)]
    pub quotemd5: String,
}

/// Request of `POST ilink/bot/sendmessage` (§sendmessage envelope).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SendReq {
    pub msg: MsgEnvelope,
    pub base_info: BaseInfo,
}

/// The `msg` envelope. `context_token` is omitted from the JSON entirely when
/// absent — never serialized as null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MsgEnvelope {
    pub from_user_id: String,
    pub to_user_id: String,
    /// Idempotency key; the server dedupes by it. Reuse across retries of the
    /// same logical send.
    pub client_id: String,
    pub message_type: i64,
    pub message_state: i64,
    pub item_list: Vec<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_token: Option<String>,
}

/// Response of `POST ilink/bot/sendmessage`. Success requires `message_id`:
/// ret==0 without it is a silent server drop (treated as uncertain).
/// `msg` (and `errcode`) are fallback spellings some deployments use instead
/// of `errmsg`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SendResp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default)]
    pub errcode: Option<i64>,
    #[serde(default)]
    pub code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errmsg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Request of `POST ilink/bot/getconfig` (typing ticket).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ConfigReq {
    pub ilink_user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_token: Option<String>,
    pub base_info: BaseInfo,
}

/// Response of `POST ilink/bot/getconfig`; `typing_ticket` is a base64 blob.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ConfigResp {
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errmsg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing_ticket: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Request of `POST ilink/bot/sendtyping` (`status`: 1 TYPING / 2 CANCEL).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TypingReq {
    pub ilink_user_id: String,
    pub typing_ticket: String,
    pub status: i64,
    pub base_info: BaseInfo,
}

/// Request of `POST ilink/bot/getuploadurl`. NOTE the media_type enum here is
/// NOT the item enum: IMAGE=1, VIDEO=2, FILE=3, VOICE=4 — mapped from item
/// types via [`crate::ilink::media::upload_media_type`]. `aeskey` is the HEX
/// STRING of the 16-byte key (not raw, not base64).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UploadReq {
    /// 32-char lowercase hex (16 random bytes hex).
    pub filekey: String,
    pub media_type: i64,
    pub to_user_id: String,
    /// Plaintext length in bytes.
    pub rawsize: u64,
    /// Hex MD5 of the plaintext.
    pub rawfilemd5: String,
    /// Ciphertext length in bytes (AES-128-ECB padded).
    pub filesize: u64,
    pub no_need_thumb: bool,
    /// HEX STRING of the 16-byte AES key (32 ascii chars).
    pub aeskey: String,
    pub base_info: BaseInfo,
}

/// Response of `POST ilink/bot/getuploadurl`. Prefer `upload_full_url`;
/// otherwise build `{cdn}/upload?encrypted_query_param=…&filekey=…`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UploadResp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_upload_param: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_full_url: Option<String>,
    #[serde(default)]
    pub ret: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errmsg: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIX: &str = "../../tests/fixtures";

    #[test]
    fn message_id_accepts_number_and_string() {
        let num: MessageId = serde_json::from_str("18446744073709551000").unwrap();
        assert_eq!(num.0, 18_446_744_073_709_551_000);
        let s: MessageId = serde_json::from_str("\"7\"").unwrap();
        assert_eq!(s.0, 7);
        // Serialize back as a plain u64 number.
        assert_eq!(serde_json::to_string(&num).unwrap(), "18446744073709551000");
        // Negative and non-numeric are rejected.
        assert!(serde_json::from_str::<MessageId>("-1").is_err());
        assert!(serde_json::from_str::<MessageId>("\"x\"").is_err());
    }

    #[test]
    fn qr_start_fixture_round_trip() {
        let raw = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/qr_start.json"));
        let resp: QrStartResp = serde_json::from_str(raw).unwrap();
        assert_eq!(resp.qrcode, "wXqR7f2kAa9Bc3De");
        assert_eq!(
            resp.qrcode_img_content.as_deref(),
            Some("https://liteapp.weixin.qq.com/q/wXqR7f2kAa9Bc3De")
        );
        assert_eq!(resp.ret, Some(0));
        let back: QrStartResp =
            serde_json::from_str(&serde_json::to_string(&resp).unwrap()).unwrap();
        assert_eq!(resp, back);
    }

    #[test]
    fn qr_confirmed_fixture_parses() {
        let raw =
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/qr_confirmed.json"));
        let resp: QrStatusResp = serde_json::from_str(raw).unwrap();
        assert_eq!(resp.status.as_deref(), Some("confirmed"));
        assert_eq!(resp.bot_token.as_deref(), Some("bot-token-0001"));
        assert_eq!(resp.ilink_bot_id.as_deref(), Some("bot-10001"));
        assert_eq!(resp.ilink_user_id.as_deref(), Some("user-10001"));
        assert_eq!(
            resp.baseurl.as_deref(),
            Some("https://ilinkai.weixin.qq.com")
        );
    }

    #[test]
    fn updates_batch_round_trip_and_message_id_forms() {
        let raw =
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/updates_batch.json"));
        let resp: UpdatesResp = serde_json::from_str(raw).unwrap();
        let msgs = resp.msgs.as_ref().unwrap();
        assert_eq!(msgs.len(), 2);
        // message_id > i64::MAX arrives as a number and parses exactly.
        assert_eq!(msgs[0].message_id.unwrap().0, 18_446_744_073_709_551_000);
        assert!(msgs[0].is_user_message());
        // message_id arrives as a decimal string and parses losslessly.
        assert_eq!(msgs[1].message_id.unwrap().0, 18_446_744_073_709_551_001);
        assert_eq!(msgs[1].message_type, Some(message_type::BOT));
        // Cursor + suggested timeout survive the round trip.
        assert_eq!(resp.get_updates_buf.as_deref(), Some("cursor-two"));
        assert_eq!(resp.longpolling_timeout_ms, Some(35_000));
        let back: UpdatesResp =
            serde_json::from_str(&serde_json::to_string(&resp).unwrap()).unwrap();
        assert_eq!(resp, back);
    }

    #[test]
    fn unknown_fields_are_preserved() {
        let raw = r#"{"ret":0,"msgs":[{"message_id":5,"from_user_id":"p","future_field":123,
            "item_list":[{"type":1,"text_item":{"text":"hi"},"tool_call_start_item":{"tool_name":"x"}}]}]}"#;
        let resp: UpdatesResp = serde_json::from_str(raw).unwrap();
        let m = &resp.msgs.as_ref().unwrap()[0];
        assert_eq!(
            m.extra.get("future_field"),
            Some(&serde_json::json!(123))
        );
        let item = m.item_list.as_ref().unwrap().first().unwrap();
        assert!(item.extra.contains_key("tool_call_start_item"));
        // And the preserved fields round-trip back out.
        let out = serde_json::to_value(m).unwrap();
        assert_eq!(out.get("future_field"), Some(&serde_json::json!(123)));
    }

    #[test]
    fn malformed_message_is_skipped_and_good_ones_parse() {
        // One bad entry (item type is a string, not a number) must not
        // poison the whole batch: the poller would otherwise livelock
        // resending the same buf forever.
        let raw = r#"{"ret":0,"get_updates_buf":"b","msgs":[
            {"message_id":1,"from_user_id":"a","message_type":1},
            {"message_id":2,"from_user_id":"b","message_type":1,
             "item_list":[{"type":"text"}]},
            {"message_id":3,"from_user_id":"c","message_type":1}
        ]}"#;
        let resp: UpdatesResp = serde_json::from_str(raw).unwrap();
        let msgs = resp.msgs.as_ref().unwrap();
        assert_eq!(msgs.len(), 2, "malformed entry skipped, good ones kept");
        assert_eq!(msgs[0].message_id.unwrap().0, 1);
        assert_eq!(msgs[1].message_id.unwrap().0, 3);
        // Tolerated absences: no message_id / from_user_id still parses
        // (the poller skips id-less messages with a warning).
        let sparse: UpdatesResp = serde_json::from_str(
            r#"{"ret":0,"msgs":[{"seq":7,"message_type":1}]}"#,
        )
        .unwrap();
        let m = &sparse.msgs.as_ref().unwrap()[0];
        assert_eq!(m.message_id, None);
        assert_eq!(m.from_user_id, None);
        assert_eq!(m.seq, Some(7));
    }

    #[test]
    fn file_item_len_accepts_number_and_string() {
        let as_string: FileItem =
            serde_json::from_value(serde_json::json!({"len": "1234"})).unwrap();
        assert_eq!(as_string.len.as_deref(), Some("1234"));
        // Numbers are tolerated and stringified (canonical type: String).
        let as_number: FileItem =
            serde_json::from_value(serde_json::json!({"len": 2048})).unwrap();
        assert_eq!(as_number.len.as_deref(), Some("2048"));
        let absent: FileItem = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(absent.len, None);
        // Serialize keeps the canonical string form.
        assert_eq!(
            serde_json::to_value(&as_number).unwrap()["len"],
            serde_json::json!("2048")
        );
    }

    #[test]
    fn context_token_is_omitted_not_null() {
        let mut env = MsgEnvelope {
            from_user_id: String::new(),
            to_user_id: "peer".into(),
            client_id: "c1".into(),
            message_type: message_type::BOT,
            message_state: message_state::FINISH,
            item_list: vec![Item::text("hi")],
            context_token: None,
        };
        let v = serde_json::to_value(&env).unwrap();
        assert!(!v.as_object().unwrap().contains_key("context_token"));
        env.context_token = Some("tk".into());
        let v = serde_json::to_value(&env).unwrap();
        assert_eq!(v.get("context_token"), Some(&serde_json::json!("tk")));
    }

    #[test]
    fn send_fixtures_parse() {
        let ok: SendResp = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/send_ok.json"
        )))
        .unwrap();
        assert_eq!(ok.message_id, Some(MessageId(18_446_744_073_709_551_500)));
        assert_eq!(ok.ret, Some(0));
        let no_id: SendResp = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/send_no_id.json"
        )))
        .unwrap();
        assert_eq!(no_id.ret, Some(0));
        assert_eq!(no_id.message_id, None);
    }

    #[test]
    fn err14_fixture_uses_code_field() {
        let raw = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/updates_err14.json"));
        let resp: UpdatesResp = serde_json::from_str(raw).unwrap();
        // muse deployments report the error in `code`, not `ret`/`errcode`.
        assert_eq!(resp.ret, None);
        assert_eq!(resp.errcode, None);
        assert_eq!(resp.code, Some(-14));
    }

    #[test]
    fn upload_resp_fixture_parses() {
        let raw =
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/upload_resp.json"));
        let resp: UploadResp = serde_json::from_str(raw).unwrap();
        assert_eq!(resp.upload_param.as_deref(), Some("enc-param-1"));
        assert_eq!(resp.thumb_upload_param.as_deref(), Some("thumb-param-1"));
        assert!(resp
            .upload_full_url
            .as_deref()
            .unwrap()
            .starts_with("https://novac2c.cdn.weixin.qq.com/c2c/upload?"));
    }

    #[test]
    fn inbound_media_fixture_parses() {
        let raw =
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/inbound_media.json"));
        let msg: Message = serde_json::from_str(raw).unwrap();
        let item = msg.item_list.as_ref().unwrap().first().unwrap();
        assert_eq!(item.r#type, item_type::IMAGE);
        let img = item.image_item.as_ref().unwrap();
        // Plain-hex aeskey preferred over media.aes_key for inbound decryption.
        assert_eq!(img.aeskey.as_deref(), Some("a3f2c1d4e5b60718293a4b5c6d7e8f90"));
        assert_eq!(img.media.as_ref().unwrap().encrypt_query_param.as_deref(), Some("dl-param-img"));
        assert_eq!(img.mid_size, Some(20_480));
    }

    #[test]
    fn inbound_quote_fixture_parses() {
        let raw =
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/inbound_quote.json"));
        let msg: Message = serde_json::from_str(raw).unwrap();
        let item = msg.item_list.as_ref().unwrap().first().unwrap();
        let quote = item.ref_msg.as_ref().unwrap();
        assert_eq!(quote.title.as_deref(), Some("summary line"));
        assert_eq!(quote.svr_id.as_deref(), Some("18446744073709550999"));
        let orig = quote.message_item.as_ref().unwrap();
        assert_eq!(orig.text_content(), Some("original text"));
        assert_eq!(item.text_content(), Some("reply text"));
    }

    #[test]
    fn base_info_defaults_to_channel_version() {
        assert_eq!(BaseInfo::new().channel_version, "2.2.0");
    }
}
