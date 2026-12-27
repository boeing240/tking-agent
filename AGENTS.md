# Project memory and working rules

These rules keep context alive across chats. The chat is disposable; files in
the repository are the source of truth.

## Session ritual

**Start — one small file, then only what the task names.**

- Read `docs/state.md` (budget 10 KB). It carries the goal, the next step,
  the live pitfalls, and pointers to the ADRs and plans that matter.
- Read nothing else up front. On demand: the ADR or plan the task cites; one
  `##` section of `docs/architecture.md` by heading; `docs/ROADMAP.md` only
  when picking the next milestone.
- `docs/history.md` is evidence (run ids, measurements, old pitfalls). Read a
  section by offset when a past run or fix is actually needed — never at
  start.

**End.**

- Update `docs/state.md`: goal, now, next step, live pitfalls. Evidence goes
  into `docs/history.md` under its release; a decision goes into a new ADR.
- `docs/state.md` over 10 KB is a bug: trim it in the same session.
- Update `docs/ROADMAP.md` if a milestone moved, then **commit and push**
  immediately — no confirmation needed.

## Documentation structure

- Keep `docs/state.md` as the session handoff for the goal, current status,
  next step, and live pitfalls. Preserve working context when updating it.
- Keep release status in `docs/ROADMAP.md`, implementation reference in
  `docs/architecture.md`, and run evidence and completed work in
  `docs/history.md`.
- Keep implementation plans in `docs/plans/` and decisions in
  `docs/decisions/` in the repository that owns them. Link to the owning
  repository for plans maintained elsewhere. Every plan is listed in
  `docs/plans/README.md`.
- Headers are fixed: a plan starts with `# Title`, a blank line, then
  `Status: active|done|superseded, YYYY-MM-DD.` followed by the details; an
  ADR starts with `# ADR NNNN — Title`, a blank line, then
  `Status: accepted, YYYY-MM-DD.` followed by optional details.

## Work cycle

- Research first, then plan, wait for approval, then execute.
- **Subagents are part of the cycle, not optional.** Use `explore` to map
  files and call sites before editing an unfamiliar area, a `general`/category
  subagent for parallel or independent checks, and a reviewer before commit
  on changes beyond a trivial fix.
- **One atomic item per session, then handoff.** Pick exactly one independent
  item from the plan, implement and verify it, update `docs/state.md` and
  `docs/history.md`, and commit/push. The next item starts in a fresh session
  from `docs/state.md`. A release bump, tag and catalog update is its own
  atomic step at the end of a release.
- Verify with `cargo fmt --all --check`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build
  --release` (README `Build and test`).

## Rules

- Never put secrets, tokens, or credentials in memory/docs files.
- Do not edit or delete files that look like uncommitted user work without
  investigating first.
- Every fix gets a release tag: a hotfix bumps the patch (`vX.Y.Z+1`), a
  feature bumps the minor (`vX.Y+1.0`); the tag sits on the release commit.
- After a release, update `extensions/index.json` in `boeing240/tking`
  (version, `min_tking`, `url`, `sha256`) as its own atomic step.
- Before releasing a new version, always run the full test suite and record
  the results in `docs/history.md`.
