@file:androidx.annotation.OptIn(markerClass = [androidx.media3.common.util.UnstableApi::class])

package com.hentaipark.hentai_park

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.activity.result.contract.ActivityResultContracts.OpenDocument
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.media3.common.C
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.util.UnstableApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.park_ffi.ChapterKey
import uniffi.park_ffi.SourceFailure
import uniffi.park_ffi.parseVideoSubtitle
import java.io.ByteArrayOutputStream
import java.io.FileNotFoundException
import java.io.IOException
import java.util.Locale

/** [key] 没有稳定分集身份时为空，字幕只对当次会话生效；[query] 是在线检索词，没有可用值时为空串。 */
data class VideoSubtitleContext(val key: ChapterKey?, val workCode: String?, val title: String, val episode: String?) {
    val query: String get() = subtitleQuery(workCode, title, episode)
}

private const val SUBTITLE_LIMIT = 4 * 1024 * 1024
private const val OFFSET_STEP = 500L

/** 文件读取或解析失败；[messageKey] 是可直接翻译的文案键。 */
internal class SubtitleLoadException(val messageKey: String) : Exception(messageKey)

/** 解析提示用显示名的扩展名（小写、不带点）；整秒的 SRT 没有逗号毫秒，只靠它识别。 */
internal fun videoSubtitleHint(name: String): String = name.substringAfterLast('.', "").lowercase()

/**
 * 读取一个外部字幕文件并交给 [parseSubtitleDocument]。在 IO 线程调用：流关闭后再解析，4 MiB 上限边读边判。
 * 失败抛出 [SubtitleLoadException]，不保留任何半成品。
 */
internal suspend fun loadVideoSubtitle(resolver: ContentResolver, uri: Uri): VideoSubtitleDocument =
    withContext(Dispatchers.IO) {
        val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        }?.takeIf { it.isNotBlank() } ?: uri.lastPathSegment.orEmpty()
        val bytes = resolver.openInputStream(uri)?.use { input ->
            val out = ByteArrayOutputStream()
            val buf = ByteArray(16384)
            while (true) {
                coroutineContext.ensureActive()
                val count = input.read(buf)
                if (count < 0) break
                require(out.size() + count <= SUBTITLE_LIMIT) { "SUBTITLE_TOO_LARGE" }
                out.write(buf, 0, count)
            }
            out.toByteArray()
        } ?: throw FileNotFoundException()
        parseSubtitleDocument(name, bytes)
    }

/** 解析一份字幕内容并建好时间轴，失败逐类映射成文案；在线下载的字幕走同一套解析。在 IO 线程调用。 */
internal fun parseSubtitleDocument(name: String, bytes: ByteArray): VideoSubtitleDocument {
    val parsed = try {
        parseVideoSubtitle(bytes, videoSubtitleHint(name), null)
    } catch (e: SourceFailure) {
        // 解析失败逐类映射成文案（Limit：条数或单条长度超限；Unsupported：编码或整秒时间轴的格式认不出），
        // 其余变体按加载失败处理：选择器里选到什么文件都不能让进程崩溃。
        throw SubtitleLoadException(
            when (e) {
                is SourceFailure.Archive -> "请先解压"
                is SourceFailure.Encoding -> "字幕编码无法识别"
                is SourceFailure.NoTimeline -> "没有有效时间轴"
                is SourceFailure.Limit -> "文件过大"
                is SourceFailure.Parse -> "文件不是字幕"
                is SourceFailure.Unsupported -> "无法识别字幕格式或编码"
                else -> "字幕加载失败"
            }
        )
    }
    val lines = parsed.cues.filter { it.endMs > it.startMs }.map { Line(it.startMs, it.endMs, it.text) }
    if (lines.isEmpty()) throw SubtitleLoadException("没有有效时间轴")
    return VideoSubtitleDocument(name, bytes, parsed.digest).apply { timeline = VideoSubtitleTimeline(lines) }
}

