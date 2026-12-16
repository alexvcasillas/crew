---
name: test-plan
description: Turn a feature or a change into a short list of tests worth writing.
category: Testing
---
# Test plan

Write a test plan for a feature or a change before the tests are written.

## Steps

1. Read the spec, the issue or the diff. Write down, in one sentence, what the change should do.
2. List the behaviours a user depends on. Each one becomes a test.
3. For each behaviour, list the cases:
   - the normal case,
   - the edges (empty, one, many, the limit and one past it),
   - the failures (bad input, missing data, a dependency that's down),
   - what must not happen (data lost, something changed silently).
4. Say where each test lives: unit, integration or end to end. Prefer the cheapest level that proves the behaviour.
5. Mark the few tests that matter most, so they get written first.

## Output

A list grouped by behaviour. Each line: the test's name as a sentence, its level, and what it checks. End with anything you chose not to test and why.

## Rules

- Test behaviour, not implementation details.
- Find the project's existing tests and follow their style and helpers.
