//! 字幕查询会话：候选 ID 按查询批次改写，下载地址只留在宿主内存里。
//!
//! 来源脚本每次搜索都从 0 重新编号候选，所以宿主在写入前改写成本批次的不透明 ID，并把地址
//! 存进授权表；`download` 与 `page` 只认当前批次、当前来源、当前动作的 ID。重试与撤销让该来源
//! 的旧批次整体失效，`invalidate` 让整轮会话失效。失败只向界面透出固定分类与状态码，不带脚本原文。

use super::{Request, SourceService};
use park_net::{Session, Sessions};
use park_runtime::{
    check_subtitle_target, subtitle_providers, subtitle_script, subtitle_session,
    Error as RuntimeError, Invocation, SubtitleError, SubtitleErrorKind, SubtitleFetch,
    SubtitleGrants, SubtitleHost, SubtitleProvider as RuntimeProvider, SubtitleSource,
};
use std::rc::Rc;
use std::time::Duration;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio_util::sync::CancellationToken;
use uniffi::{Object, Record};

/// 搜索与下载各有自己的时间预算，下载给得更长。
const SEARCH_SECONDS: u64 = 10;
const DOWNLOAD_SECONDS: u64 = 20;

/// 投影给界面的候选：`candidate_id` 是会话内的不透明 ID（批次号-序号，批次号在来源之间也不重复），
/// 名称与 ID 里都不含地址。
#[derive(Clone, Debug, PartialEq, Eq, Record)]
pub struct SubtitleCandidate {
    pub provider_id: String,
    pub candidate_id: String,
    pub name: String,
    pub language: Option<String>,
    pub format_hint: Option<String>,
    pub edition: Option<String>,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Record)]
pub struct SubtitleGroup {
    pub items: Vec<SubtitleCandidate>,
    pub partial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Record)]
pub struct SubtitleProvider {
    pub provider_id: String,
    pub name: String,
    pub actions: Vec<String>,
}

/// 字幕来源失败：只透出固定分类与状态码，不带脚本原文和诊断细节。
#[derive(Debug, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum SubtitleFailure {
    #[error("cancelled")]
    Cancelled,
    #[error("timeout")]
    Timeout,
    #[error("unavailable")]
    Unavailable,
    #[error("parse")]
    Parse,
    #[error("limit")]
    Limit,
    /// 主机拒绝：目标不在清单声明的主机里，或候选声明了未允许的动作。
    #[error("blocked")]
    Blocked,
    /// 候选不属于当前批次，或会话已失效；重新搜索即可。
    #[error("expired")]
    Expired,
    #[error("unsupported")]
    Unsupported,
    #[error("configuration")]
    Configuration,
    /// 被限流；`status` 是来源给出的状态码，没有则为 0。
    #[error("rate_limited")]
    RateLimited { status: u16 },
    /// 需要人工验证（验证页）；`status` 同上。
    #[error("confirmation_required")]
    ConfirmationRequired { status: u16 },
    /// 来源服务器错误（5xx）。
    #[error("server")]
    Server { status: u16 },
}

/// 只保留有效的 HTTP 状态码；其余按 0（没有状态码）透出。
fn status_of(status: Option<u16>) -> u16 {
    status
        .filter(|status| (100..=599).contains(status))
        .unwrap_or(0)
}

/// 脚本调用的失败投影成固定分类：状态码只在限流、验证页与服务器错误上透出，脚本原文不出宿主。
fn classify(error: SubtitleError) -> SubtitleFailure {
    let status = status_of(error.status);
    match error.kind {
        SubtitleErrorKind::Cancelled => SubtitleFailure::Cancelled,
        SubtitleErrorKind::Timeout => SubtitleFailure::Timeout,
        SubtitleErrorKind::Network => SubtitleFailure::Unavailable,
        SubtitleErrorKind::RateLimited => SubtitleFailure::RateLimited { status },
        SubtitleErrorKind::VerificationRequired => SubtitleFailure::ConfirmationRequired { status },
        SubtitleErrorKind::Http if (500..=599).contains(&status) => {
            SubtitleFailure::Server { status }
        }
        SubtitleErrorKind::Http => SubtitleFailure::Unavailable,
        // 目标已不存在：候选过期，重新搜索。
        SubtitleErrorKind::NotFound => SubtitleFailure::Expired,
        SubtitleErrorKind::Blocked => SubtitleFailure::Blocked,
        SubtitleErrorKind::Unsupported => SubtitleFailure::Unsupported,
        SubtitleErrorKind::Script => match error.code.as_str() {
            "LIMIT" => SubtitleFailure::Limit,
            "CONFIG" => SubtitleFailure::Configuration,
            _ => SubtitleFailure::Parse,
        },
    }
}

/// 脚本之外的失败（读清单、打开来源）沿用运行时错误类型，没有状态码。
fn plain(error: RuntimeError) -> SubtitleFailure {
    match error {
        RuntimeError::Cancelled => SubtitleFailure::Cancelled,
        RuntimeError::Timeout | RuntimeError::ReceiveTimeout => SubtitleFailure::Timeout,
        RuntimeError::Limit => SubtitleFailure::Limit,
        RuntimeError::Blocked => SubtitleFailure::Blocked,
        RuntimeError::Script => SubtitleFailure::Parse,
        RuntimeError::Config => SubtitleFailure::Configuration,
        RuntimeError::Incompatible | RuntimeError::Unsupported => SubtitleFailure::Unsupported,
        RuntimeError::Network
        | RuntimeError::Connection
        | RuntimeError::Dns
        | RuntimeError::Storage => SubtitleFailure::Unavailable,
    }
}

/// 下载阶段带着状态码回来：其余 HTTP 状态归服务器错误，限流、验证页、过期沿用脚本调用的映射。
fn download_failure(error: SubtitleError) -> SubtitleFailure {
    match error.kind {
        SubtitleErrorKind::Http => SubtitleFailure::Server {
            status: status_of(error.status),
        },
        _ => classify(error),
    }
}

/// 脚本不得把地址塞进候选的名称或 ID；带协议头的文本一律按夹带处理。
fn carries_url(text: &str) -> bool {
    text.contains("://")
}

/// 内置字幕来源的入口。生产实现直连运行时的清单、脚本表和来源实例；测试换成不联网的传输，
/// 清单和样例脚本都从测试注入，不随正式包发布。
trait SubtitleBackend: Send + Sync {
    fn providers(&self) -> Result<Vec<RuntimeProvider>, RuntimeError>;
    /// 清单里一个来源的脚本正文。
    fn script(&self, id: &str) -> Option<&str>;
    /// 平台交给站点脚本的同一份浏览器能力包。
    fn polyfills(&self) -> &str;
    /// 该来源的字幕会话与传输。
    fn channel(&self, id: &str) -> Result<(Session, Arc<dyn SubtitleFetch>), RuntimeError>;

