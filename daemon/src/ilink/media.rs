//! Media upload/download (§Media): AES-128-ECB + PKCS7 crypto, the
//! getuploadurl pipeline (hex-string aeskey quirk), CDN upload requiring the
//! `x-encrypted-param` response header, host allow-listed downloads.

use std::time::Duration;

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyInit};
use base64::Engine as _;
use md5::{Digest, Md5};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};

use crate::ilink::errors::{classify, IlinkError};
use crate::ilink::types::{item_type, CdnMedia, ImageItem, FileItem, Item, UploadReq, UploadResp,
                          VoiceItem,
    VideoItem};
use crate::net::client::Transport;
use crate::net::headers::{build_with_body, IlinkHeaders};

type Aes128EcbEnc = ecb::Encryptor<aes::Aes128>;
type Aes128EcbDec = ecb::Decryptor<aes::Aes128>;

/// Single-POST upload cap (§Media limits).
pub const MAX_MEDIA_BYTES: usize = 100 * 1024 * 1024;
/// CDN upload is one big POST: 120 s timeout.
pub const CDN_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// 5xx retry ladder: ×3 retries.
pub const CDN_UPLOAD_RETRIES: usize = 3;
pub const CDN_UPLOAD_RETRY_DELAY: Duration = Duration::from_millis(500);
/// getuploadurl call timeout (muse: 20 s).
pub const UPLOAD_URL_TIMEOUT: Duration = Duration::from_secs(20);
/// Download timeouts per §Media caps: image 30 s / file 60 s / voice 60 s /
/// video 120 s.
pub const DL_TIMEOUT_IMAGE: Duration = Duration::from_secs(30);
pub const DL_TIMEOUT_FILE: Duration = Duration::from_secs(60);
pub const DL_TIMEOUT_VOICE: Duration = Duration::from_secs(60);
pub const DL_TIMEOUT_VIDEO: Duration = Duration::from_secs(120);

/// SSRF guard (hermes allow-list).
pub const ALLOWED_DL_HOSTS: [&str; 7] = [
    "novac2c.cdn.weixin.qq.com",
    "ilinkai.weixin.qq.com",
    "wx.qlogo.cn",
    "thirdwx.qlogo.cn",
    "res.wx.qq.com",
    "mmbiz.qpic.cn",
    "mmbiz.qlogo.cn",
];

/// Query-component encoding for CDN params: everything except RFC 3986
/// unreserved characters (muse `quote(param, safe='')`).
const CDN_SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

/// Message item types that carry media (outbound; §sendmessage enums).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    Voice,
    File,
}

impl MediaKind {
    /// Message item type enum value.
    pub fn item_type(self) -> i64 {
        match self {
            MediaKind::Image => item_type::IMAGE,
            MediaKind::Voice => item_type::VOICE,
            MediaKind::File => item_type::FILE,
            MediaKind::Video => item_type::VIDEO,
        }
    }
}

/// getuploadurl media_type is a DIFFERENT enum (UploadMediaType):
/// IMAGE=1 VIDEO=2 FILE=3 VOICE=4 — muse maps {2:1, 5:2, 4:3, 3:4}.
pub fn upload_media_type(item_type_value: i64) -> Option<i64> {
    match item_type_value {
        2 => Some(1), // IMAGE
        5 => Some(2), // VIDEO
        4 => Some(3), // FILE
        3 => Some(4), // VOICE
        _ => None,
    }
}

/// Per-type download timeout (§Media caps/timeouts).
pub fn download_timeout(kind: MediaKind) -> Duration {
    match kind {
        MediaKind::Image => DL_TIMEOUT_IMAGE,
        MediaKind::File | MediaKind::Voice => DL_TIMEOUT_FILE,
        MediaKind::Video => DL_TIMEOUT_VIDEO,
    }
}

/// AES-128-ECB encrypt with PKCS7 padding.
pub fn encrypt_ecb_pkcs7(key: &[u8; 16], data: &[u8]) -> Vec<u8> {
    Aes128EcbEnc::new(key.into()).encrypt_padded_vec_mut::<Pkcs7>(data)
}

/// AES-128-ECB decrypt with TOLERANT PKCS7 unpad: invalid padding returns the
/// undecorated plaintext instead of erroring (upstream sends both padded and
/// unpadded bodies in the wild).
pub fn decrypt_ecb_pkcs7_tolerant(key: &[u8; 16], ciphertext: &[u8]) -> Vec<u8> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return ciphertext.to_vec();
    }
    let mut buf = ciphertext.to_vec();
    let mut dec = Aes128EcbDec::new(key.into());
    for block in buf.chunks_exact_mut(16) {
        let block = aes::cipher::generic_array::GenericArray::from_mut_slice(block);
        dec.decrypt_block_mut(block);
    }
    // Tolerant unpad: valid PKCS7 → truncated, anything else → as-is.
    let n = *buf.last().expect("non-empty checked") as usize;
    if (1..=16).contains(&n)
        && n <= buf.len()
        && buf[buf.len() - n..].iter().all(|&b| b as usize == n)
    {
        buf.truncate(buf.len() - n);
    }
    buf
}

/// Dual-format inbound key parser (§Media download): base64 → 16 raw bytes,
/// or base64 → 32 hex chars → 16 bytes. Anything else decodable ≥16 bytes
/// falls back to the first 16 (acp behavior).
pub fn parse_aes_key(s: &str) -> Option<[u8; 16]> {
    let decoded = base64::engine::general_purpose::STANDARD.decode(s).ok()?;
    key_from_decoded(decoded)
}

