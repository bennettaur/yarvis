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
        val defaults = DiagramStyle(0xFF1E1E1E.toInt(), null, solidFill = true, strokeWidth = 2f, StrokePattern.Solid, opacity = 1f, angle = 0f)

        assertEquals(defaults, shape("").style)
        assertEquals(shape(""), shape(""","strokeColor":"red","opacity":900,"strokeWidth":"9","angle":99,"backgroundColor":"transparent","link":"https://evil.example""""))
        assertEquals(20f, shape(""","label":{"text":"x","fontSize":9999}""").label?.fontSize)
        for (width in listOf(-8, 0, 17)) assertEquals(2f, shape(""","strokeWidth":$width""").style.strokeWidth)
    }

    @Test
    fun `a label takes its shape's stroke colour unless it has its own`() {
        assertEquals(0xFFFF0000.toInt(), shape(""","strokeColor":"#f00","label":{"text":"x"}""").label?.color)
        assertEquals(0xFF0000FF.toInt(), shape(""","strokeColor":"#f00","label":{"text":"x","strokeColor":"#00f"}""").label?.color)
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
                """{"id":"wide","type":"rectangle","x":0,"y":0,"width":5001,"height":10}""",
                """{"id":"many","type":"line","x":0,"y":0,"points":[${List(101) { "[$it,0]" }.joinToString(",")}]}""",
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

        val corner = place(box(extra = ""","label":{"text":"abcd","textAlign":"right","verticalAlign":"bottom"}""")).items.single() as Placed.Shape
        assertEquals(DiagramBox(55f, 25f, 40f, 20f), corner.label?.box)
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
        assertEquals(DiagramBox(30f, 60f, 40f, 100f), diamond.label?.box)

        // An ellipse leaves 60px, so four lines, in 70% of its height.
        val ellipse = place("""{"id":"e","type":"ellipse","x":0,"y":0,"width":100,"height":50,"label":{"text":"$long"}}""").items.single() as Placed.Shape
        assertEquals(90f / 0.7f, ellipse.box.height, 0.01f)
    }

    private fun dotted(id: String, points: String, extra: String = "") =
        """{"id":"$id","type":"line","x":0,"y":0,"points":[$points],"strokeStyle":"dotted"$extra}"""

    private fun patterns(vararg elements: String) = place(*elements).items.map {
        when (it) {
            is Placed.Shape -> it.element.style.pattern
            is Placed.Path -> it.element.style.pattern
            else -> null
        }
    }

    @Test
    fun `a line that would take a huge number of dashes is drawn solid, and the ones around it keep theirs`() {
        val huge = List(100) { if (it % 2 == 0) "[-100000,0]" else "[100000,0]" }.joinToString(",")

        assertEquals(
            listOf(StrokePattern.Dotted, StrokePattern.Solid, StrokePattern.Dotted),
            patterns(dotted("a", "[0,0],[5000,0]"), dotted("b", huge), dotted("c", "[0,0],[5000,0]")),
        )
    }

    @Test
    fun `many dashed shapes share one limit`() {
        val drawn = patterns(*Array(40) { """{"id":"r$it","type":"rectangle","x":0,"y":0,"width":4000,"height":4000,"strokeStyle":"dashed"}""" })

        // Each takes 16,000px at 18px a dash, so about 889 dashes, and 22 of them fit in 20,000.
        assertEquals(List(22) { StrokePattern.Dashed } + List(18) { StrokePattern.Solid }, drawn)
    }

    @Test
    fun `a shape counts the size it grew to for its label`() {
        val label = """"label":{"text":"${"x".repeat(100)}","fontSize":200}"""

        assertEquals(
            listOf(StrokePattern.Solid),
            patterns("""{"id":"a","type":"rectangle","x":0,"y":0,"width":1,"height":1,"strokeStyle":"dotted",$label}"""),
        )
    }

    @Test
    fun `gaps widen with the stroke`() {
        fun lengths(pattern: String) = dashLengths(shape(""","strokeWidth":4,"strokeStyle":"$pattern"""").style)

        assertEquals(listOf(null, 8f to 12f, 1.5f to 10f), listOf("solid", "dashed", "dotted").map(::lengths))
    }

    @Test
    fun `a curve counts the length it swings out to`() {
        val points = "[-85000,0],[0,0],[1,0],[-85000,0]"

        assertEquals(listOf(StrokePattern.Dotted), patterns(dotted("a", points)))
        assertEquals(listOf(StrokePattern.Solid), patterns(dotted("a", points, ""","roundness":{"type":2}""")))
    }

    @Test
    fun `corners round by Excalidraw's roundness types`() {
        assertEquals(listOf(0f, 100f, 32f, 25f), listOf(cornerRadius(400f, null), cornerRadius(400f, 2), cornerRadius(400f, 3), cornerRadius(100f, 3)))

        val box = DiagramBox(0f, 0f, 100f, 200f)
        val (right, bottom, left, top) = diamondCorners(box, 3)
        assertEquals(DiamondCorner(Point(87.5f, 75f), Point(100f, 100f), Point(87.5f, 125f)), right)
        assertEquals(DiamondCorner(Point(62.5f, 175f), Point(50f, 200f), Point(37.5f, 175f)), bottom)
        assertEquals(DiamondCorner(Point(12.5f, 125f), Point(0f, 100f), Point(12.5f, 75f)), left)
        assertEquals(DiamondCorner(Point(37.5f, 25f), Point(50f, 0f), Point(62.5f, 25f)), top)
        val tips = listOf(Point(100f, 100f), Point(50f, 200f), Point(0f, 100f), Point(50f, 0f))
        assertEquals(tips.map { DiamondCorner(it, it, it) }, diamondCorners(box, null))
    }

    @Test
    fun `a curve runs straight through evenly spaced points on a line`() {
        val points = List(4) { Point(it * 30f, it * 60f) }
        assertEquals(Point(40f, 80f) to Point(50f, 100f), curveControls(points, 1))
    }

    @Test
    fun `centred and right-aligned text hangs from its x as Excalidraw's does`() {
        fun left(align: String) =
            (place("""{"id":"t","type":"text","x":100,"y":0,"text":"abcd","textAlign":"$align"}""").items.single() as Placed.FreeText).text.box.left

        assertEquals(listOf(100f, 80f, 60f), listOf("left", "center", "right").map(::left))

        val middle = place("""{"id":"t","type":"text","x":0,"y":50,"text":"abcd","verticalAlign":"middle"}""").items.single() as Placed.FreeText
        assertEquals(40f, middle.text.box.top)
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
    fun `an arrowhead opens back from its tip`() {
        val tip = Point(100f, 0f)
        fun outline(kind: ArrowheadKind) = arrowhead(kind, tip, from = Point(0f, 0f), strokeWidth = 2f) as Arrowhead.Outline

        val (left, middle, right) = outline(ArrowheadKind.Arrow).points
        assertEquals(tip, middle)
        assertEquals(listOf(76.51f, 76.51f), listOf(left.x, right.x).map { Math.round(it * 100) / 100f })
        assertEquals(8.55f, left.y, 0.01f)
        assertEquals(-8.55f, right.y, 0.01f)
        assertEquals(false, outline(ArrowheadKind.Arrow).filled)

        val (downLeft, _, downRight) = (arrowhead(ArrowheadKind.Arrow, Point(0f, 100f), Point(0f, 0f), 2f) as Arrowhead.Outline).points
        assertEquals(-8.55f, downLeft.x, 0.01f)
        assertEquals(76.51f, downLeft.y, 0.01f)
        assertEquals(8.55f, downRight.x, 0.01f)
        assertEquals(76.51f, downRight.y, 0.01f)

        val triangle = outline(ArrowheadKind.Triangle)
        assertTrue(triangle.filled)
        assertEquals(86.41f, triangle.points[1].x, 0.01f)
        val diamond = outline(ArrowheadKind.Diamond)
        assertTrue(diamond.filled)
        assertEquals(76f, diamond.points[2].x, 0.01f)
        assertEquals(Arrowhead.Circle(tip, 7.5f), arrowhead(ArrowheadKind.Circle, tip, Point(0f, 0f), 2f))
    }

    @Test
    fun `the view centres a small diagram at its own size and shrinks a big one to fit`() {
        assertEquals(DiagramViewport(2f, 100f, 150f), fitViewport(DiagramBox(0f, 0f, 100f, 50f), 400f, 400f, padding = 20f, unit = 2f))
        val big = fitViewport(DiagramBox(0f, 0f, 1000f, 100f), 540f, 400f, padding = 20f, unit = 2f)
        assertEquals(0.5f, big.scale)
        assertEquals(20f, big.dx)
        val tall = fitViewport(DiagramBox(0f, 0f, 100f, 1000f), 400f, 540f, padding = 20f, unit = 2f)
        assertEquals(0.5f, tall.scale)
        assertEquals(20f, tall.dy)
    }

    @Test
    fun `zooming keeps what's under the fingers there, within limits`() {
        val zoomed = DiagramViewport(1f, 0f, 0f).transformed(100f, 50f, panX = 5f, panY = 7f, zoom = 2f, fittedScale = 1f)
        assertEquals(DiagramViewport(2f, -95f, -43f), zoomed)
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

        // Zoomed in, the reader can get back out to the fitted size.
        assertEquals(0.01f, DiagramViewport(1f, 0f, 0f).transformed(0f, 0f, 0f, 0f, zoom = 0.0001f, fittedScale = 0.01f).scale)
        // An edit that shrinks the diagram doesn't make a pan zoom in.
        assertEquals(0.01f, DiagramViewport(0.01f, 0f, 0f).transformed(0f, 0f, 0f, 0f, zoom = 1f, fittedScale = 1f).scale)
    }

    @Test
    fun `only a line that closes on itself is filled, never an arrow`() {
        fun loop(type: String) = parse("""{"id":"l","type":"$type","x":0,"y":0,"points":[[0,0],[50,0],[0,5]]}""").single() as DiagramElement.Path

        assertTrue(canFill(loop("line")))
        assertEquals(false, canFill(loop("arrow")))
    }

    @Test
    fun `a line is a loop when its ends nearly meet`() {
        val open = listOf(Point(0f, 0f), Point(50f, 0f), Point(0f, 9f))
        assertEquals(false, isLoop(open))
        assertTrue(isLoop(open.dropLast(1) + Point(0f, 8f)))
        assertEquals(false, isLoop(listOf(Point(0f, 0f), Point(1f, 0f))))
    }

    @Test
    fun `dark mode turns black light and white dark, and keeps the hue and alpha`() {
        assertEquals(0xFFFF9090.toInt(), darkened(0xFFFF0000.toInt()))
        assertEquals(0xFFCECEFF.toInt(), darkened(0xFF0000FF.toInt()))
        assertEquals(0x80EDEDED.toInt(), darkened(0x80000000.toInt()))
        assertEquals(0xFF121212.toInt(), darkened(0xFFFFFFFF.toInt()))
    }
}
