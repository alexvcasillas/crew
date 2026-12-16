---
name: bug-report
description: Turn a vague problem into a bug report someone can reproduce and fix.
category: Testing
---
# Bug report

Write a bug report from what the user saw.

## Steps

1. Ask for, or find, what happened and what they expected. Use their words.
2. Find the smallest set of steps that shows the problem. Try them yourself when you can.
3. Note where it happens: version or commit, platform, and settings that matter.
4. Collect the evidence: the error message, a log excerpt, a screenshot. Trim it to the lines that matter.
5. If you looked at the code, say where you think the cause is, with `path:line`, and how sure you are.

## Output

- **Title:** what's wrong, in one line, specific enough to search for.
- **Steps to reproduce:** numbered.
- **Expected** and **actual** result.
- **Where:** version, platform.
- **Evidence.**
- **Notes:** likely cause, workarounds, how often it happens.

## Rules

- One bug per report.
- Remove secrets, tokens and personal data from logs before you include them.
- Don't file the report anywhere unless the user asks. Hand them the text.
