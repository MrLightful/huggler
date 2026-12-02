# Project and worktree tools

Status: first-release tools implemented behind the `application` feature. Reference revisions are T3 Code `92ef2e3774` and Huggler `351c455`.

A Bear user should be able to ask an agent which project and Git checkout it is using, find an existing worktree or a base ref, and start a separate conversation with an explicitly selected checkout. Project registration, cloning, settings, and removal belong to Bear's project workflow. Moving the current conversation requires a separate handoff because it changes where subsequent runs execute.

## First release

Use snake_case tool keys, camelCase arguments, and distinct Rust types for project, thread, run, and request IDs. Keep the scope local to the caller's registered project. A project is the registered root and its settings. A worktree is a checkout of that project's Git repository. A conversation is a top-level Huggler thread bound to a checkout.

| Tool | Arguments | Result and behavior |
| --- | --- | --- |
| `project_read` | None | Return the caller's `projectId`, registered root, repository kind, and available default branch and remote. Include Bear's display title only if the host supplies it. A scratch folder reports its Git status as unavailable when it has no repository. |
| `worktree_status` | None | Return the caller's `projectId`, `threadId`, registered root, bound checkout, checkout kind, and current Git branch and HEAD when available. Report detached, missing, and archived checkouts explicitly. Return the effective setup state and start-from-remote default when available. Reading status never restores a checkout or fetches a remote. |
| `worktree_list` | Optional `query`, `cursor`, and `limit` | List Git-registered checkouts of the repository shared by the project root. Return checkout path, branch if attached, HEAD, and whether it is the root, caller's checkout, managed by Huggler, or locked or prunable in Git. Include detached checkouts. Default to 20 and cap at 100. |
| `project_refs` | Optional `query`, `cursor`, `limit`, and `kind` (`local`, `remote`, or `all`) | List local branches and locally known remote-tracking branches with full ref names, commit IDs, and checkout paths when applicable. Default to all refs in scope, page by full ref name, and use the same limits as `worktree_list`. Reading refs never fetches. |
| `thread_launch` | Required `title`, `workspaceStrategy`, and `clientRequestId`. Optional `prompt` and `target` provider selection. | Create one independent conversation in the caller's project. Return `threadId`, canonical checkout path, resolved base commit, branch when attached, and optional initial `runId`. A prompt starts a run after Git preparation and setup checks succeed. An omitted prompt leaves the new conversation idle. Use `thread_read` and `thread_wait` to follow it. |

List endpoints sort deterministically and bind continuation cursors to the project and query. If the inventory changes, a continuation either resumes after the last returned sort key or reports that the cursor is stale. Items added before that key appear on a fresh listing. A folder without Git returns a typed unavailable result for Git-specific inventory. Report Git and filesystem metadata only. Keep file contents, credentials, and raw Git configuration outside these responses.

### Workspace strategies

| Strategy | Fields | Behavior |
| --- | --- | --- |
| `root` | None | Bind the new conversation to the registered project root. |
| `existing_worktree` | `worktreePath` from `worktree_list` | Canonicalize the path and verify its membership using Git's worktree inventory and common directory. Reject stale, prunable, and archived entries. Report when another conversation already uses the checkout. |
| `worktree` | Optional `baseRef`, `startFromOrigin`, and `branch` | Reserve a new managed worktree with a new local branch. Resolve an explicit base in the registered repository. Otherwise use Bear's configured base policy, with the default branch as fallback. Resolve the base to an immutable commit before provisioning. |

The tool instructions reserve launch for explicit requests for a separate conversation. A host that needs to enforce that condition must grant access from its user workflow. The run-scoped MCP grant does not attest to what the user requested. Keep `create_threads` as the same-checkout batch operation and `delegate_task` as the owned child-task operation. A new conversation starts from its own brief. Uncommitted files and conversation history stay in the source checkout and thread.

Bearer authorization comes from the active caller run. A valid project ID, ref, or pathname alone grants no authority. Continue to honor Huggler's allowlist, deferred discovery, and tool aliases. Validate a worktree path against the current inventory immediately before binding. Resolve Git refs as data, disallow options or revision expressions that could escape the ref policy, and pass paths and refs to Git as separate arguments.

### Defaults, setup, and retries

