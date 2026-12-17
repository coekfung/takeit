# AGENTS.md

## Response style

- Keep answers short, direct, and technical.
- State what changed and what you validated when relevant.
- No filler text.

## Code rules

- Keep edits minimal and localized. This includes comments and abstraction layers.
- Avoid unnecessary defensive code and overengineering. Add tests only for a concrete requirement or regression.
- Preserve each touched file’s existing formatting style.
- Ask before removing functionality or behavior that appears intentional.
- Keep `README.md` entries concise and user-facing, with no implementation details, edge cases, or error handling.
- Don't write a helper that doesn't make its callers simpler than the code it wraps.
- After `cargo add`, shorten the version requirement to the compatible release series (e.g. `serde = "1"` or `sysinfo = "0.39"`), keeping a more specific minimum when required.

## Git safety

- Follow [conventional commit](https://www.conventionalcommits.org/en/v1.0.0/) for general commit message format.
- Review recent git history before writing a commit message so you can follow the repository's existing commit message convention.
- Never commit unless the user asks.
- Stage only files changed in the current task.
- Do not use broad staging or destructive commands such as `git add .`, `git add -A`, `git reset --hard`, `git checkout .`, `git stash`, or `git clean -fd` unless explicitly requested.
- If unrelated changes are present, leave them untouched.