fn key_from_decoded(decoded: Vec<u8>) -> Option<[u8; 16]> {
    let mut key = [0u8; 16];
    match decoded.len() {
        16 => {
            key.copy_from_slice(&decoded);
            Some(key)
        }
        32 => {
            let hex_str = String::from_utf8(decoded).ok()?;
            hex_aes_key(&hex_str)
        }
        n if n > 16 => {
            key.copy_from_slice(&decoded[..16]);
            Some(key)
        }
        _ => None,
    }
}

/// Plain-hex 16-byte key (images often carry `image_item.aeskey` this way).
pub fn hex_aes_key(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 16];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

/// Resolve the inbound decryption key for an image item: prefer the
/// plain-hex `image_item.aeskey`, fall back to `media.aes_key` dual-format.
pub fn image_key(item: &Item) -> Option<[u8; 16]> {
    let img = item.image_item.as_ref()?;
    if let Some(key) = img.aeskey.as_deref().and_then(hex_aes_key) {
        return Some(key);
    }
    let media = img.media.as_ref()?;
    let b64 = media.aes_key.as_deref()?;
    parse_aes_key(b64)
}

/// The inbound download source for an item's media: `full_url` when the
/// server supplied one, else the raw `encrypt_query_param` (§Media).
pub fn item_media_param(item: &Item) -> Option<String> {
    let media = item
        .image_item
        .as_ref()
        .and_then(|i| i.media.as_ref())
        .or_else(|| item.video_item.as_ref().and_then(|v| v.media.as_ref()))
        .or_else(|| item.file_item.as_ref().and_then(|f| f.media.as_ref()))
        .or_else(|| item.voice_item.as_ref().and_then(|v| v.media.as_ref()))?;
    media
        .full_url
        .clone()
        .or_else(|| media.encrypt_query_param.clone())
}

/// The AES key for an inbound item (images prefer the plain-hex aeskey).
pub fn item_key(item: &Item) -> Option<[u8; 16]> {
    match item.r#type {
        item_type::IMAGE => image_key(item),
        _ => {
            let media = item
                .video_item
                .as_ref()
                .and_then(|v| v.media.as_ref())
                .or_else(|| item.file_item.as_ref().and_then(|f| f.media.as_ref()))
                .or_else(|| item.voice_item.as_ref().and_then(|v| v.media.as_ref()))?;
            parse_aes_key(media.aes_key.as_deref()?)
        }
    }
}

/// MediaKind + extension for an inbound item (§Media: 2→jpg, 3→silk,
/// 4→bin, 5→mp4).
pub fn item_kind(item: &Item) -> Option<(MediaKind, &'static str)> {
    match item.r#type {
        item_type::IMAGE => Some((MediaKind::Image, "jpg")),
        item_type::VOICE => Some((MediaKind::Voice, "silk")),
        item_type::FILE => Some((MediaKind::File, "bin")),
        item_type::VIDEO => Some((MediaKind::Video, "mp4")),
        _ => None,
    }
}

/// MIME type for a downloaded inbound medium.
pub fn media_mime(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image/jpeg",
        MediaKind::Video => "video/mp4",
        MediaKind::Voice => "audio/silk",
        MediaKind::File => "application/octet-stream",
    }
}

/// Strip a file name down to a safe single path segment.
pub fn safe_file_name(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    let cleaned = cleaned.trim_matches('_');
    (!cleaned.is_empty() && !cleaned.starts_with('.')).then(|| cleaned.to_string())
}

/// `n` random bytes from `path` (production: /dev/urandom). Errors are
/// returned — never a time/pid PRNG fallback, these bytes are AES keys and
/// filekeys.
pub fn random_bytes_from(path: &str, n: usize) -> Result<Vec<u8>, IlinkError> {
    let mut out = vec![0u8; n];
    std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut out))
        .map_err(IlinkError::from)?;
    Ok(out)
}

/// `n` random bytes from /dev/urandom. On failure this returns an error —
/// no PRNG fallback for AES keys / filekeys.
pub fn random_bytes(n: usize) -> Result<Vec<u8>, IlinkError> {
    random_bytes_from("/dev/urandom", n)
}