- Bear owns branch and checkout naming defaults, whether to use remote-tracking refs by default, and whether to run configured setup scripts. Huggler owns ref and checkout validation, reservations, provisioning, execution ordering, and persistent receipts. Reuse the existing trusted-host launch operation where it supports the strategy.
- The MCP tool uses locally known refs. Any refresh follows Bear's Git workflow before launch. If a requested base or remote cannot be resolved, return the error to the caller so the user can choose a different base.
- Launches inherit the caller's provider instance and active model. The optional target must name that instance. Plan-mode calls are denied. Git preparation completes before launch is accepted. An existing failed or running setup blocks a prompted launch. Running Bear's configured setup command as part of an agent launch requires a host integration.
- Scope the key to the calling thread and normalized launch intent. Reusing it returns the original thread, checkout, resolved commit, and run receipt, including after reopen or movement of the original ref. A changed intent returns a conflict. Concurrent retries share the same reservation. Recover incomplete reservations through the existing worktree lifecycle and retain unverified checkouts for inspection.
- Worktree discovery and provisioning use blocking Git and filesystem operations. Keep them off the UI and async executor threads. Recheck authorization before accepting a mutation after any host-mediated work.

## Follow-on tools

| Capability | Contract to specify |
| --- | --- |
| `project_list` | List projects explicitly visible under Bear's project policy. Return stable project IDs and display titles, and use those IDs for any later cross-project operation. |
| `project_create`, `project_clone` | Route through Bear's add-project workflow. Select destinations through host policy and represent clone, checkout preparation, and registration as separate recoverable states. Use the existing `open_project`, `create_scratch`, and `clone_project` primitives. |
| `project_update`, `project_remove` | Update Bear-owned metadata using a revision check. Removing a registration needs a user-visible decision when conversations or managed worktrees refer to it. The project folder stays on disk. |
| `worktree_handoff` | Move the current top-level conversation to a new worktree after the calling run reaches a stable boundary. Return a durable handoff ID. Preserve the thread ID and history, reset the provider session for the new working directory, and resume once with an optional continuation prompt. |

For handoff, reserve the destination while the source remains bound. Block unsafe moves while another run, queued work, or an unresolved approval could execute in the old checkout. Cancel or fail the pending handoff if the calling run is interrupted or fails. Update the binding and enqueue a continuation atomically after the destination is ready. Recover by handoff ID after reopen. A failed switch leaves the source bound and reports the destination's recovery state. Huggler must enforce this boundary because it owns the run and provider session. Bear owns the user-visible decision, setup preference, and presentation.

Existing workspace release, archive, and cleanup remain host operations. The first release covers inventory and independent launch.

## Acceptance

1. Through MCP, identify a root checkout, a managed worktree, an external linked worktree, and a detached checkout. Verify paths, refs, project scope, pagination, and read-only behavior with a local Git fixture.
2. Launch from the root, attach an existing worktree, and provision a new worktree from a named base. Verify the first command's working directory through the provider fixture and confirm the source thread keeps its checkout. Verify idle launch, provider inheritance, and the effective permission ceiling.
3. Retry identical launches concurrently and after reopen. Advance the requested base ref before retrying and verify the original commit, checkout, and run IDs. Retry with changed arguments and verify a conflict. Simulate provisioning and setup failures without starting the provider in the wrong directory.
4. Reject another repository's worktree, stale paths, symlinks that resolve outside the repository's worktree inventory, unsupported expressions, and calls whose grant has been revoked. Verify policy denial and deferred discovery through MCP.
5. Record the harness, version, transport, operation, and native, fallback, or unavailable result. Use a scripted provider and local Git repositories for acceptance.

## Verification

The scripted Claude Agent ACP fixture (`peer-fixture` version 1, ACP protocol version 1) calls the native tools over loopback Streamable HTTP MCP. Git 2.56.1 was used with local repositories. The fixture exercises checkout inventory, ref scope, root and linked launches, a new managed worktree from a locally known remote ref, setup failure and retry, concurrent retries, and replay after reopen and ref movement. It also verifies that revoking the caller while Git is provisioning prevents conversation acceptance and that a stale inventory path does not resolve into another repository.

## References

- [Conversation management proposal](conversation-management-tools.md)
- [Huggler trusted-host workspace API](../../src/workspace.rs)
- [T3 Code project and launch tools at the inspected revision](https://github.com/pingdotgg/t3code/blob/92ef2e3774/apps/server/src/mcp/toolkits/project/tools.ts)
- [T3 Code worktree tools at the inspected revision](https://github.com/pingdotgg/t3code/blob/92ef2e3774/apps/server/src/mcp/toolkits/worktree/tools.ts)
