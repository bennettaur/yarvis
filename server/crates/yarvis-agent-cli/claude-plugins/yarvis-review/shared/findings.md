## What a finding holds

The reviewer reads every word, so each field has one job and none repeats
another.

- `path` and `line`: the changed line the finding is about, numbered as the
  patch numbers it (for a removed line, its `b` number without the `b`). When
  the fault is in a file the PR doesn't change, cite the changed line that
  reaches it and name that file in `detail`. When something is missing (a test,
  a check, a doc), cite the changed line that needs it.
- `quote`: that one line, copied exactly, without its number or `+`/`-`
  marker. When it holds a secret, stop before the secret. Yarvis looks it up: a
  finding whose quote isn't at that line can come back to you once, and is then
  shown last as "No line given".
- `title`: at most 10 words, naming what goes wrong.
- `detail`: at most 25 words: what goes wrong, and when (the input, state,
  caller or next change that sets it off). Leave the fix out.
- `security`: `true` when this may let someone do, read or run what they
  shouldn't, or may expose private data, and when you can't tell. `false` only
  when it surely can't.
- `fix`: one sentence of at most 15 words naming the change to make: "Await
  `save()` before closing the dialog", not "Improve error handling".

State what the code does. No "might", "could potentially" or "consider", no
praise, and nothing about what the PR changes: the reviewer has the diff. When
you can't say what goes wrong and when, you have no finding.
