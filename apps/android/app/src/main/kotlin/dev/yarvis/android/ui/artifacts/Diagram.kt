package dev.yarvis.android.ui.artifacts

import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.doubleOrNull

/*
 * Reads a diagram artifact: JSON `{ elements }` of Excalidraw element skeletons.
 * The server validates them on write, but the content is model-written, so
 * the same properties and limits as the web's `src/lib/artifactDiagram.ts` are
 * applied again here and anything malformed is dropped.
 */

data class Point(val x: Float, val y: Float)

enum class ShapeKind { Rectangle, Ellipse, Diamond }

enum class StrokePattern { Solid, Dashed, Dotted }

enum class Align { Start, Center, End }

enum class ArrowheadKind { Arrow, Bar, Circle, Triangle, Diamond }

/** Colours are ARGB, as the assistant picked them for a white background. */
data class DiagramStyle(
    val stroke: Int,
    /** Null for "transparent". */
    val fill: Int?,
    /** False for Excalidraw's sketched fills, such as hachure. */
    val solidFill: Boolean,
    val strokeWidth: Float,
    val pattern: StrokePattern,
    /** 0 to 1. */
    val opacity: Float,
    /** Radians, about the element's centre. */
    val angle: Float,
)

data class DiagramText(val text: String, val fontSize: Float, val horizontal: Align, val vertical: Align, val color: Int)

sealed interface DiagramElement {
    val id: String

    data class Shape(
        override val id: String,
        val kind: ShapeKind,
        val x: Float,
        val y: Float,
        val width: Float,
        val height: Float,
        /** Excalidraw's roundness type, or null for sharp corners. */
        val roundness: Int?,
        val label: DiagramText?,
        val style: DiagramStyle,
    ) : DiagramElement

    data class FreeText(override val id: String, val x: Float, val y: Float, val text: DiagramText, val style: DiagramStyle) : DiagramElement

    data class Path(
        override val id: String,
        val isArrow: Boolean,
        /** On the canvas, not relative to the element. */
        val points: List<Point>,
        val curved: Boolean,
        /** Ids of the shapes an arrow is bound to. */
        val boundTo: Set<String>,
        val startHead: ArrowheadKind?,
        val endHead: ArrowheadKind?,
        val label: DiagramText?,
        val style: DiagramStyle,
    ) : DiagramElement

    /** Each of its position and size left null is fitted to the children. */
    data class Frame(
        override val id: String,
        val children: Set<String>,
        val name: String?,
        val x: Float?,
        val y: Float?,
        val width: Float?,
        val height: Float?,
    ) : DiagramElement
}

private val ID = Regex("[A-Za-z0-9_.:-]{1,64}")
private val COLOR = Regex("#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})")
private const val MAX_TEXT = 500
private const val MAX_POINTS = 100

// Excalidraw's defaults.
private const val DEFAULT_STROKE = 0xFF1E1E1E.toInt()
private const val DEFAULT_FONT_SIZE = 20f

private val SHAPES = mapOf("rectangle" to ShapeKind.Rectangle, "ellipse" to ShapeKind.Ellipse, "diamond" to ShapeKind.Diamond)
private val ARROWHEADS = mapOf(
    "arrow" to ArrowheadKind.Arrow,
    "bar" to ArrowheadKind.Bar,
    "dot" to ArrowheadKind.Circle,
    "circle" to ArrowheadKind.Circle,
    "triangle" to ArrowheadKind.Triangle,
    "diamond" to ArrowheadKind.Diamond,
)

/** The elements in drawing order, or null when [content] isn't a diagram that can be read. */
fun parseDiagram(content: String): List<DiagramElement>? {
    if (content.isBlank()) return emptyList()
    val root = try {
        Json.parseToJsonElement(content) as? JsonObject ?: return null
    } catch (_: SerializationException) {
        return null
    }
    val all = (root["elements"] as? JsonArray).orEmpty()
        .filterIsInstance<JsonObject>()
        .filter { e -> e.string("id")?.let(ID::matches) == true }
        .distinctBy { it.string("id") }
    val shapes = all.mapNotNull { e -> SHAPES[e.string("type")]?.let { shape(e, it) } }.associateBy { it.id }
    val drawn = all.mapNotNull { e ->
        when (e.string("type")) {
            "text" -> freeText(e)
            "arrow" -> path(e, isArrow = true, shapes.keys)
            "line" -> path(e, isArrow = false, shapes.keys)
            else -> null
        }
    }.associateBy { it.id } + shapes
    return all.mapNotNull { e ->
        if (e.string("type") == "frame") frame(e, drawn.keys) else drawn[e.string("id")]
    }
}

private fun JsonObject.string(key: String): String? = (this[key] as? JsonPrimitive)?.takeIf { it.isString }?.content

private fun JsonElement?.number(min: Double, max: Double): Float? =
    (this as? JsonPrimitive)?.takeIf { !it.isString }?.doubleOrNull?.takeIf { it in min..max }?.toFloat()

private fun JsonElement?.coordinate(): Float? = number(-100_000.0, 100_000.0)

private fun JsonElement?.size(): Float? = number(1.0, 5_000.0)

/** A `#rgb`, `#rrggbb` or `#rrggbbaa` colour as ARGB, 0 for "transparent", or null. */
internal fun parseColor(value: String?): Int? {
    if (value == "transparent") return 0
    if (value == null || !COLOR.matches(value)) return null
    val hex = value.drop(1).let { if (it.length == 3) it.map { c -> "$c$c" }.joinToString("") else it }
    val alpha = if (hex.length == 8) hex.takeLast(2).toInt(16) else 0xFF
    return (alpha shl 24) or hex.take(6).toInt(16)
}