    /// 打开一个内置字幕来源：网络只能经该来源的字幕通道，会话按来源分区，主机取自清单。
    fn open(
        &self,
        provider: &RuntimeProvider,
        call: Invocation,
    ) -> Result<SubtitleSource, RuntimeError> {
        let script = self.script(&provider.id).ok_or(RuntimeError::Config)?;
        let (session, fetch) = self.channel(&provider.id)?;
        let host = SubtitleHost::new(
            &provider.id,
            session,
            fetch,
            provider.search_hosts.clone(),
            provider.download_hosts.clone(),
        )?;
        SubtitleSource::with_host(
            provider.clone(),
            script,
            self.polyfills(),
            Rc::new(host),
            call,
        )
    }

    /// 下载一个已授权的地址：会话按来源分区，主机取自清单，逐跳校验。
    /// 失败带着类别与状态码回来，限流、验证页、直链过期与服务器错误不压成同一种不可用。
    fn download(
        &self,
        provider: &RuntimeProvider,
        url: &str,
        call: &Invocation,
    ) -> Result<Vec<u8>, SubtitleError> {
        let (session, fetch) = self.channel(&provider.id).map_err(SubtitleError::host)?;
        SubtitleHost::new(
            &provider.id,
            session,
            fetch,
            provider.search_hosts.clone(),
            provider.download_hosts.clone(),
        )
        .map_err(SubtitleError::host)?
        .fetch_download(url, call)
    }
}

struct BuiltinBackend {
    polyfills: Arc<str>,
    sessions: Arc<Sessions>,
    fetch: Arc<dyn SubtitleFetch>,
}

impl SubtitleBackend for BuiltinBackend {
    fn providers(&self) -> Result<Vec<RuntimeProvider>, RuntimeError> {
        let providers = subtitle_providers()?;
        // 清单里有来源却缺脚本属于配置错误，不能等用户搜到那一个来源时才报不支持。
        if providers
            .iter()
            .any(|provider| subtitle_script(&provider.id).is_none())
        {
            return Err(RuntimeError::Config);
        }
        Ok(providers)
    }

    fn script(&self, id: &str) -> Option<&str> {
        subtitle_script(id)
    }

    fn polyfills(&self) -> &str {
        &self.polyfills
    }

    fn channel(&self, id: &str) -> Result<(Session, Arc<dyn SubtitleFetch>), RuntimeError> {
        let session = subtitle_session(&self.sessions, id).map_err(|_| RuntimeError::Blocked)?;
        Ok((session, self.fetch.clone()))
    }
}

/// 一轮播放里的字幕查询会话。候选 ID 只在当前批次的当前来源内有效。
#[derive(Object)]
pub struct SubtitleQuery {
    backend: Arc<dyn SubtitleBackend>,
    state: Mutex<QueryState>,
}

#[derive(Default)]
struct QueryState {
    /// `invalidate` 之后整轮永久失效。
    dead: bool,
    /// 在途子任务的编号，用来在结束时注销自己的取消令牌。
    next_op: u64,
    /// 最近发出的批次号；每次搜索、撤销都取一个新的，所以批次号在来源之间也不会重复。
    next_version: u64,
    sources: HashMap<String, SourceBatch>,
}

impl QueryState {
    fn next_version(&mut self) -> u64 {
        self.next_version += 1;
        self.next_version
    }
}

/// 一个来源的当前批次。
#[derive(Default)]
struct SourceBatch {
    /// 所属批次号；在途搜索写回前核对。
    version: u64,
    grants: SubtitleGrants,
    /// 该来源在途子任务的取消令牌；重试与撤销时全部取消。
    running: Vec<(u64, CancellationToken)>,
}

/// 让一个来源的当前批次整体失效：换成新批次号、清空授权、取消并注销在途子任务。
fn retire(batch: &mut SourceBatch, version: u64) {
    batch.version = version;
    batch.grants = SubtitleGrants::default();
    for (_, running) in batch.running.drain(..) {
        running.cancel();
    }
}

/// 子任务结束，注销它的令牌；返回该来源的当前批次。
fn finish<'a>(state: &'a mut QueryState, provider_id: &str, op: u64) -> &'a mut SourceBatch {
    let batch = state.sources.entry(provider_id.to_owned()).or_default();
    batch.running.retain(|(running, _)| *running != op);
    batch
}

#[uniffi::export]
impl SubtitleQuery {
    /// 搜索一个来源。入口就替换该来源的旧批次：此前发出的候选 ID 从此刻起全部失效。
    pub fn search(
        &self,
        provider_id: String,
        query: String,
        request: Arc<Request>,
    ) -> Result<SubtitleGroup, SubtitleFailure> {
        let word = query.trim();
        if word.is_empty() {
            return Err(SubtitleFailure::Configuration);
        }
        let token = request.cancelled.child_token();
        let call = Invocation::child(Duration::from_secs(SEARCH_SECONDS), &token);
        call.check().map_err(plain)?;
        let provider = self.provider(&provider_id)?;
        let (op, version) = {
            let mut state = self.lock()?;
            if state.dead {
                return Err(SubtitleFailure::Expired);
            }
            let op = state.next_op;
            state.next_op += 1;
            let version = state.next_version();
            let batch = state.sources.entry(provider_id.clone()).or_default();
            retire(batch, version);
            batch.running.push((op, token.clone()));
            (op, version)
        };
        let found = self.collect(&provider, version, word, &call);
        // 写回前再核一次：期间被重试、撤销或整轮失效的结果不交给界面。
        let mut state = self.lock()?;
        let dead = state.dead;
        let batch = finish(&mut state, &provider_id, op);
        if dead || batch.version != version {
            return Err(SubtitleFailure::Expired);
        }
        let (grants, items, partial) = found?;
        if token.is_cancelled() {
            return Err(SubtitleFailure::Cancelled);
        }
        batch.grants = grants;
        Ok(SubtitleGroup { items, partial })
    }

