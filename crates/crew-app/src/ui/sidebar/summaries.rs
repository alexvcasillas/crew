use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crew_core::ids::{ChannelId, ThreadId};
use crew_proto::{Request, ThreadSummary};
use gpui_kit::*;

use super::super::channel_view::retry_after;
use super::super::workspace::Workspace;
use super::threads::sidebar_mode;
use crate::prefs::SidebarMode;

pub(crate) const SETTLE: Duration = Duration::from_millis(500);
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(2);
/// Asks again if crewd never says counts it was working out are done.
const COUNTING_FALLBACK: Duration = Duration::from_secs(3);

pub(crate) struct Summaries {
    pub(super) by_thread: HashMap<ThreadId, ThreadSummary>,
    /// Moves whenever `by_thread` changes.
    pub(super) generation: u64,
    fetch: Option<Task<()>>,
    refetch: Option<Task<()>>,
    fallback: Option<Task<()>>,
    retry: Option<Task<()>>,
    failures: u32,
    full: bool,
    dirty: HashSet<ChannelId>,
    dirty_since: Option<Instant>,
    urgent: bool,
}

impl Default for Summaries {
    fn default() -> Self {
        Self {
            by_thread: HashMap::new(),
            generation: 0,
            fetch: None,
            refetch: None,
            fallback: None,
            retry: None,
            failures: 0,
            full: true,
            dirty: HashSet::new(),
            dirty_since: None,
            urgent: false,
        }
    }
}

impl Summaries {
    pub(super) fn shown_again(&mut self) {
        self.urgent = true;
    }

    fn wanted(&self) -> bool {
        self.full || !self.dirty.is_empty()
    }
}

/// [`SETTLE`] after the latest change, but no later than [`MAX_WAIT`] after the first.
pub(crate) fn settle_wait(since: Instant, now: Instant) -> Duration {
    let left = MAX_WAIT.saturating_sub(now.saturating_duration_since(since));
    SETTLE.min(left)
}

impl Workspace {
    /// `full` (a snapshot) asks for everything.
    pub(crate) fn threads_touched(
        &mut self,
        threads: &[ThreadId],
        stale: &[ChannelId],
        full: bool,
        cx: &mut Context<Self>,
    ) {
        let channels: Vec<ChannelId> = threads
            .iter()
            .filter_map(|t| self.state().thread(*t).map(|t| t.channel))
            .chain(stale.iter().copied())
            .collect();
        let s = &mut self.sidebar.threads.summaries;
        if full {
            s.full = true;
            s.dirty.clear();
        } else if !channels.is_empty() {
            s.dirty.extend(channels);
        } else {
            return;
        }
        let now = cx.background_executor().now();
        s.dirty_since.get_or_insert(now);
        if sidebar_mode(cx) == SidebarMode::Threads && s.fetch.is_none() && s.retry.is_none() {
            self.schedule_summaries(cx);
        }
    }

    fn schedule_summaries(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let s = &mut self.sidebar.threads.summaries;
        let wait = settle_wait(*s.dirty_since.get_or_insert(now), now);
        s.refetch = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                let s = &mut this.sidebar.threads.summaries;
                s.refetch = None;
                if s.fetch.is_none() && s.wanted() {
                    this.fetch_thread_summaries(cx);
                }
            })
            .ok();
        }));
    }

    pub(crate) fn sync_thread_summaries(&mut self, cx: &mut Context<Self>) {
        if sidebar_mode(cx) != SidebarMode::Threads {
            return;
        }
        let s = &mut self.sidebar.threads.summaries;
        if s.fetch.is_some() || s.retry.is_some() || !s.wanted() {
            return;
        }
        let first = s.full && s.generation == 0;
        if first || std::mem::take(&mut s.urgent) {
            self.fetch_thread_summaries(cx);
        } else if s.refetch.is_none() {
            self.schedule_summaries(cx);
        }
    }

    fn fetch_thread_summaries(&mut self, cx: &mut Context<Self>) {
        let s = &mut self.sidebar.threads.summaries;
        let channels: Option<Vec<ChannelId>> =
            (!s.full).then(|| s.dirty.drain().collect::<Vec<_>>());
        s.full = false;
        s.dirty.clear();
        s.dirty_since = None;
        s.refetch = None;
        s.urgent = false;
        let answer = self.client.request(Request::ThreadSummaries {
            project: None,
            channels: channels.clone(),
        });
        self.sidebar.threads.summaries.fetch = Some(cx.spawn(async move |this, cx| {
            let got = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<ThreadSummary>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                this.sidebar.threads.summaries.fetch = None;
                match got {
                    Ok(summaries) => this.take_summaries(channels, summaries, cx),
                    Err(e) => {
                        eprintln!("crew: couldn't load the threads: {e}");
                        let s = &mut this.sidebar.threads.summaries;
                        match channels {
                            Some(asked) => s.dirty.extend(asked),
                            None => s.full = true,
                        }
                        s.failures += 1;
                        let wait = retry_after(s.failures);
                        s.retry = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(wait).await;
                            this.update(cx, |this, cx| {
                                let s = &mut this.sidebar.threads.summaries;
                                s.retry = None;
                                s.urgent = true;
                                this.sync_thread_summaries(cx);
                            })
                            .ok();
                        }));
                    }
                }
                this.sync_thread_summaries(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// `None` for `channels` means all.
    fn take_summaries(
        &mut self,
        channels: Option<Vec<ChannelId>>,
        summaries: Vec<ThreadSummary>,
        cx: &mut Context<Self>,
    ) {
        let counting: HashSet<ChannelId> = summaries
            .iter()
            .filter(|s| s.counting)
            .filter_map(|s| self.state().thread(s.thread).map(|t| t.channel))
            .collect();
        let channel_of: HashMap<ThreadId, ChannelId> = match &channels {
            Some(_) => self
                .sidebar
                .threads
                .summaries
                .by_thread
                .keys()
                .filter_map(|t| self.state().thread(*t).map(|th| (*t, th.channel)))
                .collect(),
            None => HashMap::new(),
        };
        let s = &mut self.sidebar.threads.summaries;
        s.failures = 0;
        match channels {
            None => s.by_thread.clear(),
            Some(asked) => s
                .by_thread
                .retain(|t, _| channel_of.get(t).is_some_and(|c| !asked.contains(c))),
        }
        s.by_thread
            .extend(summaries.into_iter().map(|x| (x.thread, x)));
        s.generation += 1;
        if !counting.is_empty() {
            s.fallback = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COUNTING_FALLBACK).await;
                this.update(cx, |this, cx| {
                    let s = &mut this.sidebar.threads.summaries;
                    s.fallback = None;
                    s.dirty.extend(counting);
                    this.sync_thread_summaries(cx);
                })
                .ok();
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{MAX_WAIT, SETTLE, settle_wait};

    #[test]
    fn changes_settle_but_never_wait_past_the_cap() {
        let start = Instant::now();
        assert_eq!(settle_wait(start, start), SETTLE);
        let late = start + MAX_WAIT - Duration::from_millis(200);
        assert_eq!(settle_wait(start, late), Duration::from_millis(200));
        assert_eq!(settle_wait(start, start + MAX_WAIT * 2), Duration::ZERO);
    }
}
