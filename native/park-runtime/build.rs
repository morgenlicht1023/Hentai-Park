//! 构建期读取 `assets/sources/subtitles/index.json`，生成字幕脚本表：每项为来源 ID 与脚本正文。
//! 清单与脚本在这里校验一次，运行时只解析；任何不一致都让构建失败，而不是等到用户搜索时才暴露。
use serde_json::Value;
use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const ACTIONS: [&str; 2] = ["load", "openPage"];
const STATUSES: [&str; 2] = ["verified", "search-only"];

fn field<'a>(entry: &'a Value, key: &str) -> &'a Value {
    &entry[key]
}

fn text<'a>(entry: &'a Value, key: &str) -> Result<&'a str, String> {
    field(entry, key)
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{key} 必须是非空字符串"))
}

fn array<'a>(entry: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    field(entry, key)
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or_else(|| format!("{key} 必须是非空数组"))
}

/// 清单 ID 与普通站点 key 同一规则：字母、数字、下划线和连字符，长度 1 到 100，不用保留名 `_app`。
fn valid_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id != "_app"
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// 允许列表按主机逐项精确相等：小写、不带尾点、不含空白与路径分隔符。
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host == host.to_ascii_lowercase()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// 只读清单所在目录的文件名：拒绝路径分隔符、上级目录引用和隐藏文件。
fn local_file(dir: &Path, file: &str) -> Result<PathBuf, String> {
    if file.is_empty()
        || file.starts_with('.')
        || file.contains(['/', '\\', ':'])
        || file.split('.').any(|part| part.is_empty())
    {
        return Err(format!("file 必须是本目录内的文件名: {file:?}"));
    }
    let path = dir.join(file);
    if !path.is_file() {
        return Err(format!("清单指向的脚本不存在: {file:?}"));
    }
    Ok(path)
}

/// 去掉注释后的脚本文本，换行保留。字符串字面量（含模板串）原样保留，里面的 `//` 不当作注释；
/// 正则字面量不特殊处理。
fn without_comments(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    let mut chars = script.chars().peekable();
    let mut quote = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                out.push(' ');
                while chars.peek().is_some_and(|next| *next != '\n') {
                    chars.next();
                    out.push(' ');
                }
                continue;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                out.push_str("  ");
                loop {
                    match chars.next() {
                        Some('*') if chars.peek() == Some(&'/') => {
                            chars.next();
                            out.push_str("  ");
                            break;
                        }
                        Some('\n') => out.push('\n'),
                        Some(_) => out.push(' '),
                        None => break,
                    }
                }
                continue;
            }
            '\'' | '"' | '`' => quote = Some(c),
            _ => {}
        }
        out.push(c);
    }
    out
}

/// 脚本里是否按 `key: 'value'` 或 `key: "value"` 的写法声明了该字段。只认代码里的写法，注释里的同形文本不算。
fn declares(script: &str, key: &str, value: &str) -> bool {
    let code = without_comments(script);
    let quote = ['\'', '"'];
    code.match_indices(key).any(|(at, _)| {
        let before = code[..at].chars().next_back();
        let after = &code[at + key.len()..];
        (before.is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '$'))
            && after.trim_start().strip_prefix(':').is_some_and(|rest| {
                let rest = rest.trim_start();
                rest.starts_with(quote) && rest[1..].split(quote).next() == Some(value)
            })
    })
}

fn validate(dir: &Path, entries: &[Value]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("清单不能为空".into());
    }
    let mut ids = Vec::new();
    for entry in entries {
        if !entry.is_object() {
            return Err("清单每一项必须是对象".into());
        }
        let id = text(entry, "providerId")?;
        if !valid_id(id) {
            return Err(format!("providerId 不合法: {id:?}"));
        }
        if ids.contains(&id) {
            return Err(format!("providerId 重复: {id:?}"));
        }
        ids.push(id);
        text(entry, "name")?;
        let version = text(entry, "version")?;
        if field(entry, "apiVersion") != &Value::from(2) {
            return Err(format!("{id}: apiVersion 必须是 2"));
        }
        let script = fs::read_to_string(local_file(dir, text(entry, "file")?)?)
            .map_err(|error| format!("{id}: 脚本读取失败: {error}"))?;
        // 清单与脚本的 ID、版本必须一致，否则宿主核验运行时 manifest 时会拒绝该来源。
        for (key, value) in [("key", id), ("version", version)] {
            if !declares(&script, key, value) {
                return Err(format!("{id}: 脚本没有声明 {key}: '{value}'"));
            }
        }
        if !declares(&script, "type", "subtitle") {
            return Err(format!("{id}: 脚本必须声明 type: 'subtitle'"));
        }
        for key in ["searchHosts", "downloadHosts"] {
            let hosts = field(entry, key)
                .as_array()
                .ok_or_else(|| format!("{id}: {key} 必须是数组"))?;
            let mut seen = Vec::new();
            for host in hosts {
                let host = host
                    .as_str()
                    .filter(|host| valid_host(host))
                    .ok_or_else(|| format!("{id}: {key} 含无效主机: {host}"))?;
                if seen.contains(&host) {
                    return Err(format!("{id}: {key} 重复: {host}"));
                }
                seen.push(host);
            }
            if key == "searchHosts" && seen.is_empty() {
                return Err(format!("{id}: searchHosts 不能为空"));
            }
        }
        let status = text(entry, "status")?;
        if !STATUSES.contains(&status) {
            return Err(format!("{id}: status 必须是 {} 之一", STATUSES.join(" / ")));
        }
        let direct = !field(entry, "downloadHosts")
            .as_array()
            .is_some_and(Vec::is_empty);
        if (status == "verified") != direct {
            return Err(format!(
                "{id}: verified 必须带下载主机，search-only（不能直载）不能带下载主机"
            ));
        }
        let actions = array(entry, "actions")?;
        let mut seen = Vec::new();
        for action in actions {
            let action = action
                .as_str()
                .filter(|action| ACTIONS.contains(action))
                .ok_or_else(|| format!("{id}: 无效操作 {action}"))?;
            if seen.contains(&action) {
                return Err(format!("{id}: actions 重复: {action}"));
            }
            if action == "load" && !direct {
                return Err(format!("{id}: 不能直载的来源不能声明 load"));
            }
            seen.push(action);
        }
    }
    Ok(())
}

fn main() {
    let dir =
        Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../assets/sources/subtitles");
    println!("cargo:rerun-if-changed={}", dir.display());
    println!("cargo:rerun-if-changed=build.rs");
    let manifest = fs::read_to_string(dir.join("index.json")).expect("读取字幕来源清单");
    let entries: Vec<Value> =
        serde_json::from_str(&manifest).expect("字幕来源清单必须是 JSON 数组");
    if let Err(message) = validate(&dir, &entries) {
        panic!("字幕来源清单无效: {message}");
    }
    let mut out = String::from(
        "// 由 build.rs 生成：来源 ID 与脚本正文，顺序与 assets/sources/subtitles/index.json 一致。\nstatic SCRIPTS: &[(&str, &str)] = &[\n",
    );
    for entry in &entries {
        let id = entry["providerId"].as_str().expect("已校验");
        let path = dir.join(entry["file"].as_str().expect("已校验"));
        writeln!(out, "    ({id:?}, include_str!({:?})),", path.display()).expect("写入内存缓冲");
    }
    out.push_str("];\n");
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("subtitle_registry.rs"),
        out,
    )
    .expect("写入字幕脚本表");
}
