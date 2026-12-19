# Native JavaScript worker

Offline component only. No model, graph, schema editor or desktop calls this
crate. Run **only fixed synthetic fixtures** with `make test-js-worker`;
`make lint-js-worker` checks all its targets with warnings denied.

## Contract for the trusted host

Use the [Rig worker protocol](https://docs.rs/rig-js-codemode/0.48.0-rc.2/rig_js_codemode/protocol/index.html).
The plugin also pulls in Rig and ECS, so this component doesn't import it.
Bind `Worker::spawn(absolute_packaged_path, limits.timeout)` once per
`SpawnWorker::spawn` when the single Rig stack is available. Supply the
adapter's cancellable sleep on the host executor. Forward JSON text to
`post`, poll `next` (safe to drop mid-wait), and forward `terminate`.
A start failure or EOF before ready means isolation is unavailable. Preserve
controller errors separately when mapping closure to Rig's `None`.
Use ordinary typed tools if unavailable; **never replay a partially executed
script** as fallback.

Wait for `ready`, send one `exec`, and pass every worker message through
Rig's Bridge. A call's ID starts at 1 and increments by one. Reply with the
matching `tool_reply`; success resolves to **text**, rejection throws a
catchable error. Like the browser bootstrap, the program is an async
function body with `tools` and `console`. Unlike the browser:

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
| Each JSON frame on either pipe | 128 KiB UTF-8 plus 4-byte big-endian length |
| Source, declared names | 64 KiB, 64 names of at most 128 bytes each |
| Nested calls | 32 attempts, one pending, 128-byte name, object arguments |
| Reply text or refusal | 64 KiB |
| Console | 16 messages, 4 KiB of text total |
| Final value or error plus log text | 64 KiB |
| Queues | 1 host command, 18 worker events |

Frame limits include JSON escaping. Smaller Rig limits still apply. The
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
Packaging, adapter integration and independent review must precede enablement.
