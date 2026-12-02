# Conversation management tools

Status: first release implemented. Follow-on capabilities are proposed. Reference revisions: T3 Code `92ef2e3774` and Huggler `cb4db30`.

A Bear user should be able to ask an agent to find a conversation in the current project, inspect its history, wait for a specific run, or rename the current conversation. The agent should be able to follow a conversation created with `create_threads` by using the returned thread and run IDs.

## First release

Add four built-in Huggler MCP tools. Use snake_case for tool keys and camelCase for serialized arguments. Reuse the existing `thread_list`, `thread_send`, `thread_interrupt`, `pending_request`, and `create_threads` contracts. Bear can enable the new keys through its tool policy and use its existing navigation for returned thread IDs.

| Tool | Arguments | Result and behavior |
| --- | --- | --- |
| `thread_read` | Optional `threadId` (defaults to caller), `view` (`messages` by default or `activity`), `cursor`, `limit`; optional `messageId` and `textOffset` for reading a message body | Return the thread ID, title, latest run summary, requested page, and `nextCursor` when there is another page. Use newest-first history and Huggler's existing cursor invalidation rules. Default to 20 items and cap at 100. Message-body reads return up to 8 KiB of UTF-8 with a continuation offset on a character boundary. |
| `thread_search` | Required nonblank `query`; optional `limit` | Search authorized conversations in the caller's project. Match titles first, then saved user and assistant message text using Huggler's literal search semantics. Return one result per thread with `threadId`, title, match source, and a bounded snippet and message ID for message matches. Sort each group by newest match, with thread ID as the tie breaker. Default to 20 results and cap at 50. |
| `thread_wait` | Required `threadId`; optional `runId`, `timeoutMs` | Resolve an omitted run ID to the latest run once. Return immediately for a thread with no runs or for a terminal run. Otherwise return when that run settles, needs human input, or times out. Return the resolved run ID and status with outcome `idle`, `terminal`, `needs_input`, or `timed_out`. Default to 30 seconds and cap at 45 seconds. Reject a wait on the calling run. |
| `thread_update` | `action: "rename"`, `title`, `expectedRevision`, `clientRequestId`; optional `threadId` (defaults to caller) | Rename the current conversation using the existing title validation and revision check. Return the resulting title and revision. Include the title revision in `thread_read`. A revision mismatch returns a conflict so the agent can reread before deciding whether to retry. |

For paged reads, cap the serialized response at 64 KiB and return a continuation for omitted data. Return an explicit stale-cursor error and allow the caller to restart from the first page. Bind cursors and message-body reads to the target thread and view. Reject mismatched IDs and invalid offsets. Keep activity bounded to displayable tool and run summaries. Use displayable activity summaries and attachment captions and filenames. Search and message reads use the caption of an attached message. The activity view lists each run on the page containing its newest message and uses the history cursor to continue an oversized run summary.

## Authority and consistency

- Resolve the caller from the active MCP run on every invocation. For read, search, and wait, allow the current thread, independent peers in its project, and delegated children owned by the caller. Apply the same project scope to search candidates before matching or ranking. Search returns top-level conversations only. Return the same target error for unknown and inaccessible IDs. Launching or sending to a peer grants the recipient only its own run-scoped credentials.
- Gate all four tools through the existing allowlist and deferred discovery. A deferred tool becomes callable through `tool_search`. Keep existing tool aliases and bind policy checks to built-in keys.
- Scope rename to the caller's thread. Validate and apply the revision check atomically with the receipt. Replay the receipt for the same caller thread and request key with identical arguments. Reject reuse with different arguments. Emit the existing title-change notification once so Bear updates through its normal conversation feed.
- Reading and waiting observe state. Keep delegated-result acknowledgement on `task_status` so opening a history page cannot suppress a delegated completion notification.
- Make wait event-driven. Subscribe before reading state, release storage locks while waiting, and recheck caller authority before returning. Timeout, client disconnect, and authorization revocation release the observer without changing the target run or queue. A pending approval is reported as a status and handled through the existing human workflow.

## Ownership and follow-on parity

Huggler owns transcript access, target authorization, queue transitions, attachment claims, and run state. Reuse its history and activity queries, title compare-and-set, and runtime notifications. Bear owns user-facing tool policy, conversation links, sidebar organization, and model-selection workflows.

| Capability | Proposed follow-on |
| --- | --- |
| Queue management | Add `thread_queue` list/read and current-thread edit/cancel through the runtime's existing queued-run actions. Require the exact queued run ID and reject writes once dispatch claims the run. Consider reorder and promotion to steering after defining atomic queue transitions and provider fallback behavior. |
| Organize and configure | Let Bear define pin, snooze, unread, archive and settle behavior. Model/provider changes and title regeneration should use the same host workflow as the composer. |
| Context transfer | Define `thread_transfer` fork from a completed run using Huggler's existing fork history. Specify permissions and provenance before adding merge-back. |
| Attachments and structured results | Use thread-scoped staged uploads with destination ownership and retry semantics. Treat structured output as a separate run contract with schema validation and persistent results. |
| Workspace-aware launch | Specify an independent launch separately. Keep `create_threads` as the same-checkout batch entry point. |

## Acceptance

1. Through MCP, create an independent peer with a first prompt, find it by title, wait on its run ID, and retrieve its reply through `thread_read`. Use an existing recorded provider fixture and reopen the runtime to verify history and rename persistence.
2. Seed conversations in two projects, an owned child, and another caller's child. Verify that search snippets, direct reads, waits, and message IDs respect the access rules. Verify deferred discovery, tool denial by policy, and revocation during wait.
3. Page through messages and activity with long UTF-8 text. Verify continuation, stale-cursor recovery, bounded results, and that reading a delegated result preserves its pending completion notification.
4. Cover idle, failed, cancelled, approval-blocked, timed-out, and completed runs. Queue another run while waiting and verify that the observer stays on its original run. Verify that dropping the observer leaves the target running.
5. Race an agent rename with a Bear rename. Only the caller holding the current title revision can change it. An identical retry returns the original receipt without emitting another notification. Verify the title updates through Bear's normal conversation feed.
6. Record the harness, version, MCP transport, operation, and whether each verified behavior is native, a fallback, or unavailable.

## Verification

The scripted Claude Agent ACP fixture (`peer-fixture` version 1, ACP protocol version 1) calls the native Huggler tools over loopback Streamable HTTP MCP. It covers discovery and policy, title and message search, history and activity paging, attachment captions, idle and approval-blocked waits, timeouts, rename retries, and reopen persistence. Live-provider and desktop verification are still pending.

## References

- [Current agent tool catalog](../content/docs/reference/agent-tools.mdx)
- [Huggler runtime APIs](../../src/runtime.rs)
- [T3 Code cross-thread tools at the inspected revision](https://github.com/pingdotgg/t3code/blob/92ef2e3774/apps/server/src/mcp/toolkits/orchestrator/tools.ts)
- [T3 Code thread management at the inspected revision](https://github.com/pingdotgg/t3code/blob/92ef2e3774/apps/server/src/mcp/toolkits/thread/tools.ts)
