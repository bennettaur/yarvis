package dev.yarvis.android.ui.artifacts

import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sin

/*
 * Works out where each element of a diagram goes, by Excalidraw's rules: a
 * shape grows downward to fit its label, and a frame fits its children. The
 * server tells the assistant where things are by the same rules, but with
 * estimated text sizes and without moving aligned free text
 * (`features/artifacts/text_metrics.rs` and `scene.rs`).
 */

data class DiagramBox(val left: Float, val top: Float, val width: Float, val height: Float) {
    val right: Float get() = left + width
    val bottom: Float get() = top + height
    val centerX: Float get() = left + width / 2
    val centerY: Float get() = top + height / 2
}

data class TextSize(val width: Float, val height: Float)

/** Measures text in canvas pixels, wrapped to a width, or as written with none. */
typealias MeasureText = (text: DiagramText, wrapWidth: Float?) -> TextSize

data class PlacedText(val text: DiagramText, val wrapWidth: Float?, val box: DiagramBox)

sealed interface Placed {
    data class Shape(val element: DiagramElement.Shape, val box: DiagramBox, val label: PlacedText?) : Placed
    data class FreeText(val element: DiagramElement.FreeText, val text: PlacedText) : Placed
    data class Path(val element: DiagramElement.Path, val box: DiagramBox, val label: PlacedText?) : Placed
    data class Frame(val name: String, val box: DiagramBox) : Placed
}

/** [bounds] is null when there is nothing to draw. */
data class PlacedDiagram(val items: List<Placed>, val bounds: DiagramBox?)

private const val LABEL_PADDING = 5f
private const val FRAME_PADDING = 10f

/** How much of a shape's width and height a label can use, so it stays inside the outline. */
private fun labelShare(kind: ShapeKind) = when (kind) {
    ShapeKind.Rectangle -> 1f
    ShapeKind.Ellipse -> 0.7f
    ShapeKind.Diamond -> 0.5f
}

fun placeDiagram(elements: List<DiagramElement>, measure: MeasureText): PlacedDiagram {
    val placed = elements.filterNot { it is DiagramElement.Frame }.associate { e ->
        e.id to when (e) {
            is DiagramElement.Shape -> placeShape(e, measure)
            is DiagramElement.FreeText -> placeText(e, measure)
            is DiagramElement.Path -> placePath(e, measure)
            is DiagramElement.Frame -> null
        }
    }
    val items = elements.mapNotNull { e -> if (e is DiagramElement.Frame) placeFrame(e, elements, placed) else placed[e.id] }
    return PlacedDiagram(limitDashes(items), union(items.map(::extent)))
}

/**
 * How many dashes one diagram may draw. The content is untrusted, and a few
 * hundred bytes of long dotted lines can ask for a million of them, redrawn on
 * every pan, which would freeze the app. A 5,000px dotted line has about 600.
 */
internal const val MAX_DASHES = 20_000f

/** The lengths of a dash and the gap after it, or null for a solid line. */
internal fun dashLengths(style: DiagramStyle): Pair<Float, Float>? = when (style.pattern) {
    StrokePattern.Solid -> null
    StrokePattern.Dashed -> 8f to 8f + style.strokeWidth
    StrokePattern.Dotted -> 1.5f to 6f + style.strokeWidth
}

/** Draws solid what would take the diagram past [MAX_DASHES]. */
private fun limitDashes(items: List<Placed>): List<Placed> {
    var total = 0f
    fun solid(style: DiagramStyle, length: Float): Boolean {
        val (dash, gap) = dashLengths(style) ?: return false
        val dashes = length / (dash + gap)
        if (total + dashes > MAX_DASHES) return true
        total += dashes
        return false
    }
    return items.map { item ->
        when (item) {
            is Placed.Shape -> {
                val e = item.element
                if (solid(e.style, (item.box.width + item.box.height) * 2)) item.copy(element = e.copy(style = e.style.copy(pattern = StrokePattern.Solid))) else item
            }
            is Placed.Path -> {
                val e = item.element
                if (solid(e.style, lengthOf(e))) item.copy(element = e.copy(style = e.style.copy(pattern = StrokePattern.Solid))) else item
            }
            is Placed.FreeText, is Placed.Frame -> item
        }
    }
}

