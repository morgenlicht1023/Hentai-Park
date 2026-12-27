use super::{Result, SourceFailure};
use encoding_rs::{Encoding, GB18030, UTF_16BE, UTF_16LE, UTF_8};
use park_domain::subtitles;
use sha2::{Digest, Sha256};
use uniffi::Record;

/// 字幕文本的原始字节上限。
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// 单条字幕文本允许的最大 Unicode 标量数。
const MAX_CUE_CHARS: usize = 8192;
/// 一份字幕允许的最大条数。
const MAX_CUES: usize = 50000;
const ALLOWED: [&Encoding; 4] = [&UTF_8, &UTF_16LE, &UTF_16BE, &GB18030];

#[derive(Clone, Debug, PartialEq, Eq, Record)]
pub struct VideoCue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Record)]
pub struct VideoSubtitle {
    pub format: String,
    pub encoding: String,
    /// 原始字节的 SHA-256。
    pub digest: String,
    pub cues: Vec<VideoCue>,
}

/// 解码字幕文本并输出带结束时间的字幕；超限时整份失败。
#[uniffi::export]
pub fn parse_video_subtitle(
    bytes: Vec<u8>,
    hint: String,
    encoding: Option<String>,
) -> Result<VideoSubtitle> {
    parse_subtitle_bytes(&bytes, &hint, encoding.as_deref())
}

/// 借用原始字节解析，语义与错误分类同导出函数；存储层落盘前校验不必再复制一份。
pub(crate) fn parse_subtitle_bytes(
    bytes: &[u8],
    hint: &str,
    encoding: Option<&str>,
) -> Result<VideoSubtitle> {
    let (text, selected) = decode(bytes, encoding)?;
    let start = text.trim_start();
    if start.contains('\0') {
        return Err(SourceFailure::Encoding);
    }
    match park_runtime::browser_document(&serde_json::Value::Null, bytes) {
        Ok(true) => return Err(SourceFailure::Parse),
        Err(_) => return Err(SourceFailure::ConfirmationRequired),
        Ok(false) => {}
    }
    let format = detect(start, hint)?;
    let cues = subtitles::parse(&text, format)
        .into_iter()
        .filter_map(|c| {
            let end_ms = c.end_ms?;
            (c.start_ms >= 0 && end_ms > c.start_ms && !c.text.trim().is_empty()).then_some(
                VideoCue {
                    start_ms: c.start_ms,
                    end_ms,
                    text: c.text,
                },
            )
        })
        .collect::<Vec<_>>();
    if cues.is_empty() {
        return Err(SourceFailure::NoTimeline);
    }
    if cues.len() > MAX_CUES {
        return Err(SourceFailure::Limit);
    }
    if cues.iter().any(|c| c.text.chars().count() > MAX_CUE_CHARS) {
        return Err(SourceFailure::Limit);
    }
    Ok(VideoSubtitle {
        format: format.to_owned(),
        encoding: selected.name().to_owned(),
        digest: format!("{:x}", Sha256::digest(bytes)),
        cues,
    })
}

fn decode(bytes: &[u8], encoding: Option<&str>) -> Result<(String, &'static Encoding)> {
    if bytes.len() > MAX_BYTES {
        return Err(SourceFailure::Limit);
    }
    if [&b"PK\x03\x04"[..], b"PK\x05\x06", b"PK\x07\x08"]
        .iter()
        .any(|s| bytes.starts_with(s))
    {
        return Err(SourceFailure::Archive);
    }
    let (bom, skip) = Encoding::for_bom(bytes).map_or((None, 0), |(enc, n)| (Some(enc), n));
    let data = &bytes[skip..];
    let requested = encoding
        .map(|label| label.trim())
        .filter(|label| !label.is_empty());
    if bom.is_none() && !requested.is_some_and(|l| is_utf16(l)) && data.contains(&0) {
        return Err(SourceFailure::Encoding);
    }
    let selected = match requested {
        Some(label) => Encoding::for_label(label.as_bytes()).ok_or(SourceFailure::Unsupported)?,
        None => bom.unwrap_or_else(|| {
            if std::str::from_utf8(data).is_ok() {
                UTF_8
            } else {
                GB18030
            }
        }),
    };
    if !ALLOWED.contains(&selected) || bom.is_some_and(|b| b != selected) {
        return Err(SourceFailure::Unsupported);
    }
    let text = selected
        .decode_without_bom_handling_and_without_replacement(data)
        .ok_or(SourceFailure::Encoding)?
        .into_owned();
    Ok((text, selected))
}

fn is_utf16(label: &str) -> bool {
    [UTF_16LE, UTF_16BE]
        .iter()
        .any(|e| Encoding::for_label(label.as_bytes()) == Some(*e))
}

/// `WEBVTT` 头或点分毫秒按 VTT，逗号毫秒按 SRT；`hint` 只在没有分隔符时使用。
fn detect<'a>(start: &str, hint: &'a str) -> Result<&'a str> {
    if start.starts_with("WEBVTT") {
        return Ok("vtt");
    }
    if start.lines().any(|line| line.trim_start().starts_with("Dialogue:"))
        && !start.contains("-->")
    {
        return Ok(if hint.eq_ignore_ascii_case("ssa") { "ssa" } else { "ass" });
    }
    let line = start
        .lines()
        .map(str::trim)
        .find(|line| line.contains("-->"))
        .ok_or(SourceFailure::NoTimeline)?;
    let head = line.split("-->").next().unwrap_or_default();
    let hint = hint.trim_start_matches('.').to_ascii_lowercase();
    Ok(match (head.rfind(','), head.rfind('.')) {
        (Some(_), None) => "srt",
        (None, Some(_)) | (Some(_), Some(_)) => "vtt",
        (None, None) if hint == "srt" => "srt",
        (None, None) if hint == "vtt" => "vtt",
        _ => return Err(SourceFailure::Unsupported),
    })
}
