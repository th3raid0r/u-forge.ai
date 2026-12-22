# Native JavaScript worker

The [ordinary Assistant host](../u-forge-agent/src/tools/code_mode.rs)
uses this component on supported installations. Run fixed synthetic fixtures
with `make test-js-worker` and the full offline tool loop with
`make test-rig-code-mode`. `make lint-js-worker` checks all worker targets.

## Contract for the trusted host

The [Rig worker protocol](https://docs.rs/rig-js-codemode/0.48.0-rc.2/rig_js_codemode/protocol/index.html)
is driven directly by Rig's Bridge in the agent, not by a second ECS
application. Keep the spawning thread alive through termination and reap:
Linux parent-death notification is bound to that thread. A start failure
or EOF before ready means isolation is unavailable. Offer ordinary typed
tools only in optional mode; **never replay a partially executed script** as fallback.

Wait for `ready`, send one `exec`, and pass every worker message through
Rig's Bridge. A call's ID starts at 1 and increments by one. Reply with the
matching `tool_reply`; success resolves to **text**, rejection throws a
catchable error. Like the browser bootstrap, the program is an async
function body with `tools` and `console`. Each native invocation also gets
[the `graph` API](../../ARCHITECTURE.md#script-graph-api) for structured
values. It calls the same tools and decodes their JSON replies in the worker;
plain search text stays on `tools`. Local [help](src/help.js) enumerates
the graph bindings and names from `exec.tools`. Use `return help()` to list,
`return help('relationship')` to search or `return help('graph.related')`
to inspect. Add details and examples there when adding a binding. Discovery
doesn't dispatch host calls. Unlike the browser:

- A native call blocks only the helper until its reply. Even `Promise.all`
  serializes; a second call must not supply the first call's answer.
- **All names, including undeclared names, reach the host for refusal.**
  The list in `exec` is not a capability. Set Rig's max in flight to 1.
  Validate names, arguments, caller, view, permission and cancellation again
  in the trusted dispatcher. No ontology writes. Keep mutation slots and
  receipts there. Record each outcome even if the script catches a refusal,
  neglects an await, times out or fails later. Killing the helper doesn't
  cancel storage or undo commits.
- Errors are deliberately generic. An unresolved promise with no runnable
  jobs fails. Treat logs, results and requests as untrusted, not as
  authorization or proof of commit. Do not copy raw logs into history.

## Limits per invocation

| Resource | Ceiling |
| --- | --- |
| Wall time including setup and host waits | smaller of requested timeout and 5 s |
| Kernel hard CPU, address space, stack | 2 CPU seconds, 96 MiB, 2 MiB |
| QuickJS memory, JS stack setting | 8 MiB, 512 KiB |
| Each JSON frame on either pipe | 8 MiB UTF-8 plus 4-byte big-endian length |
| Source, declared names | 64 KiB UTF-8 per body, 64 names of at most 128 bytes each |
| Host calls | 1,000 attempts, one pending, 128-byte name, object arguments |
| Console | 16 messages, 4 KiB of text total |
| Queues | 1 host command, 18 worker events |

The Assistant counts at most 32 search and mutation attempts **combined**
within those 1,000 calls, including invalid arguments, and at most 8 committed
writes. Local reads (including viewpoint and paging) use only the larger
allowance. Nested macros run in the same worker and share all of the caller's
execution limits; their source isn't added to the caller's source length.

Frame limits include JSON escaping. The
controller checks lengths before allocating inbound frames. The host must
bound graph work, concurrency, and reply construction **before** serialization.
Abrupt exits, including a kernel kill, can surface simply as `Gone`; no
native diagnostics or exception payloads are forwarded.

## Platform and trust

Linux x86-64 only, with seccomp filters and `close_range(CLOEXEC)` (Linux
5.11+). Use a trusted, immutable helper and loader; absolute paths alone
don't establish provenance. No PATH lookup, shell, environment, application
handles or service. The controller sets no-new-privileges and parent-death
SIGKILL before exec. During trusted startup QuickJS seeds itself from the OS.
Before reading any input the helper closes everything except the two pipe
ends, disables dumps, sets limits and installs a default-EPERM syscall
allowlist (see [sandbox.rs](src/sandbox.rs)). No opens, sockets, process
creation, exec, signalling, module loader or host APIs beyond messages.
Memory management, clocks, random JS values and timing side channels remain;
this is not a VM or a defense against kernel bugs.

One fresh process and two host threads per invocation. The monitor owns
kill and wait independently of blocking pipe IO and executor polling.
Termination and Drop join both threads. The deadline isn't a real-time
guarantee against an unschedulable host or stalled trusted OS exec.
The standalone helper adds a C build for QuickJS; five external lock
entries (rquickjs, core, sys, relative-path and seccompiler), no second Rig.
Local Linux debug build without debug info: about 3 MiB for the helper;
not a release package size or a production throughput measurement.
Keep independent review and installed-helper checks as release prerequisites.
