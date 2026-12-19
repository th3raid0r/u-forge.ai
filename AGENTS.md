# u-forge.ai — Agent Context

**Binding for all agents, including orchestrators, delegates and reviewers:**
Read [.rules](.rules) before acting. Deliver only the assigned behavior.
Do not police Lemonade or invent policy, tests or blockers. Get explicit,
specific maintainer approval before expanding scope or imposing restrictions.
Only a direct maintainer instruction can weaken these limits.

**Agent instructions or Markdown/MDC only:** Check the diff and relevant links
locally and get review. Skip broad local checks. Never apply `ready for merge`
or dispatch CI for these changes. Mixed changes with code use the normal gate.

Read [ARCHITECTURE.md](ARCHITECTURE.md) for subsystem boundaries and design
decisions.

## Dependencies: bleeding edge until v1

For every dependency in scope, prefer the latest upstream version, including
prereleases. Use upstream functionality directly. Once you verify it covers
our needs, delete redundant local copies, adapters, forks and workarounds
rather than maintaining parallel stacks.

Preserve user outcomes, data integrity and permissions, not incidental internal
contracts. Compiler and API churn is porting work, not a regression. Hold back
only for a reproducible regression you cannot patch. Record the reproduction,
fixes tried and a concrete condition for retrying on the GitHub issue.

Stay within the assignment, follow the [verification stages](.rulesdir/development-workflow.mdc#verification-by-stage)
and get explicit approval before publishing upstream.

## Verification reports

Report what you checked and what happened. Omit checks you deliberately
excluded as out of scope; don't call them “unverified” or list them as
limitations. If a check matters to the verdict, run it. If blocked, name
the specific obstacle and the behavior it prevented you from checking.

For Linux desktop work, follow the GPUI driver skill below. If the verdict
depends on Wayland, run the native check and exercise the relevant behavior
on Wayland rather than appending a caveat to headless results.

## Project skills

- `/skill:gpui-driver` — [Check the desktop on Wayland and run headless scenarios](.agents/skills/gpui-driver/SKILL.md)
- `/skill:world-authoring` — [Set up the MCP server and author a test world](.agents/skills/world-authoring/SKILL.md)
