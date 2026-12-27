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
  which you decided no PR with a report from the checks, and reviewers found
  nothing the checks missed on your own, gets none. No day is in
  two of these reports, so after you change how often they are made, the first
  one can start up to two weeks later.

A report keeps the numbers it was made with, so later answers don't change it.

## What it counts

A report covers the PRs you approved, requested changes on or merged in the
period that had a report from the checks. Only a merge made in Yarvis counts,
since Yarvis isn't told of the others. Each PR is counted at every commit you
reviewed or answered something on since your decision before it, with what the
checks had said by then. A commit an earlier decision counted isn't counted
again, so merging what you had already approved adds nothing. A result
[reused](review-workspaces.md#kept-results) on a later commit counts there too, with the
answers you gave it on either. A problem reported on several commits counts once, with your
newest answer.

| Column | Meaning |
| --- | --- |
| **Real** | You agreed with it, gave it another severity, posted it, or sent it to a workspace |
| **Rejected** | You rejected it, rated it "none", or dropped its draft comment |
| **Ignored** | The PR's report was on your screen, and you decided the PR without doing anything about it |
| **Not opened** | You decided the PR without opening its report in the web UI. The Mac app doesn't record that yet, so a report you only read there counts here unless you answered something in it. |
| **Unknown** | From before Yarvis recorded which PRs' reports you opened |

The last two show only when there are any. A finding the review page folds away
because the second opinion disproved it, or because you rejected it on an
earlier commit, wasn't raised again, so on that commit it is left out unless you
answered it there. Click a check to see its problems and open their PRs. Checks
that raised nothing, or didn't finish on some commit, are named below the table.

**Your answers** says how often you agreed with the suggested verdict, the risk
level, the impact and the claims, and which way the others were off. It counts
only the ones you answered, and gives a percentage from 10 answers up.
**Reasons you wrote** opens to the reasons you gave with an answer.

**Your comments where the report showed nothing** opens to the comments you left
on GitHub or Azure DevOps that no problem in the report sits near: another file,
or more than five lines away in the same one. It compares where you wrote it with
what the checks had shown on any commit by your decision. A finding folded because
you rejected it counts as shown, and one the second opinion disproved doesn't.
Look there for what the checks missed. A question or a matter of taste lands there
too, and so does a comment whose problem the report gave another line. It leaves out replies, comments with
no file, comments posted from the report, your own PRs, and anything you wrote
after your decision or before the previous one.

**What reviewers found on your PRs where the report showed nothing** is the same
list for your own PRs: what other people and review bots wrote there, and who
wrote it. You don't have to decide or merge the PR in Yarvis. It covers the PRs
linked to your active workspaces, and the comments written once the first check
had finished. The fewer there are, the more of a reviewer's work the checks are
doing. The line at the top of the report says how many there were, on how many
of your PRs that the checks ran on or that got one.

Both lists are read when the report is made. If a PR's comments couldn't all be
read, the report is made without them and names the PR. **Try again** adds them
later, but doesn't ask for suggestions again.

The cost is what the checks on those commits cost, for information. A reused result's cost
counts once, with the first decision made on it. It includes
looking for ways to stop a finding recurring, which counts nowhere else in the
report.

## Suggestions

A report with at least 10 answers and comments from reviewers on your PRs, counted
together, also gets up to 10 suggested changes to the
checks, whether it was made on a schedule or with **Make one now**. Making it
starts a Claude Code run on Sonnet with no tools, which reads the problems, what
you did about them, your reasons and the comments in both lists. Links, mentions, file names
and fenced code are taken out of the comments first. From reviewers it gets the
first 30 comments on each PR, each cut at 600 characters. It is told which problems
share a PR, but not the PR, repo or file. The line under each suggestion is counted by Yarvis,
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
- the path and name of a file with a problem or such a comment, and its folders
  and its name without the ending when they are made of several words
- words that look like code in a problem's title, your reasons or the comments,
  such as `ledger_sync`
- the people, links and files the comments name, their hyphenated words, and who
  wrote them

A single ordinary word, such as a folder called `ledger` or a customer's name in
a reason, isn't caught, and neither is a description of your code. So read each
suggestion before you tick it. A PR on Yarvis itself is public and isn't checked.
