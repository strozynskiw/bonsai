# Make Bonsai comfortable for a full day of coding

**Product goal**

Make Bonsai a chat-first coding workspace where a developer can start work in
the right project, leave several agents running, come back to the right
conversation, answer a request and review the result without losing their
place or needing a tour. The experience should stay as clear with 20 projects
and hundreds of chats as it is with one. Mission Control is an optional
project overview. Everyday work starts and ends in chat.

[Try the interaction sketch](mockups/chat-first.html) with local sample data.
It illustrates the proposed behavior. It never contacts an agent or edits files.

## Current implementation

The desktop and browser share a chat-first workspace. New chats and replies
use the same keyboard behavior. The wide sidebar resizes, search stays above
the scrolling project list, and a project’s **+** opens its composer directly.
The desktop project picker and command palette both search open and saved
projects. A fresh browser launch resumes the latest chat when one exists.
Mission Control offers a focused view of requests, queues and reviews.
Run context opens on demand. The TUI and desktop both support model search
and confirmed history removal.

The sections below describe the longer-term design direction. First-message
attachments, multi-select cleanup, pinning and reversible archiving remain
ideas for later evaluation. The interaction sketch uses simulated data.

## Problems that informed the redesign

The olive palette, quieter session titles and stronger project headings already
give Bonsai a recognizable hierarchy. Keep those. The previous sidebar lost
that hierarchy when it filled up. The search field covered parts of scrolling
titles, counts stacked above repeated “Saved” and “Open” labels, and some names
became indistinguishable. A global “No saved sessions” could appear over a populated
tree. Those are layout and state problems. Recoloring the sidebar won't fix them.

The previous [UI spec](SPEC.md) puts supervision first. For this proposal,
the conversation is the primary view. Keep the existing permission, project
isolation, budget, keyboard and accessibility guarantees.

## Work in this order

### 1. Find the right project without thinking

- Give the sidebar a fixed search area and a separate scrolling tree.
  Use one baseline per project, with a chevron, name, flexible space and a
  visible **+**. Show **⋯** on hover or keyboard focus and always on touch.
  Keep hit targets stable as actions appear. Move routine counts and saved/open
  metadata to project details. Reserve inline state for work needing attention.
- Use the same row for the current project and its peers. Keep projects in
  place when selected. Distinguish duplicate names with a meaningful parent
  suffix that survives truncation. Expose the full path on focus and hover.
- Show a small set of recent chats, all pending requests and drafts, and one
  “Show older” action. Keep selected rows visible. A search temporarily expands
  matches and clearing it restores the prior folds, focus and scroll position.
- Reproduce the empty-history banner with a saved project still starting, a
  genuinely empty project and a populated project. Resolve loading, unavailable,
  empty and filtered states separately. Scope each message to its project.
- Make the sidebar resizable and remember its width. Test at the screenshot's
  approximate 248 px width before widening it. A wider default must never be
  the only way to read a name.

**Pass when** a tester can find a chat from two days ago, distinguish two repos
with identical names and scroll from top to bottom without overlap, clipped
controls, false empty states or accidental project switches.

### 2. Make every message feel like the same action

- **+** on any project focuses its composer immediately. The first message
  creates the session. If the project is opening, accept typing, show the target
  and wait for readiness before allowing Send. Never send to the prior project.
- Use one composer for first messages and replies. Share attachments, file
  mentions, model control and keyboard behavior. Enter sends, Shift+Enter
  inserts a newline, and ⌘/Ctrl+Enter still sends. Offer a consistent multiline
  preference. Respect input method composition and suggestion selection.
- Keep the model, Code/Plan and effective approval level easy to see. Put
  isolation and persistent goals behind a single disclosure. Show any
  nondefault choice beside the composer. Explain what happens if work queues.
- Retain provider-grouped search. Surface the current model and recently used
  choices on an empty query. Let people pin favorites. Search by model and
  provider together, keep the query while browsing and show which provider
  will be used. Remember a chosen project default only on explicit request.
  Never silently raise approval levels or substitute an unavailable model.
