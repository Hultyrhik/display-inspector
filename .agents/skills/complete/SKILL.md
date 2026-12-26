---
name: complete
description: Automatically picks the next task in priority order, resumes any unfinished work, and executes it directly in a single session with disk checkpoints.
---

# Priority Task Completion Protocol (`/complete`)

When the user runs `/complete` without specifying a task, automatically find, resume, and finish the next highest-priority task directly in the current session without losing progress on errors, interruptions, or timeouts.

If a task is specified (e.g., `/complete 006`), execute that task.

## CRITICAL: Single-Agent Execution Only
- **Do NOT use Swarm or Subagents:** Never invoke `swarm`, `/swarm`, `invoke_subagent`, `define_subagent`, or `run_workflow`. Execute all file reads, analysis, edits, and checks directly in this session.
- **Work in Small Batches:** Process files and subtasks sequentially in small, focused batches. Checkpoint to disk after each step so nothing is lost if an error or timeout occurs.

## 1. Recovery & Task Selection (Run First)
1. **Check for Unfinished Work:**
   - Ensure `.agents/tmp/` exists (`mkdir -p .agents/tmp`).
   - Inspect `.agents/tmp/complete-state.md`, any `.agents/tmp/notes-*.md` files, and `git status` / `git diff --stat`.
   - **If `.agents/tmp/complete-state.md` exists:**
     - If no specific task was requested (or it matches the saved task), **resume immediately** from the saved state.
     - Read `.agents/tmp/complete-state.md` and `.agents/tmp/notes-*.md` first instead of re-reading raw files already analyzed.
     - Cross-check `git status` / `git diff` against the recorded `Modified Files` and `Completed Steps` to verify nothing was left half-edited.
     - If an `Errors / Blockers` section is present, inspect it first so you resolve or bypass the previous failure instead of repeating it.
     - If the user explicitly requested a *different* task while unfinished state exists, inform the user and confirm before overwriting `.agents/tmp/complete-state.md`.
2. **Pick Next Priority Task (when no state exists):**
   - Read `docs/plan/README.md` under `Предстоящие задачи (Coming Tasks)`.
   - Select the single highest-priority uncompleted (`Not finished`) task: `Наивысший` > `Критический` > `Высокий` > `Средний`, breaking ties by lowest task number (`№`) **whose listed `Зависимости` (dependencies) are all `Finished`**.
   - Read the corresponding task specification in `docs/plan/items/item-*.md` (and `docs/architecture/` once Task `002` is finished, so every implementation follows the project ADRs (Architecture Decision Record — запись об архитектурном решении)).
3. **Initialize State File:**
   - Before making any edits or running builds/tests, create `.agents/tmp/complete-state.md` using the template below.

## 2. Mandatory Checkpoints (Zero Lost Work)
- **Save Findings to Disk Immediately:** After analyzing a batch of files or completing a subtask, write detailed findings, file paths, symbol names, and decisions to `.agents/tmp/notes-<subtask-id>.md`—never rely solely on chat context.
- **Update Master State Continuously:** Update `.agents/tmp/complete-state.md` after every completed step, file edit, or test run, and **before** any long-running or risky command (e.g., `docker compose`, full test suite).
- **State File Template (`.agents/tmp/complete-state.md`):**
  ```markdown
  # Complete State
  - **Task:** <ID and title, e.g. 003 - ...>
  - **Task Doc:** <path to docs/plan/items/item-*.md>
  - **Status:** in_progress | blocked | errored
  - **Last Updated:** <YYYY-MM-DD HH:MM>

  ## Checklist
  - [x] Step 1 ...
  - [ ] Step 2 ... (CURRENT)

  ## Modified / Created Files
  - `path/to/file` — brief summary of change

  ## Verification Results
  - `<command>` — PASS / FAIL (brief output)

  ## Errors / Blockers (if any)
  - **Step:** ...
  - **Command / Action:** ...
  - **Error:** exact error message / exit code
  - **Suspected Cause / Next Action:** ...

  ## Notes Index
  - `.agents/tmp/notes-<id>.md` — what it covers

  ## Exact Next Step
  <Clear, actionable instruction for resuming in a fresh chat>
  ```

## 3. Error & Interruption Handling (Safe Handoff to New Chat)
If you encounter an error you cannot resolve after a focused debugging attempt, a missing prerequisite/credential/environment blocker, or context/session limits:
1. **Do NOT discard or clean up `.agents/tmp/`:** Keep `.agents/tmp/complete-state.md` and all `.agents/tmp/notes-*.md` intact.
2. **Persist Full Error State:** Immediately update `.agents/tmp/complete-state.md`:
   - Set `Status` to `errored` or `blocked`.
   - Mark all finished steps `[x]` and the failing step `[ ]`.
   - Record all modified/created files and any partial work or workarounds tried in `notes-*.md`.
   - Fill in `Errors / Blockers` with the exact command, exit code, error message, and suspected root cause.
   - Write a concrete `Exact Next Step` so a new chat can pick up without repeating completed work.
3. **Verify Working Tree State:** Run `git status` so you accurately report which files are modified or untracked. Do not leave silent half-baked edits undocumented.
4. **Provide a Concise Handoff Summary to the User:**
   - Task ID & title
   - What is already done and verified
   - Exact error/blocker encountered
   - Confirmation that progress is saved in `.agents/tmp/complete-state.md`
   - Tell the user they can start a new chat and run `/complete` to resume automatically from the saved checkpoint.

## 4. Completion & Cleanup
Only when the task is 100% finished and all relevant checks/tests pass:
1. **Run Full Pre-Commit Quality Checks (Mandatory):** Before declaring the task complete, run the repository's full quality check suite so `git commit` pre-commit hooks and CI will not fail:
   - If `./scripts/check.sh` exists (Task `003`+): run `./scripts/check.sh` (covers `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets --all-features`, shell/config linters, and doc/link checks).
   - If `Cargo.toml` exists but `./scripts/check.sh` is still being created in Task `003`: run `cargo fmt --all -- --check && cargo clippy --all-targets --all-features -- -D warnings && cargo test --all-targets --all-features`.
   - Before Task `003` (documentation-only tasks such as Task `002`): verify all relative Markdown links resolve on disk, no trailing whitespace exists, and every file ends with a single newline.
   - If `pre-commit` is installed and `.pre-commit-config.yaml` exists, also run `pre-commit run --all-files`.
   - Never skip `cargo fmt --check`, `cargo clippy`, or `cargo test` after editing Rust code or tests.
2. Save any lasting architectural notes, decisions, or verification results into the task's doc in `docs/plan/items/item-*.md`.
3. Update `docs/plan/README.md`: change the task's status to `Finished` and move its row from `Предстоящие задачи (Coming Tasks)` to `Выполненные задачи (Finished Tasks)`.
4. Delete `.agents/tmp/notes-*.md` and `.agents/tmp/complete-state.md`.
