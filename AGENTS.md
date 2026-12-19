# u-forge.ai — Agent Context

Start with [.rules](.rules) for repository-specific constraints and task routing.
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

## Project skills

- `/skill:gpui-driver` — [Check the desktop headlessly or capture Wayland chrome](.agents/skills/gpui-driver/SKILL.md)
- `/skill:world-authoring` — [Set up the MCP server and author a test world](.agents/skills/world-authoring/SKILL.md)
