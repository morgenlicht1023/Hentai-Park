//! 字幕来源通道：与视频站点隔离的会话、精确主机允许列表、手动跟随重定向与实读字节上限；
//! 内置字幕来源清单（构建期生成脚本表）与在站点运行时上调用 `search` / `download` 的入口。
use crate::{browser_document, Capabilities, Error, Invocation, SourceRuntime};
use base64::prelude::{Engine, BASE64_STANDARD};
use http::{HeaderMap, Method};
use park_net::{Error as NetError, Purpose, Request, Response, Session, Sessions, Transport};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use url::Url;

/// 单次字幕响应（搜索页、JSON 或字幕文件）的实读上限，超出即整次失败。
pub const SUBTITLE_BYTE_LIMIT: usize = 4 * 1024 * 1024;
/// 手动跟随重定向的最多次数，每一跳都重新校验目标。
const MAX_REDIRECTS: usize = 3;

/// 判断字幕脚本报出的地址能否进入通道：HTTPS、443、authority 段不含 @、主机与允许列表精确相等。
/// 空 userinfo（`https://@host/`）在解析时就被丢弃，所以 @ 只能在原文上判断。
pub fn check_subtitle_target(raw: &str, allowed: &[String]) -> bool {
    raw.get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        && raw[8..]
            .split(['/', '\\', '?', '#'])
            .next()
            .is_some_and(|authority| !authority.contains('@'))
        && Url::parse(raw).is_ok_and(|url| park_net::subtitle_target(&url, allowed))
}

/// 取某个字幕提供方的会话：按提供方分区、不携带任何站点凭据，也不持久化 Cookie。
pub fn subtitle_session(sessions: &Sessions, provider: &str) -> Result<Session, NetError> {
    if !crate::source_key(provider) {
        return Err(NetError::Blocked);
    }
    sessions.partition(&format!("_subtitle_{provider}"), Purpose::Subtitle)
}

/// 一次受限的网络交换：会话、允许主机、字节上限、超时与取消全部由宿主给定，脚本不能插手。
pub trait SubtitleFetch: Send + Sync {
    fn fetch(
        &self,
        io: &tokio::runtime::Runtime,
        session: &Session,
        hosts: &[String],
        request: Request,
        limit: usize,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Response, NetError>;
}

impl SubtitleFetch for Transport {
    fn fetch(
        &self,
        io: &tokio::runtime::Runtime,
        session: &Session,
        hosts: &[String],
        request: Request,
        limit: usize,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Response, NetError> {
        io.block_on(self.execute(session, hosts, request, limit, timeout, cancel))
    }
}

/// 字幕脚本可用的网络能力：只接受指定主机的无凭据 GET。
pub struct SubtitleHost {
    provider: String,
    session: Session,
    search_hosts: Vec<String>,
    download_hosts: Vec<String>,
    fetch: Arc<dyn SubtitleFetch>,
    io: tokio::runtime::Runtime,
}

impl SubtitleHost {
    /// 会话必须是该提供方的字幕会话；搜索主机与下载主机分别校验，互不通用。
    pub fn new(
        provider: &str,
        session: Session,
        fetch: Arc<dyn SubtitleFetch>,
        search_hosts: Vec<String>,
        download_hosts: Vec<String>,
    ) -> Result<Self, Error> {
        if !crate::source_key(provider) || session.purpose() != Purpose::Subtitle {
            return Err(Error::Blocked);
        }
        let io = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Error::Network)?;
        Ok(Self {
            provider: provider.to_owned(),
            session,
            search_hosts,
            download_hosts,
            fetch,
            io,
        })
    }

