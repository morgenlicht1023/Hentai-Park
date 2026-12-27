package com.hentaipark.hentai_park

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.widget.Toast
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import uniffi.park_ffi.Request
import uniffi.park_ffi.SubtitleCandidate
import uniffi.park_ffi.SubtitleFailure
import uniffi.park_ffi.SubtitleProvider
import uniffi.park_ffi.SubtitleQuery
import java.io.IOException

/** 一个来源在本轮搜索里的状态。 */
internal sealed interface SourceResult {
    /** 还在等这个来源的响应。 */
    data object Searching : SourceResult
    /** [items] 已排好序；[partial] 表示来源还给出了不符合要求的候选，已被隐藏。 */
    data class Listed(val items: List<SubtitleEntry>, val partial: Boolean) : SourceResult
    data class Failed(val notice: SubtitleNotice) : SourceResult
}

/** 一次在途的点选下载：候选、协程和它的请求一起替换或取消。 */
private class Download(val entry: SubtitleEntry, val job: Job, val request: Request)

/**
 * 一个分集的在线字幕搜索：按来源启停与本次选择分发关键词，先返回的来源先显示；
 * 点选候选后经会话票据下载并解析。网络只在点击搜索、重试或点选时发生，面板打开和恢复都不联网。
 * 挂在 [VideoSubtitleSession.search] 上，面板关开复用；带状态，主线程使用。
 */
