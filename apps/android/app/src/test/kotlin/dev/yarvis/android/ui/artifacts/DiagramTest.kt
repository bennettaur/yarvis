package dev.yarvis.android.ui.artifacts

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DiagramTest {
    private fun parse(vararg elements: String) = parseDiagram("""{"elements":[${elements.joinToString(",")}]}""")!!

    private fun box(id: String = "a", x: Int = 0, extra: String = "") =
        """{"id":"$id","type":"rectangle","x":$x,"y":0,"width":100,"height":50$extra}"""

    private fun shape(extra: String) = parse(box(extra = extra)).single() as DiagramElement.Shape

    /** Ten pixels a character, and a line as tall as the font. */
    private val measure: MeasureText = { text, wrap ->
        val wide = text.text.lines().maxOf { it.length } * 10f
        if (wrap == null || wide <= wrap) {
            TextSize(wide, text.text.lines().size * text.fontSize)
        } else {
            TextSize(wrap, kotlin.math.ceil(wide / wrap) * text.fontSize)
        }
    }

    private fun place(vararg elements: String) = placeDiagram(parse(*elements), measure)

    @Test
    fun `it keeps a shape's geometry and style`() {
        val shape = shape(""","backgroundColor":"#a5d8ff","fillStyle":"hachure","opacity":50,"strokeStyle":"dashed","roundness":{"type":3},"label":{"text":"API","fontSize":16}""")

        assertEquals(DiagramBox(0f, 0f, 100f, 50f), DiagramBox(shape.x, shape.y, shape.width, shape.height))
        assertEquals(0xFFA5D8FF.toInt(), shape.style.fill)
        assertEquals(false, shape.style.solidFill)
        assertEquals(0.5f, shape.style.opacity)
        assertEquals(StrokePattern.Dashed, shape.style.pattern)
        assertEquals(3, shape.roundness)
        assertEquals(DiagramText("API", 16f, Align.Center, Align.Center, 0xFF1E1E1E.toInt()), shape.label)
    }

    @Test
    fun `values that aren't valid fall back to Excalidraw's defaults`() {
        assertEquals(shape(""), shape(""","strokeColor":"red","opacity":900,"strokeWidth":"9","angle":99,"backgroundColor":"transparent","link":"https://evil.example""""))
    }

    @Test
    fun `it drops elements with no usable id, type, size or position, and repeated ids`() {
        assertEquals(
            listOf("a"),
            parse(
                box(),
                box(),
                box("a b"),
                """{"id":"img","type":"image","x":0,"y":0}""",
                """{"id":"n","type":"ellipse","x":"0","y":0,"width":10,"height":10}""",
                """{"id":"w","type":"diamond","x":0,"y":0,"width":-5,"height":10}""",
                """{"id":"t","type":"text","x":0,"y":0}""",
                """{"id":"l","type":"line","x":0,"y":0,"points":[[0,0]]}""",
                """{"id":"far","type":"line","x":0,"y":0,"points":[[0,0],[1e9,0]]}""",
                "7",
            ).map { it.id },
        )
    }

    @Test
    fun `content that isn't a diagram is null, and empty content is an empty one`() {
        assertNull(parseDiagram("not json"))
        assertNull(parseDiagram("[]"))
        assertEquals(emptyList<DiagramElement>(), parseDiagram(""))
        assertEquals(emptyList<DiagramElement>(), parseDiagram("""{"elements":7}"""))
    }

    @Test
    fun `text keeps newlines but loses hidden characters and the end of a long one`() {
        assertEquals("one\ntwo", cleanText("one\ntwo\u0007\u2028\u2029\u202e"))
        assertNull(cleanText("\u200b"))
        assertEquals(500, cleanText("x".repeat(900))?.length)
    }

    @Test
    fun `colours read as ARGB`() {
        assertEquals(0xFFAABBCC.toInt(), parseColor("#abc"))
        assertEquals(0x80112233.toInt(), parseColor("#11223380"))
        assertEquals(0, parseColor("transparent"))
        assertNull(parseColor("#12345"))
        assertNull(parseColor("red"))
    }

    @Test
    fun `an arrow gets a head at its end unless null says none, and binds only to shapes that are there`() {
        val path = """"type":"arrow","x":10,"y":5,"points":[[0,0],[200,10]],"start":{"id":"a"},"end":{"id":"gone"}"""
        val (_, plain, none) = parse(box(), """{"id":"x",$path}""", """{"id":"y",$path,"startArrowhead":"dot","endArrowhead":null}""")

        plain as DiagramElement.Path
        assertEquals(listOf(Point(10f, 5f), Point(210f, 15f)), plain.points)
        assertEquals(setOf("a"), plain.boundTo)
        assertEquals(null to ArrowheadKind.Arrow, plain.startHead to plain.endHead)
        none as DiagramElement.Path
        assertEquals(ArrowheadKind.Circle to null, none.startHead to none.endHead)
    }

    @Test
    fun `a line has no heads, label or bindings`() {
        val line = parse(box(), """{"id":"l","type":"line","x":0,"y":0,"points":[[0,0],[10,5]],"start":{"id":"a"},"label":{"text":"x"},"endArrowhead":"bar","roundness":{"type":2}}""")
            .last() as DiagramElement.Path

        assertNull(line.label)
        assertNull(line.endHead)
        assertTrue(line.boundTo.isEmpty())
        assertTrue(line.curved)
    }

    @Test
    fun `a label sits in the middle of its shape`() {
        val shape = place(box(extra = ""","label":{"text":"abcd"}""")).items.single() as Placed.Shape

        assertEquals(DiagramBox(0f, 0f, 100f, 50f), shape.box)
        assertEquals(DiagramBox(30f, 15f, 40f, 20f), shape.label?.box)
    }

    @Test
    fun `a shape grows downward to fit its label, more so where the outline cuts in`() {
        // 200px of text in 90px takes three lines of 20px, plus padding.
        val long = "x".repeat(20)
        val rectangle = place(box(extra = ""","label":{"text":"$long"}""")).items.single() as Placed.Shape
        assertEquals(DiagramBox(0f, 0f, 100f, 70f), rectangle.box)

        // Half the diamond's width leaves 40px, so five lines, in half its height.
        val diamond = place("""{"id":"d","type":"diamond","x":0,"y":0,"width":100,"height":50,"label":{"text":"$long"}}""").items.single() as Placed.Shape
        assertEquals(220f, diamond.box.height)
    }

    @Test
    fun `centred and right-aligned text hangs from its x as Excalidraw's does`() {
        fun left(align: String) =
            (place("""{"id":"t","type":"text","x":100,"y":0,"text":"abcd","textAlign":"$align"}""").items.single() as Placed.FreeText).text.box.left

        assertEquals(listOf(100f, 80f, 60f), listOf("left", "center", "right").map(::left))
    }

    @Test
    fun `an arrow's label sits halfway along it`() {
        assertEquals(Point(50f, 0f), middleOf(listOf(Point(0f, 0f), Point(100f, 0f))))
        assertEquals(Point(100f, 0f), middleOf(listOf(Point(0f, 0f), Point(100f, 0f), Point(100f, 80f))))
    }

    @Test
    fun `an arrow's label is centred on it, wraps to it and counts in the bounds`() {
        fun arrow(length: Int, label: String) =
            place("""{"id":"x","type":"arrow","x":0,"y":0,"points":[[0,0],[$length,0]],"label":{"text":"$label"}}""")

        val short = arrow(100, "abcd")
        val path = short.items.single() as Placed.Path
        assertEquals(DiagramBox(0f, 0f, 100f, 0f), path.box)
        assertEquals(DiagramBox(30f, -10f, 40f, 20f), path.label?.box)
        assertEquals(DiagramBox(0f, -10f, 100f, 20f), short.bounds)
        // 11 times the font size is the least a label gets, then 70% of the arrow.
        assertEquals(220f, path.label?.wrapWidth)
        assertEquals(700f, (arrow(1000, "abcd").items.single() as Placed.Path).label!!.wrapWidth!!, 0.01f)
    }

    @Test
    fun `a frame at 0,0 moves to its children, and one with only a width keeps that and fits the rest`() {
        val away = box(x = 300)
        val zero = place(away, """{"id":"f","type":"frame","x":0,"y":0,"children":["a"]}""").items.last() as Placed.Frame
        assertEquals(DiagramBox(290f, -10f, 120f, 70f), zero.box)

        val wide = place(away, """{"id":"f","type":"frame","width":500,"children":["a"]}""").items.last() as Placed.Frame
        assertEquals(DiagramBox(290f, -10f, 500f, 70f), wide.box)
    }

    @Test
    fun `a frame fits its children and the arrows bound to them`() {
        val arrow = """{"id":"x","type":"arrow","x":100,"y":25,"points":[[0,0],[200,0]],"start":{"id":"a"}}"""
        val alone = place(box(), """{"id":"f","type":"frame","children":["a","missing"]}""").items.last() as Placed.Frame
        assertEquals(DiagramBox(-10f, -10f, 120f, 70f), alone.box)

        val withArrow = place(box(), arrow, """{"id":"f","type":"frame","children":["a"],"name":"Api"}""").items.last() as Placed.Frame
        assertEquals(Placed.Frame("Api", DiagramBox(-10f, -10f, 320f, 70f)), withArrow)
    }

    @Test
    fun `a frame's own position and size win, and one with nothing to fit isn't drawn`() {
        val sized = place("""{"id":"f","type":"frame","children":[],"x":5,"y":6,"width":70,"height":80}""")
        assertEquals(DiagramBox(5f, 6f, 70f, 80f), sized.bounds)
        assertNull(place("""{"id":"f","type":"frame","children":["gone"]}""").bounds)
    }

    @Test
    fun `bounds hold everything drawn, turned shapes included`() {
        assertEquals(DiagramBox(0f, 0f, 400f, 50f), place(box(), box("b", x = 300)).bounds)
        val upright = place(box(extra = ""","angle":${Math.PI / 2}""")).bounds!!
        assertEquals(25f, upright.left, 0.01f)
        assertEquals(-25f, upright.top, 0.01f)
        assertEquals(50f, upright.width, 0.01f)
        assertEquals(100f, upright.height, 0.01f)
        val turned = rotated(DiagramBox(0f, 0f, 100f, 50f), (Math.PI / 2).toFloat())
        assertEquals(25f, turned.left, 0.01f)
        assertEquals(50f, turned.width, 0.01f)
        assertEquals(100f, turned.height, 0.01f)
    }

    @Test
    fun `an arrowhead points along its segment and shrinks on a short one`() {
        val bar = arrowhead(ArrowheadKind.Bar, tip = Point(100f, 0f), from = Point(0f, 0f), strokeWidth = 2f) as Arrowhead.Outline
        assertEquals(listOf(100f, 100f, 100f), bar.points.map { Math.round(it.x).toFloat() })
        assertEquals(15f, kotlin.math.abs(bar.points[0].y), 0.01f)

        val short = arrowhead(ArrowheadKind.Bar, tip = Point(10f, 0f), from = Point(0f, 0f), strokeWidth = 2f) as Arrowhead.Outline
        assertEquals(5f, kotlin.math.abs(short.points[0].y), 0.01f)
        assertNull(arrowhead(ArrowheadKind.Arrow, Point(1f, 1f), Point(1f, 1f), 2f))
    }

    @Test
    fun `the view centres a small diagram at its own size and shrinks a big one to fit`() {
        assertEquals(DiagramViewport(2f, 100f, 150f), fitViewport(DiagramBox(0f, 0f, 100f, 50f), 400f, 400f, padding = 20f, unit = 2f))
        val big = fitViewport(DiagramBox(0f, 0f, 1000f, 100f), 540f, 400f, padding = 20f, unit = 2f)
        assertEquals(0.5f, big.scale)
        assertEquals(20f, big.dx)
    }

    @Test
    fun `zooming keeps what's under the fingers there, within limits`() {
        val zoomed = DiagramViewport(1f, 0f, 0f).transformed(100f, 50f, panX = 5f, panY = 0f, zoom = 2f, fittedScale = 1f)
        assertEquals(DiagramViewport(2f, -95f, -50f), zoomed)
        assertEquals(10f, zoomed.transformed(0f, 0f, 0f, 0f, zoom = 1000f, fittedScale = 1f).scale)
        assertEquals(0.05f, zoomed.transformed(0f, 0f, 0f, 0f, zoom = 0.0001f, fittedScale = 1f).scale)
    }

    @Test
    fun `panning a diagram fitted below the usual smallest zoom keeps its zoom`() {
        val fit = fitViewport(DiagramBox(0f, 0f, 40_000f, 100f), 440f, 400f, padding = 20f, unit = 2f)
        assertEquals(0.01f, fit.scale, 0.0001f)

        val panned = fit.transformed(100f, 100f, panX = 7f, panY = 0f, zoom = 1f, fittedScale = fit.scale)
        assertEquals(fit.scale, panned.scale)
        assertEquals(fit.dx + 7f, panned.dx, 0.01f)
        assertEquals(fit.scale, panned.transformed(0f, 0f, 0f, 0f, zoom = 0.5f, fittedScale = fit.scale).scale)
    }

    @Test
    fun `a line is a loop when its ends nearly meet`() {
        val open = listOf(Point(0f, 0f), Point(50f, 0f), Point(0f, 9f))
        assertEquals(false, isLoop(open))
        assertTrue(isLoop(open.dropLast(1) + Point(0f, 8f)))
        assertEquals(false, isLoop(listOf(Point(0f, 0f), Point(1f, 0f))))
    }

    @Test
    fun `dark mode turns black light and white dark, and keeps the alpha`() {
        assertEquals(0x80EDEDED.toInt(), darkened(0x80000000.toInt()))
        assertEquals(0xFF121212.toInt(), darkened(0xFFFFFFFF.toInt()))
    }
}
