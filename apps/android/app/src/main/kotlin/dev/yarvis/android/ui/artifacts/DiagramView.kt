package dev.yarvis.android.ui.artifacts

import android.content.Context
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ClipOp
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLocaleList
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextMeasurer
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.createFontFamilyResolver
import androidx.compose.ui.text.intl.LocaleList
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

/**
 * A diagram artifact, redrawn as the assistant changes it. View-only. It's
 * drawn natively rather than in a WebView, so model-written content never
 * reaches a page. The view follows the drawing until the reader pans or zooms.
 */
@Composable
fun DiagramView(content: String, modifier: Modifier = Modifier) {
    val context = LocalContext.current.applicationContext
    val locales = LocalLocaleList.current
    val measuring = remember(context, locales) { Measuring(context, locales) }
    // Off the main thread, since a big diagram is slow to measure. The last drawing stays up until the next is ready.
    val read by produceState<ReadDiagram?>(null, content) {
        value = withContext(measuring.dispatcher) {
            ReadDiagram(parseDiagram(content)?.let { drawingOf(it, measuring.measurer, checkActive = { ensureActive() }) })
        }
    }
    val drawing = when (val current = read) {
        null -> return Note("Loading the diagram…")
        else -> current.drawing
    }
    if (drawing == null) {
        Text("The diagram could not be drawn.", color = MaterialTheme.colorScheme.error, modifier = modifier.padding(16.dp))
        return
    }
    val bounds = drawing.placed.bounds
    if (bounds == null) {
        Note("Nothing written yet.")
        return
    }
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    var moved by remember { mutableStateOf<DiagramViewport?>(null) }
    BoxWithConstraints(modifier.fillMaxSize().clipToBounds()) {
        val unit = LocalDensity.current.density
        val fit = fitViewport(bounds, constraints.maxWidth.toFloat(), constraints.maxHeight.toFloat(), 16 * unit, unit)
        val viewport = moved ?: fit
        val fitted by rememberUpdatedState(fit)
        Canvas(
            Modifier
                .fillMaxSize()
                .semantics { contentDescription = drawing.description }
                .pointerInput(Unit) {
                    detectTransformGestures { centroid, pan, zoom, _ ->
                        // From [moved] itself, since two moves can land before the next composition.
                        moved = (moved ?: fitted).transformed(centroid.x, centroid.y, pan.x, pan.y, zoom, fitted.scale)
                    }
                },
        ) {
            withTransform({
                translate(viewport.dx, viewport.dy)
                scale(viewport.scale, viewport.scale, pivot = Offset.Zero)
            }) {
                for (item in drawing.placed.items) drawItem(item, drawing.texts, dark)
            }
        }
        if (moved != null) {
            FilledTonalButton(onClick = { moved = null }, modifier = Modifier.align(Alignment.BottomCenter).padding(12.dp)) {
                Text("Scroll back to content")
            }
        }
    }
}

/**
 * Measures labels away from the composition, whose own measurer isn't safe to
 * use from another thread. It's kept between edits, so only changed labels are
 * measured again.
 */
private class Measuring(context: Context, locales: LocaleList) {
    val measurer = TextMeasurer(
        defaultFontFamilyResolver = createFontFamilyResolver(context),
        defaultDensity = CanvasDensity,
        defaultLayoutDirection = LayoutDirection.Ltr,
        defaultLocaleList = locales,
        cacheSize = MAX_LABELS,
    )

    // One job at a time: the cache isn't thread-safe, and a replaced job can still be running when the next starts.
    val dispatcher = Dispatchers.Default.limitedParallelism(1)

    private companion object {
        /** The server's `MAX_DIAGRAM_ELEMENTS`. Each element has at most one label. */
        const val MAX_LABELS = 600
    }
}

/** [drawing] is null when the content can't be read. */
private class ReadDiagram(val drawing: Drawing?)

private class Drawing(val placed: PlacedDiagram, val texts: Map<Pair<DiagramText, Float?>, TextLayoutResult>, val description: String)

// One text pixel per canvas pixel, whatever the phone's font size, since boxes are sized for the text in them.
private val CanvasDensity = Density(1f, 1f)
private const val FRAME_NAME_SIZE = 14f
private const val FRAME_COLOR = 0xFFBBBBBB.toInt()

private fun drawingOf(elements: List<DiagramElement>, measurer: TextMeasurer, checkActive: () -> Unit): Drawing {
    val texts = HashMap<Pair<DiagramText, Float?>, TextLayoutResult>()
    fun layout(text: DiagramText, wrap: Float?) = texts.getOrPut(text to wrap) {
        checkActive()
        val style = TextStyle(
            fontFamily = FontFamily.SansSerif,
            fontSize = text.fontSize.sp,
            lineHeight = (text.fontSize * 1.15f).sp,
            textAlign = when (text.horizontal) {
                Align.Start -> TextAlign.Left
                Align.Center -> TextAlign.Center
                Align.End -> TextAlign.Right
            },
        )
        val constraints = if (wrap == null) Constraints() else Constraints(maxWidth = wrap.roundToInt().coerceIn(1, 10_000))
        measurer.measure(text.text, style, constraints = constraints, density = CanvasDensity)
    }
    val placed = placeDiagram(elements) { text, wrap -> layout(text, wrap).size.let { TextSize(it.width.toFloat(), it.height.toFloat()) } }
    for (item in placed.items) if (item is Placed.Frame) layout(frameName(item), null)
    val words = placed.items.mapNotNull { item ->
        when (item) {
            is Placed.Shape -> item.label?.text?.text
            is Placed.FreeText -> item.text.text.text
            is Placed.Path -> item.label?.text?.text
            is Placed.Frame -> item.name
        }
    }
    return Drawing(placed, texts, if (words.isEmpty()) "Diagram" else "Diagram: ${words.joinToString(", ")}")
}

