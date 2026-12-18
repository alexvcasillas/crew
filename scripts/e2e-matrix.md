# The end-to-end matrix

`scripts/e2e-matrix.sh` checks each feature on each signed-in CLI for real. It starts a throwaway Crew in a folder of its own, drives it through `crew-mcp --control`, and gives each CLI three one-line runs on its cheapest model: a skill, a resumed turn that hands off to Scout, and a command it has to ask about. Cards are always declined, so nothing else runs. It stops at 20 runs or $2. It never reads a CLI's sign-in, and it fails without writing anything if a CLI's config changed while it ran.

It writes `crates/crew-app/assets/what-works.json`, which Settings › Runtimes shows as "What works". Crew never runs the script itself. `--continue <folder>` runs only the steps a stopped run left out, and `--judge <folder>` writes the table again from a finished folder without any runs.
