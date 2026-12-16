---
name: release-notes
description: Draft release notes from merged pull requests since the last tag.
category: Writing
---
# Release notes

Draft release notes for the changes merged since the last tag.

## Steps

1. Run `scripts/collect-commits.sh` from the repo root. It prints one line per merged pull request since the last tag: short hash, title and author, separated by tabs. Pass a tag or commit as the first argument to start from somewhere else.
2. Pipe its output through `scripts/format-notes.py` to get a first grouping into features and everything else.
3. Read the titles, and open a pull request when its title doesn't say what changed for a user.
4. Fill in `templates/notes.md`. Write each line for the people who use the project, not for the people who built it: say what they can do now, not which files changed.
5. Leave out internal changes (refactors, CI, dependency bumps) unless they change behaviour.

## Rules

- Never invent a change. Every line points at a pull request.
- Keep each line to one sentence.
- Show the draft to the user. Don't tag, publish or push anything.
