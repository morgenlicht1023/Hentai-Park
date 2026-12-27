mod catalog;
mod crypto;
mod engine;
mod foreground;
pub use foreground::{hidden_time, set_app_foreground};
pub use catalog::{
    compatible_manifest, installed_manifest, release, Installed, PluginPreview, SourceCatalog,
};
mod native_host;
mod pool;
mod state;
pub use engine::{Capabilities, Error, Invocation, SourceRuntime};
pub use native_host::{browser_document, NativeHost};
mod subtitle_sources;
pub use subtitle_sources::{
    check_subtitle_target, subtitle_providers, subtitle_script, subtitle_session,
    SubtitleCandidate, SubtitleDescriptor, SubtitleError, SubtitleErrorKind, SubtitleFetch,
    SubtitleHost, SubtitleProvider, SubtitleSearch, SubtitleSource, SUBTITLE_BYTE_LIMIT,
    SUBTITLE_MANIFEST,
};
mod subtitle_grants;
use serde_json::Value;
pub use state::SourceState;
use std::sync::Arc;
pub use subtitle_grants::SubtitleGrants;

/// 由目标平台提供真实浏览器会话，供声明 `network.mode = "browser"` 的插件使用。
/// 实现必须自行维持平台浏览器的 Cookie 分区，返回的响应仍由宿主校验最终地址和大小。
pub trait BrowserTransport: Send + Sync {
    fn close_session(&self, _source: &str, _session: &str) {}
    fn request(&self, source: &str, request: Value, call: &Invocation) -> Result<Value, Error>;
}

pub type SharedBrowserTransport = Arc<dyn BrowserTransport>;
pub(crate) fn source_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 100
        && key != "_app"
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