    /// 下载字幕文件的原始字节：只允许下载主机。非 2xx 与以 200 返回的验证页带着类别和状态码
    /// 交给上层，限流、需要人工验证、直链过期与服务器错误因此可区分。
    pub fn fetch_download(&self, url: &str, call: &Invocation) -> Result<Vec<u8>, SubtitleError> {
        let (_, response) = self
            .exchange(url, &self.download_hosts, None, call)
            .map_err(SubtitleError::host)?;
        let status = response.status.as_u16();
        if !response.status.is_success() {
            return Err(SubtitleError::http(download_failure(status), status));
        }
        if browser_document(&document_headers(&response.headers), &response.body).is_err() {
            return Err(SubtitleError::http(
                SubtitleErrorKind::VerificationRequired,
                status,
            ));
        }
        Ok(response.body.to_vec())
    }

    /// 单一截止时间内逐跳请求；每一跳重新校验目标，超过重定向上限按拒绝处理。
    fn exchange(
        &self,
        raw: &str,
        hosts: &[String],
        budget: Option<Duration>,
        call: &Invocation,
    ) -> Result<(Url, Response), Error> {
        call.check()?;
        let mut current = Url::parse(raw).map_err(|_| Error::Config)?;
        let deadline = budget.and_then(|budget| Instant::now().checked_add(budget));
        for _ in 0..=MAX_REDIRECTS {
            call.check()?;
            if !park_net::subtitle_target(&current, hosts) {
                return Err(Error::Blocked);
            }
            let timeout = deadline
                .map_or_else(
                    || call.remaining(),
                    |end| end.saturating_duration_since(Instant::now()),
                )
                .min(call.remaining());
            if timeout.is_zero() {
                return Err(Error::Timeout);
            }
            let response = self.fetch.fetch(
                &self.io,
                &self.session,
                hosts,
                Request {
                    url: current.clone(),
                    method: Method::GET,
                    headers: HeaderMap::new(),
                    body: None,
                    connect_address: None,
                    follow_redirects: false,
                },
                SUBTITLE_BYTE_LIMIT,
                timeout,
                &call.cancelled,
            )?;
            // 响应途中到达的取消同样生效，不把过期的成功交还给脚本。
            call.check()?;
            if response.status.is_redirection() {
                let Some(location) = response
                    .headers
                    .get(http::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                else {
                    return Err(Error::Network);
                };
                current = current.join(location).map_err(|_| Error::Network)?;
                continue;
            }
            if response.body.len() > SUBTITLE_BYTE_LIMIT {
                return Err(Error::Limit);
            }
            return Ok((current, response));
        }
        Err(Error::Blocked)
    }

    /// 字幕通道只接受无凭据的原生 GET：请求体、自定义头、连接地址、自动重定向与非 GET 方法一律拒绝。
    /// 浏览器回退不是这条通道声明的能力，按不支持处理：运行时据此沿用原生请求的原始结果或失败原因，
    /// 脚本报出的错误不会在这里被改写成“被拦截”。
    /// 返回脚本给出的超时预算；没有给出时由调用期限决定。
    fn budget(&self, args: &Value) -> Result<Option<Duration>, Error> {
        let Some(args) = args.as_object() else {
            return Err(Error::Config);
        };
        match args.get("mode").and_then(Value::as_str) {
            None | Some("native" | "auto") => {}
            Some(_) => return Err(Error::Unsupported),
        }
        let method = args.get("method").and_then(Value::as_str);
        let headers = match args.get("headers") {
            None | Some(Value::Null) => None,
            Some(Value::Object(headers)) if headers.is_empty() => None,
            Some(_) => Some(()),
        };
        if method.is_some_and(|method| method != "GET")
            || headers.is_some()
            || [
                "body",
                "bodyBase64",
                "json",
                "form",
                "multipart",
                "connectAddress",
            ]
            .iter()
            .copied()
            .any(|key| args.get(key).is_some_and(|value| !value.is_null()))
            || args.get("followRedirects") == Some(&Value::Bool(true))
        {
            return Err(Error::Blocked);
        }
        Ok(match args.get("timeout") {
            None | Some(Value::Null) => None,
            Some(value) => Some(Duration::from_millis(value.as_u64().ok_or(Error::Config)?)),
        })
    }
}

/// 响应按脚本要求给出 Base64 或按声明字符集解码的文本；状态码与最终地址一并返回。
fn payload(args: &Value, url: &Url, response: Response) -> Value {
    let body = if args["responseType"].as_str() == Some("base64") {
        BASE64_STANDARD.encode(&response.body)
    } else {
        text(&response.headers, &response.body)
    };
    let headers: BTreeMap<_, _> = response
        .headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str(), value)))
        .collect();
    json!({"status": response.status.as_u16(), "url": url.as_str(), "body": body, "headers": headers})
}