- Preserve unsent text, selections and attachments as people switch projects,
  review changes or recover from a failed send. Keep drafts in memory by
  default. Explain any limits before closing a view with unsent work.

**Pass when** a first-time user can start a chat in a collapsed project,
choose a model with the keyboard, paste a screenshot, send a multiline task
and send a follow-up without learning a second set of controls.

### 3. Manage a busy day across projects

- Give chats recognizable, editable titles. Prefer an existing task title or
  a useful first line to “Session 643”. Keep the number searchable. Offer
  Pin, Rename and Archive in a chat's own menu. Archive is reversible.
- Make **⋯** a real project menu. Separate “Close project”, “Archive chats”
  and “Delete history”. Search and review chat titles, dates, model and state
  before selecting one, several or all. Spell out the exact scope, count
  and path at confirmation. Keep Cancel focused. A filtered subset must never
  silently grow into the whole project.
- Name any live agent, queued start or unfinished worktree that blocks
  deletion and link to it. Revalidate at confirmation. Keep files, trust,
  settings and saved plans intact. Never offer Undo for permanent deletion.
- Give running, queued, blocked, failed and ready-for-review work distinct
  text labels in context. A compact “Needs you” entry jumps to the exact
  request and offers a way back. Preserve the user's place while agents update.

**Pass when** someone can leave a half-written message, handle a pending
request elsewhere, return to the same draft and clean up old chats without
opening Mission Control or accidentally interrupting work.

### 4. Finish with confidence

- At a decision, show the project, chat, proposed action, affected files or
  command, and permission duration. Keep the one-time choice easy to reach.
  Navigation, Enter on arrival and restored focus must never grant approval.
- At completion, give one concise answer to “What changed, what was checked,
  what remains?” Link to the exact run's diff and failures. Distinguish
  skipped, failed, stale and passing checks. Leave simple answers uncluttered.
- Keep inline review comments, Ask and Fix in context. Preserve drafts and
  scroll when moving between review and chat. Show whether work is in the
  checkout or a separate worktree before any merge, keep or discard decision.
- When a connection drops or a model becomes unavailable, preserve the draft,
  explain the problem and offer the appropriate recovery. Verify what the
  server accepted before retrying. Never duplicate a turn or approval.

**Pass when** a tester can explain which project needs attention, what an
approval permits, which files changed and whether verification actually passed.

## How to pursue it

1. Capture the current experience with synthetic data. Prototype the narrow
   sidebar and first-to-second-message flow before changing shared controls.
2. Ship each numbered workflow end to end. Reuse the embedded web UI in the
   desktop shell. Keep browser access scoped to the current workspace.
   Preserve TUI equivalents for model search, session management, approvals
   and review. Use the existing engine and storage for shared state.
3. Exercise each change in the actual desktop app, browser and affected TUI
   flows. Compare before and after at the same width, light and dark themes,
   100% and 150% text size, keyboard only and touch. Test a narrow window
   and a 390 px phone. Include offline, empty, loading and permission-denied
   cases. Use fixture histories for every destructive test.
4. Run automated UI checks against source and compiled assets, desktop tests,
   Rust formatting, Clippy and the locked test suite. Record any gaps. Avoid
   broad visual rewrites or new dashboards as substitutes for fixing a flow.

## Proposed usability study

Use a repeatable fixture with 20 projects, 100 chats in one project, duplicate
folder names, long titles, two pending requests, a queue and a failed check.
The four pass conditions above must hold with no wrong-project action, lost
draft, accidental permission grant or unintended deletion. Verify one-click
entry to a new chat and zero mandatory setup screens for a configured project.

For usability validation, observe five developers completing the four tasks
without coaching. Target at least four of five completing each task unaided.
Record hesitation, wrong turns and time to the first verified change. Any
unsafe action blocks release. Report automated checks and observed usability
separately. Save participant recruitment and outreach for explicit approval.

This proposal supports the [0.9.0 graphical UI work](https://github.com/strozynskiw/bonsai/issues/237)
and [maintainer study](https://github.com/strozynskiw/bonsai/issues/258).
