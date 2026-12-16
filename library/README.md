# Crew library

Agents, skills and team templates anyone can add to Crew. Crew reads this folder from GitHub when you open the library, so a change here ships without a Crew release.

## Layout

```
library/
  index.json             generated, never edit it by hand
  NOTICE                 third-party notices
  agents/<slug>.md       one agent per file
  skills/<slug>/SKILL.md a skill, plus any files it uses
  teams/<slug>.json      a team template
```

A slug is lowercase letters, digits and single dashes, and it's the file or folder name.

## Agents

Front matter, then the instructions. Required: `name`, `role`, `description`, `emoji`, `division` (Engineering, Testing, Security, Design or Product). Optional: `runtime` (`claude-code` or `codex`), `model`, `permission` (`read-only`, `edit-files` or `auto`), `can` (a few words for the card, like "edits files"), `min_crew` (the oldest Crew version it works with) and `based_on` (an https link to the source).

## Skills

The standard `SKILL.md` format, with `name` equal to the folder name and a `description`. Optional: `category`, `min_crew`, `based_on`. A skill is marked "Runs code" if it has any file that isn't Markdown, a shell code block, a line that pipes a download into a shell (like `curl … | sh`) or a link to a script. Crew shows every file before it installs.

## Teams

JSON with `name`, `description` and `agents`, a list of agent slugs from `agents/`.

## Limits

- An agent's instructions stay under 12,000 tokens (characters ÷ 4).
- Every file is text and at most 64 KB. No binaries, symlinks or hidden files, and no `:`, `\` or control characters in file names.
- Only `agents/`, `skills/`, `teams/`, `index.json`, `NOTICE` and this README live at the top.
- No secrets and no absolute paths, including ones that start with `~`. Use paths relative to the repo or the skill.
- Names and slugs are unique within agents, skills and teams.

Before you push, run:

```
cargo run -p crew-library --bin library-check -- --write
```

CI runs the same check and fails when `index.json` is stale.