internal class VideoSubtitleSearch(
    context: Context,
    private val session: VideoSubtitleSession,
    initialTerm: String,
    private val preferredLanguages: Set<String>,
    private val edition: String,
) : AutoCloseable {
    private val context = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val policy = VideoSubtitleQuery()
    private var batch: Batch? = null
    private var download by mutableStateOf<Download?>(null)
    private var closed = false

    /** 来源目录，按服务给出的顺序。 */
    var providers by mutableStateOf<List<SubtitleProvider>>(emptyList())
        private set
    /** 已停用的来源，持久保存；其余来源启用。 */
    var disabled by mutableStateOf<Set<String>>(emptySet())
        private set
    /** 本次要发送的来源：启用时加入，停用时移除，其余由用户临时勾选。 */
    var selected by mutableStateOf<Set<String>>(emptySet())
    var term by mutableStateOf(initialTerm)
    /** 本轮各来源的结果，只有发送过的来源有条目。 */
    var results by mutableStateOf<Map<String, SourceResult>>(emptyMap())
        private set
    /** 正在下载的候选。 */
    val loading: SubtitleEntry? get() = download?.entry
    /** 正在显示的字幕来自哪个候选，连同它的摘要；从设备加载或换文件后不再匹配。 */
    var active by mutableStateOf<Pair<SubtitleEntry, String>?>(null)
        private set
    /** 点选的失败提示，连同它所属的候选，显示在那一条下面；下一次点选或搜索时清掉。 */
    var notice by mutableStateOf<SubtitleNotice?>(null)
    /** 搜索过没有；隐私提示只在首次搜索前显示。 */
    var searched by mutableStateOf(false)
        private set

    init {
        providers = AndroidSources.get(context).subtitleProviders()
        val ids = providers.map { it.providerId }.toSet()
        disabled = AndroidSources.disabledSubtitleSources(context).intersect(ids)
        selected = ids - disabled
    }

    private fun enabled() = providers.map { it.providerId }.toSet() - disabled

    fun toggle(id: String) {
        selected = if (id in selected) selected - id else selected + id
    }

    /** 在启用的来源里全选；已全选时全部取消。 */
    fun selectAll() {
        val enabled = enabled()
        selected = if (selected.containsAll(enabled)) emptySet() else enabled
    }

    /** 用户点「搜索」：新开一轮，上一轮作废。没有词或没有可发送的来源时什么都不做。 */
    fun search() {
        val word = term.trim()
        val targets = selected.intersect(enabled())
        if (closed || word.isEmpty() || targets.isEmpty()) return
        cancelDownload()
        notice = null
        searched = true
        results = emptyMap()
        batch?.retire()
        val next = Batch(session.nextSearch(), AndroidSources.get(context).openSubtitleQuery(), word)
        batch = next
        next.token = policy.submit(word, targets, enabled()) { source, _ -> next.launch(source) }
    }

    /** 重试一个来源：同一轮里只替换它的请求和授权，其他来源的结果不动。 */
    fun retry(id: String) {
        val current = batch
        if (closed || current == null || id !in enabled()) return
        cancelDownload(id)
        current.launch(id)
    }

    /** 停用立即生效：在途的搜索和下载作废、分组移除；重新启用后等下次点搜索才发送。 */
    fun setEnabled(id: String, on: Boolean) {
        val already = if (on) id !in disabled else id in disabled
        if (closed || already) return
        disabled = if (on) disabled - id else disabled + id
        AndroidSources.updateSubtitleSources(context, disabled)
        if (on) {
            selected = selected + id
            return
        }
        selected = selected - id
        policy.disable(id)
        cancelDownload(id)
        batch?.revoke(id)
        results = results - id
    }

    /** 点选一个候选：`openPage` 只取出网页地址交给 [open]；其余动作下载后交给会话，成功即切换到这条字幕。 */
    fun choose(entry: SubtitleEntry, open: (String) -> Unit) {
        val current = batch
        if (closed || current == null) return
        notice = null
        if (entry.action == "openPage") {
            try {
                open(current.query.page(entry.providerId, entry.candidateId))
            } catch (e: SubtitleFailure) {
                notice = subtitleFailureNotice(e)?.copy(provider = entry.providerId, entry = entry)
            }
            return
        }
        cancelDownload()
        val ticket = session.begin(entry.providerId, entry.language)
        val request = Request()
        val job = scope.launch(start = CoroutineStart.LAZY) {
            try {
                val document = withContext(Dispatchers.IO) {
                    parseSubtitleDocument(entry.name, current.query.download(entry.providerId, entry.candidateId, request))
                }
                if (session.accept(ticket, document.digest, document)) active = entry to document.digest
            } catch (cancel: CancellationException) {
                session.fail(ticket)
                throw cancel
            } catch (e: SubtitleFailure) {
                session.fail(ticket)
                notice = subtitleFailureNotice(e, download = true)?.copy(provider = entry.providerId, entry = entry)
            } catch (e: SubtitleLoadException) {
                session.fail(ticket)
                // 解析失败是确定性的：同一条重试还是失败，不给重试。
                notice = SubtitleNotice(e.messageKey, retry = false, entry = entry)
            } finally {
                // 只有它仍是当前下载时才清；被更新的点选取代后，转圈留给新的那一条。
                if (download?.request === request) download = null
            }
        }
        download = Download(entry, job, request)
        job.start()
    }

    /** 会话销毁时调用：取消在途的搜索和下载，之后迟到的结果一律丢弃。 */
    override fun close() {
        if (closed) return
        closed = true
        cancelDownload()
        batch?.retire()
        batch = null
        policy.close()
        scope.cancel()
    }

    /** 取消在途下载；给了 [source] 时只取消该来源的。请求同步取消，阻塞中的下载随即返回。 */
    private fun cancelDownload(source: String? = null) {
        val running = download ?: return
        if (source != null && running.entry.providerId != source) return
        download = null
        session.failSource(running.entry.providerId)
        running.request.cancel()
        running.job.cancel()
    }

    /** 人工验证页：到 IO 线程读清单取来源的第一个检索主机，回到主线程交给 [open]；清单里没有这个来源时不打开。 */
    fun openConfirm(providerId: String, open: (String) -> Unit) {
        if (closed) return
        scope.launch { confirmUrl(providerId)?.let(open) }
    }

    /** 取来源在清单里的第一个检索主机；清单里没有这个来源时为空。清单从资产读取，放到 IO 线程。 */
    private suspend fun confirmUrl(providerId: String): String? = withContext(Dispatchers.IO) {
        try {
            val manifest = JSONArray(context.assets.open("sources/subtitles/index.json").bufferedReader().use { it.readText() })
            (0 until manifest.length()).map { manifest.getJSONObject(it) }.firstOrNull { it.optString("providerId") == providerId }
                ?.optJSONArray("searchHosts")?.optString(0)?.takeIf { it.isNotBlank() }?.let { "https://$it/" }
        } catch (e: IOException) {
            null
        } catch (e: JSONException) {
            null
        }
    }

    /** 一轮搜索的授权批次：换词或重搜时整轮作废；重试只换某个来源的请求。 */
    private inner class Batch(val id: Long, val query: SubtitleQuery, val word: String) {
        var token = 0L
        private val requests = HashMap<String, Request>()
        private val jobs = HashMap<String, Job>()
        private var workers = 0
        private var retired = false

        /** 给 [source] 发一次搜索；这一轮里它之前的请求先作废。 */
        fun launch(source: String) {
            if (retired) return
            cancel(source)
            val request = Request()
            requests[source] = request
            results = results + (source to SourceResult.Searching)
            workers++
            val job = scope.launch {
                try {
                    val group = withContext(Dispatchers.IO) { query.search(source, word, request) }
                    if (live(source, request)) {
                        val items = group.items.map { it.toEntry() }
                        results = results + (source to SourceResult.Listed(orderSubtitleEntries(items, word, preferredLanguages, edition), group.partial))
                    }
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (e: SubtitleFailure) {
                    // 一个来源失败不影响其他来源发布；取消不提示。
                    val notice = if (live(source, request)) subtitleFailureNotice(e)?.copy(provider = source) else null
                    if (notice != null) results = results + (source to SourceResult.Failed(notice))
                }
            }
            jobs[source] = job
            job.invokeOnCompletion {
                workers--
                release()
            }
        }

        /** 回到主线程后再核一遍：这一轮仍是会话的当前查询、来源没被停用、请求没被替换，结果才交给界面。 */
        private fun live(source: String, request: Request) =
            !retired && batch === this && session.isCurrentSearch(id) && policy.accepts(token, source) && requests[source] === request

        /** 来源被停用时调用：作废它在这一轮里的授权，在途的搜索一并取消。 */
        fun revoke(source: String) {
            cancel(source)
            query.revoke(source)
        }

        /** 换词或会话结束时调用：候选立即失效，请求全部取消，等在途调用返回后关闭。 */
        fun retire() {
            if (retired) return
            retired = true
            jobs.keys.toList().forEach { cancel(it) }
            query.invalidate()
            release()
        }

        private fun cancel(source: String) {
            jobs.remove(source)?.let { job ->
                requests[source]?.cancel()
                job.cancel()
            }
            requests.remove(source)
        }

        private fun release() {
            if (retired && workers == 0) query.close()
        }
    }
}

private fun SubtitleCandidate.toEntry() = SubtitleEntry(
    providerId, candidateId, name,
    language?.takeIf { it.isNotBlank() },
    formatHint?.takeIf { it.isNotBlank() },
    action,
    edition?.takeIf { it.isNotBlank() },
)

/**
 * 十二档失败各有文案，`status` 经 `{value0}` 显示；[download] 为真时换成下载语境的说法。
 * 可原样重试的档位保留 [SubtitleNotice.retry]；过期只能重新搜索；需要人工验证的另给验证和重新搜索入口。
 */
internal fun subtitleFailureNotice(e: SubtitleFailure, download: Boolean = false): SubtitleNotice? = when (e) {
    is SubtitleFailure.Cancelled -> null
    is SubtitleFailure.Timeout -> SubtitleNotice("来源响应超时")
    is SubtitleFailure.Unavailable -> SubtitleNotice("来源暂时无法连接")
    is SubtitleFailure.Parse -> SubtitleNotice("来源返回的内容无法识别")
    is SubtitleFailure.Limit -> SubtitleNotice(if (download) "文件过大" else "来源结果过多，已停止读取")
    is SubtitleFailure.Blocked -> SubtitleNotice("来源地址不在允许范围内", retry = false)
    is SubtitleFailure.Expired -> SubtitleNotice("候选已过期，请重新搜索", retry = false, research = true)
    is SubtitleFailure.Unsupported -> SubtitleNotice(if (download) "无法识别字幕格式或编码" else "来源不支持此操作", retry = false)
    is SubtitleFailure.Configuration -> SubtitleNotice(if (download) "来源不支持此操作" else "搜索词无效", retry = false)
    is SubtitleFailure.RateLimited -> SubtitleNotice("来源限流（状态码 {value0}）", e.status.toInt())
    is SubtitleFailure.ConfirmationRequired -> SubtitleNotice("来源需要人工验证（状态码 {value0}）", e.status.toInt(), research = true, confirm = true)
    is SubtitleFailure.Server -> SubtitleNotice("来源服务器出错（状态码 {value0}）", e.status.toInt())
}

/** 在系统浏览器里打开一个来源网页；没有浏览器可接时提示 [failure]。 */
internal fun openSubtitlePage(context: Context, address: String, failure: String) {
    val uri = Uri.parse(address).takeIf { it.scheme in setOf("https", "http") && !it.host.isNullOrEmpty() && it.userInfo == null } ?: return
    try {
        context.startActivity(Intent(Intent.ACTION_VIEW, uri).addCategory(Intent.CATEGORY_BROWSABLE))
    } catch (e: ActivityNotFoundException) {
        Toast.makeText(context, failure, Toast.LENGTH_SHORT).show()
    }
}