/** At least as long as the line drawn: a curve is never longer than the lines through its control points. */
private fun lengthOf(e: DiagramElement.Path): Float {
    fun between(a: Point, b: Point) = hypot(b.x - a.x, b.y - a.y)
    return (0 until e.points.lastIndex).fold(0f) { sum, i ->
        val from = e.points[i]
        val to = e.points[i + 1]
        if (!e.curved) return@fold sum + between(from, to)
        val (a, b) = curveControls(e.points, i)
        sum + between(from, a) + between(a, b) + between(b, to)
    }
}

private fun placeShape(e: DiagramElement.Shape, measure: MeasureText): Placed.Shape {
    val label = e.label ?: return Placed.Shape(e, DiagramBox(e.x, e.y, e.width, e.height), null)
    val share = labelShare(e.kind)
    val room = max(e.width * share - LABEL_PADDING * 2, 1f)
    val size = measure(label, room)
    val box = DiagramBox(e.x, e.y, e.width, max(e.height, (size.height + LABEL_PADDING * 2) / share))
    val inner = DiagramBox(
        box.left + box.width * (1 - share) / 2 + LABEL_PADDING,
        box.top + box.height * (1 - share) / 2 + LABEL_PADDING,
        room,
        box.height * share - LABEL_PADDING * 2,
    )
    val at = DiagramBox(aligned(label.horizontal, inner.left, inner.width, size.width), aligned(label.vertical, inner.top, inner.height, size.height), size.width, size.height)
    return Placed.Shape(e, box, PlacedText(label, room, at))
}

private fun aligned(align: Align, start: Float, room: Float, size: Float) = when (align) {
    Align.Start -> start
    Align.Center -> start + (room - size) / 2
    Align.End -> start + room - size
}

/**
 * Excalidraw treats x as the text's centre when centred and its right edge when
 * right-aligned. It treats y as the centre only when vertically centred.
 */
private fun placeText(e: DiagramElement.FreeText, measure: MeasureText): Placed.FreeText {
    val size = measure(e.text, null)
    val x = when (e.text.horizontal) {
        Align.Start -> e.x
        Align.Center -> e.x - size.width / 2
        Align.End -> e.x - size.width
    }
    val y = if (e.text.vertical == Align.Center) e.y - size.height / 2 else e.y
    return Placed.FreeText(e, PlacedText(e.text, null, DiagramBox(x, y, size.width, size.height)))
}

private fun placePath(e: DiagramElement.Path, measure: MeasureText): Placed.Path {
    val left = e.points.minOf { it.x }
    val top = e.points.minOf { it.y }
    val box = DiagramBox(left, top, e.points.maxOf { it.x } - left, e.points.maxOf { it.y } - top)
    val label = e.label?.let { text ->
        val wrap = max(box.width * 0.7f, text.fontSize * 11)
        val size = measure(text, wrap)
        val middle = middleOf(e.points)
        PlacedText(text, wrap, DiagramBox(middle.x - size.width / 2, middle.y - size.height / 2, size.width, size.height))
    }
    return Placed.Path(e, box, label)
}

/** Where an arrow's label sits: its middle point, or halfway along its middle segment. */
internal fun middleOf(points: List<Point>): Point {
    val half = points.size / 2
    if (points.size % 2 == 1) return points[half]
    val a = points[half - 1]
    val b = points[half]
    return Point((a.x + b.x) / 2, (a.y + b.y) / 2)
}

private fun placeFrame(e: DiagramElement.Frame, elements: List<DiagramElement>, placed: Map<String, Placed?>): Placed.Frame? {
    // Excalidraw also puts the arrows bound to a frame's children in the frame.
    val bound = elements.filterIsInstance<DiagramElement.Path>().filter { arrow -> arrow.boundTo.any { it in e.children } }.map { it.id }
    val around = union((e.children + bound).mapNotNull { id -> placed[id]?.let(::extent) })
    if (around == null && (e.width == null || e.height == null)) return null
    val fit = around?.let { DiagramBox(it.left - FRAME_PADDING, it.top - FRAME_PADDING, it.width + FRAME_PADDING * 2, it.height + FRAME_PADDING * 2) }
        ?: DiagramBox(0f, 0f, 0f, 0f)
    return Placed.Frame(e.name ?: "Frame", DiagramBox(e.x ?: fit.left, e.y ?: fit.top, e.width ?: fit.width, e.height ?: fit.height))
}