impl Capabilities for SubtitleHost {
    fn call(
        &self,
        source: &str,
        operation: &str,
        args: Value,
        invocation: &Invocation,
    ) -> Result<Value, Error> {
        invocation.check()?;
        if source != self.provider || operation != "request" {
            return Err(Error::Blocked);
        }
        let Some(url) = args["url"].as_str() else {
            return Err(Error::Config);
        };
        let budget = self.budget(&args)?;
        let (current, response) = self.exchange(url, &self.search_hosts, budget, invocation)?;
        Ok(payload(&args, &current, response))
    }
}

/// 按响应声明的字符集解码文本；没有声明或声明无效时按 UTF-8。
fn text(headers: &HeaderMap, body: &[u8]) -> String {
    let charset = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .split(';')
                .skip(1)
                .filter_map(|part| part.trim().split_once('='))
                .find(|(key, _)| key.trim().eq_ignore_ascii_case("charset"))
        })
        .and_then(|(_, value)| {
            encoding_rs::Encoding::for_label(value.trim().trim_matches('"').as_bytes())
        })
        .unwrap_or(encoding_rs::UTF_8);
    charset.decode(body).0.into_owned()
}

/// 内置字幕来源清单原文；清单与脚本的一致性由构建脚本校验。
pub const SUBTITLE_MANIFEST: &str = include_str!("../../../assets/sources/subtitles/index.json");
// 构建期按清单生成的脚本表：来源 ID 与脚本正文，顺序与清单一致。
include!(concat!(env!("OUT_DIR"), "/subtitle_registry.rs"));

/// 清单里的一个字幕来源。搜索与下载主机逐项精确相等，构建期和运行时都不做归一化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleProvider {
    pub id: String,
    pub name: String,
    pub version: String,
    pub search_hosts: Vec<String>,
    pub download_hosts: Vec<String>,
    /// 脚本可以给候选声明的操作：`load` 由宿主解析地址后下载，`openPage` 由宿主校验域名后打开网页。
    pub actions: Vec<String>,
    /// 能否由宿主直接下载字幕文件；不能直载的来源只能跳转网页。
    pub direct: bool,
}

impl SubtitleProvider {
    /// 该来源是否声明了某个操作；宿主拒绝脚本给出的未声明操作。
    pub fn allows(&self, action: &str) -> bool {
        self.actions.iter().any(|declared| declared == action)
    }
}

fn provider(entry: &Value) -> Option<SubtitleProvider> {
    let text = |key: &str| {
        entry[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let list = |key: &str| {
        entry[key]
            .as_array()?
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    };
    let download_hosts = list("downloadHosts")?;
    Some(SubtitleProvider {
        id: text("providerId")?,
        name: text("name")?,
        version: text("version")?,
        search_hosts: list("searchHosts")?,
        direct: !download_hosts.is_empty(),
        download_hosts,
        actions: list("actions")?,
    })
}

/// 解析内置字幕来源清单；清单读不出来或与构建期生成的脚本表不一致时视为配置错误。
pub fn subtitle_providers() -> Result<Vec<SubtitleProvider>, Error> {
    let entries: Vec<Value> = serde_json::from_str(SUBTITLE_MANIFEST).map_err(|_| Error::Config)?;
    let providers = entries
        .iter()
        .map(provider)
        .collect::<Option<Vec<_>>>()
        .ok_or(Error::Config)?;
    if providers
        .iter()
        .any(|provider| subtitle_script(&provider.id).is_none())
    {
        return Err(Error::Config);
    }
    Ok(providers)
}

/// 内置字幕来源的脚本正文。
pub fn subtitle_script(id: &str) -> Option<&'static str> {
    SCRIPTS
        .iter()
        .find(|(key, _)| *key == id)
        .map(|(_, script)| *script)
}

/// 一次搜索里的一个候选：`action` 是 `load`（可下载的字幕）或 `openPage`（字幕所在的网页，
/// `page` 是它的公开地址）。下载地址留在宿主内存里，候选 ID 只在当前来源实例内有效。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCandidate {
    pub id: String,
    pub name: String,
    pub language: Option<String>,
    pub format_hint: Option<String>,
    pub edition: Option<String>,
    pub action: String,
    pub page: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleSearch {
    pub items: Vec<SubtitleCandidate>,
    pub partial: bool,
}

/// 解析出的下载地址：已按清单的下载主机校验，只能交给 `SubtitleHost::fetch_download`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleDescriptor {
    pub url: String,
    pub format_hint: String,
}

