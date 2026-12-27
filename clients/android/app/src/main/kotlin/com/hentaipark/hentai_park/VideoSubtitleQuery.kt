package com.hentaipark.hentai_park

import java.util.Locale

/**
 * 一次在线搜索的传输分发策略：决定哪些来源收到关键词，以及迟到的结果是否还算数。
 * 主线程使用；每次 [submit] 产生新一代次，[accepts] 只认当前代次且未停用的来源。
 */
class VideoSubtitleQuery {
    private var generation = 0L
    private var active = emptySet<String>()

    /** 关键词去空白后发给 [ids] 与 [enabled] 的交集；没有词或没有来源时不产生新代次。返回本轮代次。 */
    fun submit(term: String, ids: Set<String>, enabled: Set<String>, send: (String, String) -> Unit): Long {
        val word = term.trim()
        val targets = ids.intersect(enabled)
        if (word.isEmpty() || targets.isEmpty()) return generation
        generation++
        active = targets
        targets.forEach { send(it, word) }
        return generation
    }

    /** [id] 是当前代次且 [source] 没被停用时，它的结果才交给界面。 */
    fun accepts(id: Long, source: String) = id == generation && source in active

    /** 停用一个来源：它的在途结果从此不算，其他来源不受影响。 */
    fun disable(source: String) { active = active - source }

    /** 会话结束：之后任何迟到结果都不算。 */
    fun close() { generation++; active = emptySet() }
}

/**
 * 界面上的一条候选：来源与候选编号是查询会话内的身份；名称、语言、格式提示和版本按来源原样保留，
 * 来源没给出的值为空。[action] 是来源声明的操作：`load` 由宿主下载，`openPage` 由宿主打开网页。
 */
internal data class SubtitleEntry(
    val providerId: String,
    val candidateId: String,
    val name: String,
    val language: String?,
    val formatHint: String?,
    val action: String,
    val edition: String? = null,
)

/**
 * 一个来源的候选排序：精确编号（字母数字边界，`DEMO-001` 与 `DEMO-0012` 分开）优先，
 * 再按语言偏好、版本或集号、来源原序号；同一来源内按候选身份去重，不同剪辑与语言各自保留。
 */
internal fun orderSubtitleEntries(
    items: List<SubtitleEntry>,
    query: String,
    preferredLanguages: Set<String>,
    edition: String,
): List<SubtitleEntry> {
    val exact = Regex("(?<![A-Za-z0-9])" + Regex.escape(query) + "(?![A-Za-z0-9])", RegexOption.IGNORE_CASE)
    return items.distinctBy { it.providerId to it.candidateId }.withIndex()
        .sortedWith(compareBy(
            { !exact.containsMatchIn(it.value.name) },
            { !it.value.prefers(preferredLanguages) },
            { edition.isNotBlank() && !it.value.name.contains(edition, true) },
            { it.index },
        ))
        .map { it.value }
}

private fun SubtitleEntry.prefers(preferredLanguages: Set<String>): Boolean =
    preferredLanguages.isNotEmpty() &&
        language.orEmpty().split('/').any { subtitleLanguageCode(it) in preferredLanguages }

/** 来源给出的语言名片段 → 主语言码；只用包含匹配，键都是不会误伤的语言名。 */
private val LANGUAGE_NAMES = listOf(
    "简体" to "zh", "繁體" to "zh", "繁体" to "zh", "中文" to "zh", "汉语" to "zh", "漢語" to "zh", "chinese" to "zh",
    "英语" to "en", "英文" to "en", "english" to "en", "日语" to "ja", "日文" to "ja", "japanese" to "ja",
    "韩语" to "ko", "韓語" to "ko", "korean" to "ko", "俄语" to "ru", "russian" to "ru",
    "西班牙语" to "es", "spanish" to "es", "阿拉伯语" to "ar", "arabic" to "ar",
)

/** 中文的简写只按整串认，避免两个字母的片段误伤其他语言码。 */
private val CHINESE_SHORT = setOf("chs", "cht", "sc", "tc")

/** 把来源给出的语言名或语言码归一成小写主语言码；认不出的返回 null（界面标「未知」）。 */
internal fun subtitleLanguageCode(raw: String?): String? {
    val value = raw.orEmpty().trim().lowercase(Locale.ROOT).replace('_', '-')
    if (value in CHINESE_SHORT) return "zh"
    LANGUAGE_NAMES.firstOrNull { it.first in value }?.let { return it.second }
    return Locale.forLanguageTag(value).language.takeIf { it in Locale.getISOLanguages() }
}

/**
 * 分源显示的失败提示。[key] 是文案键；[status] 非 0 时用 `{value0}` 显示来源给的状态码。
 * [retry] 可原样重试，[research] 只能重新搜索，[confirm] 要先去来源完成人工验证；[provider] 是这条提示所属的来源。
 * [entry] 是提示所属的候选：点选失败时记下，提示跟在那一条下面而不是列表底部。
 */
internal data class SubtitleNotice(
    val key: String,
    val status: Int = 0,
    val retry: Boolean = true,
    val research: Boolean = false,
    val confirm: Boolean = false,
    val provider: String? = null,
    val entry: SubtitleEntry? = null,
) {
    fun text(tr: (String, Map<String, String>) -> String): String =
        tr(key, if (status == 0) emptyMap() else mapOf("value0" to status.toString()))
}
