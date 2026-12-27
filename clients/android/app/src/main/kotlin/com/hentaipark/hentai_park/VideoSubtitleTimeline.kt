package com.hentaipark.hentai_park

/** 一条字幕，时间为媒体毫秒，区间左闭右开。调用方保证 start 不大于 end（解析层已过滤 end <= start 的记录）；零长度行（两者相等）永不显示。 */
internal data class Line(val start: Long, val end: Long, val text: String)

/**
 * 可跳转的重叠字幕时间轴：给出某一媒体时刻应显示的全部文本，以及下一次变化的时刻。
 * 顺播只应用新增事件；跳转、倒退、偏移变化，或偏移未变的大步前进（待应用事件数超过阈值）时，在按开始时间划分的区间树上重定位，单次查询不扫描全部行。
 * 结果按输入先后排列。带游标状态，不是线程安全的：单个线程使用，调用方负责线程约束。
 */
internal class VideoSubtitleTimeline(private val lines: List<Line>) {
    private val size = lines.size
    // 按起点排序后的行；ids 保存原始下标，active 按它排序即得到稳定的输出顺序。输入已有序时直接沿用。
    private val ids = run {
        var sorted = true
        for (i in 1 until size) {
            if (lines[i].start < lines[i - 1].start) {
                sorted = false
                break
            }
        }
        if (sorted) IntArray(size) { it } else (0 until size).sortedBy { lines[it].start }.toIntArray()
    }
    private val starts = LongArray(size) { lines[ids[it]].start }
    private val ends = LongArray(size) { lines[ids[it]].end }
    // 以下标为根的子树内的最大结束时间，重定位时剪掉 maxEnd <= q 的子树。
    private val maxEnd = LongArray(size)
    // 开始与结束事件，按时间、开始在前、原始下标排列。
    private val evAt = LongArray(size * 2)
    private val evStart = BooleanArray(size * 2)
    private val evId = IntArray(size * 2)
    private val active = sortedSetOf<Int>()
    private var cursor = 0
    private var offset = 0L
    private var located = false
    private var lastQ = 0L

    init {
        if (size > 0) index(0, size)
        val endOrder = (0 until size).sortedWith(compareBy({ ends[it] }, { ids[it] }))
        var s = 0
        var e = 0
        for (k in 0 until size * 2) {
            if (e == size || (s < size && starts[s] <= ends[endOrder[e]])) {
                evAt[k] = starts[s]
                evStart[k] = true
                evId[k] = ids[s]
                s++
            } else {
                val i = endOrder[e]
                evAt[k] = ends[i]
                evId[k] = ids[i]
                e++
            }
        }
    }

    /**
     * 距下一次字幕变化的媒体毫秒；之后不再变化时为 null。
     * 以最近一次 [at] 为准：返回值严格大于那一次的 mediaMs；改偏移后必须先调用 [at] 再调用本方法。
     * 从未调用过 [at] 时返回首个事件时刻（偏移按 0）。
     */
    fun nextMediaMs(): Long? = if (cursor == evAt.size) null else evAt[cursor] + offset

    /** 返回 [mediaMs] 时刻（减去用户偏移 [offsetMs]）应显示的文本，空列表代表空画面。 */
    fun at(mediaMs: Long, offsetMs: Long): List<String> {
        val q = mediaMs - offsetMs
        // 偏移未变且时间未倒退时只应用新增事件；待应用事件远多于当前显示行数时改为重定位。
        // 阈值 64：待应用事件超过「64 + 2 × 当前显示行数」时，重定位（收集量约等于显示行数）比逐个应用更省。
        if (located && offsetMs == offset && q >= lastQ && (cursor == evAt.size || evAt[cursor] > q ||
                upperBound(q) - cursor <= 64 + active.size * 2)
        ) {
            while (cursor < evAt.size && evAt[cursor] <= q) {
                if (evStart[cursor]) active.add(evId[cursor]) else active.remove(evId[cursor])
                cursor++
            }
        } else {
            cursor = upperBound(q)
            offset = offsetMs
            located = true
            active.clear()
            if (size > 0) collect(0, size, q)
        }
        lastQ = q
        return active.map { lines[it].text }
    }

    private fun index(lo: Int, hi: Int): Long {
        val mid = (lo + hi) ushr 1
        var m = ends[mid]
        if (lo < mid) m = maxOf(m, index(lo, mid))
        if (mid + 1 < hi) m = maxOf(m, index(mid + 1, hi))
        maxEnd[mid] = m
        return m
    }

    /** 把起点不晚于 q 且尚未结束的行放入 active。 */
    private fun collect(lo: Int, hi: Int, q: Long) {
        val mid = (lo + hi) ushr 1
        if (maxEnd[mid] <= q) return
        if (q < starts[mid]) {
            if (lo < mid) collect(lo, mid, q)
            return
        }
        if (q < ends[mid]) active.add(ids[mid])
        if (mid + 1 < hi) collect(mid + 1, hi, q)
        if (lo < mid) collect(lo, mid, q)
    }

    /** 第一个晚于 q 的事件下标。 */
    private fun upperBound(q: Long): Int {
        var lo = 0
        var hi = evAt.size
        while (lo < hi) {
            val mid = (lo + hi) ushr 1
            if (evAt[mid] <= q) lo = mid + 1 else hi = mid
        }
        return lo
    }
}
