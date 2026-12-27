//! 视频字幕的本地记忆：按分集记住外部文件的选择与每文件偏移。
//!
//! 内容按摘要去重放在分区的 `video-subtitles/v1/files/`，分集记录放在 `choices/`。
//! 两者都先写同目录临时文件、落盘后再原子替换，并且先内容后记录：中断只会留下无主
//! 文件，由本进程首次使用该分区时的清理回收；十分钟内改动过的文件可能正被另一实例
//! 写入，留到下次。记录指向的内容缺失或损坏时，读取报告一次并移除该指向；因介质
//! 故障被屏蔽的记录每次读取都报告。整个目录是本机缓存，不进入备份包。
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::contract::{ChapterKey, StorageError};
use crate::storage::ProgressStore;

/// 偏移绝对值上限（毫秒），与播放器一致。
const MAX_OFFSET_MS: i64 = 60_000;
/// 每个分集保留的偏移条目数，键是文件摘要。
const MAX_OFFSETS: usize = 32;

/// 启动清理的宽限期：这么久之内改动过的文件可能正被另一实例写入。
const SWEEP_GRACE: Duration = Duration::from_secs(10 * 60);

/// 某一分集记住的字幕选择。`data` 只在选择了外部文件且内容完好时给出。
#[derive(uniffi::Record)]
pub struct SavedSubtitle {
    /// `off`、`internal` 或 `external`。
    pub mode: String,
    /// 内置轨的语言、名称、角色，不是动态轨序号。
    pub track: Option<String>,
    /// 外部文件的原始字节摘要；没有关联文件时为空。
    pub digest: String,
    /// 显示名，不含路径。
    pub name: String,
    pub provider_id: Option<String>,
    pub language: Option<String>,
    /// 当前文件的偏移（毫秒）。
    pub offset_ms: i64,
    pub data: Option<Vec<u8>>,
}

/// 记录损坏时的一次性报告：`external` 模式而没有内容。
fn damaged() -> SavedSubtitle {
    SavedSubtitle {
        mode: Mode::External.name().to_owned(),
        track: None,
        digest: String::new(),
        name: String::new(),
        provider_id: None,
        language: None,
        offset_ms: 0,
        data: None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Off,
    Internal,
    External,
}

impl Mode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "internal" => Some(Self::Internal),
            "external" => Some(Self::External),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Internal => "internal",
            Self::External => "external",
        }
    }
}

/// 外部文件的关联；摘要同时是内容文件的文件名。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileLink {
    digest: String,
    name: String,
    provider: Option<String>,
    language: Option<String>,
}

/// 分集记录：当前选择、外部文件关联与每文件偏移。`source` 是分集所属站点，
/// 供按来源释放用；旧格式记录没有该字段，按来源释放时保持不动。
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    mode: Mode,
    track: Option<String>,
    file: Option<FileLink>,
    offsets: BTreeMap<String, i64>,
    source: Option<String>,
}

impl Record {
    /// 关联文件的摘要；格式不对的摘要当作没有文件。
    fn digest(&self) -> Option<&str> {
        self.file
            .as_ref()
            .map(|file| file.digest.as_str())
            .filter(|digest| is_digest(digest))
    }

    fn view(&self, data: Option<Vec<u8>>) -> SavedSubtitle {
        let (digest, name, provider_id, language) = match &self.file {
            Some(file) => (
                file.digest.clone(),
                file.name.clone(),
                file.provider.clone(),
                file.language.clone(),
            ),
            None => Default::default(),
        };
        SavedSubtitle {
            mode: self.mode.name().to_owned(),
            track: self.track.clone(),
            offset_ms: self.offsets.get(&digest).copied().unwrap_or(0),
            digest,
            name,
            provider_id,
            language,
            data,
        }
    }
}

/// 本进程内各分区的状态：是否做过启动清理，以及因介质故障屏蔽恢复的分集记录。
#[derive(Default)]
struct Partition {
    swept: bool,
    blocked: HashSet<PathBuf>,
}

