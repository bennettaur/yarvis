# Workstream notes

One file per workstream of the sidecar port. Each records what its port does
differently from the sidecar, and why, so the cutover review and
`docs/rust-port.md`'s status table can be written from them. A difference
that changes a security rule also goes in `../security-checklist.md`.

| Workstream | Ports | Where | Migrations |
|---|---|---|---|
| [0A](0a.md) | git, exec, process, lib, logs, core facade | `yarvis-git`, `features/{lib,logs,core}` | `0100`–`0109` |
| [0B](0b.md) | GitHub client | `yarvis-forge::github` | `0110`–`0119` |
| [0C](0c.md) | Azure, JIRA and Azure Boards clients | `yarvis-forge::{azure,jira,azure_boards}` | `0120`–`0129` |
| [0D](0d.md) | chat runtime, llm routes, approvals, call reason, chat tools | `features/chat`, `features/llm`, `features/mcp/{approvals,call_reason,chat_tools,mounted_tools}` | `0130`–`0139` |
| [0E](0e.md) | MCP client and agent tools | `features/mcp` (rest), `features/agent_tools` | `0140`–`0149` |
| [0F](0f.md) | job scheduler and startup | `features/jobs` (scheduler, cron, schedule, store, registry, routes), `features/startup` | `0150`–`0159` |
| [0G](0g.md) | attention remainder, activity, questions | `features/{attention,activity,questions}` | `0160`–`0169` |
| [1A](1a.md) | workspaces service | `features/workspaces` (service, routes, prs, tracker, brief, playbooks, workspace_folder, extra_worktree, harnesses) | `0200`–`0209` |
| [1B](1b.md) | workspace sessions and channel | `features/workspaces` (session files), `features/channel` | `0210`–`0219` |
| [1C](1c.md) | issues, JIRA, Azure Boards | `features/{issues,jira,azure_boards}` | `0220`–`0229` |
| [1D](1d.md) | GitHub and Azure routes, PR code source | `features/{github,azure}`, `features/pr/{source,code_tools}` | `0230`–`0239` |
| [1E](1e.md) | PR part 1 | `features/pr` (ask, evidence, graph, guides, guide_run, insights, tour, models, model_routes, review_tools, start_review_tools) | `0240`–`0249` |
| [1F](1f.md) | agent runs | `yarvis-agent-cli`, `features/agent_runs` | `0250`–`0259` |
| [1G](1g.md) | agents, help, tool families of ported modules | `features/{agents,help}`, `tools.rs` of tasks, memory, projects, todos, events, alarms, google | `0260`–`0269` |
| [1H](1h.md) | web, artifacts, browser, verify | `features/{web,artifacts,browser,verify}` | `0270`–`0279` |
| [2A](2a.md) | review workspaces core | `features/review_workspaces` (service, routes, queue, kickoff, cache, progress, claude_session, drafts, review_marks) | `0300`–`0309` |
| [2B](2b.md) | review workspaces repo layer | `features/review_workspaces` (git, setup_guard, repo_commands, repo_instructions, test_commands, patch_files, definitions, agent_context, fake_agents) | `0310`–`0319` |
| [2C](2c.md) | verification | `features/review_workspaces` (verification, checklist, coverage, tripwires) | `0320`–`0329` |
| [2D](2d.md) | rereview | `features/review_workspaces` (rereview, since_review, feedback) | `0330`–`0339` |
| [2E](2e.md) | mutation testing | `features/review_workspaces` (mutation_*, mutants, mutant_copy, test_sandbox, test_repo) | `0340`–`0349` |
| [2F](2f.md) | PR part 2 and workspace poller | `features/pr` (routes, workspace, upstack, resolve_conflicts, fix_checks, tickets, review_marks), `features/workspaces/{poller,stack,tools}` | `0350`–`0359` |
| [2G](2g.md) | Telegram and the MCP endpoint | `features/{telegram,mcp_server}` | `0360`–`0369` |
| [2H](2h.md) | Claude tasks, revert investigation, scheduled tasks | `features/{claude_tasks,revert_investigation,scheduled_tasks}` | `0370`–`0379` |
| [3A](3a.md) | review prep | `features/review_prep` | `0400`–`0409` |
| [3B](3b.md) | heads-down loop | `features/heads_down` (loop, pass, pass_tools, pass_record, prompt, control, wake, hub, service, routes, config, attention) | `0410`–`0419` |
| [3C](3c.md) | heads-down policy and work streams | `features/heads_down` (policy, auto_approve, routines, merge_feedback, tools), `features/work_streams` | `0420`–`0429` |
| [3D](3d.md) | digest, WIP, reflections | `features/{digest,wip,reflections}` | `0430`–`0439` |
| [3E](3e.md) | job bodies | `features/jobs` (consolidate, agent_jobs, runners, cc_sessions, github_review_sync) | `0440`–`0449` |
| [cutover](cutover.md) | sidecar removal | the session listener, bundling, CI, docs, voice supervisors | `0500`–`0509` |
