# Tool schema snapshots

The name, description and input JSON Schema of every tool the Bun sidecar offered
a model. The server's schema snapshot tests compare against these files.

Taken from the sidecar at commit `35ab398a363c36f2e7b45f4620745f2b48023d86`.

Each file is `{ "<toolName>": { "description", "inputSchema" } }`. Tools are sorted
by name. Keys inside a schema keep the order the sidecar sent them in.

## How they were generated

A one-off Bun script that read the sidecar. The paths below are in the commit
above, not in today's tree. To regenerate from that commit:

- Build each family of `builtinToolFamilies` (`sidecar/src/chat/builtinTools.ts`)
  with an undefined db and memory service and `config: { secrets: {} }`.
- Build `buildMetaTools`, `buildPassTools` (with `alwaysOn: true`),
  `buildPrCodeTools` and `buildSubmitTool` (private to `pr/tour.ts`, so export it
  for the run) the same way.
- For each tool, take `description` and `await asSchema(tool.inputSchema).jsonSchema`.
  This is what the AI SDK hands the provider.
- For `mcpServer.json`, connect an in-memory MCP client to `createYarvisMcpServer`
  with a workspace (including `addWorktree`) and question deps, then `listTools`.
- `channelRelay.json` is the literal tool in `channel/relay.ts`.

## Files

`<family>.json` holds a built-in family as a chat turn at the app gets it, with
remote control off. The other files are:

| File | Tools |
| --- | --- |
| `meta.json` | `search_tools`, `mount_tools`, `unmount_tools`. `search_tools` takes a `category` and `mount_tools` mentions related tools, which the sidecar's didn't |
| `headsDownPass.json` | Heads-down pass tools. `create_routine` is only there with always-on. `ask_user` takes `post`, which the sidecar's didn't |
| `prCode.json` | PR code reading tools (PR tour and PR ask), GitHub source |
| `prTour.json` | `submit_tour` |
| `mcpServer.json` | Served over MCP to Claude Code sessions, not through the AI SDK. The optional `purpose` property was added to this file by hand after the snapshot |
| `channelRelay.json` | The channel relay's MCP tool |

`ask_user` is in `questions.json`, `headsDownPass.json` and `mcpServer.json`, with a
different definition in each place it differs.

Changed in `mcpServer.json` since the snapshot, so it now records the server's own
tools: `ask_user` takes `wait`, `list_questions`, `review_changes` and
`answer_finding` were added, and `link_pull_request` says what happens to the report.

## Variants

A `<family>.<variant>.json` file holds the whole family as composed for that case.

| File | When | Differs in |
| --- | --- | --- |
| `workspaces.remoteControl.json` | Remote control on | Four descriptions |
| `jira.remoteControl.json` | Remote control on | `jira_start_work_on_issue` description |
| `artifacts.unattended.json` | Heads-down pass or specialist run | Three descriptions |
| `workStreams.unattended.json` | Heads-down pass | Two descriptions |
| `alarms.unattended.json` | Heads-down pass | No `set_alarm` or `cancel_alarm` |
| `scheduledTasks.headsDownPass.json` | A heads-down pass itself, not a task it scheduled | `schedule_task` also takes `wakePass` |
| `prCode.azure.json` | Azure DevOps PR | `search_code` description |

The `questions` family is empty when the user can't answer from the app: Telegram,
heads-down passes and delegated runs.

## Not in these files

- **`callReason`.** A tool that needs approval has this added to its schema at
  runtime (`features/mcp/call_reason.rs`). It applies only when the root is
  `type: "object"` with no `callReason` property of its own. The field is appended
  to `properties` and `required`:

  ```json
  {
    "type": "string",
    "minLength": 1,
    "maxLength": 300,
    "description": "Why you are making this call, in one short sentence, tied to what the user asked. It needs their approval, and they see this before deciding."
  }
  ```

- **Third-party MCP tools.** Their schemas come from whatever servers the user connected.
- **Structured output schemas** (`llm/decision.ts` and similar). They are not tools.