/** 把会话里的来源与轨道选择写到播放器：外部或关闭时禁用内置文字轨，保证同一时刻只有一层字幕。 */
internal fun applySubtitleTracks(player: Player, session: VideoSubtitleSession) {
    val builder = player.trackSelectionParameters.buildUpon()
    when (session.mode) {
        Mode.OFF, Mode.EXTERNAL -> builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true).clearOverridesOfType(C.TRACK_TYPE_TEXT)
        Mode.INTERNAL -> {
            builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false).clearOverridesOfType(C.TRACK_TYPE_TEXT)
            val restored = session.restoredTrack
            if (restored != null) {
                // 记住的内置轨要等播放器报告轨道后才能对上：按语言、名和角色重选，对不上就交回自动选择。
                val entries = player.currentTracks.groups.filter { it.type == C.TRACK_TYPE_TEXT }
                    .flatMap { g -> (0 until g.length).map { i -> TrackSelectionOverride(g.mediaTrackGroup, i) to trackKey(g.getTrackFormat(i)) } }
                if (entries.isNotEmpty()) {
                    session.restoring = true
                    try { session.builtinTrack = entries.firstOrNull { it.second == restored }?.first } finally { session.restoring = false }
                    session.restoredTrack = null
                }
            }
            session.builtinTrack?.let { builder.setOverrideForType(it) }
        }
    }
    player.trackSelectionParameters = builder.build()
}

/**
 * 把字幕会话绑到当前播放器与外部字幕层：来源、轨道或偏移变化时重放轨道选择并刷新画面。
 * 播放器或字幕层重建时重新绑定，不重置媒体来源。
 */
@Composable
internal fun SyncVideoSubtitles(player: Player, session: VideoSubtitleSession, view: () -> VideoSubtitleView?, onApplied: () -> Unit) {
    var version by remember(player) { mutableIntStateOf(0) }
    DisposableEffect(player, session) {
        val listener = object : Player.Listener {
            override fun onTracksChanged(tracks: Tracks) { version++ }
        }
        player.addListener(listener)
        val previous = session.onChange
        session.onChange = { previous(); version++ }
        onDispose {
            player.removeListener(listener)
            session.onChange = previous
            view()?.clear()
        }
    }
    LaunchedEffect(player, session, version) {
        applySubtitleTracks(player, session)
        val layer = view()
        val document = session.loaded
        val timeline = document?.timeline
        if (session.mode == Mode.EXTERNAL && timeline != null) layer?.show(timeline, session.offsetMs) else layer?.clear()
        onApplied()
    }
}

