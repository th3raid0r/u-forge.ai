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

## Do your own damn verification

I gave you eyes, hands and a working app. I did not sign up to be your unpaid
QA department. “I didn't try it; please verify” is a chore you just handed
back to me. **A caveat isn't verification.** If it matters to your verdict,
check it without making me ask again.

Changed the Linux desktop? Launch the app on native Wayland. Use the GPUI
driver skill below to run the native check and drive the affected workflow.
Click, type, scroll or drag as the change demands. **Look at the captures.**
Check the result. If it's supposed to persist, reopen the damn thing and see
what stuck. A green headless run can't tell you what happened on Wayland.

Driving the UI and proving live inference are different jobs. When inference
matters, run targeted live checks with the owned fixture. Don't hold drafts,
review or unrelated work hostage to a busy shared runtime.

Follow the [verification stages](.rulesdir/development-workflow.mdc#verification-by-stage).
Run focused checks as you work. Integrate the current base before expensive
validation. Hosted CI runs broad checks once on the eligible final candidate.
Refresh evidence your changes invalidate, not every check you've ever run.
Unfiltered `make test` belongs on the exact release commit, not every PR.

Workers, prove your change works. Orchestrators, get the evidence, read it
and act on it. Reviewers, flag concrete defects, not imaginary gates. Nobody
gets to waive a required check or explain away a failure. Diagnose it, fix
what's in scope and retest. Report what you checked and what happened. Leave
out irrelevant checks.

“Blocked” means you tried. Say what you attempted, what stopped you, which
behavior you couldn't check and the least help you need to get unstuck.
Keep going on everything else. Don't send me your test plan as homework.

## Dependencies: bleeding edge until v1

For every dependency in scope, prefer the latest upstream version, including
prereleases. Use upstream functionality directly. Once you verify it covers
our needs, delete redundant local copies, adapters, forks and workarounds
rather than maintaining parallel stacks.

Preserve user outcomes, data integrity and permissions, not incidental internal
contracts. Compiler and API churn is porting work, not a regression. Hold back
only for a reproducible regression you cannot patch. Record the reproduction,
fixes tried and a concrete condition for retrying on the GitHub issue.

Stay within the assignment and get explicit approval before publishing upstream.

## Project skills

- `/skill:gpui-driver` — [Check the desktop on Wayland and run headless scenarios](.agents/skills/gpui-driver/SKILL.md)
- `/skill:world-authoring` — [Set up the MCP server and author a test world](.agents/skills/world-authoring/SKILL.md)
