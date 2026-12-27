package com.hentaipark.hentai_park

/**
 * 一次字幕加载的票据：会话号加会话内递增的选择序号；[source] 是发起加载的在线来源，本地文件没有来源时为空；
 * [language] 是在线条目的语言，记住字幕时随文件一起保存。
 */
data class LoadTicket(val session: Long, val serial: Long, val source: String? = null, val language: String? = null)

/** 正在显示的字幕来源。 */
enum class Mode { OFF, INTERNAL, EXTERNAL }

/** 一个已成功解析的外部字幕文件；文件名、原始内容与时间轴作为一个整体替换。 */
class VideoSubtitleDocument(val name: String, val bytes: ByteArray, val digest: String) {
    /** 解析出的时间轴，加载时填入；只在本模块内使用。 */
    internal var timeline: VideoSubtitleTimeline? = null
}

/**
 * 一个分集的字幕状态：把搜索、加载和正在显示的选择分开，迟到的加载结果不会覆盖更新的选择。
 * 由当前分集持有，换分集时另建实例。带状态，不是线程安全的：所有调用在主线程串行。
 */
class VideoSubtitleSession {
    private companion object { val ids = java.util.concurrent.atomic.AtomicLong() }
    private val session = ids.incrementAndGet()
    private var disposed = false
    private var serial = 0L
    private var pending: LoadTicket? = null

    /** 正在显示的字幕来源，关闭时也保留已加载的文件。 */
    var mode = Mode.OFF
        private set
    /** 已加载的外部字幕文件标识；关闭或选内置时保留，销毁后清空。 */
    var digest: String? = null
        private set
    /** 已加载的外部字幕文件内容与时间轴，与 [digest] 同时替换；关闭或选内置时保留。 */
    var loaded: VideoSubtitleDocument? = null
        private set
    /** 恢复出的内置轨描述（语言、名称、角色），播放器报告轨道后据此重选；为空时交给播放器自动选。 */
    var restoredTrack: String? = null
    /** 字幕时间偏移，毫秒，范围 [-60000, 60000]。 */
    var offsetMs = 0L
        private set
    /** 当前搜索查询号；发起新词后用 [isCurrentSearch] 判定结果是否仍有效。 */
    var searchId = 0L
        private set
    /** 要告诉用户的记忆问题文案键（缓存失效需要重新选择、未能记住）；下一次成功加载文件时清空。 */
    var notice: String? = null
        set(value) {
            if (field == value) return
            field = value
            onChange()
        }
    /** 关闭状态下仍记住的外部文件名（重启后内容未加载时非空）；重新加载或移除后清空。 */
    var rememberedName: String? = null
        set(value) {
            if (field == value) return
            field = value
            onChange()
        }

    /** 可见状态（[mode]、[digest]、[offsetMs]）变化后在主线程同步调用一次，供界面和渲染器读取同一快照。 */
    var onChange: () -> Unit = {}

    /** 在线搜索控制器，由字幕面板挂到会话上，面板关开复用同一实例；销毁时一并关闭。 */
    internal var search: VideoSubtitleSearch? = null
    /** 外部文件加载成功后调用（恢复记忆时不算），供记忆保存该文件。 */
    internal var onAccepted: ((LoadTicket, VideoSubtitleDocument) -> Unit)? = null
    /** 用户切换来源或内置轨生效后调用；恢复记忆引起的变化不通知。 */
    internal var onSelectionChanged: (() -> Unit)? = null
    /** 用户重选关闭状态下记住的外部文件时调用；由记忆把记录改回外部并重新加载内容。 */
    var onRememberedSelected: (() -> Unit)? = null
    /** 用户手动调整偏移生效后调用。 */
    internal var onOffsetChanged: (() -> Unit)? = null
    /** 用户移除本集字幕后调用，供记忆删掉该集的记录。 */
    internal var onRemoved: (() -> Unit)? = null
    /** 实例销毁时最先调用，供记忆解绑并提交末次偏移。 */
    internal var onDisposed: (() -> Unit)? = null
    /** 用户手动调偏移的次数；迟到的“上次偏移”只在次数未变时才自动套用。 */
    internal var offsetAdjusts = 0L
        private set
    /** 正在套用记住的选择：这期间的变化不写回存储。 */
    internal var restoring = false
    /** 恢复时指定内置轨：不经过用户选择的通知。 */
    var builtinTrack: androidx.media3.common.TrackSelectionOverride? = null
        set(value) {
            if (field == value) return
            field = value
            if (!restoring) onSelectionChanged?.invoke()
        }

