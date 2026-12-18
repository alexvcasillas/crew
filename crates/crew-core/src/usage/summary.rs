use serde::{Deserialize, Serialize};

use super::{TokenCounts, Tool};
use crate::ids::{AgentId, ChannelId, JobId, ProjectId, ThreadId};
use crate::store::ScanProgress;

/// Day `i` is `[day_starts_ms[i], day_starts_ms[i + 1])`; the last day ends at
/// `until_ms`. The app sends local midnights, so days follow its time zone.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct UsageQuery {
    pub day_starts_ms: Vec<i64>,
    pub until_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Part {
    pub cost_micros: u64,
    /// Processed tokens.
    pub tokens: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Totals {
    pub cost_micros: u64,
    pub tokens: TokenCounts,
    pub sessions: u32,
    pub savings_micros: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct DayUsage {
    pub start_ms: i64,
    pub claude: Part,
    pub codex: Part,
    /// Grok and Gemini count only the runs Crew started.
    #[serde(default)]
    pub grok: Part,
    #[serde(default)]
    pub gemini: Part,
    pub crew: Part,
    pub sessions: u32,
    /// What cached input saved, and the cached input tokens.
    #[serde(default)]
    pub savings: Part,
    /// Crew runs with any usage that day.
    #[serde(default)]
    pub crew_runs: u32,
}

impl DayUsage {
    pub fn part(&self, tool: Tool) -> &Part {
        match tool {
            Tool::Claude => &self.claude,
            Tool::Codex => &self.codex,
            Tool::Grok => &self.grok,
            Tool::Gemini => &self.gemini,
        }
    }

    pub fn part_mut(&mut self, tool: Tool) -> &mut Part {
        match tool {
            Tool::Claude => &mut self.claude,
            Tool::Codex => &mut self.codex,
            Tool::Grok => &mut self.grok,
            Tool::Gemini => &mut self.gemini,
        }
    }

    /// Every CLI's part added up.
    pub fn all(&self) -> Part {
        Tool::ALL.iter().fold(Part::default(), |acc, t| Part {
            cost_micros: acc.cost_micros + self.part(*t).cost_micros,
            tokens: acc.tokens + self.part(*t).tokens,
        })
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ToolUsage {
    pub tool: Tool,
    pub sessions: u32,
    pub cost_micros: u64,
    pub tokens: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ModelUsage {
    pub tool: Tool,
    pub model: String,
    pub sessions: u32,
    pub tokens: TokenCounts,
    /// `None`: no published price.
    pub cost_micros: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct CostByType {
    pub input_micros: u64,
    pub cache_read_micros: u64,
    pub cache_write_micros: u64,
    pub output_micros: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct CrewUsage {
    pub cost_micros: u64,
    pub tokens: u64,
    pub runs: u32,
    pub sessions: u32,
    pub from_record_micros: u64,
    pub from_record_runs: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct AgentUsage {
    pub agent: AgentId,
    pub runs: u32,
    pub cost_micros: u64,
    pub tokens: u64,
    pub from_record: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ProjectUsage {
    pub project: ProjectId,
    pub cost_micros: u64,
    pub tokens: u64,
    pub channels: Vec<ChannelUsage>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ChannelUsage {
    pub channel: ChannelId,
    pub cost_micros: u64,
    pub tokens: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ThreadUsage {
    pub thread: ThreadId,
    pub agent: AgentId,
    pub cost_micros: u64,
    pub tokens: u64,
    pub models: Vec<String>,
    pub from_record: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct JobUsage {
    pub job: JobId,
    pub runs: u32,
    pub cost_micros: u64,
    /// Aligned with `UsageSummary::days`.
    pub per_day: Vec<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct UsageSummary {
    pub days: Vec<DayUsage>,
    pub tools: Vec<ToolUsage>,
    /// By cost, then tokens, most first.
    pub models: Vec<ModelUsage>,
    pub totals: Totals,
    pub cost_by_type: CostByType,
    pub unpriced: Vec<String>,
    pub crew: CrewUsage,
    pub agents: Vec<AgentUsage>,
    pub projects: Vec<ProjectUsage>,
    pub threads: Vec<ThreadUsage>,
    pub jobs: Vec<JobUsage>,
    pub scan: Vec<ScanProgress>,
}
