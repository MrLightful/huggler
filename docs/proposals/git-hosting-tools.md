# Git hosting tools

Status: first-release Huggler tools implemented. Bear credential wiring is pending. Reference revisions are T3 Code `92ef2e3774` and Huggler `2f0f3d5`. Huggler's GitHub exact-number lookup exists on branch revision `5f8808f`.

A Bear user should be able to ask an agent to find the pull request for a branch, read a specific pull request or issue, and see which checks ran on the pull request's head commit. Agents should use the service account and repository bindings selected by the host.

## First release

Expose read-only GitHub tools through Huggler's run-scoped MCP server with the `application` feature. Use typed Rust IDs for repository bindings, pull requests, issues, and commit IDs. Keep tool keys in snake_case and arguments in camelCase.

| Tool | Arguments | Result and behavior |
| --- | --- | --- |
| `repository_list` | None | Return the caller project's eligible repository bindings with their IDs, driver, and repository names. A binding can be present before its host credentials are configured. |
| `pull_request_read` | Positive `number` and optional `bindingId` | Look up the exact pull request. Return its number, title, URL, state, draft flag, author, bounded body, base and head refs, head repository and commit, and available review or merge status. A closed or merged pull request remains readable. Missing data remains unknown. |
| `pull_request_list` | Optional `bindingId`, `state`, `headBranch`, `headOwner`, `baseBranch`, `cursor`, and `limit` | Return paged summaries with open as the default state. Match branch names literally. If branches with the same name exist in multiple forks, include the head repository so the caller can choose the intended PR. |
| `pull_request_checks` | Positive `number`, optional `bindingId`, `expectedHeadCommit`, `cursor`, and `limit` | Resolve the PR and inspect checks for its exact head commit. Return the resolved commit, check name, state or conclusion, optional details URL, and a cursor. If the expected head differs, return a conflict. Report unavailable check data explicitly when permissions or fork visibility prevent inspection. |
| `issue_read` | Positive `number` and optional `bindingId` | Return the exact GitHub issue, including title, URL, state, author, bounded body, and labels. A PR backed by the same GitHub issues API is excluded from issue lookup. |
| `issue_list` | Optional `bindingId`, `state`, `cursor`, and `limit` | Return paged issue summaries, open by default. Filter out pull requests and handle pages containing only pull requests without losing the service continuation. |

An omitted `bindingId` selects the sole eligible binding or a host-selected default. Otherwise return an ambiguity error and direct the caller to `repository_list`. An unbound project returns a missing-binding result. Full URLs in results are for navigation. Inputs select repositories by binding ID and items by number.

Lists default to 20 results and cap at 50. Bind cursors to the tool, binding, query, and resolved head when applicable. Treat provider pagination as best effort when the remote list changes. Use provider page tokens or validated page numbers. The HTTP client constructs follow-up requests against the bound origin. Cap returned title and body text by UTF-8 bytes and mark truncated fields. For checks, distinguish pending, failed, successful, skipped, and unknown. An empty check list records the absence of returned checks, while unavailable records why the list could not be obtained.

## Ownership and authorization

- Bear owns repository selection, account sign-in, credential storage, and the decision to enable a tool. Resolve credentials through a trusted host service scoped to the persisted binding. Do not accept credentials, origins, repository paths, or arbitrary request URLs from tool arguments. Avoid a shell fallback to the user's global `gh` session.
- Huggler derives the project from the active caller run, validates binding ownership before requesting credentials, and rechecks run authority before returning remote data. Use existing allowlists, deferred discovery, and tool aliases. Keep credentials out of MCP responses, receipts, errors, and transcripts.
- Reuse the origin-bound repository HTTP client, including its redirect policy and time and size bounds. Treat vendor-returned bodies, titles, links, and check names as data. Expose structured fields without interpreting remote text as tool instructions.
- Reuse the exact-number GitHub client at `5f8808f` when it is available in the implementation base. That revision adds a Rust client method and a fixture. Agent access still needs MCP routing and host credential resolution. The existing generic `list` and `checks` methods are starting points for paginated and typed projections.
- Preserve existing host support for other repository providers. For a bound provider without a first-release implementation, return an unsupported result. Report login required, binding or item unavailable, rate limiting, stale head, and transient transport failures distinctly. List and read calls create no thread links, watches, or external writes.

## Follow-on parity

| Capability | Contract to specify |
| --- | --- |
| Thread links and watches | Add list, link, and unlink tools for the caller's conversation using existing persisted repository links. A watch requires host support for polling or webhooks. Reuse Huggler's watch revisions and deduplicated delivery. |
| PR comments, reviews, creation, and updates | Use the host's external-write policy. Preview the target repository, PR number, and intended action before approval. For review comments, bind approval to the exact head commit and line context. Persist accepted intent and distinguish confirmed delivery from uncertain delivery before retrying. |
| PR merge and queue | Check the approved head again immediately before submission and use the provider's head precondition where available. Report direct merge, queued merge, and inability to enforce the approved head distinctly. |
| Issue writes | Add create, comment, and state changes through the same host external-write policy. Dedicated issue trackers can define their own binding and identifier mapping. |
| CI logs and reruns | Add bounded, redacted log excerpts from the selected check run. Define reruns as separate external writes. |
| Other Git hosts | Map capability availability per driver. Preserve vendor status and review semantics when a common result cannot represent them accurately. |

## Acceptance

1. Use a recorded GitHub HTTP fixture and scripted ACP caller over Streamable HTTP MCP. Find a PR by exact number and branch, fetch a closed PR, read an issue, and page through fixtures containing PRs and issues. Exercise identical branch names in two forks and closed versus merged filters.
2. Bind multiple repositories and show that the agent can discover and select an eligible binding. Verify ambiguity, missing credentials, and identical error behavior for unknown and out-of-project bindings. Confirm denied or deferred tools cannot execute before discovery allows them.
3. Verify that redirects and arbitrary origins cannot receive credentials. Revoke the caller while a fixture response is pending and verify that the tool withholds the response. Confirm that reads produce no external writes, links, or watches.
4. Verify that checks use the resolved PR head, including when the base and head repositories differ. Cover missing checks, unavailable fork data, stale head, multi-page results, and rate limiting. Ensure large text is bounded and continuation requests stay on the configured origin.
5. Record the harness, version, transport, operation, and whether the result is native, a fallback, or unavailable.

## Verification

Scripted Claude Agent ACP fixture `peer-fixture` version 1, protocol version 1, invoking the native Huggler tools over loopback Streamable HTTP MCP. A local HTTP fixture supplies GitHub GraphQL responses and REST pages. The fixture covers exact PR and issue reads, branch and state filters, fork checks, empty check lists, head conflicts, empty filtered pages, partial GraphQL data, missing repositories, direct verification of redirect rejection, both primary and secondary rate limiting, credential scope, and grant revocation. No live GitHub account is required.

## References

- [Huggler repository client and watch APIs](../../src/repository.rs)
- [GitHub exact-number PR lookup revision](https://github.com/MrLightful/huggler/commit/5f8808f)
- [T3 Code pull request tools at the inspected revision](https://github.com/pingdotgg/t3code/blob/92ef2e3774/apps/server/src/mcp/toolkits/pullRequests/tools.ts)
- [T3 Code issue tools at the inspected revision](https://github.com/pingdotgg/t3code/blob/92ef2e3774/apps/server/src/mcp/toolkits/issues/tools.ts)
- [GitHub REST pull request endpoints](https://docs.github.com/en/rest/pulls/pulls)
- [GitHub REST check run endpoints](https://docs.github.com/en/rest/checks/runs)