private fun frameName(frame: Placed.Frame) = DiagramText(frame.name, FRAME_NAME_SIZE, Align.Start, Align.Start, 0xFF999999.toInt())

private fun paint(argb: Int, dark: Boolean, opacity: Float): Color =
    Color(if (dark) darkened(argb) else argb).let { it.copy(alpha = it.alpha * opacity) }

private fun DrawScope.drawItem(item: Placed, texts: Map<Pair<DiagramText, Float?>, TextLayoutResult>, dark: Boolean) {
    fun draw(placed: PlacedText, opacity: Float) {
        val layout = texts[placed.text to placed.wrapWidth] ?: return
        drawText(layout, color = paint(placed.text.color, dark, opacity), topLeft = Offset(placed.box.left, placed.box.top))
    }
    when (item) {
        is Placed.Shape -> turned(item.box, item.element.style.angle) {
            drawShape(item, dark)
            item.label?.let { draw(it, item.element.style.opacity) }
        }
        is Placed.FreeText -> turned(item.text.box, item.element.style.angle) { draw(item.text, item.element.style.opacity) }
        is Placed.Path -> turned(item.box, item.element.style.angle) {
            val gap = item.label?.box
            if (gap == null) {
                drawPathElement(item.element, dark)
            } else {
                clipRect(gap.left - 4, gap.top, gap.right + 4, gap.bottom, ClipOp.Difference) { drawPathElement(item.element, dark) }
                draw(item.label, item.element.style.opacity)
            }
        }
        is Placed.Frame -> {
            val box = item.box
            drawRoundRect(Color(FRAME_COLOR), Offset(box.left, box.top), Size(box.width, box.height), CornerRadius(8f), Stroke(2f))
            val name = frameName(item)
            texts[name to null]?.let { drawText(it, color = Color(name.color), topLeft = Offset(box.left, box.top - it.size.height - 3)) }
        }
    }
}

private fun DrawScope.turned(box: DiagramBox, angle: Float, draw: DrawScope.() -> Unit) {
    if (angle == 0f) return draw()
    withTransform({ rotate(Math.toDegrees(angle.toDouble()).toFloat(), Offset(box.centerX, box.centerY)) }, draw)
}

private fun strokeOf(style: DiagramStyle): Stroke = Stroke(
    width = style.strokeWidth,
    cap = StrokeCap.Round,
    join = StrokeJoin.Round,
    pathEffect = when (style.pattern) {
        StrokePattern.Solid -> null
        StrokePattern.Dashed -> PathEffect.dashPathEffect(floatArrayOf(8f, 8f + style.strokeWidth))
        StrokePattern.Dotted -> PathEffect.dashPathEffect(floatArrayOf(1.5f, 6f + style.strokeWidth))
    },
)

// Excalidraw's sketched fills leave gaps, so a lighter flat fill stands in for them.
private fun fillOf(style: DiagramStyle, dark: Boolean): Color? =
    style.fill?.let { paint(it, dark, if (style.solidFill) style.opacity else style.opacity * 0.5f) }

private fun DrawScope.drawShape(item: Placed.Shape, dark: Boolean) {
    val box = item.box
    val style = item.element.style
    val outline = Path().apply {
        val rect = Rect(box.left, box.top, box.right, box.bottom)
        when (item.element.kind) {
            ShapeKind.Rectangle -> addRoundRect(RoundRect(rect, CornerRadius(cornerRadius(minOf(box.width, box.height), item.element.roundness))))
            ShapeKind.Ellipse -> addOval(rect)
            ShapeKind.Diamond -> {
                moveTo(box.centerX, box.top)
                lineTo(box.right, box.centerY)
                lineTo(box.centerX, box.bottom)
                lineTo(box.left, box.centerY)
                close()
            }
        }
    }
    fillOf(style, dark)?.let { drawPath(outline, it) }
    drawPath(outline, paint(style.stroke, dark, style.opacity), style = strokeOf(style))
}

private fun DrawScope.drawPathElement(element: DiagramElement.Path, dark: Boolean) {
    val points = element.points
    val style = element.style
    val color = paint(style.stroke, dark, style.opacity)
    val line = Path().apply {
        moveTo(points[0].x, points[0].y)
        for (i in 0 until points.lastIndex) {
            val to = points[i + 1]
            if (element.curved) {
                val (a, b) = curveControls(points, i)
                cubicTo(a.x, a.y, b.x, b.y, to.x, to.y)
            } else {
                lineTo(to.x, to.y)
            }
        }
    }
    if (isLoop(points)) fillOf(style, dark)?.let { drawPath(line, it) }
    drawPath(line, color, style = strokeOf(style))
    element.startHead?.let { kind -> arrowhead(kind, points[0], points[1], style.strokeWidth)?.let { drawHead(it, style, color) } }
    element.endHead?.let { kind -> arrowhead(kind, points.last(), points[points.lastIndex - 1], style.strokeWidth)?.let { drawHead(it, style, color) } }
}

private fun DrawScope.drawHead(head: Arrowhead, style: DiagramStyle, color: Color) {
    when (head) {
        is Arrowhead.Circle -> drawCircle(color, head.radius, Offset(head.center.x, head.center.y))
        is Arrowhead.Outline -> {
            val outline = Path().apply {
                moveTo(head.points[0].x, head.points[0].y)
                for (p in head.points.drop(1)) lineTo(p.x, p.y)
                if (head.filled) close()
            }
            if (head.filled) drawPath(outline, color)
            drawPath(outline, color, style = strokeOf(style.copy(pattern = StrokePattern.Solid)))
        }
    }
}