    /// 下载当前批次里一个 `load` 候选；ID 不属于该来源的最新批次或会话已失效都拒绝。
    pub fn download(
        &self,
        provider_id: String,
        candidate_id: String,
        request: Arc<Request>,
    ) -> Result<Vec<u8>, SubtitleFailure> {
        let token = request.cancelled.child_token();
        let call = Invocation::child(Duration::from_secs(DOWNLOAD_SECONDS), &token);
        call.check().map_err(plain)?;
        let provider = self.provider(&provider_id)?;
        let (url, op) = {
            let mut state = self.lock()?;
            if state.dead {
                return Err(SubtitleFailure::Expired);
            }
            let op = state.next_op;
            state.next_op += 1;
            let batch = state
                .sources
                .get_mut(&provider_id)
                .ok_or(SubtitleFailure::Expired)?;
            let url = batch
                .grants
                .resolve(&provider_id, &candidate_id, "load")
                .ok_or(SubtitleFailure::Expired)?
                .to_owned();
            // 授权写入时已按清单核过主机；仍然再核一次，保证交给通道的地址一定在声明之内。
            if !check_subtitle_target(&url, &provider.download_hosts) {
                return Err(SubtitleFailure::Blocked);
            }
            batch.running.push((op, token.clone()));
            (url, op)
        };
        let bytes = self
            .backend
            .download(&provider, &url, &call)
            .map_err(download_failure);
        // 下载期间被重试、撤销或整轮失效的字节不交给界面。
        let mut state = self.lock()?;
        let dead = state.dead;
        let batch = finish(&mut state, &provider_id, op);
        if dead || batch.grants.resolve(&provider_id, &candidate_id, "load") != Some(url.as_str()) {
            return Err(SubtitleFailure::Expired);
        }
        bytes
    }

    /// 取当前批次里一个 `openPage` 候选的公开网页地址；界面拿到后走现有浏览器入口打开。
    pub fn page(
        &self,
        provider_id: String,
        candidate_id: String,
    ) -> Result<String, SubtitleFailure> {
        let provider = self.provider(&provider_id)?;
        let state = self.lock()?;
        if state.dead {
            return Err(SubtitleFailure::Expired);
        }
        let page = state
            .sources
            .get(&provider_id)
            .ok_or(SubtitleFailure::Expired)?
            .grants
            .resolve(&provider_id, &candidate_id, "openPage")
            .ok_or(SubtitleFailure::Expired)?;
        // 授权写入时已按清单核过主机；仍然再核一次，保证交给浏览器的地址一定在来源域名之内。
        check_subtitle_target(page, &provider.search_hosts)
            .then(|| page.to_owned())
            .ok_or(SubtitleFailure::Blocked)
    }

    /// 来源被停用时调用：该来源的候选从此全部失效，在途的搜索与下载一并取消；其他来源不受影响。
    pub fn revoke(&self, provider_id: String) {
        let Ok(mut state) = self.lock() else {
            return;
        };
        let version = state.next_version();
        if let Some(batch) = state.sources.get_mut(&provider_id) {
            retire(batch, version);
        }
    }

    /// 切集或离开播放页时调用：整轮会话永久失效，之后的搜索、下载、打开网页都被拒绝。
    pub fn invalidate(&self) {
        let Ok(mut state) = self.lock() else {
            return;
        };
        state.dead = true;
        let version = state.next_version();
        for batch in state.sources.values_mut() {
            retire(batch, version);
        }
    }
}

