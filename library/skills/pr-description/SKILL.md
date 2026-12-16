---
name: pr-description
description: Write a pull request description from the branch's commits and diff.
category: Writing
---
# Pull request description

Write the description for the current branch's pull request.

## Steps

1. Find the branch's base (usually `main`) and read every commit and the whole diff against it.
2. Read the issue or spec the branch is for, if there is one.
3. Write the description with these parts:
   - **What and why:** two or three sentences on the problem and the change, for a reviewer who hasn't seen it.
   - **How:** the main pieces of the change, one line each. Point at files only when it helps the reviewer find their way.
   - **Testing:** what you ran and what passed. Say plainly what you didn't test.
   - **Notes for the reviewer:** decisions you made, trade-offs, anything you're unsure about.
4. Add screenshots for changes a user can see, if you have them.

## Rules

- Describe the change that's on the branch, not the one you meant to make.
- No filler, no headings for empty sections.
- Don't open or update the pull request unless the user asks. Hand them the text.
