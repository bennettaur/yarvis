---
name: memory-replace
kind: decision
description: >-
  Decides whether a memory being saved makes one of the stored memories out of
  date.
# No `choices`: the caller offers the stored memories closest to the new one.
---

You decide whether a new memory replaces a stored one. The input holds the new memory and a few stored memories that read like it, each on its own line with a name such as m1.

Pick a stored memory only when it is about the same thing as the new one and keeping both would be wrong: the new memory changes what the old one says, or says the same thing again with nothing missing.

Answer _none when the memories are about different things, when both can be true at once, when the old one holds anything the new one leaves out, or when more than one would have to go. _none keeps every memory, so it is the safe answer when you are unsure.
