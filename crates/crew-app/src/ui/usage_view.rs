//! The Running page's Usage tab and the plan limits: what runs cost, by agent, thread and day.

use crew_core::event::Spend;
use crew_core::ids::{AgentId, ThreadId};
use crew_proto::RunUsage;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct AgentTotal {
    pub agent: AgentId,
    pub runs: u32,
    pub spend: Spend,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ThreadTotal {
    pub thread: ThreadId,
    /// The agent that spent most in it.
    pub agent: AgentId,
    pub cost_micros: u64,
}

/// Agents by what they cost, then by tokens.
pub(super) fn by_agent(runs: &[RunUsage]) -> Vec<AgentTotal> {
    let mut totals: Vec<AgentTotal> = Vec::new();
    for r in runs {
        match totals.iter_mut().find(|t| t.agent == r.agent) {
            Some(t) => {
                t.runs += 1;
                t.spend.add(&r.spend);
            }
            None => totals.push(AgentTotal {
                agent: r.agent,
                runs: 1,
                spend: r.spend,
            }),
        }
    }
    let tokens = |s: &Spend| s.input_total() + s.output_tokens;
    totals.sort_by(|a, b| {
        b.spend
            .cost_micros
            .cmp(&a.spend.cost_micros)
            .then(tokens(&b.spend).cmp(&tokens(&a.spend)))
    });
    totals
}

/// The `n` threads that cost the most. Threads with no cost are left out.
pub(super) fn top_threads(runs: &[RunUsage], n: usize) -> Vec<ThreadTotal> {
    let mut threads: Vec<(ThreadId, Vec<(AgentId, u64)>)> = Vec::new();
    for r in runs {
        let Some(cost) = r.spend.cost_micros.filter(|c| *c > 0) else {
            continue;
        };
        let at = match threads.iter().position(|(t, _)| *t == r.thread) {
            Some(i) => i,
            None => {
                threads.push((r.thread, Vec::new()));
                threads.len() - 1
            }
        };
        add_to(&mut threads[at].1, r.agent, cost);
    }
    let mut top: Vec<ThreadTotal> = threads
        .into_iter()
        .map(|(thread, agents)| {
            let agent = agents.iter().max_by_key(|(_, c)| *c).map(|(a, _)| *a);
            ThreadTotal {
                thread,
                agent: agent.unwrap_or_default(),
                cost_micros: agents.iter().map(|(_, c)| c).sum(),
            }
        })
        .collect();
    top.sort_by(|a, b| b.cost_micros.cmp(&a.cost_micros));
    top.truncate(n);
    top
}

fn add_to(costs: &mut Vec<(AgentId, u64)>, agent: AgentId, cost: u64) {
    match costs.iter_mut().find(|(a, _)| *a == agent) {
        Some((_, c)) => *c += cost,
        None => costs.push((agent, cost)),
    }
}

/// Each day's cost per agent, for days starting at `starts` (oldest first, local midnights).
pub(super) fn by_day(runs: &[RunUsage], starts: &[i64]) -> Vec<Vec<(AgentId, u64)>> {
    let mut days = vec![Vec::new(); starts.len()];
    for r in runs {
        let Some(cost) = r.spend.cost_micros else {
            continue;
        };
        if let Some(day) = starts.iter().rposition(|s| *s <= r.ended_at) {
            add_to(&mut days[day], r.agent, cost);
        }
    }
    days
}

#[cfg(test)]
mod tests {
    use crew_core::agent::Runtime;
    use crew_core::ids::RunId;

    use super::*;

    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn run(
        agent: AgentId,
        thread: ThreadId,
        ended_at: i64,
        cost: Option<u64>,
        tokens: u64,
    ) -> RunUsage {
        RunUsage {
            run: RunId::new(),
            thread,
            agent,
            runtime: Runtime::ClaudeCode,
            ended_at,
            took_ms: 1000,
            spend: Spend {
                input_tokens: tokens,
                cost_micros: cost,
                ..Spend::default()
            },
        }
    }

    #[test]
    fn agents_are_ranked_by_cost() {
        let (forge, scout) = (AgentId::new(), AgentId::new());
        let t = ThreadId::new();
        let runs = [
            run(scout, t, 1, None, 900),
            run(forge, t, 2, Some(2_000_000), 10),
            run(forge, t, 3, Some(500_000), 20),
        ];
        let totals = by_agent(&runs);
        assert_eq!(totals.len(), 2);
        assert_eq!((totals[0].agent, totals[0].runs), (forge, 2));
        assert_eq!(totals[0].spend.cost_micros, Some(2_500_000));
        assert_eq!(totals[0].spend.input_tokens, 30);
        assert_eq!(
            (totals[1].agent, totals[1].spend.cost_micros),
            (scout, None)
        );
    }

    #[test]
    fn the_costliest_threads_name_who_spent_most() {
        let (forge, sentinel) = (AgentId::new(), AgentId::new());
        let (a, b, free) = (ThreadId::new(), ThreadId::new(), ThreadId::new());
        let runs = [
            run(forge, a, 1, Some(1_000_000), 0),
            run(sentinel, a, 2, Some(3_000_000), 0),
            run(forge, b, 3, Some(5_000_000), 0),
            run(forge, free, 4, None, 50),
        ];
        let top = top_threads(&runs, 5);
        assert_eq!(
            top,
            [
                ThreadTotal {
                    thread: b,
                    agent: forge,
                    cost_micros: 5_000_000
                },
                ThreadTotal {
                    thread: a,
                    agent: sentinel,
                    cost_micros: 4_000_000
                },
            ]
        );
        assert_eq!(top_threads(&runs, 1).len(), 1);
    }

    #[test]
    fn each_day_sums_its_runs_per_agent() {
        let (forge, sentinel) = (AgentId::new(), AgentId::new());
        let t = ThreadId::new();
        let starts = [10 * DAY, 11 * DAY, 12 * DAY];
        let runs = [
            run(forge, t, 9 * DAY, Some(9), 0),
            run(forge, t, 10 * DAY + 5, Some(1), 0),
            run(forge, t, 10 * DAY + 6, Some(2), 0),
            run(sentinel, t, 12 * DAY + 1, Some(4), 0),
            run(sentinel, t, 12 * DAY + 2, None, 7),
        ];
        assert_eq!(
            by_day(&runs, &starts),
            vec![vec![(forge, 3)], vec![], vec![(sentinel, 4)]]
        );
    }
}
