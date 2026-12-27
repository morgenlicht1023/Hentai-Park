@file:androidx.annotation.OptIn(markerClass = [androidx.media3.common.util.UnstableApi::class])

package com.hentaipark.hentai_park

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.media3.common.Format
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.park_ffi.ChapterKey
import uniffi.park_ffi.ProgressStore
import uniffi.park_ffi.SavedSubtitle
import java.util.WeakHashMap

/** 缓存写不进去时给用户的文案键：字幕本次照常可用，只是没能记住。 */
internal const val NOTICE_NOT_REMEMBERED = "本次可用，未能记住字幕"
/** 记住的字幕文件已不可用时给用户的文案键。 */
internal const val NOTICE_RESELECT = "字幕缓存已失效，请重新选择"

/** 内置轨的稳定描述：语言、显示名与角色标志，不含随播放器变化的轨序号。 */
internal fun trackKey(format: Format): String = listOf(format.language.orEmpty(), format.label.orEmpty(), format.roleFlags).joinToString("|")

/** 把分集的字幕会话接到记忆上：恢复上次记住的选择，并在此后写回。无痕模式下不读；中途进入无痕后，之前打开的分集不再写回。 */
@Composable
internal fun RememberVideoSubtitles(store: ProgressStore, prefs: ReaderPreferences, key: ChapterKey?, session: VideoSubtitleSession) {
    // 进入无痕会换一代：记下打开时的这一代，之后的写入只在这一代内有效。
    val privacy = remember(session) { prefs.privacyGeneration.takeUnless { prefs.incognito } }
    LaunchedEffect(session, key) {
        if (key != null && privacy != null) {
            VideoSubtitleMemory.of(store).restore(key, session) { !prefs.incognito && privacy == prefs.privacyGeneration }
        }
    }
}

/** 一个分集的串行写入链：同一分集的存储操作按提交顺序执行，后到的选择自然覆盖先到的。 */
private class Partition {
    val queue = ArrayDeque<suspend () -> Unit>()
    var runner: Job? = null
}

/** 一个已挂接会话的记账：[generation] 是它挂接（或换新文件）时的清理代次，清理之前的会话不再写回。 */
private class Attached(val key: ChapterKey) {
    var generation = 0L
    lateinit var allowed: () -> Boolean
    var disposed = false
    var restore: Job? = null
    var offset: Job? = null
    /** 捕获的待写偏移（文件摘要 to 毫秒值）：换文件或换轨重写记录前按捕获值先行提交。 */
    var pendingOffset: Pair<String, Long>? = null
}
/**
 * 分集字幕的记忆：分集打开时把上次记住的选择恢复到会话，此后会话里的选择变化按分集排队写回。
 * 通过 [of] 按存储共用一个实例，切集后仍在排队的已确认写入不会被丢掉，清理也能作用到所有分集。
 * 只在主线程使用；存储调用一律在 [Dispatchers.IO]，失败不抛给播放。
 */