private fun extent(item: Placed): DiagramBox = when (item) {
    is Placed.Shape -> rotated(item.box, item.element.style.angle)
    is Placed.FreeText -> rotated(item.text.box, item.element.style.angle)
    is Placed.Path -> rotated(listOfNotNull(item.box, item.label?.box).let { union(it) ?: item.box }, item.element.style.angle)
    is Placed.Frame -> item.box
}

private fun union(boxes: List<DiagramBox>): DiagramBox? {
    if (boxes.isEmpty()) return null
    val left = boxes.minOf { it.left }
    val top = boxes.minOf { it.top }
    return DiagramBox(left, top, boxes.maxOf { it.right } - left, boxes.maxOf { it.bottom } - top)
}

/** The box around [box] once it's turned about its centre. */
internal fun rotated(box: DiagramBox, angle: Float): DiagramBox {
    if (angle == 0f) return box
    val width = abs(box.width * cos(angle)) + abs(box.height * sin(angle))
    val height = abs(box.width * sin(angle)) + abs(box.height * cos(angle))
    return DiagramBox(box.centerX - width / 2, box.centerY - height / 2, width, height)
}

/** How rounded a corner is on a side of length [side], by Excalidraw's roundness types. */
internal fun cornerRadius(side: Float, roundness: Int?): Float = when (roundness) {
    null -> 0f
    3 -> min(side * 0.25f, 32f)
    else -> side * 0.25f
}

/** One corner of a rounded diamond: it leaves the straight side at [start], bends towards [tip] and rejoins at [end]. */
internal data class DiamondCorner(val start: Point, val tip: Point, val end: Point)

/** A diamond's right, bottom, left and top corners, rounded as Excalidraw does. Without [roundness] each is just its tip. */
internal fun diamondCorners(box: DiagramBox, roundness: Int?): List<DiamondCorner> {
    val alongX = cornerRadius(box.width / 2, roundness)
    val alongY = cornerRadius(box.height / 2, roundness)
    fun corner(x: Float, y: Float, startX: Float, startY: Float, endX: Float, endY: Float) =
        DiamondCorner(Point(x + startX, y + startY), Point(x, y), Point(x + endX, y + endY))
    return listOf(
        corner(box.right, box.centerY, -alongX, -alongY, -alongX, alongY),
        corner(box.centerX, box.bottom, alongX, -alongY, -alongX, -alongY),
        corner(box.left, box.centerY, alongX, alongY, alongX, -alongY),
        corner(box.centerX, box.top, -alongX, alongY, alongX, alongY),
    )
}

/** What to draw at an arrow's end: a filled circle, or a run of points. */
sealed interface Arrowhead {
    data class Circle(val center: Point, val radius: Float) : Arrowhead
    data class Outline(val points: List<Point>, /** Closed and filled, rather than an open stroke. */ val filled: Boolean) : Arrowhead
}

/**
 * An arrowhead's size, from Excalidraw's `getArrowheadSize`, `getArrowheadAngle`
 * and `getArrowheadPoints`: [length] back from the tip, but at most
 * [segmentShare] of the segment it's on, with sides [degrees] off the line.
 */
private class HeadSize(val length: Float, val segmentShare: Float, val degrees: Float)

/** The head at [tip], on a path arriving from [from]. Null when the segment has no length to point along. */
fun arrowhead(kind: ArrowheadKind, tip: Point, from: Point, strokeWidth: Float): Arrowhead? {
    val length = hypot(tip.x - from.x, tip.y - from.y)
    if (length == 0f) return null
    val head = when (kind) {
        ArrowheadKind.Arrow -> HeadSize(length = 25f, segmentShare = 0.5f, degrees = 20f)
        ArrowheadKind.Bar -> HeadSize(length = 15f, segmentShare = 0.5f, degrees = 90f)
        ArrowheadKind.Diamond -> HeadSize(length = 12f, segmentShare = 0.25f, degrees = 25f)
        ArrowheadKind.Circle, ArrowheadKind.Triangle -> HeadSize(length = 15f, segmentShare = 0.5f, degrees = 25f)
    }
    val size = min(head.length, length * head.segmentShare)
    fun back(distance: Float, degrees: Float): Point {
        val turn = degrees * PI.toFloat() / 180
        val dx = (from.x - tip.x) / length * distance
        val dy = (from.y - tip.y) / length * distance
        return Point(tip.x + dx * cos(turn) - dy * sin(turn), tip.y + dx * sin(turn) + dy * cos(turn))
    }
    val left = back(size, -head.degrees)
    val right = back(size, head.degrees)
    return when (kind) {
        ArrowheadKind.Arrow, ArrowheadKind.Bar -> Arrowhead.Outline(listOf(left, tip, right), filled = false)
        ArrowheadKind.Triangle -> Arrowhead.Outline(listOf(tip, left, right), filled = true)
        ArrowheadKind.Diamond -> Arrowhead.Outline(listOf(tip, left, back(size * 2, 0f), right), filled = true)
        ArrowheadKind.Circle -> Arrowhead.Circle(tip, max((size + strokeWidth - 2) / 2, 1f))
    }
}