/** 字幕面板：选择关闭、视频自带轨道、外部文件或在线搜索到的字幕，并在外部字幕下校准同步偏移。不改变播放状态。 */
@Composable
fun VideoSubtitlePanel(context: VideoSubtitleContext, session: VideoSubtitleSession, player: Player, dismiss: () -> Unit) {
    val prefs = LocalParkPreferences.current
    val resolver = LocalContext.current.contentResolver
    val scope = rememberCoroutineScope()
    var version by remember { mutableIntStateOf(0) }
    var tracks by remember(player) { mutableStateOf(player.currentTracks) }
    var sawBuiltin by remember(player) { mutableStateOf(player.currentCues.cues.any { !it.text.isNullOrEmpty() }) }
    var pending by remember { mutableStateOf<LoadTicket?>(null) }
    var job by remember { mutableStateOf<Job?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var expanded by remember { mutableStateOf(false) }

    DisposableEffect(player) {
        val listener = object : Player.Listener {
            override fun onTracksChanged(current: Tracks) { tracks = current }
            override fun onCues(cueGroup: androidx.media3.common.text.CueGroup) {
                if (cueGroup.cues.any { !it.text.isNullOrEmpty() }) sawBuiltin = true
            }
        }
        player.addListener(listener)
        val previous = session.onChange
        session.onChange = { previous(); version++ }
        onDispose {
            player.removeListener(listener)
            session.onChange = previous
            // 关闭面板即放弃进行中的加载，已生效的文件不受影响。
            job?.cancel()
            pending?.let { session.fail(it); pending = null }
        }
    }

    val launcher = rememberLauncherForActivityResult(OpenDocument()) { uri ->
        val ticket = pending ?: return@rememberLauncherForActivityResult
        pending = null
        if (uri == null) {
            session.fail(ticket)
            return@rememberLauncherForActivityResult
        }
        job = scope.launch {
            try {
                val document = loadVideoSubtitle(resolver, uri)
                if (session.accept(ticket, document.digest, document)) error = null
            } catch (cancel: CancellationException) {
                session.fail(ticket)
                throw cancel
            } catch (e: SubtitleLoadException) {
                session.fail(ticket)
                error = e.messageKey
            } catch (e: IllegalArgumentException) {
                session.fail(ticket)
                error = if (e.message == "SUBTITLE_TOO_LARGE") "文件过大" else "字幕加载失败"
            } catch (e: IOException) {
                session.fail(ticket)
                error = "字幕加载失败"
            } finally {
                job = null
            }
        }
    }
    fun pick() {
        if (pending != null || job != null) return
        error = null
        pending = session.begin()
        launcher.launch(arrayOf("*/*"))
    }

    // 贴底面板沿用 AdaptiveSheet（同屏的倍速弹层同一写法、同一深色主题）：紧凑窗口是底部弹层，宽屏居中，长内容在面板内滚动。
    AdaptiveSheet(onDismiss = dismiss, prefs = prefs, darkTheme = true) {
        // 会话的来源、文件和偏移不是 Compose 状态；读一次 version 只为订阅，变化后下面整块立即重组。
        version
        // 单选组：关闭、自带轨道和搜索到的文件互斥，读屏按「单选按钮，第几项」播报；搜索结果行不占单选位，正在显示的那条打勾。
        Column(
            Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).selectableGroup()
                .padding(horizontal = ParkGap.page, vertical = ParkGap.m).navigationBarsPadding(),
        ) {
            Text(prefs.tr("字幕"), style = MaterialTheme.typography.titleMedium)
            Text(
                listOfNotNull(context.title, context.episode).joinToString(" · "),
                style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 2, overflow = TextOverflow.Ellipsis,
            )
            HorizontalDivider(Modifier.padding(vertical = 10.dp))

            ChoiceRow(prefs.tr("关闭字幕"), session.mode == Mode.OFF) { session.select(Mode.OFF) }

            val entries = tracks.groups.filter { it.type == C.TRACK_TYPE_TEXT }.flatMap { g ->
                (0 until g.length).map { i -> g.getTrackFormat(i) to TrackSelectionOverride(g.mediaTrackGroup, i) }
            }
            if (entries.isEmpty()) {
                // 只有流内字幕、没有轨道元数据：保留一个开关。
                val hasBuiltin = sawBuiltin || tracks.groups.any { it.type == C.TRACK_TYPE_TEXT }
                ChoiceRow(prefs.tr("视频自带字幕"), session.mode == Mode.INTERNAL, enabled = hasBuiltin) {
                    session.builtinTrack = null
                    session.select(Mode.INTERNAL)
                }
                // 记住了内置字幕而这条视频没有自带字幕时说明原因，不悄悄换成别的来源。
                if (!hasBuiltin && session.mode == Mode.INTERNAL) Text(prefs.tr("此视频没有自带字幕"), color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium)
            } else entries.forEachIndexed { index, (format, override) ->
                val label = trackLabel(format, index + 1, { prefs.tr(it) }) { k, p -> prefs.tr(k, p) }
                ChoiceRow(label, session.mode == Mode.INTERNAL && session.builtinTrack == override) {
                    session.builtinTrack = override
                    session.select(Mode.INTERNAL)
                }
            }

            HorizontalDivider(Modifier.padding(vertical = 10.dp))
            Row(
                Modifier.fillMaxWidth().heightIn(min = 48.dp)
                    .clickable(enabled = pending == null && job == null, role = Role.Button, onClick = ::pick).padding(vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(prefs.tr("从设备加载"), Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge)
                if (pending != null || job != null) CircularProgressIndicator(Modifier.padding(start = 8.dp))
            }
            val local = LocalContext.current
            val search = remember(session) {
                session.search ?: VideoSubtitleSearch(
                    context = local, session = session, initialTerm = context.query,
                    preferredLanguages = setOf((prefs.language.takeIf { it.isNotBlank() }?.let(Locale::forLanguageTag) ?: Locale.getDefault()).language),
                    edition = context.episode.orEmpty(),
                ).also { session.search = it }
            }
            if (search.providers.isNotEmpty()) {
                // 正在显示的字幕摘要和会话模式都不是 Compose 状态，随面板的 version 重组后传下去判断选中态。
                SubtitleSearchSection(search, session, prefs, if (session.mode == Mode.EXTERNAL) session.digest else null)
            }
            // 已加载的文件（重启前的外部）和仅记住文件名（重启前的关闭）都在这里列出：点行恢复，按钮按集移除。
            val fileName = session.loaded?.name ?: session.rememberedName
            if (fileName != null) {
                val choose: () -> Unit = {
                    error = null
                    if (session.loaded != null) {
                        session.select(Mode.EXTERNAL)
                    } else {
                        // 重启前的关闭：把记录改回外部并重新加载内容，离线也能恢复。
                        session.onRememberedSelected?.invoke()
                    }
                }
                // 整行点选即恢复这一行；长按展开或收起被截断的长文件名，不和点击抢同一个手势。
                Row(
                    Modifier.fillMaxWidth().heightIn(min = 48.dp)
                        .combinedClickable(
                            enabled = pending == null && job == null,
                            role = Role.RadioButton,
                            onLongClickLabel = prefs.tr(if (expanded) "收起" else "展开"),
                            onLongClick = { expanded = !expanded },
                            onClick = choose,
                        )
                        .semantics { this.selected = session.mode == Mode.EXTERNAL }
                        .padding(vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    RadioButton(selected = session.mode == Mode.EXTERNAL, onClick = null)
                    Column(Modifier.weight(1f)) {
                        Text(prefs.tr("搜索字幕"), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Text(fileName, style = MaterialTheme.typography.bodyLarge,
                            maxLines = if (expanded) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
                    }
                }
                TextButton(onClick = { session.remove() }) { Text(prefs.tr("移除本集字幕")) }
            }
            val current = when {
                session.mode == Mode.OFF -> prefs.tr("关闭字幕")
                session.mode == Mode.EXTERNAL -> session.loaded?.name ?: ""
                else -> prefs.tr("视频自带字幕")
            }
            Text(prefs.tr("当前字幕") + "：" + current, style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = if (expanded) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
            error?.let { Text(prefs.tr(it), color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodyMedium) }
            session.notice?.let { Text(prefs.tr(it), color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium) }

            if (session.mode == Mode.EXTERNAL) {
                HorizontalDivider(Modifier.padding(vertical = 10.dp))
                Text(prefs.tr("字幕同步"), style = MaterialTheme.typography.titleSmall)
                Text(offsetLabel(session.offsetMs, prefs), style = MaterialTheme.typography.bodyMedium)
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    TextButton(onClick = { session.setOffset(session.offsetMs - OFFSET_STEP) }, enabled = session.offsetMs > -60000L) { Text(prefs.tr("提前 0.5 秒")) }
                    TextButton(onClick = { session.setOffset(0L) }, enabled = session.offsetMs != 0L) { Text(prefs.tr("重置")) }
                    TextButton(onClick = { session.setOffset(session.offsetMs + OFFSET_STEP) }, enabled = session.offsetMs < 60000L) { Text(prefs.tr("延后 0.5 秒")) }
                }
            }
        }
    }
}

private fun offsetLabel(offsetMs: Long, prefs: ReaderPreferences): String {
    val seconds = (kotlin.math.abs(offsetMs) / 1000.0).toString().removeSuffix(".0")
    return when {
        offsetMs < 0 -> prefs.tr("提前 {value0} 秒", mapOf("value0" to seconds))
        offsetMs > 0 -> prefs.tr("延后 {value0} 秒", mapOf("value0" to seconds))
        else -> prefs.tr("与画面同步")
    }
}

/** 轨道名依次取标签、语言、听障/对白标志，都没有时用序号。 */
private fun trackLabel(format: androidx.media3.common.Format, index: Int, tr: (String) -> String, trParams: (String, Map<String, String>) -> String): String {
    val parts = ArrayList<String>()
    format.label?.takeIf { it.isNotBlank() }?.let(parts::add)
    format.language?.takeIf { it.isNotBlank() && it != "und" }?.let { code ->
        parts.add(Locale.forLanguageTag(code).let { locale -> locale.getDisplayName(locale) }.takeIf { it.isNotBlank() && it != code } ?: code)
    }
    if (format.roleFlags and C.ROLE_FLAG_CAPTION != 0) parts.add(tr("视频自带字幕"))
    return parts.distinct().joinToString(" · ").ifBlank { trParams("字幕 {value0}", mapOf("value0" to index.toString())) }
}

/** 一条单选项：整行至少 48 dp 的触控高度，长标签自由换行；停用时整行变淡。 */
@Composable
private fun ChoiceRow(label: String, selected: Boolean, enabled: Boolean = true, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp)
            .selectable(selected = selected, enabled = enabled, role = Role.RadioButton, onClick = onClick).padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        RadioButton(selected = selected, onClick = null, enabled = enabled)
        // 停用时文字和单选按钮一样淡（38%），不然整行看着还能点。
        Text(
            label, style = MaterialTheme.typography.bodyLarge,
            color = if (enabled) Color.Unspecified else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.38f),
        )
    }
}

/** 在线搜索区：选来源、填关键词、看分组结果并点选加载；只有点搜索、重试或点选时才联网。 */
@Composable
private fun SubtitleSearchSection(search: VideoSubtitleSearch, session: VideoSubtitleSession, prefs: ReaderPreferences, shown: String?) {
    val context = LocalContext.current
    var managing by remember { mutableStateOf(false) }
    var expanded by remember { mutableStateOf<String?>(null) }
    val providers = search.providers
    val selected = search.selected
    val results = search.results
    val enabled = providers.map { it.providerId }.toSet() - search.disabled
    val open: (String) -> Unit = { openSubtitlePage(context, it, prefs.tr("无法打开原站")) }

    Text(prefs.tr("在线搜索"), style = MaterialTheme.typography.titleSmall)
    // 来源可多选：M3 筛选片自带复选语义，这一行标成选择组后读屏报「第几个，共几个」。
    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).selectableGroup(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        ParkFilterChip(selected = enabled.isNotEmpty() && selected.containsAll(enabled), onClick = search::selectAll, label = { Text(prefs.tr("全选")) })
        providers.forEach { provider ->
            val id = provider.providerId
            ParkFilterChip(selected = id in selected, onClick = { search.toggle(id) }, label = { Text(provider.name) }, enabled = id !in search.disabled)
        }
    }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        val names = providers.filter { it.providerId in selected }.joinToString("、") { it.name }
        val hint = when {
            names.isNotEmpty() -> prefs.tr("本次发送给：{value0}", mapOf("value0" to names))
            providers.any { it.providerId !in search.disabled } -> prefs.tr("请至少选择一个字幕来源")
            else -> prefs.tr("没有启用的字幕来源")
        }
        Text(
            hint,
            Modifier.weight(1f), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 2, overflow = TextOverflow.Ellipsis,
        )
        TextButton(onClick = { managing = !managing }) { Text(prefs.tr("管理来源")) }
    }
    // 停用立即生效并记住；重新启用后等下次点搜索才发送。
    if (managing) providers.forEach { provider ->
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            val label = if (provider.providerId == "avsub") provider.name + " · " + prefs.tr("未验证") else provider.name
            Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
            Switch(checked = provider.providerId !in search.disabled, onCheckedChange = { search.setEnabled(provider.providerId, it) })
        }
    }
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(
            value = search.term, onValueChange = { search.term = it },
            modifier = Modifier.weight(1f), placeholder = { Text(prefs.tr("关键词")) }, singleLine = true,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
            keyboardActions = KeyboardActions(onSearch = { search.search() }),
        )
        Button(onClick = { search.search() }, enabled = search.term.isNotBlank() && selected.isNotEmpty(), modifier = Modifier.padding(start = 8.dp)) {
            Text(prefs.tr("搜索"))
        }
    }
    // 隐私提示只在首次搜索前出现。
    if (!search.searched) {
        Text(prefs.tr("在线搜索会把关键词发送给所选字幕来源。"), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }

    // 分组按目录顺序；先返回的来源先出现，没返回的显示搜索中。
    if (results.isNotEmpty()) LazyColumn(Modifier.fillMaxWidth().heightIn(max = 360.dp)) {
        providers.mapNotNull { provider -> results[provider.providerId]?.let { provider to it } }.forEach { (provider, result) ->
            val id = provider.providerId
            item(key = id) { SubtitleGroupHeader(provider.name, result, prefs) }
            when (result) {
                is SourceResult.Listed -> items(result.items, key = { "$id:${it.candidateId}" }) { entry ->
                    val key = "$id:${entry.candidateId}"
                    val active = search.active
                    // 上次点选失败的原因和重试入口紧跟在这一条下面，不落到列表底下。
                    val notice = search.notice?.takeIf { it.entry == entry }
                    CandidateRow(
                        entry, prefs = prefs, busy = search.loading === entry, expanded = expanded == key,
                        selected = session.mode == Mode.EXTERNAL && shown != null && active != null && active.second == shown && active.first == entry,
                        onClick = { search.choose(entry, open) }, onToggle = { expanded = if (expanded == key) null else key },
                        failure = if (notice == null) null else {{
                            SubtitleFailureRow(
                                notice, prefs, onRetry = { search.choose(entry, open) },
                                onResearch = { search.search() }, onConfirm = { search.openConfirm(entry.providerId, open) },
                            )
                        }},
                    )
                }
                is SourceResult.Failed -> item(key = "$id:failed") {
                    SubtitleFailureRow(result.notice, prefs, onRetry = { search.retry(id) }, onResearch = { search.search() }, onConfirm = { search.openConfirm(id, open) })
                }
                SourceResult.Searching -> Unit
            }
        }
    }
}