/// 一次搜索或解析失败的完整原因：粗分类、脚本错误码、HTTP 状态与传输原因。
/// 粗分类按设计 §8 收敛成用户可见的少数几档；错误码与状态码留给日志与上层进一步区分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleError {
    pub kind: SubtitleErrorKind,
    pub code: String,
    pub status: Option<u16>,
    pub reason: Option<String>,
}

/// 失败的粗分类，翻译给用户的依据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleErrorKind {
    /// 请求被取消。
    Cancelled,
    /// 超出时间预算。
    Timeout,
    /// 传输失败（DNS、连接、读超时），`reason` 给出具体原因。
    Network,
    /// 限流：HTTP 429 或脚本码 `RATE_LIMITED`。
    RateLimited,
    /// 需要人工验证：脚本码 `CONFIRM_REQUIRED` / `CLOUDFLARE`，或验证页。
    VerificationRequired,
    /// 带 HTTP 状态码的错误响应。
    Http,
    /// 目标不存在：HTTP 404 或脚本码 `NOT_FOUND`。
    NotFound,
    /// 被拦截：主机不在清单内、宿主拒绝或站点拒绝。
    Blocked,
    /// 通道或来源不支持该请求。
    Unsupported,
    /// 脚本没有按约定返回：解析失败、自定义错误码、结构不符。
    Script,
}

impl SubtitleError {
    /// 宿主在脚本之外判定失败：沿用运行时错误类型的类别，没有 HTTP 状态。
    pub fn host(error: Error) -> Self {
        let code = error.to_string();
        let reason = match &error {
            Error::Dns => Some("DNS"),
            Error::Connection => Some("CONNECTION"),
            Error::ReceiveTimeout => Some("RECEIVE_TIMEOUT"),
            _ => None,
        };
        Self {
            // 读超时的错误码是 NETWORK：类别按超时算，界面才提示超时而不是不可用。
            kind: match &error {
                Error::ReceiveTimeout => SubtitleErrorKind::Timeout,
                _ => kind(&code, None),
            },
            code,
            status: None,
            reason: reason.map(str::to_owned),
        }
    }

    /// 带 HTTP 状态码的失败：粗分类由调用方按状态给出。
    pub fn http(kind: SubtitleErrorKind, status: u16) -> Self {
        Self {
            kind,
            code: "HTTP".to_owned(),
            status: Some(status),
            reason: None,
        }
    }
}

/// 一个已打开的内置字幕来源：脚本运行在站点运行时里，网络只能经字幕通道。
pub struct SubtitleSource {
    provider: SubtitleProvider,
    runtime: SourceRuntime,
    /// 本次搜索登记的网页候选：候选 ID 到公开网页地址。
    pages: BTreeMap<String, String>,
}

impl std::fmt::Debug for SubtitleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleSource")
            .field("provider", &self.provider.id)
            .finish()
    }
}