class VideoSubtitleMemory(private val store: ProgressStore) {
    companion object {
        private val shared = WeakHashMap<ProgressStore, VideoSubtitleMemory>()

        /** 连续调偏移后合并写入的等待时间（毫秒）。 */
        private const val OFFSET_DELAY = 800L

        /** 取得这个存储共用的记忆实例。 */
        fun of(store: ProgressStore): VideoSubtitleMemory = synchronized(shared) { shared.getOrPut(store) { VideoSubtitleMemory(store) } }
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    /** 每次清理加一；旧世代的恢复结果与排队中的写入一律丢弃。 */
    private var generation = 0L
    private val attached = WeakHashMap<VideoSubtitleSession, Attached>()
    private val partitions = mutableMapOf<ChapterKey, Partition>()

    /**
     * 分集打开时把会话接上记忆：按 [key] 恢复上一次的选择，此后会话里的选择变化会写回。
     * 同一会话重复调用没有效果。[allowed] 在每次写回前求值，为假时这次写入丢弃。
     * 恢复先在主线程领票据再异步读缓存，期间用户一旦有新操作，晚到的结果就丢弃。
     */
    fun restore(key: ChapterKey, session: VideoSubtitleSession, allowed: () -> Boolean = { true }) {
        if (attached.containsKey(session)) return
        val state = Attached(key)
        state.generation = generation
        state.allowed = allowed
        attached[session] = state
        session.onAccepted = { ticket, document -> accepted(key, session, document, ticket.source, ticket.language, state) }
        session.onSelectionChanged = { writeSelection(key, session, state) }
        session.onOffsetChanged = { scheduleOffset(key, session, state) }
        session.onRememberedSelected = { reselect(key, session, state) }
        session.onRemoved = { forget(key, state) }
        session.onDisposed = { dispose(session, state) }
        val ticket = session.begin()
        state.restore = scope.launch {
            // 接手票据的分支（外部文件要等解析完）自己收尾，其余在这里收掉。
            var handedOff = false
            try {
                val saved = io {
                    store.restoreVideoSubtitle(key)
                }
                if (session.isCurrent(ticket)) handedOff = apply(key, session, ticket, state, saved)
            } finally {
                // 恢复被清理或解绑打断时收掉自己签的票据，面板不留转圈。
                if (!handedOff && !state.disposed && session.isCurrent(ticket)) session.fail(ticket)
            }
        }
    }

    /**
     * 清空字幕缓存：取消未完成的恢复与旧写入，等已经开始的写入落盘后再清；正在看的文件可继续用到退出。
     * 返回是否有一步没做成。
     */
    suspend fun clear(): Boolean = withContext(Dispatchers.Main.immediate) {
        generation++
        attached.values.toList().forEach { state ->
            state.restore?.cancel()
            state.restore = null
            state.offset?.cancel()
            state.offset = null
            state.pendingOffset = null
        }
        partitions.values.toList().forEach { it.runner?.join() }
        io { store.clearVideoSubtitles(); true } != true
    }

    /**
     * 清理站点数据时释放该站记住的字幕：等已经开始的写入落盘后，该站还挂着的会话取消未完成的
     * 偏移写回并失去写回资格（换新文件才重新获得），再按来源删除记录与内容引用。返回释放的分集数，失败按 0 处理。
     */
    suspend fun releaseForSource(source: String): UInt = withContext(Dispatchers.Main.immediate) {
        partitions.values.toList().forEach { it.runner?.join() }
        generation++
        attached.values.toList().forEach { state ->
            if (state.key.source == source) {
                state.offset?.cancel()
                state.offset = null
                state.pendingOffset = null
            } else if (state.generation == generation - 1) {
                // 别的站点原本有写回资格的会话照旧，只有该站的被这次释放挡住。
                state.generation = generation
            }
        }
        io { store.releaseVideoSubtitlesForSource(source) } ?: 0u
    }

    /** 用户加载了外部文件：记住文件，并把该文件上次记住的偏移套回去（用户已经调过时间时不套）。 */
    private fun accepted(key: ChapterKey, session: VideoSubtitleSession, document: VideoSubtitleDocument, source: String?, language: String?, state: Attached) {
        // 清理之后的旧会话，换新文件才重新获得写回资格。
        state.generation = generation
        // 换文件会重写记录：上一个文件还在等待的偏移先按捕获值落盘。
        flushPendingOffset(key, state)
        val digest = document.digest
        val adjusts = session.offsetAdjusts
        submit(key, state) {
            val remembered = io { store.saveVideoSubtitle(key, document.bytes, document.name, source, language) }
            if (remembered == null) {
                if (!state.disposed && session.digest == digest) session.notice = NOTICE_NOT_REMEMBERED
                return@submit
            }
            if (!state.disposed && session.digest == digest) {
                if (session.offsetAdjusts == adjusts) {
                    session.restoring = true
                    try { session.setOffset(remembered) } finally { session.restoring = false }
                } else if (session.offsetAdjusts > 0) {
                    // 等待落盘期间用户已经调过时间：用户调的值要记到这份新文件上。
                    flushOffset(key, session, state)
                }
            }
        }
    }

    /** 用户切换了来源或内置轨：记住当前模式；内置模式带上轨道描述，下次按语言、名和角色重选。 */
    private fun writeSelection(key: ChapterKey, session: VideoSubtitleSession, state: Attached) {
        // 换轨或开关会重写记录：还在等待的偏移先按捕获值落盘。
        flushPendingOffset(key, state)
        val mode = session.mode.name.lowercase()
        val track = session.builtinTrack?.let { trackKey(it.mediaTrackGroup.getFormat(it.trackIndices.first())) }
        submit(key, state) {
            if (io { store.rememberSubtitleMode(key, mode, track) } == null && !state.disposed) session.notice = NOTICE_NOT_REMEMBERED
        }
    }

    /** 连续调偏移只提交最后一次；调度时就捕获文件摘要与毫秒值，换文件前由 [flushPendingOffset] 按捕获值先行提交，解绑前由 [dispose] 立即提交。 */
    private fun scheduleOffset(key: ChapterKey, session: VideoSubtitleSession, state: Attached) {
        val digest = session.digest ?: return
        val pending = digest to session.offsetMs
        state.pendingOffset = pending
        state.offset?.cancel()
        state.offset = scope.launch {
            delay(OFFSET_DELAY)
            state.offset = null
            if (state.pendingOffset == pending) state.pendingOffset = null
            submitOffset(key, state, pending)
        }
    }

    /** 把捕获的偏移交给分集队列；不是当前文件的迟到写入由存储按摘要拒绝。 */
    private fun submitOffset(key: ChapterKey, state: Attached, pending: Pair<String, Long>) {
        submit(key, state, last = true) { io { store.setSubtitleOffset(key, pending.first, pending.second) } }
    }

    /** 换文件或换轨会重写记录：把还在等待的偏移按捕获值插队提交，保证旧文件的调整先落盘。 */
    private fun flushPendingOffset(key: ChapterKey, state: Attached) {
        val pending = state.pendingOffset ?: return
        state.pendingOffset = null
        state.offset?.cancel()
        state.offset = null
        submitOffset(key, state, pending)
    }

    /** 按文件提交会话当前的偏移；不是当前文件的迟到写入由存储按摘要拒绝。 */
    private fun flushOffset(key: ChapterKey, session: VideoSubtitleSession, state: Attached) {
        val digest = session.digest ?: return
        val ms = session.offsetMs
        submit(key, state, last = true) { io { store.setSubtitleOffset(key, digest, ms) } }
    }

    /** 会话销毁：取消未完成的恢复，提交最后一次偏移。 */
    private fun dispose(session: VideoSubtitleSession, state: Attached) {
        state.disposed = true
        state.restore?.cancel()
        state.offset?.cancel()
        if (session.offsetAdjusts > 0) flushOffset(state.key, session, state)
    }

    /** 把读到的记录套到会话上；只在主线程、票据仍是当前票据时调用。返回是否已把票据交给后续任务收尾。 */
    private fun apply(key: ChapterKey, session: VideoSubtitleSession, ticket: LoadTicket, state: Attached, saved: SavedSubtitle?): Boolean {
        when (saved?.mode) {
            "internal" -> {
                session.restoredTrack = saved.track
                session.restoring = true
                try { session.select(Mode.INTERNAL) } finally { session.restoring = false }
            }
            "external" -> {
                val data = saved.data
                if (data == null) {
                    unavailable(key, session, ticket, state)
                    return false
                }
                state.restore = scope.launch {
                    try {
                        val document = io { parseSubtitleDocument(saved.name, data) }
                        if (!session.isCurrent(ticket)) return@launch
                        // 摘要对上才提交，且这次提交不写回；对不上的记录已失效，移除指向后请用户重新选择。
                        if (document == null || document.digest != saved.digest) return@launch unavailable(key, session, ticket, state)
                        session.restoring = true
                        try {
                            session.accept(ticket, document.digest, document)
                            session.setOffset(saved.offsetMs)
                        } finally { session.restoring = false }
                    } finally {
                        if (!state.disposed && session.isCurrent(ticket)) session.fail(ticket)
                    }
                }
                return true
            }
            "off" -> {
                // 重启前的关闭被记住：面板保留可重选的文件名；没有名字的记录（移除或内置后关闭）不成行，用户重选时改回外部并重新加载内容。
                val record = saved ?: return false
                session.rememberedName = record.name.takeIf { it.isNotBlank() }
            }
        }
        return false
    }

    /** 用户重选了关闭状态下记住的文件：把记录改回外部并按恢复流程重新加载内容（离线也能恢复）。 */
    private fun reselect(key: ChapterKey, session: VideoSubtitleSession, state: Attached) {
        if (session.rememberedName == null) return
        session.rememberedName = null
        val ticket = session.begin()
        state.restore = scope.launch {
            var handedOff = false
            try {
                if (state.disposed || !state.allowed()) return@launch
                // 记录先从关闭改回外部（此时内容还没读），再走与恢复相同的外部分支读内容、解析、提交。
                if (io { store.rememberSubtitleMode(key, "external", null) } == null) {
                    if (!state.disposed && session.isCurrent(ticket)) session.notice = NOTICE_RESELECT
                    return@launch
                }
                val saved = io { store.restoreVideoSubtitle(key) }
                if (session.isCurrent(ticket)) handedOff = apply(key, session, ticket, state, saved)
            } finally {
                if (!handedOff && !state.disposed && session.isCurrent(ticket)) session.fail(ticket)
            }
        }
    }

    /** 记住的文件已不可用：作废这次恢复并提示重新选择，一并移除记录里的失效指向。 */
    private fun unavailable(key: ChapterKey, session: VideoSubtitleSession, ticket: LoadTicket, state: Attached) {
        session.fail(ticket)
        session.notice = NOTICE_RESELECT
        forget(key, state)
    }

    /** 移除这个分集记住的文件；模式与内置轨的选择由存储保留。 */
    private fun forget(key: ChapterKey, state: Attached) {
        // 记录将被删除，等着的偏移写入作废。
        state.offset?.cancel()
        state.offset = null
        state.pendingOffset = null
        enqueue(key) { if (state.allowed()) io { store.forgetVideoSubtitle(key) } }
    }

    /** 把一次存储操作排进该分集的串行队列。 */
    private fun enqueue(key: ChapterKey, write: suspend () -> Unit) {
        val part = partitions.getOrPut(key) { Partition() }
        part.queue.addLast(write)
        if (part.runner == null) part.runner = scope.launch {
            try { while (part.queue.isNotEmpty()) part.queue.removeFirst()() }
            finally {
                part.runner = null
                if (part.queue.isEmpty()) partitions.remove(key)
            }
        }
    }

    /** 会话引起的写入：轮到它时若已清理过、会话已失去写回资格或不允许写，直接丢弃；已解绑的会话只放行末次偏移。 */
    private fun submit(key: ChapterKey, state: Attached, last: Boolean = false, write: suspend () -> Unit) {
        val epoch = generation
        enqueue(key) {
            if (epoch == generation && state.generation == generation && state.allowed() && (!state.disposed || last)) write()
        }
    }

    /** 存储调用统一放到 IO 线程；失败按“没有记住”处理并返回空，取消照常向上抛。 */
    private suspend fun <T> io(call: () -> T): T? = try {
            withContext(Dispatchers.IO) {
                call()
            }
    } catch (e: CancellationException) {
        throw e
    } catch (_: Exception) {
        null
    }
}
