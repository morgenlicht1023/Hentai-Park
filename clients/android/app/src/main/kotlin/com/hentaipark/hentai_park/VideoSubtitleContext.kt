package com.hentaipark.hentai_park

/**
 * 字幕检索词：有番号时只用番号，否则用标题；分集标题不重复时追加。
 * 协议地址、路径和占位值一律不当检索词，返回空串表示没有可用检索词。
 */
fun subtitleQuery(code:String?, title:String, episode:String?):String {
    fun safe(raw:String?) = raw.orEmpty().trim().takeUnless {
        it in setOf("_","-","—","...") || it.contains("://") || '/' in it || '\\' in it
    }.orEmpty()
    val base = safe(code).ifEmpty { safe(title) }
    val part = safe(episode)
    if (base.isEmpty() || safe(code).isNotEmpty() || part.isEmpty() || base.contains(part,true)) return base
    return "$base $part"
}

/** 标题与内部 ID（作品 ID、分集 ID）相同时不是给人看的标题，面板与检索词都不用它。 */
internal fun subtitleTitle(title:String?, vararg ids:String?):String =
    title.orEmpty().trim().takeUnless { it.isBlank() || it in ids }.orEmpty()

/**
 * 帖子附件的稳定身份：原站给的附件或分集 ID 才可用，前缀 `postVideo:` 与分集 ID 区分。
 * 没有稳定身份（空、临时列表序号、临时地址、已带前缀的重复输入）时返回 null，字幕只对当次会话生效。
 */
fun attachmentChapter(id:String?):String? = id?.takeIf {
    it.isNotBlank() && it != "_" && !it.startsWith("media:") && !it.startsWith("postVideo:") &&
        "://" !in it && '/' !in it && '\\' !in it
}?.let { "postVideo:$it" }