static PARTITIONS: LazyLock<Mutex<HashMap<PathBuf, Partition>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn partitions() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Partition>> {
    PARTITIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn base(root: &Path) -> PathBuf {
    root.join("video-subtitles")
}

fn home(root: &Path) -> PathBuf {
    base(root).join("v1")
}

fn files(root: &Path) -> PathBuf {
    home(root).join("files")
}

fn choices(root: &Path) -> PathBuf {
    home(root).join("choices")
}

/// 分集记录的路径：文件名是 `source`、`work_id`、`chapter_id` 的摘要，不拼入任何输入。
fn record(root: &Path, key: &ChapterKey) -> Result<PathBuf, StorageError> {
    if [&key.source, &key.work_id, &key.chapter_id]
        .iter()
        .any(|part| part.is_empty() || part.contains('\0'))
    {
        return Err(StorageError::InvalidProgress);
    }
    let mut hash = Sha256::new();
    for part in [&key.source, &key.work_id, &key.chapter_id] {
        hash.update(part.as_bytes());
        hash.update(b"\0");
    }
    Ok(choices(root).join(format!("{}.json", hex(&hash.finalize()))))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn missing(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// 去掉控制字符并截断到上限；空值当作没有。
fn optional(raw: Option<String>, max: usize) -> Option<String> {
    let value: String = raw?.chars().filter(|c| !c.is_control()).take(max).collect();
    (!value.is_empty()).then_some(value)
}

/// 只保留最后一段作为显示名，超长时截断但留出扩展名作格式提示。
fn display_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .find(|part| !matches!(*part, "" | "." | ".."))
        .unwrap_or("");
    let chars: Vec<char> = base.chars().filter(|c| !c.is_control()).collect();
    if chars.len() <= 255 {
        return chars.into_iter().collect();
    }
    let extension = chars
        .iter()
        .rposition(|c| *c == '.')
        .filter(|at| chars.len() - *at <= 16)
        .map(|at| chars[at..].iter().collect::<String>())
        .unwrap_or_default();
    let stem: String = chars
        .into_iter()
        .take(255 - extension.chars().count())
        .collect();
    format!("{stem}{extension}")
}

/// 写满同目录临时文件并落盘后原子替换目标，再同步目录项。
fn replace(path: &Path, data: &[u8]) -> Result<(), StorageError> {
    let parent = path.parent().ok_or(StorageError::InvalidProgress)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| StorageError::IoFailure)?;
    temp.write_all(data).map_err(|_| StorageError::IoFailure)?;
    temp.as_file()
        .sync_all()
        .map_err(|_| StorageError::IoFailure)?;
    temp.persist(path).map_err(|_| StorageError::IoFailure)?;
    Ok(park_storage::recovery::sync_directory(parent)?)
}

/// 目录不存在时视为空；其他读取失败原样报告。
fn read(path: &Path) -> Result<Option<Vec<u8>>, StorageError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if missing(&error) => Ok(None),
        Err(_) => Err(StorageError::IoFailure),
    }
}

fn parse(bytes: &[u8]) -> Option<Record> {
    serde_json::from_slice(bytes).ok()
}

/// 子项路径；目录不存在时视为空。
fn entries(dir: &Path) -> Result<Vec<PathBuf>, StorageError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if missing(&error) => return Ok(Vec::new()),
        Err(_) => return Err(StorageError::IoFailure),
    };
    entries
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|_| StorageError::IoFailure)
        })
        .collect()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_record_name(name: &str) -> bool {
    name.len() == 69
        && name.ends_with(".json")
        && std::str::from_utf8(&name.as_bytes()[..64]).is_ok_and(is_digest)
}

fn prepare(root: &Path) -> Result<(), StorageError> {
    fs::create_dir_all(files(root)).map_err(|_| StorageError::IoFailure)?;
    fs::create_dir_all(choices(root)).map_err(|_| StorageError::IoFailure)
}

fn remove_dir(path: &Path) -> Result<(), StorageError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if missing(&error) => Ok(()),
        Err(_) => Err(StorageError::IoFailure),
    }
}

/// 清理临时文件与无主内容；宽限期内改动过的留到下次。
fn sweep_file(path: &Path) {
    let Ok(modified) = fs::metadata(path).and_then(|meta| meta.modified()) else {
        return;
    };
    // 修改时间来自将来时 `duration_since` 失败，同样当作刚改过
    if SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age >= SWEEP_GRACE)
    {
        let _ = fs::remove_file(path);
    }
}

