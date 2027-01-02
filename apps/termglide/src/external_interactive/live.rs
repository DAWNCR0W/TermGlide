//! Use Chrome compositor events on a real TTY. No page scripts or periodic screenshots
//! are needed for idle tabs. The caller can still drive a deterministic snapshot loop.
use super::{ExternalInteractiveError as Error, RunningExternalEngine as Engine};
use serde_json::{Value, json};
use tg_network::{CdpError, CdpEvent};

#[derive(Default)]
pub(super) struct Feed {
    pub(super) active: bool,
    failed: bool,
    pub(super) pending: Option<String>,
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
        self.feed.pending = None;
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
        let mut target = self.cdp.session(self.target_session_id.clone())?;
        match target
            .send("Page.screencastFrameAck", json!({"sessionId":sequence}))
            .await
        {
            Ok(_) => {
                self.feed.pending = Some(data);
                Ok(true)
            }
            Err(CdpError::Protocol(_)) => {
                self.feed.active = false;
                self.feed.failed = true;
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
}

use std::time::Duration;
use tokio::time::Instant;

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