    /**
     * 先申请一张加载票据使其成为当前票据，再启动文件选择器或下载；加载成功后用 [accept] 提交。
     * 实例已销毁时仍返回票据，但它不会成为当前票据，其结果一律被 [accept] 拒绝。
     */
    fun begin(source: String? = null, language: String? = null): LoadTicket {
        val ticket = LoadTicket(session, ++serial, source, language)
        if (!disposed) pending = ticket
        return ticket
    }

    /**
     * 只接受当前票据；成功后显示该文件，文件或来源有变化时通知 [onChange]。
     * [document] 为空且摘要与已加载文件相同时保留原文件，否则一并替换；换了文件时偏移从零开始。
     */
    fun accept(ticket: LoadTicket, digest: String, document: VideoSubtitleDocument? = null): Boolean {
        if (!isCurrent(ticket)) return false
        pending = null
        val switched = this.digest != digest
        val changed = switched || mode != Mode.EXTERNAL
        // 换了文件，上一个文件的偏移不带过来。
        if (switched) offsetMs = 0L
        this.digest = digest
        loaded = document ?: loaded?.takeIf { it.digest == digest }
        mode = Mode.EXTERNAL
        rememberedName = null
        notice = null
        if (changed) onChange()
        if (document != null && !restoring) onAccepted?.invoke(ticket, document)
        return true
    }

    /** 当前票据的加载失败；已生效的文件不受影响。 */
    fun fail(ticket: LoadTicket) {
        if (pending == ticket) pending = null
    }

    /** 某来源被停用时调用：只有仍在其发起的加载上等待的票据作废，其他来源的在途加载不受影响。 */
    fun failSource(source: String) {
        if (pending?.source == source) pending = null
    }

    fun isCurrent(ticket: LoadTicket): Boolean = !disposed && pending == ticket

    /**
     * 切换正在显示的来源；选外部需已有文件。有效的选择会取消进行中的加载，
     * 没有文件时选择 EXTERNAL 被忽略，不取消进行中的加载。
     * 模式没变但作废了在途的加载时也算一次选择：用户明确不要那个结果，记忆据此写回。
     */
    fun select(mode: Mode) {
        if (disposed || (mode == Mode.EXTERNAL && digest == null)) return
        val cancelled = pending != null
        pending = null
        val changed = this.mode != mode
        this.mode = mode
        if (changed) onChange()
        if ((changed || cancelled) && !restoring) onSelectionChanged?.invoke()
    }

    /** 把字幕整体提前（负值）或延后（正值），超出 ±60000 毫秒的值夹到边界。 */
    fun setOffset(ms: Long) {
        if (disposed) return
        val clamped = ms.coerceIn(-60000L, 60000L)
        if (clamped == offsetMs) return
        offsetMs = clamped
        onChange()
        if (restoring) return
        offsetAdjusts++
        onOffsetChanged?.invoke()
    }

    /** 移除本集的外部字幕文件：清掉已加载文件与偏移并回到关闭，内置轨选择保留；记忆里的记录由调用方一并删除。 */
    fun remove() {
        if (disposed) return
        pending = null
        val dirty = mode != Mode.OFF || digest != null || offsetMs != 0L
        digest = null
        loaded = null
        mode = Mode.OFF
        offsetMs = 0L
        rememberedName = null
        notice = null
        if (dirty) onChange()
        onRemoved?.invoke()
    }


    /** 发起新词或播放器切换、退出时调用，使旧查询号失效并返回新查询号。 */
    fun nextSearch(): Long = ++searchId

    fun isCurrentSearch(id: Long): Boolean = !disposed && id == searchId

    /** 销毁本实例：清空全部状态，之后的加载、选择与偏移一律无效。新分集另建实例。 */
    fun invalidate() {
        restoring = true
        onDisposed?.invoke()
        search?.close()
        disposed = true
        pending = null
        val dirty = mode != Mode.OFF || digest != null || offsetMs != 0L
        mode = Mode.OFF
        digest = null
        loaded = null
        builtinTrack = null
        rememberedName = null
        offsetMs = 0L
        if (dirty) onChange()
    }
}
