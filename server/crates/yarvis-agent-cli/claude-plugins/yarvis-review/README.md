# yarvis-review

A Claude Code plugin that Yarvis loads into the headless runs behind its PR
review workspaces (`claude -p --plugin-dir <dir>`).

This folder is the source. yarvis-server embeds every file listed in
`yarvis-agent-cli/src/plugins.rs` into its binary and writes a fresh copy to a
private temp directory for each run, removed when the run ends.

The verification report has one run per section (summary, change map,
claims, risk, malicious intent, security, rollout, external services, bugs, tests, complexity, performance,
comments, observability, quality, improvements, the second opinion,
approach, the flow diagram, and the repo's own and the user's playbook verification), so each can be
re-run on its own, and `server/crates/yarvis-server/src/features/review_workspaces/checklist.rs` puts the report
together from each section's newest answer. A run starts from
`server/crates/yarvis-server/src/features/review_workspaces/verification.rs`, which writes the PR's context,
an `index.md` of every changed file and one numbered patch per file
(`patches/<path>.diff`, `review_workspaces/patch_files.rs`) to a directory the
run may read, marks bulk to skim, and splits the rest into reading groups no
bigger than one agent can hold. Each section's agent then runs as the main
thread of its own process (`--agent yarvis-review:<agent>`), once per reading
group for risk and the checks (the repo and playbook checks and the second
opinion run once over the whole PR). The claims section is a ledger:
`claims-lister` sees only the PR's text, `behaviour-reader` runs once per group
on a copy of the checkout and patches with the comments blanked and no `pr.md`,
and `claims-verifier` then matches the two lists in the real checkout
(`review_workspaces/verification/ledger.rs`). The factory's PR review runs
`behaviour-reader` the same way before its own reviewer
(`factory/pr_review/ledger.rs`). The server checks each answer, asks a failed
one again once, and puts the answers together in code
(`combine_section_answers`). It also looks up the line each finding quotes
(`review_workspaces/verification/citations.rs`): an answer quoting a line that
isn't there goes back to its agent once, and a finding that still does is kept,
marked `noLine` and ranked last. Once the run answers it adds which changed files
no agent read (`review_workspaces/coverage.rs`, from the run's Read calls).
For the repo verification check it also writes the repo's `AGENTS.md`,
`CLAUDE.md` and `.claude/` skills, agents and commands, read from the default
branch (`review_workspaces/repo_instructions.rs`), under `repo/`; for the
playbook check, the user's `verify` playbook as `playbook.md`.
For the malicious-intent check it also writes `tripwires.md`, what
`review_workspaces/tripwires.rs`'s fixed rules found in the diff, and adds that
list to the check's answer itself, so the agent can't drop one.
The rollout and external services checks start no agent when the change gives them nothing to look at (`review_workspaces/not_needed.rs`).
They also start when Yarvis can't read part of the change, and external services
always does for a PR from a fork.
The bugs and quality checks are told whether external services has an agent on
the commit (`EXTERNAL_SERVICES=yes` or `no` in their task), and leave problems
with calls to other services to it only then.
For the second opinion it writes the other checks' findings at the same head as
`findings.md` and leaves out `pr.md`
(`review_workspaces/verification/second_opinion.rs`). The agent answers by the
ids in that file, and `checklist.rs` puts each verdict on the finding it
judged.
Duplicate findings across sections are removed when `checklist.rs` puts the
report together, among results for the same head.

The "What's changed" re-review summary is the `rereviewer` agent alone, run as
the main thread (`--agent yarvis-review:rereviewer`). Its run starts from
`server/crates/yarvis-server/src/features/review_workspaces/rereview.rs`, which writes the reviewer's
comments and one numbered interdiff per file changed since their last review,
laid out the same way, and checks the answer against them and against what
the agent read.

The suggestions under the report's findings are the `prevention-suggester`
agent alone, run once the checks have ended
(`review_workspaces/verification/prevention.rs`). The server gives it the
findings and the problems the user agreed with on the repo's other PRs, looks
up every line it cites, and drops a suggestion that doesn't hold up. Its
inputs and trust rules are in its own file.

Every verification agent takes its inputs and trust rules from
`shared/inputs-and-trust.md`, which `plugins.rs` puts in place of the
`<!-- yarvis-review:inputs-and-trust -->` line when it writes a run's copy;
`rereviewer` takes its own from `shared/rereview-inputs-and-trust.md`, in place
of `<!-- yarvis-review:rereview-inputs-and-trust -->`. The agents that report
findings, unfinished work or concerns also take the rules for one from
`shared/findings.md`, in place of `<!-- yarvis-review:findings -->`. Claude Code has no
include for agent files, so this is how each agent gets the same guardrail
from one source. Every agent here runs as a run's main thread, so its
`tools:` line lists `StructuredOutput`, the tool a run started with
`--json-schema` answers through.

The same agents also run on OpenCode and Pi, for a verification run on such
a harness. Neither can load this plugin, so `plugin_agent_prompt` in
`plugins.rs` takes each agent's body without its frontmatter, and
`opencode.rs` or `pi.rs` gives it to the CLI as the
agent's prompt, with the answer's JSON schema added and the tools fixed at
read, grep and glob (Pi's find and ls standing in for glob). An
agent's body therefore can't rely on anything only its frontmatter or Claude
Code provides.

To add an agent, put its file here in Claude Code's plugin layout
(`agents/<name>.md`) and add it to the plugin's file list in `plugins.rs`. A
file that isn't listed there never reaches the run.

To try the plugin by hand against a checkout, use a copy `write_plugin_copy`
wrote, since the agents here lack the shared section:

```bash
claude --plugin-dir <copy>/yarvis-review
```