/// 32-char lowercase hex filekey from 16 random bytes (muse "%032x").
pub fn new_filekey() -> Result<String, IlinkError> {
    Ok(hex_encode(&random_bytes(16)?))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn hex_md5(data: &[u8]) -> String {
    hex_encode(&Md5::digest(data))
}

/// Enforce the 100 MB single-POST cap (uploads) / download cap.
pub fn check_media_size(len: usize) -> Result<(), IlinkError> {
    if len > MAX_MEDIA_BYTES {
        Err(IlinkError::TooLarge(len))
    } else {
        Ok(())
    }
}

/// `{cdn}/download?encrypted_query_param=<urlencoded>` (§Media download).
pub fn cdn_download_url(cdn_base: &str, param: &str) -> String {
    format!(
        "{cdn_base}/download?encrypted_query_param={}",
        utf8_percent_encode(param, CDN_SET)
    )
}

/// `{cdn}/upload?encrypted_query_param=<urlencoded>&filekey=<urlencoded>`.
pub fn cdn_upload_url(cdn_base: &str, upload_param: &str, filekey: &str) -> String {
    format!(
        "{cdn_base}/upload?encrypted_query_param={}&filekey={}",
        utf8_percent_encode(upload_param, CDN_SET),
        utf8_percent_encode(filekey, CDN_SET)
    )
}

/// Exact-host allow-list check on an absolute URL.
pub fn host_allowed(url: &str) -> bool {
    let rest = match url.split_once("://") {
        Some((_, r)) => r,
        None => return false,
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    ALLOWED_DL_HOSTS.contains(&host.as_str())
}

/// Result of the upload pipeline — everything needed to build the outbound
/// message item.
#[derive(Debug, Clone)]
pub struct UploadedMedia {
    /// {encrypt_query_param, aes_key (base64 of the hex-string bytes), encrypt_type: 1}.
    pub media: CdnMedia,
    /// 32-char lowercase hex filekey sent in getuploadurl.
    pub filekey: String,
    /// Hex MD5 of the plaintext.
    pub md5: String,
    pub rawsize: usize,
    /// Ciphertext size (PKCS7-padded) — goes into image_item.mid_size /
    /// video_item.video_size.
    pub cipher_size: usize,
}

/// The 5-step upload pipeline (§Media step-by-step):
/// 1. key/filekey/md5 generation + AES-128-ECB encryption
/// 2. getuploadurl (media_type = UploadMediaType map, aeskey HEX STRING)
/// 3. upload URL: prefer upload_full_url, else built from upload_param
/// 4. POST ciphertext octet-stream; success REQUIRES x-encrypted-param;
///    5xx retries ×3, 4xx aborts
/// 5. outbound aes_key = base64(hex-string bytes) — NOT base64(raw key).
pub async fn upload_media(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    cdn_base: &str,
    to: &str,
    kind: MediaKind,
    data: &[u8],
) -> Result<UploadedMedia, IlinkError> {
    check_media_size(data.len())?;
    let media_type = upload_media_type(kind.item_type()).ok_or(IlinkError::Upstream {
        code: -1,
        errmsg: format!("media kind {:?} has no upload type", kind),
    })?;
    let key_bytes = random_bytes(16)?;
    let mut key = [0u8; 16];
    key.copy_from_slice(&key_bytes);
    let aeskey_hex = hex_encode(&key);
    let filekey = new_filekey()?;
    let rawfilemd5 = hex_md5(data);
    let ciphertext = encrypt_ecb_pkcs7(&key, data);

    // 2. getuploadurl — note the hex-string aeskey (NOT raw, NOT base64).
    let req = UploadReq {
        filekey: filekey.clone(),
        media_type,
        to_user_id: to.to_string(),
        rawsize: data.len() as u64,
        rawfilemd5: rawfilemd5.clone(),
        filesize: ciphertext.len() as u64,
        no_need_thumb: true,
        aeskey: aeskey_hex.clone(),
        base_info: crate::ilink::types::BaseInfo::new(),
    };
    let http = build_with_body(
        headers,
        "/ilink/bot/getuploadurl",
        None,
        &serde_json::to_value(&req)?,
    );
    let resp = super::send(t, http, UPLOAD_URL_TIMEOUT).await?;
    let upload: UploadResp = serde_json::from_slice(&resp.body)?;
    if let Some(ret) = upload.ret.filter(|r| *r != 0) {
        return Err(classify(ret, upload.errmsg.as_deref().unwrap_or("")));
    }
    // 3. Prefer the server-provided full URL — same SSRF allow-list as
    // downloads applies to uploads.
    let url = match upload
        .upload_full_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        Some(full) => {
            if !host_allowed(full) {
                let host = full
                    .split_once("://")
                    .map(|(_, r)| r)
                    .unwrap_or(full)
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or(full)
                    .to_string();
                return Err(IlinkError::BlockedHost(host));
            }
            full.to_string()
        }
        None => match upload.upload_param.as_deref() {
            Some(param) => cdn_upload_url(cdn_base, param, &filekey),
            None => {
                return Err(IlinkError::Upstream {
                    code: -1,
                    errmsg: "getuploadurl returned neither upload_param nor upload_full_url"
                        .into(),
                })
            }
        },
    };

    // 4. POST the ciphertext (octet-stream); 5xx → retry ×3; 4xx → abort.
    let mut last_err: Option<IlinkError> = None;
    for attempt in 0..=CDN_UPLOAD_RETRIES {
        let req = http::Request::builder()
            .method(http::Method::POST)
            .uri(&url)
            .header("content-type", "application/octet-stream")
            .body(bytes::Bytes::copy_from_slice(&ciphertext))
            .map_err(|e| IlinkError::Upstream {
                code: -1,
                errmsg: format!("bad upload url: {e}"),
            })?;
        let upload_resp = super::send(t, req, CDN_UPLOAD_TIMEOUT).await;
        match upload_resp {
            Ok(resp) => {
                let status = resp.status;
                if (500..600).contains(&status) {
                    let msg = header_value(&resp.headers, "x-error-message")
                        .unwrap_or_else(|| "CDN 5xx".into());
                    log::warn!("CDN upload 5xx (attempt {attempt}): {msg}");
                    last_err = Some(IlinkError::Upstream {
                        code: status as i64,
                        errmsg: msg,
                    });
                    tokio::time::sleep(CDN_UPLOAD_RETRY_DELAY).await;
                    continue;
                }
                if !(200..300).contains(&status) {
                    // 4xx (and anything else): abort immediately.
                    let msg = header_value(&resp.headers, "x-error-message")
                        .unwrap_or_else(|| format!("HTTP {status}"));
                    return Err(IlinkError::Upstream {
                        code: status as i64,
                        errmsg: msg,
                    });
                }
                // Success REQUIRES the download param header.
                let download_param = header_value(&resp.headers, "x-encrypted-param")
                    .ok_or(IlinkError::NoEncryptedParam)?;
                // 5. Outbound aes_key = base64 of the HEX-STRING bytes
                // (44-char b64 of the 32 ascii hex chars).
                let aes_key_b64 =
                    base64::engine::general_purpose::STANDARD.encode(aeskey_hex.as_bytes());
                return Ok(UploadedMedia {
                    media: CdnMedia {
                        encrypt_query_param: Some(download_param),
                        aes_key: Some(aes_key_b64),
                        encrypt_type: Some(1),
                        full_url: None,
                    },
                    filekey,
                    md5: rawfilemd5,
                    rawsize: data.len(),
                    cipher_size: ciphertext.len(),
                });
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or(IlinkError::NoEncryptedParam))
}

fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

/// Build the outbound message item for an uploaded medium (§sendmessage):
/// IMAGE carries mid_size = ciphertext size; VIDEO carries video_size +
/// play_length; FILE carries file_name/md5/len where len is a STRING of the
/// plaintext size. Outbound VOICE is dropped upstream → error.
pub fn outbound_item(
    upload: &UploadedMedia,
    kind: MediaKind,
    file_name: Option<&str>,
    play_length_ms: Option<u64>,
) -> Result<Item, IlinkError> {
    let item = match kind {
        MediaKind::Voice => {
            return Err(IlinkError::Upstream {
                code: -1,
                errmsg: "outbound voice is dropped by iLink upstream".into(),
            })
        }
        MediaKind::Image => Item {
            r#type: item_type::IMAGE,
            text_item: None,
            image_item: Some(ImageItem {
                media: Some(upload.media.clone()),
                thumb_media: None,
                aeskey: None,
                url: None,
                mid_size: Some(upload.cipher_size as u64),
            }),
            video_item: None,
            file_item: None,
            voice_item: None,
            ref_msg: None,
            extra: Default::default(),
        },
        MediaKind::Video => Item {
            r#type: item_type::VIDEO,
            text_item: None,
            image_item: None,
            video_item: Some(VideoItem {
                media: Some(upload.media.clone()),
                thumb_media: None,
                video_size: Some(upload.cipher_size as u64),
                play_length: play_length_ms,
            }),
            file_item: None,
            voice_item: None,
            ref_msg: None,
            extra: Default::default(),
        },
        MediaKind::File => Item {
            r#type: item_type::FILE,
            text_item: None,
            image_item: None,
            video_item: None,
            file_item: Some(FileItem {
                media: Some(upload.media.clone()),
                file_name: file_name.map(str::to_string),
                md5: Some(upload.md5.clone()),
                // Upstream quirk: len is a STRING of the plaintext size.
                len: Some(upload.rawsize.to_string()),
            }),
            voice_item: None,
            ref_msg: None,
            extra: Default::default(),
        },
    };
    Ok(item)
}

/// Outbound voice item (yuuouu `send_voice` parity, app/ilink.py:921-953):
/// native `voice_item` with 16-bit/8 kHz SILK metadata. NOTE: muse/hermes/
/// openclaw all report upstream accepts this send (ret 0) but never renders
/// the bubble — yuuouu ships the endpoint anyway for client parity, so the
/// compat `/api/send_voice` route allows it; the canonical API keeps its
/// static 400.
pub fn outbound_voice_item(upload: &UploadedMedia, playtime_ms: u64, text: &str) -> Item {
    Item {
        r#type: item_type::VOICE,
        text_item: None,
        image_item: None,
        video_item: None,
        file_item: None,
        voice_item: Some(VoiceItem {
            media: Some(upload.media.clone()),
            text: (!text.is_empty()).then(|| text.to_string()),
            playtime: Some(playtime_ms),
            encode_type: Some(1),
            bits_per_sample: Some(16),
            sample_rate: Some(8000),
        }),
        ref_msg: None,
        extra: Default::default(),
    }
}

/// SILK v3 magic (`#!SILK_V3`), optionally prefixed by the 0x02 length byte
/// WeChat files carry (yuuouu `is_silk`, app/media.py:429-431).
pub fn is_silk(data: &[u8]) -> bool {
    const MAGIC: &[u8] = b"#!SILK_V3";
    data.starts_with(MAGIC) || (data.starts_with(&[0x02]) && data[1..].starts_with(MAGIC))
}

/// Download (and optionally decrypt) a medium. `url_or_param` is either the
/// full `media.full_url` (host allow-listed) or a raw
/// `encrypt_query_param` (built onto the CDN base). The key, when given,
/// is used for tolerant AES-128-ECB decryption.
pub async fn download_media(
    t: &dyn Transport,
    cdn_base: &str,
    url_or_param: &str,
    key: Option<&[u8; 16]>,
    timeout: Duration,
) -> Result<Vec<u8>, IlinkError> {
    let url = if url_or_param.starts_with("http://") || url_or_param.starts_with("https://") {
        url_or_param.to_string()
    } else {
        cdn_download_url(cdn_base, url_or_param)
    };
    if !host_allowed(&url) {
        return Err(IlinkError::BlockedHost(
            url.split('/').nth(2).unwrap_or(&url).to_string(),
        ));
    }
    let req = http::Request::builder()
        .method(http::Method::GET)
        .uri(&url)
        .body(bytes::Bytes::new())?;
    // Enforce the 100 MB cap at the transport: an oversized Content-Length
    // fails BEFORE the body is buffered.
    let resp = super::send_capped(t, req, timeout, Some(MAX_MEDIA_BYTES)).await?;
    if !(200..300).contains(&resp.status) {
        return Err(IlinkError::Upstream {
            code: resp.status as i64,
            errmsg: format!("download HTTP {}", resp.status),
        });
    }
    // Guard the declared size too (transports that do not enforce the cap),
    // before buffering into the plaintext path.
    if let Some(declared) = header_value(&resp.headers, "content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        check_media_size(declared)?;
    }
    // And the post-read check stays: chunked bodies have no Content-Length.
    check_media_size(resp.body.len())?;
    let body = resp.body.to_vec();
    Ok(match key {
        Some(key) => decrypt_ecb_pkcs7_tolerant(key, &body),
        None => body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::{block_on, FakeTransport, Scripted};
    use crate::net::client::HttpResponse;
    use bytes::Bytes;

    fn json_resp(v: &serde_json::Value) -> Scripted {
        Scripted::Resp(HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(v.to_string()),
        })
    }

    fn cdn_resp(status: u16, headers: Vec<(String, String)>, body: &[u8]) -> Scripted {
        Scripted::Resp(HttpResponse {
            status,
            headers,
            body: Bytes::copy_from_slice(body),
        })
    }

    fn headers() -> IlinkHeaders {
        IlinkHeaders {
            base_url: "https://ilinkai.weixin.qq.com".into(),
            token: Some("tok".into()),
            channel_version: crate::net::headers::CHANNEL_VERSION.into(),
        }
    }

    const CDN: &str = "https://novac2c.cdn.weixin.qq.com/c2c";

    #[test]
    fn nist_ecb_aes128_known_answer() {
        // NIST SP 800-38A F.1.1 ECB-AES128.Encrypt, block #1.
        let key = hex_aes_key("2b7e151628aed2a6abf7158809cf4f3c").unwrap();
        let pt = hex_aes_key("6bc1bee22e409f96e93d7e117393172a").unwrap();
        let ct = encrypt_ecb_pkcs7(&key, &pt);
        assert_eq!(ct.len(), 32, "16 bytes + full PKCS7 pad block");
        assert_eq!(
            hex_encode(&ct[..16]),
            "3ad77bb40d7a3660a89ecaf32466ef97"
        );
        // Full 4-block NIST plaintext round-trips through encrypt+decrypt.
        let nist_pt = hex_decode_nist(
            "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51\
             30c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710",
        );
        let ct2 = encrypt_ecb_pkcs7(&key, &nist_pt);
        assert_eq!(decrypt_ecb_pkcs7_tolerant(&key, &ct2), nist_pt);
    }

    fn hex_decode_nist(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn pkcs7_edge_cases() {
        let key = [7u8; 16];
        // Block-aligned plaintext gets a full 0x10 pad block.
        let ct = encrypt_ecb_pkcs7(&key, &[0xAB; 16]);
        assert_eq!(ct.len(), 32);
        assert_eq!(decrypt_ecb_pkcs7_tolerant(&key, &ct), vec![0xAB; 16]);
        // 5-byte payload → 11 bytes of 0x0b padding.
        let ct5 = encrypt_ecb_pkcs7(&key, b"hello");
        assert_eq!(ct5.len(), 16);
        assert_eq!(decrypt_ecb_pkcs7_tolerant(&key, &ct5), b"hello".to_vec());
        // Tolerant: garbage padding → returned as-is, no error.
        let mut garbage = vec![0u8; 16];
        garbage[15] = 0x99; // invalid pad value
        let out = decrypt_ecb_pkcs7_tolerant(&key, &garbage);
        assert_eq!(out.len(), 16);
        // Non-multiple length passes through untouched.
        assert_eq!(decrypt_ecb_pkcs7_tolerant(&key, b"123"), b"123");
    }

    #[test]
    fn dual_format_key_parsing() {
        // base64 of 16 raw bytes.
        let raw_key: [u8; 16] = [0x0f, 0x1e, 0x2d, 0x3c, 0x4b, 0x5a, 0x69, 0x78, 0x87, 0x96,
            0xa5, 0xb4, 0xc3, 0xd2, 0xe1, 0xf0];
        let b64_raw = base64::engine::general_purpose::STANDARD.encode(raw_key);
        assert_eq!(parse_aes_key(&b64_raw), Some(raw_key));
        // base64 of a 32-char hex STRING (the outbound quirk).
        let hex_str = "a3f2c1d4e5b60718293a4b5c6d7e8f90";
        let b64_hex = base64::engine::general_purpose::STANDARD.encode(hex_str.as_bytes());
        assert_eq!(
            parse_aes_key(&b64_hex),
            hex_aes_key(hex_str),
            "b64(hex-string) parses to the same 16 bytes"
        );
        // Plain hex helper (image_item.aeskey).
        assert_eq!(hex_aes_key(hex_str), hex_aes_key(hex_str.to_uppercase().as_str()));
        assert_eq!(hex_aes_key("short"), None);
        assert_eq!(hex_aes_key("zz3f2c1d4e5b60718293a4b5c6d7e8f9"), None);
        // Undecodable input.
        assert_eq!(parse_aes_key("!!!"), None);
        // Fallback: >16 decoded bytes → first 16.
        let long = vec![1u8; 24];
        let long_b64 = base64::engine::general_purpose::STANDARD.encode(&long);
        assert_eq!(parse_aes_key(&long_b64).unwrap(), [1u8; 16]);
    }

    #[test]
    fn upload_url_building_and_host_allow_list() {
        let u = cdn_upload_url(CDN, "enc param/x?y", "0abc-def");
        assert_eq!(
            u,
            format!("{CDN}/upload?encrypted_query_param=enc%20param%2Fx%3Fy&filekey=0abc-def")
        );
        let d = cdn_download_url(CDN, "dl/param 1");
        assert_eq!(d, format!("{CDN}/download?encrypted_query_param=dl%2Fparam%201"));
        assert!(host_allowed(&d));
        assert!(host_allowed("https://novac2c.cdn.weixin.qq.com/c2c/download?a=1"));
        assert!(host_allowed("https://ilinkai.weixin.qq.com/x"));
        assert!(host_allowed("https://mmbiz.qlogo.cn/mmsns/abc"));
        // SSRF rejects: evil hosts, lookalike suffix hosts, no scheme.
        assert!(!host_allowed("https://evil.example.com/download"));
        assert!(!host_allowed("https://novac2c.cdn.weixin.qq.com.evil.com/download"));
        assert!(!host_allowed("http://192.168.30.1/admin"));
        assert!(!host_allowed("/relative/path"));
    }

    #[test]
    fn upload_media_type_map_matches_muse() {
        // muse: upload_type = {2: 1, 3: 4, 4: 3, 5: 2}[media_type]
        assert_eq!(upload_media_type(2), Some(1)); // IMAGE→1
        assert_eq!(upload_media_type(5), Some(2)); // VIDEO→2
        assert_eq!(upload_media_type(4), Some(3)); // FILE→3
        assert_eq!(upload_media_type(3), Some(4)); // VOICE→4
        assert_eq!(upload_media_type(1), None, "text has no upload type");
        assert_eq!(upload_media_type(11), None);
    }

    #[test]
    fn size_cap_enforced() {
        assert!(check_media_size(MAX_MEDIA_BYTES).is_ok());
        assert!(matches!(
            check_media_size(MAX_MEDIA_BYTES + 1),
            Err(IlinkError::TooLarge(_))
        ));
    }

    #[test]
    fn random_bytes_never_falls_back_to_a_prng() {
        let ok = random_bytes(16).expect("urandom available on test hosts");
        assert_eq!(ok.len(), 16);
        // An unreadable source is an error — never time/pid bytes for keys.
        assert!(random_bytes_from("/nonexistent/urandom", 16).is_err());
        assert!(random_bytes_from("/dev/null", 16).is_err(), "EOF read is an error");
        // filekey helper surfaces the same failure mode.
        assert!(new_filekey().is_ok());
    }

    #[test]
    fn upload_full_url_host_is_allow_listed() {
        // SSRF: getuploadurl must not be able to point the CDN POST anywhere.
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":0,"upload_full_url":"https://evil.example.com/upload?a=1"}
        ))]);
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, b"x"));
        assert!(matches!(out, Err(IlinkError::BlockedHost(_))));
        // Only the getuploadurl call happened — no POST to the evil host.
        assert_eq!(t.request_count(), 1);
        assert!(t.last_request().url.contains("getuploadurl"));
    }

    #[test]
    fn download_rejects_oversized_content_length() {
        // Declared size over the cap → rejected before buffering/decrypting.
        let t = FakeTransport::new(vec![cdn_resp(
            200,
            vec![("content-length".into(), format!("{}", MAX_MEDIA_BYTES + 1))],
            b"tiny",
        )]);
        let out = block_on(download_media(&t, CDN, "param", None, DL_TIMEOUT_IMAGE));
        assert!(matches!(out, Err(IlinkError::TooLarge(_))), "got {out:?}");
        // Under the cap (with body matching) → fine.
        let t2 = FakeTransport::new(vec![cdn_resp(
            200,
            vec![("content-length".into(), "4".into())],
            b"tiny",
        )]);
        assert!(block_on(download_media(&t2, CDN, "param", None, DL_TIMEOUT_IMAGE)).is_ok());
    }

    #[test]
    fn getuploadurl_golden_body() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"upload_param":"enc-p"})),
            cdn_resp(200, vec![("x-encrypted-param".into(), "dl-p".into())], b""),
        ]);
        let data = b"plaintext bytes";
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, data))
            .expect("upload ok");

        let body = t.request(0).body_json();
        let filekey = body["filekey"].as_str().unwrap();
        let aeskey = body["aeskey"].as_str().unwrap();
        // Exact field set per §Media (nothing more, nothing less).
        let mut keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "aeskey",
                "base_info",
                "filekey",
                "filesize",
                "media_type",
                "no_need_thumb",
                "rawfilemd5",
                "rawsize",
                "to_user_id"
            ]
        );
        // filekey: 32-char lowercase hex (16 random bytes).
        assert_eq!(filekey.len(), 32);
        assert!(filekey.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        // aeskey: HEX STRING of the 16-byte key (32 ascii chars), not b64.
        assert_eq!(aeskey.len(), 32);
        assert!(aeskey.bytes().all(|b| b.is_ascii_hexdigit()));
        // Sizes and md5.
        let plain_md5 = hex_md5(data);
        let cipher_len = encrypt_ecb_pkcs7(&hex_aes_key(aeskey).unwrap(), data).len();
        assert_eq!(body["rawsize"], serde_json::json!(data.len()));
        assert_eq!(body["rawfilemd5"], serde_json::json!(plain_md5));
        assert_eq!(body["filesize"], serde_json::json!(cipher_len));
        assert_eq!(body["media_type"], serde_json::json!(1), "IMAGE→1");
        assert_eq!(body["no_need_thumb"], serde_json::json!(true));
        assert_eq!(body["base_info"]["channel_version"], serde_json::json!("2.2.0"));

        // CDN POST: octet-stream ciphertext, upload URL built from param.
        let cdn_req = t.request(1);
        assert!(cdn_req.url.starts_with(&format!("{CDN}/upload?encrypted_query_param=enc-p")));
        assert!(cdn_req.url.contains(&format!("filekey={filekey}")));
        assert_eq!(cdn_req.header("content-type"), Some("application/octet-stream"));
        assert_eq!(
            cdn_req.body.as_deref().unwrap(),
            encrypt_ecb_pkcs7(&hex_aes_key(aeskey).unwrap(), data).as_slice()
        );
        // Result media: download param from header, aes_key = base64(hex-string).
        assert_eq!(out.media.encrypt_query_param.as_deref(), Some("dl-p"));
        let aes_key_b64 = out.media.aes_key.as_deref().unwrap();
        assert_eq!(
            aes_key_b64,
            base64::engine::general_purpose::STANDARD.encode(aeskey.as_bytes()),
            "outbound aes_key is base64 of the hex-string bytes (44 chars)"
        );
        assert_eq!(aes_key_b64.len(), 44);
        assert_eq!(out.media.encrypt_type, Some(1));
        assert_eq!(out.filekey, filekey);
        assert_eq!(out.rawsize, data.len());
        assert_eq!(out.cipher_size, cipher_len);
        assert_eq!(out.md5, plain_md5);
    }

    #[test]
    fn upload_prefers_full_url_and_maps_video_type() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::from_str::<serde_json::Value>(
                include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/upload_resp.json")),
            ).unwrap()),
            cdn_resp(200, vec![("x-encrypted-param".into(), "dl".into())], b""),
        ]);
        let data = b"video bytes";
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Video, data))
            .expect("upload ok");
        // upload_full_url preferred over upload_param.
        let cdn_req = t.request(1);
        assert!(cdn_req.url.starts_with("https://novac2c.cdn.weixin.qq.com/c2c/upload?"));
        assert_eq!(cdn_req.body.as_deref().unwrap(), encrypt_ecb_pkcs7(&hex_aes_key(
            // recover the hex key from the golden body's aeskey
            t.request(0).body_json()["aeskey"].as_str().unwrap()).unwrap(), data).as_slice());
        // media_type 2 = VIDEO in the UploadMediaType enum.
        assert_eq!(t.request(0).body_json()["media_type"], serde_json::json!(2));
        assert_eq!(out.media.encrypt_query_param.as_deref(), Some("dl"));
    }

    #[test]
    fn cdn_5xx_retries_three_times_then_succeeds() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"upload_param":"p"})),
            cdn_resp(500, vec![], b""),
            cdn_resp(502, vec![("x-error-message".into(), "upstream hiccup".into())], b""),
            cdn_resp(200, vec![("x-encrypted-param".into(), "dl".into())], b""),
        ]);
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, b"x"))
            .expect("retry then success");
        assert_eq!(out.media.encrypt_query_param.as_deref(), Some("dl"));
        assert_eq!(t.request_count(), 4);
    }

    #[test]
    fn cdn_5xx_exhausted_is_error() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"upload_param":"p"})),
            cdn_resp(500, vec![], b""),
            cdn_resp(500, vec![], b""),
            cdn_resp(500, vec![], b""),
            cdn_resp(500, vec![], b""),
        ]);
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, b"x"));
        assert!(matches!(out, Err(IlinkError::Upstream { code: 500, .. })));
        // 1 getuploadurl + 1 + 3 retries = 5 requests.
        assert_eq!(t.request_count(), 5);
    }

    #[test]
    fn cdn_4xx_aborts_without_retry() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"upload_param":"p"})),
            cdn_resp(403, vec![("x-error-message".into(), "forbidden".into())], b""),
        ]);
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, b"x"));
        assert!(matches!(out, Err(IlinkError::Upstream { code: 403, .. })));
        assert_eq!(t.request_count(), 2);
    }

    #[test]
    fn missing_x_encrypted_param_is_no_encrypted_param() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"upload_param":"p"})),
            cdn_resp(200, vec![], b""),
        ]);
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, b"x"));
        assert!(matches!(out, Err(IlinkError::NoEncryptedParam)));
    }

    #[test]
    fn getuploadurl_error_and_missing_params() {
        // ret != 0 → classified.
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":-14,"errmsg":"session expired"}
        ))]);
        let out = block_on(upload_media(&t, &headers(), CDN, "peer", MediaKind::Image, b"x"));
        assert!(matches!(out, Err(IlinkError::StaleSession)));
        // Neither upload_param nor upload_full_url → error.
        let t2 = FakeTransport::new(vec![json_resp(&serde_json::json!({"ret":0}))]);
        let out2 = block_on(upload_media(&t2, &headers(), CDN, "peer", MediaKind::Image, b"x"));
        assert!(matches!(out2, Err(IlinkError::Upstream { .. })));
    }

    #[test]
    fn outbound_items_carry_the_right_shapes() {
        let upload = UploadedMedia {
            media: CdnMedia {
                encrypt_query_param: Some("dl".into()),
                aes_key: Some("NDQ0NA==".into()),
                encrypt_type: Some(1),
                full_url: None,
            },
            filekey: "fk".into(),
            md5: "abc123".into(),
            rawsize: 100,
            cipher_size: 112,
        };
        let img = outbound_item(&upload, MediaKind::Image, None, None).unwrap();
        assert_eq!(img.r#type, item_type::IMAGE);
        let img_item = img.image_item.as_ref().unwrap();
        assert_eq!(img_item.mid_size, Some(112), "image mid_size = ciphertext size");
        assert_eq!(img_item.media.as_ref().unwrap().encrypt_query_param.as_deref(), Some("dl"));

        let vid = outbound_item(&upload, MediaKind::Video, None, Some(4321)).unwrap();
        let vid_item = vid.video_item.as_ref().unwrap();
        assert_eq!(vid_item.video_size, Some(112));
        assert_eq!(vid_item.play_length, Some(4321));

        let file = outbound_item(&upload, MediaKind::File, Some("report.pdf"), None).unwrap();
        let file_item = file.file_item.as_ref().unwrap();
        // Upstream quirk: file len is a STRING of the plaintext size.
        assert_eq!(serde_json::to_value(file_item).unwrap()["len"], serde_json::json!("100"));
        assert_eq!(file_item.md5.as_deref(), Some("abc123"));
        assert_eq!(file_item.file_name.as_deref(), Some("report.pdf"));

        // Outbound voice is dropped upstream.
        assert!(outbound_item(&upload, MediaKind::Voice, None, None).is_err());
    }

    #[test]
    fn download_with_param_and_key_decrypts() {
        let key: [u8; 16] = [9u8; 16];
        let plaintext = b"secret image bytes".to_vec();
        let ciphertext = encrypt_ecb_pkcs7(&key, &plaintext);
        let t = FakeTransport::new(vec![cdn_resp(
            200,
            vec![("content-type".into(), "application/octet-stream".into())],
            &ciphertext,
        )]);
        let out = block_on(download_media(&t, CDN, "dl param", Some(&key), DL_TIMEOUT_IMAGE))
            .expect("download ok");
        assert_eq!(out, plaintext);
        assert_eq!(
            t.last_request().url,
            format!("{CDN}/download?encrypted_query_param=dl%20param")
        );
    }

    #[test]
    fn download_full_url_and_rejects_disallowed_hosts() {
        // full_url (allowed host) passes through; no key → raw body.
        let t = FakeTransport::new(vec![cdn_resp(200, vec![], b"raw-bytes")]);
        let out = block_on(download_media(
            &t,
            CDN,
            "https://novac2c.cdn.weixin.qq.com/c2c/download?encrypted_query_param=x",
            None,
            DL_TIMEOUT_FILE,
        ))
        .unwrap();
        assert_eq!(out, b"raw-bytes");
        // SSRF: non-allow-listed host is rejected without a request.
        let t2 = FakeTransport::new(vec![]);
        let out2 = block_on(download_media(
            &t2,
            CDN,
            "https://evil.example.com/download?encrypted_query_param=x",
            None,
            DL_TIMEOUT_FILE,
        ));
        assert!(matches!(out2, Err(IlinkError::BlockedHost(_))));
        assert_eq!(t2.request_count(), 0);
    }

    #[test]
    fn download_http_error_is_upstream() {
        let t = FakeTransport::new(vec![cdn_resp(404, vec![], b"")]);
        let out = block_on(download_media(&t, CDN, "p", None, DL_TIMEOUT_IMAGE));
        assert!(matches!(out, Err(IlinkError::Upstream { code: 404, .. })));
    }

    #[test]
    fn inbound_image_key_prefers_plain_hex_aeskey() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/inbound_media.json"
        )))
        .unwrap();
        let msg: crate::ilink::types::Message = serde_json::from_value(fixture).unwrap();
        let item = msg.item_list.as_ref().unwrap().first().unwrap();
        let key = image_key(item).expect("key resolvable");
        assert_eq!(hex_encode(&key), "a3f2c1d4e5b60718293a4b5c6d7e8f90");
        // The dual-format media.aes_key would resolve to the same key.
        assert_eq!(
            parse_aes_key("YTNmMmMxZDRlNWI2MDcxODI5M2E0YjVjNmQ3ZThmOTA=").unwrap(),
            key
        );
    }

    #[test]
    fn per_type_download_timeouts() {
        assert_eq!(download_timeout(MediaKind::Image), Duration::from_secs(30));
        assert_eq!(download_timeout(MediaKind::Voice), Duration::from_secs(60));
        assert_eq!(download_timeout(MediaKind::File), Duration::from_secs(60));
        assert_eq!(download_timeout(MediaKind::Video), Duration::from_secs(120));
    }
}
