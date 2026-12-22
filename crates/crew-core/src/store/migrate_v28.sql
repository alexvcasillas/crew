-- v27 to v28: a Claude run's spend was its session's total so far; keep only what the run added.
WITH reported AS (
    SELECT id, input_tokens AS i, output_tokens AS o, cache_read_tokens AS r,
           cache_write_tokens AS w, cost_micros AS c,
           LAG(input_tokens) OVER session AS pi, LAG(output_tokens) OVER session AS po,
           LAG(cache_read_tokens) OVER session AS pr, LAG(cache_write_tokens) OVER session AS pw,
           LAG(cost_micros) OVER session AS pc
    FROM runs
    WHERE runtime = 'claude_code' AND session_id <> ''
      AND input_tokens + output_tokens + cache_read_tokens + cache_write_tokens
          + COALESCE(cost_micros, 0) > 0
    WINDOW session AS (PARTITION BY session_id ORDER BY started_at, ord)
)
UPDATE runs SET
    input_tokens = i - pi,
    output_tokens = o - po,
    cache_read_tokens = r - pr,
    cache_write_tokens = w - pw,
    cost_micros = c - COALESCE(pc, 0)
FROM reported
WHERE reported.id = runs.id
  -- A lower total means the CLI started counting again, so it is already the run's own.
  AND i >= pi AND o >= po AND r >= pr AND w >= pw AND COALESCE(c >= pc, 1);