impl SubtitleSource {
    /// 打开一个内置字幕来源：脚本运行在给定的网络能力上——生产是建在应用传输上的字幕宿主，
    /// 测试是替身；`polyfills` 是平台交给站点脚本的同一份浏览器能力包。脚本的登记必须与清单条目
    /// 一致，否则拒绝运行：内置脚本加载失败同样算不兼容，而不是脚本的运行期错误。
    pub fn with_host(
        provider: SubtitleProvider,
        script: &str,
        polyfills: &str,
        host: Rc<dyn Capabilities>,
        call: Invocation,
    ) -> Result<Self, Error> {
        let runtime = SourceRuntime::open(
            &provider.id,
            script,
            polyfills,
            &json!({}),
            host,
            call,
            false,
        )
        .map_err(|error| match error {
            Error::Script | Error::Config => Error::Incompatible,
            other => other,
        })?;
        let manifest = runtime.manifest();
        if manifest["type"] != "subtitle" || manifest["version"] != provider.version.as_str() {
            return Err(Error::Incompatible);
        }
        Ok(Self {
            provider,
            runtime,
            pages: BTreeMap::new(),
        })
    }

    pub fn provider(&self) -> &SubtitleProvider {
        &self.provider
    }

    /// 搜索字幕。关键词按站点脚本的同一约定放进搜索请求的 `keyword`，结果里的操作必须在清单声明之内。
    /// 空白关键词不发任何请求，按宿主拒绝处理。失败保留类别、脚本错误码与 HTTP 状态：
    /// 限流、需要验证、HTTP、未找到、被拦截、超时与网络错误彼此可区分，上层翻译时不再丢信息。
    pub fn search(
        &mut self,
        query: &str,
        call: Invocation,
    ) -> Result<SubtitleSearch, SubtitleError> {
        let keyword = query.trim();
        if keyword.is_empty() {
            return Err(SubtitleError::host(Error::Blocked));
        }
        // 脚本每次搜索都从 0 重新编号：网页候选跟着本次搜索重新登记，旧批次的 ID 不再解析得到网页。
        self.pages.clear();
        let value = unpacked(
            self.runtime
                .invoke("search", &[json!({ "keyword": keyword })], call)
                .map_err(SubtitleError::host)?,
        )?;
        let items = value["items"]
            .as_array()
            .ok_or_else(|| SubtitleError::host(Error::Script))?
            .iter()
            .map(|item| candidate(item, &self.provider))
            .collect::<Result<Vec<_>, _>>()?;
        let partial = match value["partial"] {
            Value::Bool(partial) => partial,
            Value::Null => false,
            _ => return Err(SubtitleError::host(Error::Script)),
        };
        self.pages.extend(
            items
                .iter()
                .filter_map(|item| Some((item.id.clone(), item.page.clone()?))),
        );
        Ok(SubtitleSearch { items, partial })
    }

    /// 把本次搜索得到的候选 ID 解析成地址：`load` 候选交给脚本换回下载地址，`openPage` 候选取
    /// 登记的网页。候选过期、操作未声明或主机不在清单内都不能通过。
    pub fn resolve(
        &mut self,
        candidate: &str,
        call: Invocation,
    ) -> Result<SubtitleDescriptor, SubtitleError> {
        if let Some(page) = self.pages.get(candidate) {
            // 网页由浏览器打开，不经字幕通道；地址必须落在来源自己的搜索主机里。
            return check_subtitle_target(page, &self.provider.search_hosts)
                .then(|| SubtitleDescriptor {
                    url: page.clone(),
                    format_hint: String::new(),
                })
                .ok_or_else(|| SubtitleError::host(Error::Blocked));
        }
        if !self.provider.allows("load") {
            return Err(SubtitleError::host(Error::Blocked));
        }
        let value = unpacked(
            self.runtime
                .invoke("download", &[json!(candidate)], call)
                .map_err(SubtitleError::host)?,
        )?;
        let url = value["url"]
            .as_str()
            .filter(|url| check_subtitle_target(url, &self.provider.download_hosts))
            .ok_or_else(|| SubtitleError::host(Error::Blocked))?;
        let format_hint = value["formatHint"].as_str().unwrap_or_default().to_owned();
        Ok(SubtitleDescriptor {
            url: url.to_owned(),
            format_hint,
        })
    }
}