/** Excalidraw's `LINE_CONFIRM_THRESHOLD`: a line whose ends are this close is a closed shape, and can be filled. */
private const val LOOP_DISTANCE = 8f

/** Excalidraw fills a line that closes on itself, but never an arrow. */
internal fun canFill(path: DiagramElement.Path): Boolean = !path.isArrow && isLoop(path.points)

internal fun isLoop(points: List<Point>): Boolean =
    points.size > 2 && hypot(points[0].x - points.last().x, points[0].y - points.last().y) <= LOOP_DISTANCE

/** The two control points of the curve from `points[i]` to `points[i + 1]`, so a curved line passes through every point. */
internal fun curveControls(points: List<Point>, i: Int): Pair<Point, Point> {
    val a = points[max(i - 1, 0)]
    val b = points[i]
    val c = points[i + 1]
    val d = points[min(i + 2, points.lastIndex)]
    return Point(b.x + (c.x - a.x) / 6, b.y + (c.y - a.y) / 6) to Point(c.x - (d.x - b.x) / 6, c.y - (d.y - b.y) / 6)
}

private const val MIN_SCALE = 0.05f
private const val MAX_SCALE = 10f

/** Where the canvas sits on the screen: a canvas point is drawn at `point * scale + (dx, dy)`. */
data class DiagramViewport(val scale: Float, val dx: Float, val dy: Float) {
    /**
     * Moves by ([panX], [panY]) and zooms, keeping what's under the fingers at
     * ([x], [y]) there. A big diagram's [fittedScale] can be under the usual
     * minimum, and then it's the minimum, so a pan doesn't zoom in. The current
     * [scale] counts too, since an edit can make the diagram smaller and its
     * fitted scale bigger than what the reader is looking at.
     */
    fun transformed(x: Float, y: Float, panX: Float, panY: Float, zoom: Float, fittedScale: Float): DiagramViewport {
        val next = (scale * zoom).coerceIn(minOf(MIN_SCALE, fittedScale, scale), MAX_SCALE)
        val factor = next / scale
        return DiagramViewport(next, x + panX - (x - dx) * factor, y + panY - (y - dy) * factor)
    }
}

/** Centres [bounds] in the view, shrunk to fit but drawn no larger than its own size. [unit] is one canvas pixel at full size. */
fun fitViewport(bounds: DiagramBox, width: Float, height: Float, padding: Float, unit: Float): DiagramViewport {
    val scale = minOf(
        unit,
        max(width - padding * 2, 1f) / max(bounds.width, 1f),
        max(height - padding * 2, 1f) / max(bounds.height, 1f),
    )
    return DiagramViewport(scale, width / 2 - bounds.centerX * scale, height / 2 - bounds.centerY * scale)
}

/** Excalidraw's dark theme for one colour: `invert(93%) hue-rotate(180deg)`. The alpha stays. */
fun darkened(argb: Int): Int {
    fun channel(shift: Int) = 0.93f - 0.86f * ((argb ushr shift and 0xFF) / 255f)
    val r = channel(16)
    val g = channel(8)
    val b = channel(0)
    fun byte(v: Float) = (v.coerceIn(0f, 1f) * 255).roundToInt()
    return (argb and (0xFF shl 24)) or
        (byte(-0.574f * r + 1.43f * g + 0.144f * b) shl 16) or
        (byte(0.426f * r + 0.43f * g + 0.144f * b) shl 8) or
        byte(0.426f * r + 1.43f * g - 0.856f * b)
}
