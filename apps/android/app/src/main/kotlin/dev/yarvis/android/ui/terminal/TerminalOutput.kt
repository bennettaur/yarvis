package dev.yarvis.android.ui.terminal

/** Where a terminal's output goes: the page that draws it. */
interface TerminalSink {
    fun reset()
    fun write(bytes: ByteArray)

    /** The size the server gives the terminal, in order with the output around it. */
    fun resize(cols: Int, rows: Int)
}

/** The server keeps 1 MiB of scrollback per session, so a replay never needs more. */
const val REPLAY_CAPACITY = 1 shl 20

/**
 * The most recent [capacity] bytes of a session's output, so a new page (after
 * a rotation, or a WebView crash) can be brought back to the same screen.
 * Trimming can cut an escape sequence in half; the server's own snapshot has the
 * same edge, and the next redraw fixes it.
 */
class ReplayBuffer(private val capacity: Int = REPLAY_CAPACITY) {
    private val chunks = ArrayDeque<ByteArray>()

    var size: Int = 0
        private set

    fun append(bytes: ByteArray) {
        if (bytes.isEmpty()) return
        if (bytes.size >= capacity) {
            clear()
            chunks.addLast(bytes.copyOfRange(bytes.size - capacity, bytes.size))
            size = capacity
            return
        }
        chunks.addLast(bytes)
        size += bytes.size
        while (size > capacity) {
            val first = chunks.removeFirst()
            val excess = size - capacity
            if (first.size > excess) {
                chunks.addFirst(first.copyOfRange(excess, first.size))
                size -= excess
            } else {
                size -= first.size
            }
        }
    }

    fun clear() {
        chunks.clear()
        size = 0
    }

    fun snapshot(): ByteArray {
        val out = ByteArray(size)
        var at = 0
        for (chunk in chunks) {
            chunk.copyInto(out, at)
            at += chunk.size
        }
        return out
    }
}

/** One call into the page. */
sealed interface OutputBatch {
    data object Reset : OutputBatch

    data class Resize(val cols: Int, val rows: Int) : OutputBatch

    class Bytes(val bytes: ByteArray) : OutputBatch
}

/**
 * Coalesces output between flushes, so a big catch-up is a few page calls
 * rather than one per socket frame. Each call is capped at [maxBatchBytes] so no
 * single base64 string handed to the page gets huge. Not thread-safe: the page
 * side uses it from the main thread only.
 */
class OutputBatcher(private val maxBatchBytes: Int = 256 * 1024) {
    private var resetPending = false

    /** Output, split wherever the size changed. */
    private val pending = mutableListOf<Pending>()

    private sealed interface Pending {
        class Output(val buffer: ReplayBuffer = ReplayBuffer(Int.MAX_VALUE)) : Pending
        class Size(val resize: OutputBatch.Resize) : Pending
    }

    val isEmpty: Boolean get() = !resetPending && pending.isEmpty()

    fun write(bytes: ByteArray) {
        if (bytes.isEmpty()) return
        val last = pending.lastOrNull() as? Pending.Output ?: Pending.Output().also(pending::add)
        last.buffer.append(bytes)
    }

    fun resize(cols: Int, rows: Int) {
        if (pending.lastOrNull() is Pending.Size) pending.removeAt(pending.lastIndex)
        pending += Pending.Size(OutputBatch.Resize(cols, rows))
    }

    /** Output written before a reset would be cleared straight away, so it is dropped. The size still holds. */
    fun reset() {
        val size = pending.lastOrNull { it is Pending.Size }
        pending.clear()
        if (size != null) pending += size
        resetPending = true
    }

    fun drain(): List<OutputBatch> {
        val out = mutableListOf<OutputBatch>()
        if (resetPending) out += OutputBatch.Reset
        for (part in pending) {
            when (part) {
                is Pending.Size -> out += part.resize
                is Pending.Output -> {
                    val bytes = part.buffer.snapshot()
                    for (at in bytes.indices step maxBatchBytes) {
                        out += OutputBatch.Bytes(bytes.copyOfRange(at, minOf(bytes.size, at + maxBatchBytes)))
                    }
                }
            }
        }
        resetPending = false
        pending.clear()
        return out
    }
}
