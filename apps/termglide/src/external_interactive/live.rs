//! Use Chrome compositor events on a real TTY. No page scripts or periodic screenshots
//! are needed for idle tabs. The caller can still drive a deterministic snapshot loop.
use super::{ExternalInteractiveError as Error, RunningExternalEngine as Engine};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tg_network::{CdpError, CdpEvent};
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Feed {
    pub(super) active: bool,
    failed: bool,
    pub(super) pending: Option<String>,
    delayed: bool,
    verify_at: Option<Instant>,
}

impl Feed {
    const STALL: Duration = Duration::from_millis(50);
    const QUIET: Duration = Duration::from_millis(160);

    // Chrome can skip paints while earlier frames await acknowledgement.
    // Only arm a single fresh capture after a delayed frame changed the TTY.
    // A healthy stream or an unchanged first frame needs no polling.
    fn received(&mut self, now: Instant, age: Option<Duration>) {
        self.delayed = age.is_some_and(|age| age >= Self::STALL);
        if self.verify_at.is_some() {
            self.verify_at = Some(now + Self::QUIET);
        }
    }

    pub(super) fn published(&mut self, start: Instant, end: Instant) {
        if self.delayed || end.saturating_duration_since(start) >= Self::STALL {
            self.verify_at = Some(end + Self::QUIET);
        }
    }

    pub(super) fn verification(&self, pacing: &Pacing) -> Option<Instant> {
        self.verify_at.map(|at| at.max(pacing.next(at)))
    }

    fn reset_frames(&mut self) {
        self.pending = None;
        self.delayed = false;
        self.verify_at = None;
    }
}

