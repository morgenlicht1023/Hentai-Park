//! 查询会话内的候选授权表：UI 只拿到不透明的候选 ID，下载地址与网页地址留在宿主内存。
//!
//! 一张表对应一次查询批次。`insert` 入表时核对动作已声明且 ID 不重复；`resolve` 只在
//! 来源、ID、动作三者同时匹配时给出地址。

use crate::Error;
use std::collections::HashMap;

/// 候选授权表：`(来源, 候选 ID) -> (动作, 地址)`。
/// 键里的来源是纵深防御而非功能必需：调用方本来按来源各持一张表，带上来源后即使 ID 串了
/// 表也解析不出地址。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SubtitleGrants {
    grants: HashMap<(String, String), (String, String)>,
}

impl SubtitleGrants {
    /// 入表一条授权。重复的 `(来源, 候选 ID)` 与未声明的动作都是宿主侧错误。
    pub fn insert(
        &mut self,
        provider: &str,
        candidate: &str,
        action: &str,
        target: &str,
    ) -> Result<(), Error> {
        if !matches!(action, "load" | "openPage") {
            return Err(Error::Config);
        }
        let key = (provider.to_owned(), candidate.to_owned());
        if self.grants.contains_key(&key) {
            return Err(Error::Config);
        }
        self.grants
            .insert(key, (action.to_owned(), target.to_owned()));
        Ok(())
    }

    /// 只在来源、ID 与动作同时匹配时给出地址。
    pub fn resolve(&self, provider: &str, candidate: &str, action: &str) -> Option<&str> {
        self.grants
            .get(&(provider.to_owned(), candidate.to_owned()))
            .filter(|(granted, _)| granted == action)
            .map(|(_, target)| target.as_str())
    }
}