impl SubtitleQuery {
    fn open(backend: Arc<dyn SubtitleBackend>) -> Arc<Self> {
        Arc::new(Self {
            backend,
            state: Mutex::new(QueryState::default()),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, QueryState>, SubtitleFailure> {
        self.state.lock().map_err(|_| SubtitleFailure::Unavailable)
    }

    /// 清单里的一项；清单里没有的来源不能搜索也不能下载。
    fn provider(&self, id: &str) -> Result<RuntimeProvider, SubtitleFailure> {
        self.backend
            .providers()
            .map_err(plain)?
            .into_iter()
            .find(|provider| provider.id == id)
            .ok_or(SubtitleFailure::Unsupported)
    }

    /// 出锁执行搜索；候选 ID 改写成「批次号-序号」，旧批次的 ID 落不到新批次的地址上，地址只进授权表。
    fn collect(
        &self,
        provider: &RuntimeProvider,
        version: u64,
        word: &str,
        call: &Invocation,
    ) -> Result<(SubtitleGrants, Vec<SubtitleCandidate>, bool), SubtitleFailure> {
        let mut source = self.backend.open(provider, call.clone()).map_err(plain)?;
        let found = match source.search(word, call.clone()) {
            Ok(found) => found,
            // 脚本明确报告没有匹配：这是有效的空结果，不是失败。
            Err(error) if error.kind == SubtitleErrorKind::NotFound => {
                return Ok((SubtitleGrants::default(), Vec::new(), false));
            }
            Err(error) => return Err(classify(error)),
        };
        let mut grants = SubtitleGrants::default();
        let mut items = Vec::with_capacity(found.items.len());
        let mut partial = found.partial;
        for item in &found.items {
            // 两种操作各自核对清单里为它声明的主机：字幕看下载主机，网页看搜索主机。
            let hosts: &[String] = match item.action.as_str() {
                "load" => &provider.download_hosts,
                "openPage" => &provider.search_hosts,
                _ => {
                    partial = true;
                    continue;
                }
            };
            // 脚本不得把地址塞进名称或 ID；夹带的候选整条丢弃。
            if carries_url(&item.name) || carries_url(&item.id) {
                partial = true;
                continue;
            }
            let descriptor = match source.resolve(&item.id, call.clone()) {
                Ok(descriptor) => descriptor,
                Err(error) if error.kind == SubtitleErrorKind::Cancelled => {
                    return Err(classify(error))
                }
                // 解析不出地址的候选（地址已失效或不在声明的主机里）整条丢弃，结果标记为部分。
                Err(_) => {
                    partial = true;
                    continue;
                }
            };
            // 网页地址与下载地址一样必须落在清单为该动作声明的主机里；否则整条丢弃。
            if !check_subtitle_target(&descriptor.url, hosts) {
                partial = true;
                continue;
            }
            let candidate_id = format!("{version}-{}", items.len());
            grants
                .insert(&provider.id, &candidate_id, &item.action, &descriptor.url)
                .map_err(plain)?;
            items.push(SubtitleCandidate {
                provider_id: provider.id.clone(),
                candidate_id,
                name: item.name.clone(),
                language: item.language.clone(),
                format_hint: item.format_hint.clone().or_else(|| {
                    (!descriptor.format_hint.is_empty()).then(|| descriptor.format_hint.clone())
                }),
                edition: item.edition.clone(),
                action: item.action.clone(),
            });
        }
        Ok((grants, items, partial))
    }
}

impl From<RuntimeProvider> for SubtitleProvider {
    fn from(provider: RuntimeProvider) -> Self {
        Self {
            provider_id: provider.id,
            name: provider.name,
            actions: provider.actions,
        }
    }
}

#[uniffi::export]
impl SourceService {
    /// 内置字幕来源；`actions` 是每个来源可用的操作。
    pub fn subtitle_providers(&self) -> Result<Vec<SubtitleProvider>, SubtitleFailure> {
        Ok(self
            .subtitle_backend()
            .providers()
            .map_err(plain)?
            .into_iter()
            .map(SubtitleProvider::from)
            .collect())
    }

    /// 开一轮字幕查询会话；切集或离开播放页时调用 `invalidate`。
    pub fn open_subtitle_query(&self) -> Arc<SubtitleQuery> {
        SubtitleQuery::open(self.subtitle_backend())
    }
}

impl SourceService {
    fn subtitle_backend(&self) -> Arc<dyn SubtitleBackend> {
        Arc::new(BuiltinBackend {
            polyfills: Arc::clone(&self.polyfills),
            sessions: Arc::clone(&self.routes.sessions),
            fetch: self.routes.transport.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::{HeaderMap, HeaderValue, StatusCode};
    use park_net::{Error as NetError, Request as HttpRequest, Response};
    use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
    use std::sync::mpsc;
    use url::Url;

    const DEMO: &str = "demo";
    const MIRROR: &str = "mirror";
    const PAGE: &str = "demo_page";

    /// 测试清单里的样例脚本：搜索结果来自传输替身，候选每次从 0 编号，与正式脚本同一约定。
    const SCRIPT: &str = r#"
const SEARCH = 'https://__KEY__.example.org/search?q='
const DOWNLOAD = 'https://files.__KEY__.invalid/'
const downloads = new Map()
Park.register({
  key: '__KEY__', name: '演示', version: '0.1.0', apiVersion: 2, type: 'subtitle',
  homepage: 'https://__KEY__.example.org/', domains: ['__KEY__.example.org'],
  async search({ keyword }) {
    const rows = JSON.parse(await this.http.text(SEARCH + encodeURIComponent(keyword), { mode: 'native' }))
    if (rows.notFound) throw Park.error('NOT_FOUND', '没有匹配的字幕')
    downloads.clear()
    const items = []
    for (const row of rows) {
      const candidate = { candidateId: String(items.length), name: row.name, language: row.language, formatHint: row.formatHint, edition: null }
      if (row.page) {
        items.push({ ...candidate, action: 'openPage', page: row.page })
        continue
      }
      const file = row.file
      downloads.set(candidate.candidateId, { url: file.startsWith('https://') ? file : DOWNLOAD + file, formatHint: 'srt' })
      items.push({ ...candidate, action: 'load' })
    }
    return { items, partial: false }
  },
  download(candidateId) { return downloads.get(candidateId) },
})
"#;

    /// 只实现搜索的来源：候选一律是网页，由宿主核对域名后交给界面打开。
    const PAGE_SCRIPT: &str = r#"
Park.register({
  key: 'demo_page', name: '示例', version: '0.1.0', apiVersion: 2, type: 'subtitle',
  homepage: 'https://example.org/', domains: ['example.org'],
  async search({ keyword }) {
    const rows = JSON.parse(await this.http.text('https://example.org/search?q=' + encodeURIComponent(keyword), { mode: 'native' }))
    const items = rows.map(({ name, page }, index) => ({ candidateId: String(index), name, action: 'openPage', page }))
    return { items, partial: false }
  },
})
"#;

    fn provider(id: &str) -> RuntimeProvider {
        let page_only = id == PAGE;
        RuntimeProvider {
            id: id.to_owned(),
            name: if page_only { "示例" } else { id }.to_owned(),
            version: "0.1.0".into(),
            search_hosts: vec![if page_only {
                "example.org".to_owned()
            } else {
                format!("{id}.example.org")
            }],
            download_hosts: if page_only {
                Vec::new()
            } else {
                vec![format!("files.{id}.invalid")]
            },
            // 按简报的演练清单：demo_page 只开放网页；其余来源同时声明两种操作。
            actions: if page_only {
                vec!["openPage".into()]
            } else {
                vec!["load".into(), "openPage".into()]
            },
            direct: !page_only,
        }
    }

    fn reply(status: u16, body: &str, url: &Url) -> Response {
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        Response {
            status: StatusCode::from_u16(status).unwrap(),
            headers,
            body: body.as_bytes().to_vec().into(),
            url: url.clone(),
        }
    }

    /// 一次搜索返回的条目：`file` 是下载路径（不以 https 开头的拼到下载主机上），`page` 非空的条目
    /// 是网页候选；语言与格式提示可为空，字幕猫的候选就常常不带。
    fn rows(word: &str, key: &str) -> String {
        let download = format!("https://files.{key}.invalid/");
        let load = |name: &str, file: String| serde_json::json!({ "name": name, "file": file, "language": "zh", "formatHint": "srt" });
        let rows: Vec<serde_json::Value> = match word {
            "alpha" => vec![
                load("Alpha 1", format!("{download}a/1.srt")),
                load("Alpha 2", format!("{download}a/2.srt")),
            ],
            "beta" => vec![load("Beta 1", format!("{download}b/1.srt"))],
            "leaky" => vec![load(
                &format!("{download}leak.srt"),
                format!("{download}leak.srt"),
            )],
            "rogue" => vec![load("Rogue", "https://evil.example.org/x.srt".to_owned())],
            "bare" => vec![serde_json::json!({
                "name": "Bare 1", "file": format!("{download}bare/1.srt"), "language": null, "formatHint": null
            })],
            "mixed" => vec![
                load("Mixed file", format!("{download}m/1.srt")),
                serde_json::json!({ "name": "Mixed page", "page": format!("https://{key}.example.org/m/1") }),
            ],
            "pages" => vec![
                serde_json::json!({ "name": "Page 1", "page": "https://example.org/demo" }),
                serde_json::json!({ "name": "Off-site", "page": "https://evil.example.org/x" }),
                serde_json::json!({ "name": "Page 2", "page": "https://example.org/two" }),
            ],
            _ => vec![],
        };
        serde_json::to_string(&rows).unwrap()
    }

    /// 不联网的传输替身：搜索按关键词回固定条目，下载按路径回字节；命中的请求停在闸门上直到测试放行。
    #[derive(Default)]
    struct Fake {
        seen: Mutex<Vec<(String, Vec<String>)>>,
        gate: Mutex<Option<Arc<Gate>>>,
        /// 搜索请求回复的状态码；0 表示正常回复。
        search_status: AtomicU16,
        /// 下载请求回复的状态码；0 表示正常回复。
        download_status: AtomicU16,
        /// 对任何请求都回验证页。
        challenge: AtomicBool,
    }

    struct Gate {
        prefix: String,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl SubtitleFetch for Fake {
        fn fetch(
            &self,
            _io: &tokio::runtime::Runtime,
            _session: &Session,
            hosts: &[String],
            request: HttpRequest,
            _limit: usize,
            _timeout: Duration,
            _cancel: &CancellationToken,
        ) -> Result<Response, NetError> {
            assert!(
                park_net::subtitle_target(&request.url, hosts),
                "目标必须在该次交换允许的主机里"
            );
            let url = request.url.to_string();
            self.seen
                .lock()
                .unwrap()
                .push((url.clone(), hosts.to_vec()));
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate.filter(|gate| url.starts_with(&gate.prefix)) {
                gate.entered.send(()).unwrap();
                gate.release.lock().unwrap().recv().unwrap();
            }
            if self.challenge.load(Ordering::SeqCst) {
                return Ok(challenge(&request.url));
            }
            let search = url.contains("/search?");
            let status = if search {
                &self.search_status
            } else {
                &self.download_status
            }
            .load(Ordering::SeqCst);
            if status != 0 {
                return Ok(reply(status, "", &request.url));
            }
            if !search {
                return Ok(reply(
                    200,
                    &format!("BYTES {}", request.url.path()),
                    &request.url,
                ));
            }
            let key = request
                .url
                .host_str()
                .unwrap_or_default()
                .strip_suffix(".example.org")
                .unwrap_or_default();
            let word = url.split("q=").nth(1).unwrap_or_default();
            let body = if word == "missing" {
                r#"{"notFound":true}"#.to_owned()
            } else {
                rows(word, key)
            };
            Ok(reply(200, &body, &request.url))
        }
    }

    /// 对任何请求都回同一张验证页：200、text/html，正文带挑战页特征。
    fn challenge(url: &Url) -> Response {
        let mut response = reply(
            200,
            "<html><head><title>Just a moment...</title><script>window._cf_chl_opt = {};</script></head><body></body></html>",
            url,
        );
        response.headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        response
    }

    /// 测试清单与样例脚本都从这里注入；打开来源与下载和生产走同一段代码，只有传输是替身。
    struct FakeBackend {
        sessions: Sessions,
        fetch: Arc<Fake>,
        providers: Vec<RuntimeProvider>,
        scripts: HashMap<String, String>,
        _root: tempfile::TempDir,
    }

    impl FakeBackend {
        fn new(ids: &[&str]) -> Arc<Self> {
            let root = tempfile::tempdir().unwrap();
            Arc::new(Self {
                sessions: Sessions::new(root.path()),
                fetch: Arc::default(),
                providers: ids.iter().map(|id| provider(id)).collect(),
                scripts: ids
                    .iter()
                    .map(|id| ((*id).to_owned(), script(id)))
                    .collect(),
                _root: root,
            })
        }
    }

    /// 样例脚本按来源实例化：`demo_page` 用只实现搜索的那一份。
    fn script(id: &str) -> String {
        match id {
            PAGE => PAGE_SCRIPT,
            _ => SCRIPT,
        }
        .replace("__KEY__", id)
    }

    impl SubtitleBackend for FakeBackend {
        fn providers(&self) -> Result<Vec<RuntimeProvider>, RuntimeError> {
            Ok(self.providers.clone())
        }

        fn script(&self, id: &str) -> Option<&str> {
            self.scripts.get(id).map(String::as_str)
        }

        fn polyfills(&self) -> &str {
            ""
        }

        fn channel(&self, id: &str) -> Result<(Session, Arc<dyn SubtitleFetch>), RuntimeError> {
            let session =
                subtitle_session(&self.sessions, id).map_err(|_| RuntimeError::Blocked)?;
            Ok((session, self.fetch.clone()))
        }
    }

    fn search(
        query: &SubtitleQuery,
        provider: &str,
        word: &str,
    ) -> Result<SubtitleGroup, SubtitleFailure> {
        query.search(provider.into(), word.into(), Arc::new(Request::default()))
    }

    fn download(
        query: &SubtitleQuery,
        provider: &str,
        id: &str,
    ) -> Result<Vec<u8>, SubtitleFailure> {
        query.download(provider.into(), id.into(), Arc::new(Request::default()))
    }

    /// 装一道闸门：前缀命中的请求会停住，直到 `release` 被调用；`entered` 收到信号表示请求已停在闸门上。
    fn gate(fake: &Fake, prefix: &str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, entered_rx) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        *fake.gate.lock().unwrap() = Some(Arc::new(Gate {
            prefix: prefix.into(),
            entered,
            release: Mutex::new(release),
        }));
        (entered_rx, release_tx)
    }

    /// 一组结果里的候选 ID。
    fn ids(group: &SubtitleGroup) -> Vec<String> {
        group
            .items
            .iter()
            .map(|item| item.candidate_id.clone())
            .collect()
    }

    #[test]
    fn video_grants_search_rewrites_ids_and_keeps_addresses_out_of_results() {
        let backend = FakeBackend::new(&[DEMO]);
        let query = SubtitleQuery::open(backend.clone());
        let found = search(&query, DEMO, "alpha").unwrap();
        // 脚本给的 0、1 被改写成会话内的不透明 ID：彼此不同，也不等于脚本原值。
        let first = ids(&found);
        assert_eq!(first.len(), 2);
        assert_ne!(first[0], first[1]);
        assert!(first.iter().all(|id| id != "0" && id != "1"));
        assert!(!found.partial);
        assert_eq!(found.items[0].provider_id, DEMO);
        assert_eq!(found.items[0].name, "Alpha 1");
        assert_eq!(found.items[0].language.as_deref(), Some("zh"));
        assert_eq!(found.items[0].format_hint.as_deref(), Some("srt"));
        assert_eq!(found.items[0].action, "load");
        // 投影里没有任何地址。
        let projected = format!("{found:?}");
        assert!(!carries_url(&projected) && !projected.contains(".invalid"));
        assert_eq!(
            download(&query, DEMO, &first[0]).unwrap(),
            b"BYTES /a/1.srt"
        );
        assert_eq!(
            download(&query, DEMO, &first[1]).unwrap(),
            b"BYTES /a/2.srt"
        );
        // 脚本自己的编号不是授权：拿 0、1 取不到任何地址。
        for raw in ["0", "1", ""] {
            assert!(matches!(
                download(&query, DEMO, raw),
                Err(SubtitleFailure::Expired)
            ));
        }
        // 搜索只经搜索主机，下载只经下载主机。
        let seen = backend.fetch.seen.lock().unwrap().clone();
        assert_eq!(
            seen[0],
            (
                format!("https://{DEMO}.example.org/search?q=alpha"),
                vec![format!("{DEMO}.example.org")]
            )
        );
        assert_eq!(
            seen[1],
            (
                format!("https://files.{DEMO}.invalid/a/1.srt"),
                vec![format!("files.{DEMO}.invalid")]
            )
        );
    }

    #[test]
    fn video_grants_retry_rejects_the_previous_batch() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        let alpha = search(&query, DEMO, "alpha").unwrap();
        assert_eq!(alpha.items.len(), 2);
        let beta = search(&query, DEMO, "beta").unwrap();
        assert_eq!(beta.items.len(), 1);
        // 先搜 A 再搜 B：A 批次的每个 ID 都取不到 B 的字幕，哪怕脚本每次都从 0 重新编号。
        for stale in &alpha.items {
            assert!(
                matches!(
                    download(&query, DEMO, &stale.candidate_id),
                    Err(SubtitleFailure::Expired)
                ),
                "A 批次的 ID {} 不该再换到地址",
                stale.candidate_id
            );
        }

        // 旧 ID 在授权表里已经没有地址：不是换到了别的地址，而是整条授权随旧批次退场。
        {
            let state = query.lock().unwrap();
            assert!(state.sources[DEMO]
                .grants
                .resolve(DEMO, &alpha.items[0].candidate_id, "load")
                .is_none());
        }
        assert_eq!(
            download(&query, DEMO, &beta.items[0].candidate_id).unwrap(),
            b"BYTES /b/1.srt"
        );
    }

    #[test]
    fn video_grants_ids_belong_to_one_provider() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO, MIRROR]));
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        // 另一个来源还没搜过：拿这个来源的 ID 取不到任何地址。
        assert!(matches!(
            download(&query, MIRROR, &demo[0]),
            Err(SubtitleFailure::Expired)
        ));
        let mirror = ids(&search(&query, MIRROR, "beta").unwrap());
        // 两个来源的 ID 不能互用。
        assert!(matches!(
            download(&query, MIRROR, &demo[1]),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            download(&query, DEMO, &mirror[0]),
            Err(SubtitleFailure::Expired)
        ));
        assert_eq!(download(&query, DEMO, &demo[0]).unwrap(), b"BYTES /a/1.srt");
        assert_eq!(
            download(&query, MIRROR, &mirror[0]).unwrap(),
            b"BYTES /b/1.srt"
        );
    }

    #[test]
    fn video_grants_revoke_retires_only_that_provider() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO, MIRROR]));
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        let mirror = ids(&search(&query, MIRROR, "beta").unwrap());
        query.revoke(DEMO.into());
        assert!(matches!(
            download(&query, DEMO, &demo[0]),
            Err(SubtitleFailure::Expired)
        ));
        assert_eq!(
            download(&query, MIRROR, &mirror[0]).unwrap(),
            b"BYTES /b/1.srt"
        );
        // 停用后重新搜索得到的是新批次：旧 ID 仍然被拒，新 ID 可用。
        let again = ids(&search(&query, DEMO, "beta").unwrap());
        assert_eq!(again.len(), 1);
        assert_ne!(again[0], demo[0]);
        assert!(matches!(
            download(&query, DEMO, &demo[0]),
            Err(SubtitleFailure::Expired)
        ));
        assert_eq!(
            download(&query, DEMO, &again[0]).unwrap(),
            b"BYTES /b/1.srt"
        );
    }

    #[test]
    fn video_grants_invalidate_retires_the_whole_session() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO, MIRROR]));
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        let mirror = ids(&search(&query, MIRROR, "beta").unwrap());
        query.invalidate();
        assert!(matches!(
            search(&query, DEMO, "beta"),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            download(&query, DEMO, &demo[0]),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            download(&query, MIRROR, &mirror[0]),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            query.page(DEMO.into(), demo[0].clone()),
            Err(SubtitleFailure::Expired)
        ));
        // 失效之后再撤销、再失效都不改变结论。
        query.revoke(DEMO.into());
        query.invalidate();
        assert!(matches!(
            download(&query, MIRROR, &mirror[0]),
            Err(SubtitleFailure::Expired)
        ));
    }

    #[test]
    fn video_grants_action_cannot_be_swapped() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        // load 候选的 ID 不能当 openPage 用。
        assert!(matches!(
            query.page(DEMO.into(), demo[0].clone()),
            Err(SubtitleFailure::Expired)
        ));
    }

    #[test]
    fn video_grants_candidates_smuggling_urls_are_dropped() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        let found = search(&query, DEMO, "leaky").unwrap();
        assert!(found.items.is_empty());
        assert!(found.partial);
        // 被丢弃候选的脚本编号 0 不是授权。
        assert!(matches!(
            download(&query, DEMO, "0"),
            Err(SubtitleFailure::Expired)
        ));
    }

    #[test]
    fn video_grants_candidates_outside_declared_hosts_are_never_requested() {
        let backend = FakeBackend::new(&[DEMO]);
        let query = SubtitleQuery::open(backend.clone());
        let found = search(&query, DEMO, "rogue").unwrap();
        assert!(found.items.is_empty());
        assert!(found.partial);
        assert!(matches!(
            download(&query, DEMO, "0"),
            Err(SubtitleFailure::Expired)
        ));
        let seen = backend.fetch.seen.lock().unwrap().clone();
        assert!(seen
            .iter()
            .all(|(url, _)| !url.contains("evil.example.org")));
    }

    #[test]
    fn video_grants_not_found_is_a_valid_empty_result() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        let found = search(&query, DEMO, "missing").unwrap();
        assert!(found.items.is_empty());
        assert!(!found.partial);
    }

    #[test]
    fn video_grants_rejects_blank_unknown_and_cancelled_requests() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        assert!(matches!(
            search(&query, DEMO, "   "),
            Err(SubtitleFailure::Configuration)
        ));
        assert!(matches!(
            search(&query, "nope", "alpha"),
            Err(SubtitleFailure::Unsupported)
        ));
        assert!(matches!(
            download(&query, "nope", "0"),
            Err(SubtitleFailure::Unsupported)
        ));
        // 请求已取消：搜索与下载都不再发出。
        let request = Arc::new(Request::default());
        request.cancel();
        assert!(matches!(
            query.search(DEMO.into(), "alpha".into(), request.clone()),
            Err(SubtitleFailure::Cancelled)
        ));
        assert!(matches!(
            query.download(DEMO.into(), "0".into(), request),
            Err(SubtitleFailure::Cancelled)
        ));
    }

    #[test]
    fn video_grants_failed_search_still_retires_the_previous_batch() {
        let backend = FakeBackend::new(&[DEMO]);
        let query = SubtitleQuery::open(backend.clone());
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        assert_eq!(demo.len(), 2);
        // 5xx 与限流各自带着状态码透出，脚本原文不出宿主。
        backend.fetch.search_status.store(503, Ordering::SeqCst);
        assert!(matches!(
            search(&query, DEMO, "beta"),
            Err(SubtitleFailure::Server { status: 503 })
        ));
        backend.fetch.search_status.store(429, Ordering::SeqCst);
        assert!(matches!(
            search(&query, DEMO, "beta"),
            Err(SubtitleFailure::RateLimited { status: 429 })
        ));
        // 重试失败也不会把上一批候选留给界面。
        assert!(matches!(
            download(&query, DEMO, &demo[0]),
            Err(SubtitleFailure::Expired)
        ));
    }

    #[test]
    fn video_grants_retry_supersedes_a_search_in_flight() {
        let backend = FakeBackend::new(&[DEMO]);
        let (entered, release) = gate(
            backend.fetch.as_ref(),
            "https://demo.example.org/search?q=alpha",
        );
        let query = SubtitleQuery::open(backend);
        let in_flight = query.clone();
        let older = std::thread::spawn(move || search(&in_flight, DEMO, "alpha"));
        entered.recv().unwrap();
        let beta = search(&query, DEMO, "beta").unwrap();
        assert_eq!(beta.items.len(), 1);
        release.send(()).unwrap();
        // 被顶替的那次搜索不交出任何候选。
        assert!(matches!(
            older.join().unwrap(),
            Err(SubtitleFailure::Expired | SubtitleFailure::Cancelled)
        ));
        assert_eq!(
            download(&query, DEMO, &beta.items[0].candidate_id).unwrap(),
            b"BYTES /b/1.srt"
        );
    }

    #[test]
    fn video_grants_revoke_during_download_leaves_other_providers_untouched() {
        let backend = FakeBackend::new(&[DEMO, MIRROR]);
        let query = SubtitleQuery::open(backend.clone());
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        let mirror = ids(&search(&query, MIRROR, "beta").unwrap());

        // 撤销另一个来源：正在下载的这个来源照常拿到字节。
        let (entered, release) = gate(backend.fetch.as_ref(), "https://files.demo.invalid/a/1.srt");
        let loading = query.clone();
        let id = demo[0].clone();
        let bytes = std::thread::spawn(move || download(&loading, DEMO, &id));
        entered.recv().unwrap();
        query.revoke(MIRROR.into());
        release.send(()).unwrap();
        assert_eq!(bytes.join().unwrap().unwrap(), b"BYTES /a/1.srt");
        // 被撤销的那个来源：旧批次随之失效。
        assert!(matches!(
            download(&query, MIRROR, &mirror[0]),
            Err(SubtitleFailure::Expired)
        ));

        // 撤销正在下载的来源：在途的字节不交给界面。
        let (entered, release) = gate(backend.fetch.as_ref(), "https://files.demo.invalid/a/2.srt");
        let loading = query.clone();
        let id = demo[1].clone();
        let bytes = std::thread::spawn(move || download(&loading, DEMO, &id));
        entered.recv().unwrap();
        query.revoke(DEMO.into());
        release.send(()).unwrap();
        assert!(matches!(
            bytes.join().unwrap(),
            Err(SubtitleFailure::Expired)
        ));
    }

    #[test]
    fn video_grants_download_rechecks_the_declared_host() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        search(&query, DEMO, "alpha").unwrap();
        query
            .lock()
            .unwrap()
            .sources
            .get_mut(DEMO)
            .unwrap()
            .grants
            .insert(DEMO, "9", "load", "https://evil.example.org/x.srt")
            .unwrap();
        assert!(matches!(
            download(&query, DEMO, "9"),
            Err(SubtitleFailure::Blocked)
        ));
    }

    #[test]
    fn video_grants_failures_project_to_fixed_classes() {
        use SubtitleErrorKind as Kind;
        use SubtitleFailure as Failure;
        let error = |kind, code: &str, status: Option<u16>| SubtitleError {
            kind,
            code: code.to_owned(),
            status,
            reason: None,
        };
        for (error, expected) in [
            (
                error(Kind::Cancelled, "CANCELLED", None),
                Failure::Cancelled,
            ),
            (error(Kind::Timeout, "TIMEOUT", None), Failure::Timeout),
            (error(Kind::Network, "NETWORK", None), Failure::Unavailable),
            (
                error(Kind::RateLimited, "HTTP", Some(429)),
                Failure::RateLimited { status: 429 },
            ),
            (
                error(Kind::RateLimited, "RATE_LIMITED", None),
                Failure::RateLimited { status: 0 },
            ),
            (
                error(Kind::VerificationRequired, "CONFIRM_REQUIRED", Some(403)),
                Failure::ConfirmationRequired { status: 403 },
            ),
            (
                error(Kind::Http, "HTTP", Some(503)),
                Failure::Server { status: 503 },
            ),
            (error(Kind::Http, "HTTP", Some(403)), Failure::Unavailable),
            (error(Kind::NotFound, "NOT_FOUND", None), Failure::Expired),
            (error(Kind::Blocked, "BLOCKED", None), Failure::Blocked),
            (
                error(Kind::Unsupported, "UNSUPPORTED", None),
                Failure::Unsupported,
            ),
            (error(Kind::Script, "LIMIT", None), Failure::Limit),
            (error(Kind::Script, "CONFIG", None), Failure::Configuration),
            (error(Kind::Script, "PARSE", None), Failure::Parse),
            (
                error(Kind::Script, "WHATEVER_THE_SCRIPT_SAID", None),
                Failure::Parse,
            ),
            // 无效的状态码不透出。
            (
                error(Kind::RateLimited, "RATE_LIMITED", Some(9999)),
                Failure::RateLimited { status: 0 },
            ),
            (error(Kind::Http, "HTTP", Some(600)), Failure::Unavailable),
        ] {
            assert_eq!(classify(error.clone()), expected, "{error:?}");
        }
        use RuntimeError::*;
        for (error, expected) in [
            (Cancelled, Failure::Cancelled),
            (Timeout, Failure::Timeout),
            (ReceiveTimeout, Failure::Timeout),
            (Limit, Failure::Limit),
            (Blocked, Failure::Blocked),
            (Script, Failure::Parse),
            (Config, Failure::Configuration),
            (Incompatible, Failure::Unsupported),
            (Unsupported, Failure::Unsupported),
            (Network, Failure::Unavailable),
            (Connection, Failure::Unavailable),
            (Dns, Failure::Unavailable),
            (Storage, Failure::Unavailable),
        ] {
            assert_eq!(plain(error), expected, "{error:?}");
        }
        // 下载阶段的宿主错误同样带着类别：宿主把读超时标成超时，界面才显示超时而不是不可用。
        assert_eq!(
            download_failure(SubtitleError::host(RuntimeError::ReceiveTimeout)),
            Failure::Timeout
        );
    }

    #[test]
    fn video_grants_download_failures_keep_their_class() {
        let backend = FakeBackend::new(&[DEMO, MIRROR]);
        let query = SubtitleQuery::open(backend.clone());
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        let mirror = ids(&search(&query, MIRROR, "alpha").unwrap());
        // 下载阶段的失败不再压成同一种「不可用」：限流、验证页、直链过期、服务器错误各自可区分，状态码照带。
        for (status, expected) in [
            (429, SubtitleFailure::RateLimited { status: 429 }),
            (403, SubtitleFailure::ConfirmationRequired { status: 403 }),
            (404, SubtitleFailure::Expired),
            (410, SubtitleFailure::Expired),
            (500, SubtitleFailure::Server { status: 500 }),
        ] {
            backend
                .fetch
                .download_status
                .store(status, Ordering::SeqCst);
            assert_eq!(download(&query, DEMO, &demo[0]), Err(expected), "{status}");
        }
        // 以 200 返回的验证页同样按需要人工验证处理。
        backend.fetch.challenge.store(true, Ordering::SeqCst);
        assert_eq!(
            download(&query, DEMO, &demo[0]),
            Err(SubtitleFailure::ConfirmationRequired { status: 200 })
        );
        backend.fetch.challenge.store(false, Ordering::SeqCst);
        // 下载失败不让批次失效：来源恢复后同一个 ID 仍能取到字节，另一个来源全程不受影响。
        backend.fetch.download_status.store(0, Ordering::SeqCst);
        assert_eq!(download(&query, DEMO, &demo[0]).unwrap(), b"BYTES /a/1.srt");
        assert_eq!(
            download(&query, MIRROR, &mirror[0]).unwrap(),
            b"BYTES /a/1.srt"
        );
    }

    #[test]
    fn video_grants_page_candidates_open_only_their_declared_page() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO, PAGE]));
        let found = search(&query, PAGE, "pages").unwrap();
        // 网页不在搜索主机里的候选整条丢弃，结果标记为部分。
        let opened = ids(&found);
        assert_eq!(opened.len(), 2);
        assert!(found.partial);
        assert_eq!(found.items[0].name, "Page 1");
        assert_eq!(found.items[0].action, "openPage");
        let projected = format!("{found:?}");
        assert!(!carries_url(&projected) && !projected.contains("example.org"));
        assert_eq!(
            query.page(PAGE.into(), opened[0].clone()).unwrap(),
            "https://example.org/demo"
        );
        assert_eq!(
            query.page(PAGE.into(), opened[1].clone()).unwrap(),
            "https://example.org/two"
        );
        // 只声明了网页的来源：这些 ID 取不到字幕字节，脚本自己的编号也换不到网页。
        assert!(matches!(
            download(&query, PAGE, &opened[0]),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            query.page(PAGE.into(), "0".into()),
            Err(SubtitleFailure::Expired)
        ));
        // 普通目录照旧独立：可下载来源的 ID 换不到网页，网页候选的 ID 也落不到它上面。
        let demo = ids(&search(&query, DEMO, "alpha").unwrap());
        assert!(matches!(
            query.page(DEMO.into(), demo[0].clone()),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            query.page(DEMO.into(), opened[0].clone()),
            Err(SubtitleFailure::Expired)
        ));
        assert_eq!(download(&query, DEMO, &demo[0]).unwrap(), b"BYTES /a/1.srt");
    }

    #[test]
    fn video_grants_one_candidate_binds_one_action() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        let found = search(&query, DEMO, "mixed").unwrap();
        assert_eq!(found.items.len(), 2);
        assert!(!found.partial);
        assert_eq!(found.items[0].action, "load");
        assert_eq!(found.items[1].action, "openPage");
        let file = found.items[0].candidate_id.clone();
        let webpage = found.items[1].candidate_id.clone();
        assert_eq!(download(&query, DEMO, &file).unwrap(), b"BYTES /m/1.srt");
        assert_eq!(
            query.page(DEMO.into(), webpage.clone()).unwrap(),
            "https://demo.example.org/m/1"
        );
        // 动作不能冒用：字幕候选的 ID 换不到网页，网页候选的 ID 取不到字节。
        assert!(matches!(
            query.page(DEMO.into(), file),
            Err(SubtitleFailure::Expired)
        ));
        assert!(matches!(
            download(&query, DEMO, &webpage),
            Err(SubtitleFailure::Expired)
        ));
    }

    #[test]
    fn video_grants_candidates_may_omit_language_and_format() {
        let query = SubtitleQuery::open(FakeBackend::new(&[DEMO]));
        let found = search(&query, DEMO, "bare").unwrap();
        assert_eq!(found.items.len(), 1);
        // 字幕猫的候选常常不带语言与格式：按可空透出，不因此丢弃。
        assert_eq!(found.items[0].language, None);
        assert_eq!(found.items[0].name, "Bare 1");
        assert_eq!(
            download(&query, DEMO, &found.items[0].candidate_id).unwrap(),
            b"BYTES /bare/1.srt"
        );
    }

    #[test]
    fn video_grants_challenge_page_is_visible_as_confirmation_required() {
        // 与平台同一份能力包：运行时靠其中的 URL 判断响应属于本站，认得出 200 的验证页。
        let root = tempfile::tempdir().unwrap();
        let backend = Arc::new(BuiltinBackend {
            // 能力包是网页端的构建产物，不入库：与运行时的用例一样在运行时读取，干净检出也能编译。
            polyfills: Arc::from(
                std::fs::read_to_string(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../clients/web/assets/runtime/polyfills.js"
                ))
                .expect("polyfills.js"),
            ),
            sessions: Arc::new(Sessions::new(root.path())),
            fetch: Arc::new(Fake {
                challenge: AtomicBool::new(true),
                ..Fake::default()
            }),
        });
        let query = SubtitleQuery::open(backend);
        let failure = search(&query, "xunlei", "DEMO-001").unwrap_err();
        assert_eq!(
            failure,
            SubtitleFailure::ConfirmationRequired { status: 200 },
            "{failure:?}"
        );
    }
}