fn candidate(
    item: &Value,
    provider: &SubtitleProvider,
) -> Result<SubtitleCandidate, SubtitleError> {
    let optional = |key: &str| match &item[key] {
        Value::Null => Ok(None),
        Value::String(value) => Ok(Some(value.clone())),
        _ => Err(SubtitleError::host(Error::Script)),
    };
    let required = |key: &str| {
        item[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| SubtitleError::host(Error::Script))
    };
    let action = item["action"]
        .as_str()
        .filter(|action| provider.allows(action))
        .ok_or_else(|| SubtitleError::host(Error::Blocked))?;
    // 只有网页候选带网页地址；其余操作对 `page` 不作约定。
    let page = if action == "openPage" {
        Some(required("page")?)
    } else {
        None
    };
    Ok(SubtitleCandidate {
        id: required("candidateId")?.to_owned(),
        name: required("name")?.to_owned(),
        language: optional("language")?,
        format_hint: optional("formatHint")?,
        edition: optional("edition")?,
        action: action.to_owned(),
        page: page.map(str::to_owned),
    })
}

/// 把运行时的调用包按 `ok` / `value` 解开；失败包保留类别、脚本错误码、HTTP 状态与传输原因，
/// 上层收敛成固定的用户可见分类时不再丢信息。
fn unpacked(mut value: Value) -> Result<Value, SubtitleError> {
    if value["ok"] == true {
        return Ok(value["value"].take());
    }
    let error = &value["error"];
    let code = error["code"].as_str().unwrap_or("PARSE");
    let status = error["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok());
    let reason = error["diagnostics"]["reason"].as_str();
    Err(SubtitleError {
        kind: kind(code, status),
        code: code.to_owned(),
        status,
        reason: reason.map(str::to_owned),
    })
}

/// 按运行时错误包的脚本错误码与 HTTP 状态归类。脚本码沿用站点插件协议的既有约定：
/// `RATE_LIMITED` 表示限流，`CONFIRM_REQUIRED` / `CLOUDFLARE` 表示需要人工验证。
fn kind(code: &str, status: Option<u16>) -> SubtitleErrorKind {
    match (status, code) {
        (Some(429), _) | (_, "RATE_LIMITED") => SubtitleErrorKind::RateLimited,
        (_, "CONFIRM_REQUIRED" | "CLOUDFLARE") => SubtitleErrorKind::VerificationRequired,
        (_, "NOT_FOUND") => SubtitleErrorKind::NotFound,
        (_, "HTTP") => SubtitleErrorKind::Http,
        (_, "BLOCKED") => SubtitleErrorKind::Blocked,
        (_, "UNSUPPORTED") => SubtitleErrorKind::Unsupported,
        (_, "CANCELLED") => SubtitleErrorKind::Cancelled,
        (_, "TIMEOUT") => SubtitleErrorKind::Timeout,
        (_, "NETWORK") => SubtitleErrorKind::Network,
        // PARSE、CONFIG、LIMIT 与脚本自定义的错误码：来源没有按约定返回。
        _ => SubtitleErrorKind::Script,
    }
}

/// 下载失败按状态归类：限流、需要人工验证、直链过期，其余都是普通的 HTTP 错误。
fn download_failure(status: u16) -> SubtitleErrorKind {
    match status {
        429 => SubtitleErrorKind::RateLimited,
        403 => SubtitleErrorKind::VerificationRequired,
        404 | 410 => SubtitleErrorKind::NotFound,
        _ => SubtitleErrorKind::Http,
    }
}

/// 验证页识别只看两个响应头：`cf-mitigated` 与内容类型。
fn document_headers(headers: &HeaderMap) -> Value {
    let mut value = serde_json::Map::new();
    for name in ["cf-mitigated", "content-type"] {
        if let Some(text) = headers.get(name).and_then(|value| value.to_str().ok()) {
            value.insert(name.to_owned(), Value::String(text.to_owned()));
        }
    }
    Value::Object(value)
}