/**
 * Newlines stay, since a label may want two lines. Other control characters
 * and separators go, and so do format characters like a right-to-left
 * override, which can make a label read differently from what it says.
 */
internal fun cleanText(value: String?): String? = value?.let {
    buildString {
        it.codePoints().forEach { c ->
            val hidden = when (Character.getType(c).toByte()) {
                Character.CONTROL, Character.FORMAT, Character.LINE_SEPARATOR, Character.PARAGRAPH_SEPARATOR -> c != '\n'.code
                else -> false
            }
            if (!hidden) appendCodePoint(c)
        }
    }.take(MAX_TEXT)
}?.ifEmpty { null }

private fun style(e: JsonObject) = DiagramStyle(
    stroke = parseColor(e.string("strokeColor")) ?: DEFAULT_STROKE,
    fill = parseColor(e.string("backgroundColor"))?.takeIf { it != 0 },
    solidFill = e.string("fillStyle") !in setOf("hachure", "cross-hatch", "zigzag"),
    strokeWidth = e["strokeWidth"].number(0.5, 16.0) ?: 2f,
    pattern = when (e.string("strokeStyle")) {
        "dashed" -> StrokePattern.Dashed
        "dotted" -> StrokePattern.Dotted
        else -> StrokePattern.Solid
    },
    opacity = (e["opacity"].number(0.0, 100.0) ?: 100f) / 100f,
    angle = e["angle"].number(-7.0, 7.0) ?: 0f,
)

private fun text(e: JsonObject, horizontal: Align, vertical: Align, inherited: Int): DiagramText? {
    val text = cleanText(e.string("text")) ?: return null
    return DiagramText(
        text,
        fontSize = e["fontSize"].number(8.0, 200.0) ?: DEFAULT_FONT_SIZE,
        horizontal = when (e.string("textAlign")) {
            "left" -> Align.Start
            "center" -> Align.Center
            "right" -> Align.End
            else -> horizontal
        },
        vertical = when (e.string("verticalAlign")) {
            "top" -> Align.Start
            "middle" -> Align.Center
            "bottom" -> Align.End
            else -> vertical
        },
        color = parseColor(e.string("strokeColor")) ?: inherited,
    )
}

private fun label(e: JsonObject, inherited: Int) = (e["label"] as? JsonObject)?.let { text(it, Align.Center, Align.Center, inherited) }

private fun roundness(e: JsonObject): Int? = (e["roundness"] as? JsonObject)?.get("type").number(1.0, 3.0)?.toInt()

private fun shape(e: JsonObject, kind: ShapeKind): DiagramElement.Shape? {
    val style = style(e)
    return DiagramElement.Shape(
        id = e.string("id") ?: return null,
        kind = kind,
        x = e["x"].coordinate() ?: return null,
        y = e["y"].coordinate() ?: return null,
        width = e["width"].size() ?: return null,
        height = e["height"].size() ?: return null,
        roundness = roundness(e),
        label = label(e, style.stroke),
        style = style,
    )
}

private fun freeText(e: JsonObject): DiagramElement.FreeText? {
    val style = style(e)
    return DiagramElement.FreeText(
        id = e.string("id") ?: return null,
        x = e["x"].coordinate() ?: return null,
        y = e["y"].coordinate() ?: return null,
        text = text(e, Align.Start, Align.Start, style.stroke) ?: return null,
        style = style,
    )
}

private fun path(e: JsonObject, isArrow: Boolean, shapeIds: Set<String>): DiagramElement.Path? {
    val x = e["x"].coordinate() ?: return null
    val y = e["y"].coordinate() ?: return null
    val raw = (e["points"] as? JsonArray)?.takeIf { it.size in 2..MAX_POINTS } ?: return null
    val points = raw.map { p ->
        val pair = p as? JsonArray ?: return null
        Point(x + (pair.getOrNull(0).coordinate() ?: return null), y + (pair.getOrNull(1).coordinate() ?: return null))
    }
    // A JSON null means no arrowhead; a missing or unknown one gets Excalidraw's default.
    fun head(key: String, default: ArrowheadKind?) = if (e[key] is JsonNull) null else ARROWHEADS[e.string(key)] ?: default
    val style = style(e)
    return DiagramElement.Path(
        id = e.string("id") ?: return null,
        isArrow = isArrow,
        points = points,
        curved = roundness(e) != null,
        boundTo = if (isArrow) listOf("start", "end").mapNotNull { (e[it] as? JsonObject)?.string("id") }.filter { it in shapeIds }.toSet() else emptySet(),
        startHead = if (isArrow) head("startArrowhead", null) else null,
        endHead = if (isArrow) head("endArrowhead", ArrowheadKind.Arrow) else null,
        label = if (isArrow) label(e, style.stroke) else null,
        style = style,
    )
}

private fun frame(e: JsonObject, kept: Set<String>): DiagramElement.Frame? = DiagramElement.Frame(
    id = e.string("id") ?: return null,
    children = (e["children"] as? JsonArray).orEmpty().mapNotNull { (it as? JsonPrimitive)?.content }.filter { it in kept }.toSet(),
    name = cleanText(e.string("name"))?.take(100),
    // Like Excalidraw, a 0 counts as unset.
    x = e["x"].coordinate()?.takeIf { it != 0f },
    y = e["y"].coordinate()?.takeIf { it != 0f },
    width = e["width"].size(),
    height = e["height"].size(),
)
