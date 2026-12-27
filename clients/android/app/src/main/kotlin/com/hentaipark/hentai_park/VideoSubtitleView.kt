package com.hentaipark.hentai_park

import android.graphics.Color
import android.view.View
import android.view.ViewGroup
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.media3.common.Player
import androidx.media3.common.text.Cue
import androidx.media3.common.util.UnstableApi
import androidx.media3.ui.CaptionStyleCompat
import androidx.media3.ui.PlayerView
import androidx.media3.ui.SubtitleView
import kotlin.math.ceil

/** 默认字幕层与外部层共用的观感：白字、透明底、黑色描边；[VideoControls] 初始化默认层时也用它。 */
internal val BUILTIN_CAPTION_STYLE = CaptionStyleCompat(
    Color.WHITE, Color.TRANSPARENT, Color.TRANSPARENT, CaptionStyleCompat.EDGE_TYPE_OUTLINE, Color.BLACK, null
)

/**
 * 原生点播的外部字幕显示层：独立于 [PlayerView] 自带的默认字幕层，按媒体时间显示 [VideoSubtitleTimeline] 的对白。
 *
 * 内置文字轨仍由 [PlayerView] 与 [VideoControls.onCues] 写入默认层，本层不经过那条回调，因此内置轨的空回调不会清掉它。
 * 播放中只在下一次对白变化的媒体时刻唤醒一次；暂停、缓冲、结束、跳转、倍速变化与全屏切换后按真实媒体时间重排。
 * 与 [VideoSubtitleTimeline] 一样不是线程安全的：所有方法都在播放器应用线程调用。
 */
@androidx.annotation.OptIn(UnstableApi::class)
internal class VideoSubtitleView(private val view: PlayerView, private val player: Player) {
    private val external = SubtitleView(view.context)
    private var timeline: VideoSubtitleTimeline? = null
    private var offsetMs = 0L
    /** 绑定代次：每次绑定、清空、释放递增，已排队的唤醒不再写入。 */
    private var generation = 0
    private var armed = 0
    private var released = false
    private val tick = Runnable {
        if (released || armed != generation) return@Runnable
        refresh()
    }
    private val listener = object : Player.Listener {
        override fun onEvents(player: Player, events: Player.Events) {
            if (events.containsAny(
                    Player.EVENT_POSITION_DISCONTINUITY, Player.EVENT_PLAYBACK_STATE_CHANGED, Player.EVENT_IS_PLAYING_CHANGED,
                    Player.EVENT_PLAYBACK_PARAMETERS_CHANGED, Player.EVENT_TIMELINE_CHANGED)
            ) refresh()
        }
    }

    init {
        val builtin = view.subtitleView
        // media3 布局里默认层嵌在画面容器内，是 PlayerView 的孙辈；把外部层挂到同一父容器、默认层之上，
        // 外部字幕才落在画面矩形内、且不盖住控制层。没有默认层时退而锚在控制层之下（z 序更低，同样不遮挡）；
        // 连控制层都找不到（无 controller 布局）时才挂顶层——此时不存在会被遮挡的控制层。
        val controller = builtin ?: view.findViewById<View>(androidx.media3.ui.R.id.exo_controller)
        val host = controller?.parent as? ViewGroup ?: view
        val index = controller?.let { host.indexOfChild(it) } ?: -1
        val insertAt = when {
            builtin != null -> index + 1
            index >= 0 -> index
            else -> host.childCount
        }
        host.addView(external, insertAt, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        external.setStyle(BUILTIN_CAPTION_STYLE)
        external.setUserDefaultTextSize()
        // 安全区：宿主未让出系统栏与刘海时在这里让出。
        ViewCompat.setOnApplyWindowInsetsListener(external) { target, insets ->
            val safe = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            target.setPadding(safe.left, safe.top, safe.right, safe.bottom)
            insets
        }
        external.visibility = View.GONE
        player.addListener(listener)
    }

    /** 绑定时间轴与偏移并立即按当前媒体时间显示；重复调用替换上一份，不会叠加第二个外部层。 */
    fun show(timeline: VideoSubtitleTimeline, offsetMs: Long) {
        generation++
        this.timeline = timeline
        this.offsetMs = offsetMs
        external.visibility = View.VISIBLE
        refresh()
    }

    /** 按播放器的真实媒体时间重画并重排下一次唤醒；先撤销上一次排队的唤醒。 */
    fun refresh() {
        external.removeCallbacks(tick)
        if (released) return
        val current = timeline ?: return
        val now = player.currentPosition
        val texts = current.at(now, offsetMs)
        // 与默认层同一套合并：SubtitleView 不做堆叠避让，重叠对白要由 CueMerger 合成多行才都可见。
        external.setCues(CueMerger.merge(texts.map { Cue.Builder().setText(it).build() }))
        val next = current.nextMediaMs()
        if (player.isPlaying && next != null) {
            val delayMs = ceil((next - now).toDouble() / player.playbackParameters.speed).toLong().coerceAtLeast(1L)
            armed = generation
            external.postDelayed(tick, delayMs)
        }
    }

    /** 解除绑定：清空文字、隐藏并撤销唤醒；之后 [refresh] 不再写入，直到再次 [show]。 */
    fun clear() {
        generation++
        external.removeCallbacks(tick)
        timeline = null
        external.setCues(emptyList())
        external.visibility = View.GONE
    }

    /** 释放：在 [clear] 之外移除播放器监听器与外部层本身，之后任何旧回调都不能写入。 */
    fun release() {
        if (released) return
        clear()
        released = true
        player.removeListener(listener)
        ViewCompat.setOnApplyWindowInsetsListener(external, null)
        (external.parent as? ViewGroup)?.removeView(external)
    }
}
