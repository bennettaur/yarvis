# Reflect

The **Reflect** tab shows how well the [verification
checks](review-workspaces.md) on your PRs are doing: which ones find real
problems, which are noise, and how often you agree with them. Everything on it
is counted from your own reviews, on this machine. A model writes only the
suggestions, and none of them changes anything until you start a session.

## Making a report

Reports are off until you ask for one. The ⚙ button has:

- **Make one now**, which covers the last two weeks, or the last week when
  reports are weekly.
- **Make a report**, which makes one every week or every two weeks. It is made
  on the Monday after, or as soon as Yarvis next runs, once the reviews you gave
  on github.com are read. If GitHub can't be reached, Yarvis tries again an hour
  later. A bell item and a dot on the tab tell you it is ready. A period in
  which you decided no PR with a report from the checks gets none. No day is in
  two of these reports, so after you change how often they are made, the first
  one can start up to two weeks later.

A report keeps the numbers it was made with, so later answers don't change it.

## What it counts

A report covers the PRs you approved, requested changes on or merged in the
period that had a report from the checks. Only a merge made in Yarvis counts,
since Yarvis isn't told of the others. Each PR is counted at every commit you
reviewed or answered something on since your decision before it, with what the
checks had said by then. A commit an earlier decision counted isn't counted
again, so merging what you had already approved adds nothing. A problem reported
on several commits counts once, with your newest answer.

| Column | Meaning |
| --- | --- |
| **Real** | You agreed with it, gave it another severity, posted it, or sent it to a workspace |
| **Rejected** | You rejected it, rated it "none", or dropped its draft comment |
| **Ignored** | The PR's report was on your screen, and you decided the PR without doing anything about it |
| **Not opened** | You decided the PR without opening its report in the web UI. The Mac app doesn't record that yet, so a report you only read there counts here unless you answered something in it. |
| **Unknown** | From before Yarvis recorded which PRs' reports you opened |

The last two show only when there are any. A finding the review page folds away
because the second opinion disproved it, or because you rejected it on an
earlier commit, was never shown, so it is left out unless you answered it there. Click a check to see its problems and open their PRs.
Checks that raised nothing, or didn't finish on some commit, are named below the
table.

**Your answers** says how often you agreed with the suggested verdict, the risk
level, the impact and the claims, and which way the others were off. It counts
only the ones you answered, and gives a percentage from 10 answers up.
**Reasons you wrote** opens to the reasons you gave with an answer.

The cost is what the checks on those commits cost, for information. It includes
looking for ways to stop a finding recurring, which counts nowhere else in the
report.

## Suggestions

A report with at least 10 answers also gets up to 10 suggested changes to the
checks, whether it was made on a schedule or with **Make one now**. Making it
starts a Claude Code run on Sonnet with no tools, which reads the problems, what
you did about them and your reasons. It is told which problems share a PR, but
not the PR, repo or file. The line under each suggestion is counted by Yarvis,
not written by the model. The page shows what the run cost, for information. If
it fails, the report stays and **Try again** runs it once more.

- Tick the ones you want and press **Start a session**. Yarvis opens one
  workspace on `bennettaur/yarvis`, which has to be one of your repositories in
  Settings, and starts a session that works on them. The suggestion then links
  to that workspace.
- **Dismiss** removes one for good, until you start a session on it. A later
  report leaves out an idea that repeats an earlier one, from a report or from
  [Suggestions from Yarvis](assistant.md#suggestions-from-yarvis).

Yarvis's repository is public and your PRs may not be. The session gets the
text you ticked and the counts, and is told to use invented names and to push
nothing until you say so. A suggestion that names something from the report's
PRs is left out, and the page says how many were. However it is written
(`ledger_sync`, `LedgerSync` or "ledger sync"), that covers:

- the owner, the repo and the Azure project, and the owner's first word unless
  it is a common one such as "open"
- the path and name of a file with a problem, and its folders and its name
  without the ending when they are made of several words
- words that look like code in a problem's title or in your reasons, such as
  `ledger_sync`

A single ordinary word, such as a folder called `ledger` or a customer's name in
a reason, isn't caught, and neither is a description of your code. So read each
suggestion before you tick it. A PR on Yarvis itself is public and isn't checked.