/** 分组头：来源名和这一组的状态——搜索中、条数或没找到；来源还给出了不符合要求的候选时说明一声。 */
@Composable
private fun SubtitleGroupHeader(name: String, result: SourceResult, prefs: ReaderPreferences) {
    val detail = when (result) {
        SourceResult.Searching -> prefs.tr("正在搜索…")
        is SourceResult.Listed -> if (result.items.isEmpty()) prefs.tr("未找到匹配字幕") else prefs.tr("{value0} 条结果", mapOf("value0" to result.items.size.toString()))
        is SourceResult.Failed -> null
    }
    Row(Modifier.fillMaxWidth().padding(top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(name, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
        detail?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant) }
    }
    if (result is SourceResult.Listed && result.partial) {
        Text(prefs.tr("部分结果因不符合要求已隐藏"), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

/** 一条失败提示：文案后面按需跟「重试」「重新搜索」「去验证」。 */
@Composable
private fun SubtitleFailureRow(notice: SubtitleNotice, prefs: ReaderPreferences, onRetry: (() -> Unit)?, onResearch: () -> Unit, onConfirm: (() -> Unit)?) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(notice.text { key, params -> prefs.tr(key, params) }, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.error)
        if (notice.retry && onRetry != null) TextButton(onClick = onRetry) { Text(prefs.tr("重试")) }
        if (notice.research) TextButton(onClick = onResearch) { Text(prefs.tr("重新搜索")) }
        if (notice.confirm && onConfirm != null) TextButton(onClick = onConfirm) { Text(prefs.tr("去验证")) }
    }
}

/**
 * 一个候选：整行（含名称）点选即下载并切换，下载中转圈，正在显示的那条尾部打勾——单选位只在上方
 * 「关闭／自带／搜索字幕」里，候选行不占。长按展开或收起被截断的长名称，展开不挂在点击上，
 * 点到名称不会只展开而不选中。语言和版本列在第二行；[failure] 是上次点选失败的原因和重试入口，跟在这一条下面。
 */
@Composable
private fun CandidateRow(
    entry: SubtitleEntry, prefs: ReaderPreferences, selected: Boolean, busy: Boolean, expanded: Boolean,
    onClick: () -> Unit, onToggle: () -> Unit, failure: (@Composable () -> Unit)? = null,
) {
    val language = entry.language?.let { code -> languageLabel(code).let { if (it == code) code else "$code · $it" } } ?: prefs.tr("未知")
    val meta = listOfNotNull(language, entry.edition, if (entry.action == "openPage") prefs.tr("打开网页") else null).joinToString(" · ")
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp)
            .combinedClickable(
                role = Role.Button,
                onLongClickLabel = prefs.tr(if (expanded) "收起" else "展开"),
                onLongClick = onToggle,
                onClick = onClick,
            )
            .semantics { this.selected = selected }
            .padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(entry.name, style = MaterialTheme.typography.bodyMedium,
                maxLines = if (expanded) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
            Text(meta, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = if (expanded) Int.MAX_VALUE else 1, overflow = TextOverflow.Ellipsis)
            failure?.invoke()
        }
        if (busy) CircularProgressIndicator(Modifier.padding(start = 8.dp).size(20.dp), strokeWidth = 2.dp)
        else if (selected) CheckMark(Modifier.padding(start = 12.dp).size(18.dp))
    }
}

/** 正在显示的标记：主题色对勾。 */
@Composable
private fun CheckMark(modifier: Modifier) {
    val color = MaterialTheme.colorScheme.primary
    Canvas(modifier) {
        val stroke = 2.dp.toPx()
        drawLine(color, Offset(3f, 9.5f), Offset(7.5f, 14f), strokeWidth = stroke, cap = StrokeCap.Round)
        drawLine(color, Offset(7.5f, 14f), Offset(15f, 4.5f), strokeWidth = stroke, cap = StrokeCap.Round)
    }
}

/** 候选语言的显示名，取该语言自己的叫法；认不出的代码原样返回。 */
private fun languageLabel(code: String): String {
    val locale = Locale.forLanguageTag(code)
    return locale.getDisplayName(locale).takeIf { locale.language.isNotEmpty() && it != code } ?: code
}
