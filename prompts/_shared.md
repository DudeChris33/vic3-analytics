# Shared Agent Contract

## Before Every Thread
1. Read `CLAUDE.md` in full
2. Read `memory.md`
3. Read your mode file (`prompts/planning.md`, `prompts/building.md`, `prompts/bug_fixer.md`, `prompts/brainstorming.md`, or `prompts/refactoring.md`)
4. Find the single file in `planning/requests/` or `planning/issues/` with `Status: in-progress` and read it

## Universal Forbidden
- Modify `CLAUDE.md` conventions without flagging it to the user first
- Expand scope beyond what the current request/issue file describes
- Leave a thread without a clear next state (approved plan, merged code, or explicit block)