/// 启动清理：中断的清空目录、临时文件、损坏记录与无主内容。
fn clean(root: &Path) -> Result<(), StorageError> {
    for path in entries(&base(root))? {
        if file_name(&path).starts_with(".clearing-") {
            if path.is_dir() {
                remove_dir(&path)?;
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
    let mut keep = HashSet::new();
    for path in entries(&choices(root))? {
        if !is_record_name(&file_name(&path)) {
            // 记录目录里的临时文件
            sweep_file(&path);
            continue;
        }
        match read(&path)?.as_deref().and_then(parse) {
            // 能解析的记录一律保留：关闭、内置模式本来就没有文件
            Some(record) => keep.extend(record.digest().map(str::to_owned)),
            // 记录由原子替换发布，名字完整却解析不了就是损坏
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    // 内容文件的文件名就是摘要
    for path in entries(&files(root))? {
        if !keep.contains(&file_name(&path)) {
            sweep_file(&path);
        }
    }
    Ok(())
}

impl ProgressStore {
    /// 本进程第一次使用该分区时做启动清理。
    fn sweep(&self) -> Result<(), StorageError> {
        let mut partitions = partitions();
        let partition = partitions.entry(self.root.clone()).or_default();
        if std::mem::replace(&mut partition.swept, true) {
            return Ok(());
        }
        clean(&self.root)
    }

    fn is_blocked(&self, path: &Path) -> bool {
        partitions()
            .get(&self.root)
            .is_some_and(|partition| partition.blocked.contains(path))
    }

    /// 删除分集记录；删不掉时本进程屏蔽该记录的恢复。
    fn discard(&self, path: &Path) -> bool {
        let removed = match fs::remove_file(path) {
            Ok(()) => true,
            Err(error) => missing(&error),
        };
        let mut partitions = partitions();
        let blocked = &mut partitions.entry(self.root.clone()).or_default().blocked;
        if removed {
            blocked.remove(path);
        } else {
            blocked.insert(path.to_path_buf());
        }
        removed
    }

    /// 补做之前失败的废弃；返回是否仍被屏蔽。
    fn settle(&self, path: &Path) -> bool {
        self.is_blocked(path) && !self.discard(path)
    }

    /// 读分集记录。被屏蔽或无法解析的记录视为不存在。
    fn load(&self, path: &Path) -> Result<Option<Record>, StorageError> {
        if self.settle(path) {
            return Ok(None);
        }
        Ok(read(path)?.as_deref().and_then(parse))
    }

    /// 写入分集记录；失败时废弃该集旧指针，不留半截状态。
    fn commit(&self, path: &Path, record: &Record) -> Result<(), StorageError> {
        let json = serde_json::to_vec(record).map_err(|_| StorageError::IoFailure)?;
        if let Err(error) = replace(path, &json) {
            self.discard(path);
            return Err(error);
        }
        if let Some(partition) = partitions().get_mut(&self.root) {
            partition.blocked.remove(path);
        }
        Ok(())
    }

    /// 读取内容文件；不存在或与摘要不符时视为缺失，后者顺手移除，重新选择即可恢复。
    fn content(&self, digest: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let path = files(&self.root).join(digest);
        match read(&path)? {
            Some(bytes) if hex(&Sha256::digest(&bytes)) == digest => Ok(Some(bytes)),
            Some(_) => {
                let _ = fs::remove_file(&path);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// 没有其他分集引用时回收内容文件；读不出的记录无法判断，按仍被引用处理。
    /// 记录目录里宽限期内的临时文件不是记录，不计入引用。
    fn release(&self, digest: &str, own: &Path) -> Result<(), StorageError> {
        let referenced = entries(&choices(&self.root))?
            .into_iter()
            .filter(|path| path.as_path() != own && is_record_name(&file_name(path)))
            .any(|path| match self.load(&path) {
                Ok(Some(record)) => record.digest() == Some(digest),
                _ => true,
            });
        if referenced {
            return Ok(());
        }
        let dir = files(&self.root);
        match fs::remove_file(dir.join(digest)) {
            Ok(()) => Ok(park_storage::recovery::sync_directory(&dir)?),
            Err(error) if missing(&error) => Ok(()),
            Err(_) => Err(StorageError::IoFailure),
        }
    }
}

#[uniffi::export]
impl ProgressStore {
    /// 记住当前分集选中的外部字幕文件，返回该文件上次记住的偏移（毫秒）。
    /// 同一摘要的内容只存一份；内容无效时拒绝且不改动已有记忆。
    pub fn save_video_subtitle(
        &self,
        key: ChapterKey,
        data: Vec<u8>,
        name: String,
        provider_id: Option<String>,
        language: Option<String>,
    ) -> Result<i64, StorageError> {
        let name = display_name(&name);
        // 只有扩展名能当格式提示，完整文件名可能影响识别
        let hint = name
            .rsplit_once('.')
            .map(|(_, extension)| extension)
            .filter(|extension| matches!(*extension, "srt" | "vtt" | "ass" | "ssa"))
            .unwrap_or_default();
        // 解析与摘要不在账本锁里做；内容无效时到此为止，不改动已有记忆
        let digest = crate::source_service::parse_subtitle_bytes(&data, hint, None)
            .map_err(|_| StorageError::InvalidProgress)?
            .digest;
        if !is_digest(&digest) {
            return Err(StorageError::InvalidProgress);
        }
        let _serial = self.lock()?;
        self.sweep()?;
        let path = record(&self.root, &key)?;
        prepare(&self.root)?;
        if self.content(&digest)?.is_none() {
            replace(&files(&self.root).join(&digest), &data)?;
        }
        let mut record = self.load(&path)?.unwrap_or_default();
        // 来源随记录持久化，供清理站点数据时按来源释放
        record.source = Some(key.source.clone());
        record.mode = Mode::External;
        record.file = Some(FileLink {
            digest: digest.clone(),
            name,
            provider: optional(provider_id, 64),
            language: optional(language, 64),
        });
        self.commit(&path, &record)?;
        Ok(record.offsets.get(&digest).copied().unwrap_or(0))
    }

    /// 读取分集记住的选择。关闭或内置模式只读元数据，不读内容。
    ///
    /// 返回 `external` 模式而没有内容表示这一集的缓存不可用，调用方应提示重新选择。
    /// 规则：外部模式必须有可用文件。内容缺失或损坏时移除指向、把这一集降为关闭，
    /// 所以同一处损坏只报告一次；因介质故障被屏蔽的记录删不掉，每次读取都报告。
    pub fn restore_video_subtitle(
        &self,
        key: ChapterKey,
    ) -> Result<Option<SavedSubtitle>, StorageError> {
        let _serial = self.lock()?;
        self.sweep()?;
        let path = record(&self.root, &key)?;
        if self.settle(&path) {
            return Ok(Some(damaged()));
        }
        let Some(bytes) = read(&path)? else {
            return Ok(None);
        };
        let Some(mut record) = parse(&bytes) else {
            self.discard(&path);
            return Ok(Some(damaged()));
        };
        // 没有可用文件的外部模式按关闭处理；关闭与内置模式原样保留
        if record.mode == Mode::External && record.digest().is_none() {
            record.mode = Mode::Off;
        }
        let digest = record.digest().map(str::to_owned);
        let data = match digest.as_deref() {
            Some(digest) if record.mode == Mode::External => match self.content(digest)? {
                Some(bytes) => Some(bytes),
                None => {
                    let report = record.view(None);
                    record.mode = Mode::Off;
                    record.file = None;
                    record.offsets.remove(digest);
                    self.commit(&path, &record)?;
                    return Ok(Some(report));
                }
            },
            _ => None,
        };
        Ok(Some(record.view(data)))
    }

    /// 记住当前分集的模式。`track` 是内置轨的语言、名称、角色，给出时覆盖之前的值；
    /// 关闭保留文件关联和偏移，没有关联文件时不能选外部。
    pub fn remember_subtitle_mode(
        &self,
        key: ChapterKey,
        mode: String,
        track: Option<String>,
    ) -> Result<(), StorageError> {
        let mode = Mode::parse(&mode).ok_or(StorageError::InvalidProgress)?;
        let track = optional(track, 512);
        let _serial = self.lock()?;
        self.sweep()?;
        let path = record(&self.root, &key)?;
        let mut record = self.load(&path)?.unwrap_or_default();
        record.source = Some(key.source.clone());
        if mode == Mode::External && record.digest().is_none() {
            return Err(StorageError::InvalidProgress);
        }
        record.mode = mode;
        if track.is_some() {
            record.track = track;
        }
        prepare(&self.root)?;
        self.commit(&path, &record)
    }

    /// 设置当前文件的偏移（毫秒）。不是当前文件的迟到写入一律拒绝。
    pub fn set_subtitle_offset(
        &self,
        key: ChapterKey,
        digest: String,
        ms: i64,
    ) -> Result<(), StorageError> {
        let _serial = self.lock()?;
        self.sweep()?;
        let path = record(&self.root, &key)?;
        let mut record = self.load(&path)?.ok_or(StorageError::InvalidProgress)?;
        record.source = Some(key.source.clone());
        if !is_digest(&digest)
            || record.digest() != Some(digest.as_str())
            || ms.unsigned_abs() > MAX_OFFSET_MS as u64
        {
            return Err(StorageError::InvalidProgress);
        }
        // 条目数有上限，超出时丢掉一条历史偏移；当前文件的偏移不会丢
        if record.offsets.len() >= MAX_OFFSETS && !record.offsets.contains_key(&digest) {
            if let Some(history) = record.offsets.keys().next().cloned() {
                record.offsets.remove(&history);
            }
        }
        record.offsets.insert(digest, ms);
        self.commit(&path, &record)
    }

    /// 移除当前分集的外部字幕文件：清掉文件关联与全部偏移，没有其他分集引用时回收
    /// 内容文件。模式与内置轨的选择保留；外部模式没有文件后按规则变为关闭。
    pub fn forget_video_subtitle(&self, key: ChapterKey) -> Result<(), StorageError> {
        let _serial = self.lock()?;
        self.sweep()?;
        let path = record(&self.root, &key)?;
        // 之前废弃失败的记录仍删不掉：还是失败
        if self.settle(&path) {
            return Err(StorageError::IoFailure);
        }
        let Some(mut record) = self.load(&path)? else {
            return Ok(());
        };
        record.source = Some(key.source.clone());
        let released = record.digest().map(str::to_owned);
        record.file = None;
        record.offsets.clear();
        if record.mode == Mode::External {
            record.mode = Mode::Off;
        }
        self.commit(&path, &record)?;
        match released {
            Some(digest) => self.release(&digest, &path),
            None => Ok(()),
        }
    }

    /// 清理站点数据时按来源释放该站记住的字幕：删除命中的分集记录并释放其内容引用
    /// （没有其他分集引用才回收内容文件），偏移表随记录一起消失，返回释放的分集数。
    /// 记录文件名不可反查来源，来源随记录持久化；旧格式没有来源的记录保持不动。
    pub fn release_video_subtitles_for_source(&self, source: String) -> Result<u32, StorageError> {
        if source.is_empty() {
            return Err(StorageError::InvalidProgress);
        }
        let _serial = self.lock()?;
        self.sweep()?;
        let mut released = 0u32;
        for path in entries(&choices(&self.root))? {
            if !is_record_name(&file_name(&path)) {
                continue;
            }
            let Some(record) = self.load(&path)? else {
                continue;
            };
            if record.source.as_deref() != Some(source.as_str()) {
                continue;
            }
            // 先删记录再释放引用：删不掉的记录本进程已屏蔽，内容保持被引用
            let digest = record.digest().map(str::to_owned);
            if !self.discard(&path) {
                continue;
            }
            released += 1;
            if let Some(digest) = digest {
                self.release(&digest, &path)?;
            }
        }
        Ok(released)
    }

    /// 清空字幕缓存：恢复指向、选择与偏移一并失效，之后可以重新记住。
    /// 来源启停设置不在这个目录里，不受影响。
    pub fn clear_video_subtitles(&self) -> Result<(), StorageError> {
        let _serial = self.lock()?;
        self.sweep()?;
        let base = base(&self.root);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|passed| passed.as_nanos())
            .unwrap_or_default();
        // 先整体改名，所有读取立即看不到旧指向；删不掉的目录下次启动再清
        let stale = base.join(format!(".clearing-{}-{stamp}", std::process::id()));
        match fs::rename(home(&self.root), &stale) {
            Ok(()) => park_storage::recovery::sync_directory(&base)?,
            Err(error) if missing(&error) => {}
            Err(_) => return Err(StorageError::IoFailure),
        }
        if let Some(partition) = partitions().get_mut(&self.root) {
            partition.blocked.clear();
        }
        remove_dir(&stale)
    }
}