impl Engine {
    pub(super) async fn update_feed(&mut self, wanted: bool) -> Result<(), Error> {
        if !wanted {
            return self.stop_feed().await;
        }
        if self.feed.active || self.feed.failed {
            return Ok(());
        }
        let mut target = self.cdp.session(self.target_session_id.clone())?;
        match target
            .send(
                "Page.startScreencast",
                json!({"format":"png","everyNthFrame":1}),
            )
            .await
        {
            Ok(_) => self.feed.active = true,
            Err(CdpError::Protocol(_)) => self.feed.failed = true,
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    pub(super) async fn stop_feed(&mut self) -> Result<(), Error> {
        self.feed.reset_frames();
        if self.feed.active {
            self.feed.active = false;
            let mut target = self.cdp.session(self.target_session_id.clone())?;
            match target.send("Page.stopScreencast", json!({})).await {
                Ok(_) | Err(CdpError::Protocol(_)) => {}
                Err(e) => return Err(e.into()),
            }
            self.cdp.discard_stopped_frames(&self.target_session_id);
        }
        Ok(())
    }

    pub(super) async fn accept_frame(&mut self, mut event: CdpEvent) -> Result<bool, Error> {
        if !self.feed.active || event.session_id.as_ref() != Some(&self.target_session_id) {
            return Ok(false);
        }
        let Some(sequence) = event.params["sessionId"].as_u64() else {
            return Err(CdpError::InvalidResponse("screencast frame number").into());
        };
        let Value::String(data) = event.params["data"].take() else {
            return Err(CdpError::InvalidResponse("screencast image").into());
        };
        let swapped = event.params["metadata"]["timestamp"].as_f64();
        let mut target = self.cdp.session(self.target_session_id.clone())?;
        match target
            .send("Page.screencastFrameAck", json!({"sessionId":sequence}))
            .await
        {
            Ok(_) => {
                // The optional CDP swap time is seconds since the Unix epoch.
                // It is used only to detect backlog. Deadlines stay monotonic.
                let age = swapped
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                    .and_then(|then| {
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .ok()?
                            .checked_sub(then)
                    });
                self.feed.received(Instant::now(), age);
                self.feed.pending = Some(data);
                Ok(true)
            }
            Err(CdpError::Protocol(_)) => {
                self.feed.reset_frames();
                self.feed.active = false;
                self.feed.failed = true;
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// Schedule only frames the browser has actually produced. Keep acknowledging
/// the stream, overwriting its single pending image between deadlines. A paused
/// stream or a static document never creates a pacing timer.
pub(super) struct Pacing {
    limit: Option<Duration>,
    previous: Option<Instant>,
    interactive_until: Option<Instant>,
}

impl Pacing {
    pub(super) fn new(max_fps: Option<u16>) -> Result<Self, Error> {
        if max_fps.is_some_and(|n| !(1..=120).contains(&n)) {
            return Err(Error::InvalidRequest {
                field: "maximum frame rate",
            });
        }
        Ok(Self {
            limit: max_fps.map(|fps| Duration::from_secs(1) / u32::from(fps)),
            previous: None,
            interactive_until: None,
        })
    }

    pub(super) fn interacted(&mut self, now: Instant) {
        self.previous = None;
        self.interactive_until = Some(now + Duration::from_millis(300));
    }

    pub(super) fn painted(&mut self, started: Option<Instant>) {
        self.previous = started;
    }

    pub(super) fn next(&self, now: Instant) -> Instant {
        let Some(previous) = self.previous else {
            return now;
        };
        let interval = self.limit.unwrap_or_else(|| {
            if self.interactive_until.is_some_and(|until| now < until) {
                Duration::ZERO
            } else {
                Duration::from_secs(1) / 30
            }
        });
        previous + interval
    }

    pub(super) fn ready(&self, now: Instant) -> bool {
        self.next(now) <= now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_frames_get_one_quiet_check_but_normal_streams_do_not() -> Result<(), Error> {
        let now = Instant::now();
        let pacing = Pacing::new(None)?;
        let mut feed = Feed::default();
        feed.received(now, None);
        feed.published(now, now + Duration::from_millis(5));
        assert_eq!(feed.verification(&pacing), None);
        let later = now + Feed::STALL;
        feed.published(now, later);
        assert_eq!(feed.verification(&pacing), Some(later + Feed::QUIET));
        let next = later + Duration::from_millis(20);
        feed.received(next, Some(Duration::ZERO));
        assert_eq!(feed.verification(&pacing), Some(next + Feed::QUIET));
        feed.reset_frames();
        assert_eq!(feed.verification(&pacing), None);
        feed.received(next, Some(Feed::STALL));
        // A duplicate after restarting the feed does not publish anything.
        assert_eq!(feed.verification(&pacing), None);
        feed.published(next, next);
        assert_eq!(feed.verification(&pacing), Some(next + Feed::QUIET));
        Ok(())
    }

    #[test]
    fn a_quiet_check_cannot_bypass_the_frame_budget() -> Result<(), Error> {
        let now = Instant::now();
        let mut pacing = Pacing::new(Some(1))?;
        let mut feed = Feed::default();
        pacing.painted(Some(now));
        feed.published(now, now + Feed::STALL);
        assert_eq!(
            feed.verification(&pacing),
            Some(now + Duration::from_secs(1))
        );
        Ok(())
    }

    #[test]
    fn automatic_pacing_allows_a_burst_after_input_then_coalesces() -> Result<(), Error> {
        let now = Instant::now();
        let mut pacing = Pacing::new(None)?;
        assert!(pacing.ready(now));
        pacing.painted(Some(now));
        assert!(!pacing.ready(now + Duration::from_millis(15)));
        let after = now + Duration::from_millis(34);
        assert!(pacing.ready(after));
        pacing.interacted(after);
        pacing.painted(Some(after));
        assert!(pacing.ready(after));
        let quiet = after + Duration::from_secs(1);
        pacing.painted(Some(quiet));
        assert!(!pacing.ready(quiet));
        Ok(())
    }

    #[test]
    fn fixed_rate_keeps_a_tail_deadline_and_bypasses_it_for_first_input() -> Result<(), Error> {
        assert!(Pacing::new(Some(0)).is_err());
        assert!(Pacing::new(Some(121)).is_err());
        let mut pacing = Pacing::new(Some(4))?;
        let now = Instant::now();
        pacing.painted(Some(now));
        assert_eq!(
            pacing.next(now + Duration::from_millis(80)),
            now + Duration::from_millis(250)
        );
        let pressed = now + Duration::from_millis(90);
        pacing.interacted(pressed);
        assert!(pacing.ready(pressed));
        pacing.painted(Some(pressed));
        assert!(!pacing.ready(pressed + Duration::from_millis(100)));
        assert!(pacing.ready(pressed + Duration::from_millis(250)));
        Ok(())
    }
}
