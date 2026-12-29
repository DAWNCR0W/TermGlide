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
