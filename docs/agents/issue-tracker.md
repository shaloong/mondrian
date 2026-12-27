# Issue tracker: Local Markdown

Issues and PRDs for this repository live temporarily as Markdown files under `.scratch/`.
Use these conventions when a task needs tracking or a skill requests a ticket/PRD;
routine edits do not require creating an issue.

## Conventions

- One feature per directory: `.scratch/<feature-slug>/`
- The PRD is `.scratch/<feature-slug>/PRD.md`
- Implementation issues are `.scratch/<feature-slug>/issues/<NN>-<slug>.md`, numbered from `01`
- Triage state is recorded as a `Status:` line near the top of each issue file
- Comments and conversation history append under a `## Comments` heading
- Remove task-owned scratch files after completion; preserve unrelated or
  unfinished work. Cleanup does not require creating a commit.

## Publishing and fetching

When a skill says to publish to the issue tracker, create or update the appropriate file under `.scratch/<feature-slug>/`.

When a skill says to fetch a ticket, read the referenced local Markdown file.
