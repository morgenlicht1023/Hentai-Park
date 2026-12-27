use regex_lite::Regex;
use std::sync::LazyLock;

#[derive(Clone, Debug)]
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub text: String,
}
fn clean(text: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    TAG.replace_all(text, "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .trim()
        .to_owned()
}
fn scale(fraction: &str) -> i64 {
    fraction.parse::<i64>().unwrap_or(0) * 10i64.pow(3 - fraction.len() as u32)
}
fn milliseconds(s: &str) -> Option<i64> {
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:([0-9]{1,3}):)?([0-9]{1,2}):([0-5][0-9])(?:[.,]([0-9]{1,3}))?$").unwrap()
    });
    let cap = TIME.captures(s)?;
    let hours = cap.get(1).map_or("0", |v| v.as_str()).parse::<i64>().ok()?;
    let minutes = cap[2].parse::<i64>().ok()?;
    if minutes >= 60 {
        return None;
    }
    let millis = cap.get(4).map_or(0, |v| scale(v.as_str()));
    Some((hours * 3600 + minutes * 60 + cap[3].parse::<i64>().ok()?) * 1000 + millis)
}
fn blocks(text: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let label = line.trim();
        if matches!(label, "NOTE" | "STYLE" | "REGION") || label.starts_with("NOTE ") {
            while lines.next_if(|l| !l.trim().is_empty()).is_some() {}
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(start) = parts.next() else { continue };
        if parts.next() != Some("-->") {
            continue;
        }
        let Some(end) = parts.next() else { continue };
        let mut body = Vec::new();
        while let Some(l) = lines.next_if(|l| !l.trim().is_empty()) {
            body.push(l);
        }
        if let (Some(start_ms), Some(end_ms)) = (milliseconds(start), milliseconds(end)) {
            let text = clean(&body.join("\n"));
            if end_ms > start_ms && !text.is_empty() {
                cues.push(Cue {
                    start_ms,
                    end_ms: Some(end_ms),
                    text,
                });
            }
        }
    }
    cues
}
fn lyrics(text: &str) -> Vec<Cue> {
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\[([0-9]{1,3}):([0-5][0-9])(?:[.:]([0-9]{1,3}))?\]").unwrap()
    });
    let mut values = Vec::new();
    let mut offset = 0;
    for line in text.lines() {
        let mut rest = line.trim();
        if let Some(n) = rest
            .to_ascii_lowercase()
            .strip_prefix("[offset:")
            .and_then(|s| s.strip_suffix(']'))
        {
            offset = n.parse::<i64>().unwrap_or(0);
            continue;
        }
        let mut times = Vec::new();
        while let Some(cap) = TIME.captures(rest) {
            times.push(
                (cap[1].parse::<i64>().unwrap() * 60 + cap[2].parse::<i64>().unwrap()) * 1000
                    + scale(cap.get(3).map_or("", |s| s.as_str())),
            );
            rest = &rest[cap.get(0).unwrap().end()..];
        }
        let label = clean(rest);
        if !label.is_empty() {
            for start_ms in times {
                values.push(Cue {
                    start_ms,
                    end_ms: None,
                    text: label.clone(),
                });
            }
        }
    }
    values.sort_by_key(|c| c.start_ms);
    let adjusted = |ms: i64| ms.saturating_add(offset).clamp(0, i64::from(i32::MAX));
    let mut next = None;
    let mut end = None;
    for cue in values.iter_mut().rev() {
        if next.is_some_and(|n| n > cue.start_ms) {
            end = next.map(adjusted);
        }
        next = Some(cue.start_ms);
        cue.end_ms = end;
        cue.start_ms = adjusted(cue.start_ms);
    }
    values
}
// ASS/SSA 的标准 Dialogue 行前九列是元数据，正文可含逗号。
fn dialogue(text: &str) -> Vec<Cue> {
    static STYLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
    text.lines()
        .filter_map(|line| {
            let mut fields = line.trim_start().strip_prefix("Dialogue:")?.splitn(10, ',');
            let start_ms = milliseconds(fields.nth(1)?.trim())?;
            let end_ms = milliseconds(fields.next()?.trim())?;
            let body = fields.nth(6)?;
            let text = STYLE.replace_all(body, "")
                .replace(r"\N", "\n")
                .replace(r"\n", "\n")
                .replace(r"\h", " ");
            let text = text.trim();
            (end_ms > start_ms && !text.is_empty()).then(|| Cue {
                start_ms,
                end_ms: Some(end_ms),
                text: text.to_owned(),
            })
        })
        .collect()
}

pub fn parse(text: &str, format: &str) -> Vec<Cue> {
    let normalized = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut cues = match format.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "lrc" => lyrics(&normalized),
        "srt" | "vtt" => blocks(&normalized),
        "ass" | "ssa" => dialogue(&normalized),
        _ => Vec::new(),
    };
    cues.sort_by_key(|v| v.start_ms);
    cues
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn times(format: &str, text: &str) -> Vec<(i64, Option<i64>)> {
        parse(text, format)
            .iter()
            .map(|c| (c.start_ms, c.end_ms))
            .collect()
    }

    #[test]
    fn styled_dialogue_preserves_commas_and_line_breaks() {
        let source = "[Events]\r\nComment: ignored\r\nDialogue: 0,0:00:02.05,0:00:04.13,Default,,0,0,0,,{\\i1}one,two\\Nthree\r\nDialogue: Marked=0,0:00:00.10,0:00:01.00,Default,,0,0,0,,first";
        for format in ["ass", "ssa"] {
            let cues = parse(source, format);
            assert_eq!(cues.len(), 2);
            assert_eq!(cues[0].text, "first");
            assert_eq!(cues[1].start_ms, 2050);
            assert_eq!(cues[1].end_ms, Some(4130));
            assert_eq!(cues[1].text, "one,two\nthree");
        }
    }

    #[test]
    fn srt_whole_seconds() {
        assert_eq!(
            times("srt", "1\n00:00:01 --> 00:00:02\n甲\n"),
            vec![(1000, Some(2000))]
        );
    }

    #[test]
    fn vtt_short_form_whole_seconds() {
        // WebVTT 短形式 mm:ss ：00:01 即 1 秒
        assert_eq!(
            times("vtt", "WEBVTT\n\n00:01 --> 00:02\n甲\n"),
            vec![(1000, Some(2000))]
        );
    }

    #[test]
    fn milliseconds_unchanged() {
        assert_eq!(
            times(
                "srt",
                "00:00:10,500 --> 00:00:12\n甲\n\n00:00:20.250 --> 00:00:21.500\n乙\n"
            ),
            vec![(10500, Some(12000)), (20250, Some(21500))]
        );
    }

    #[test]
    fn lrc_end_stays_none() {
        assert_eq!(times("lrc", "[00:01]甲\n"), vec![(1000, None)]);
    }
}
