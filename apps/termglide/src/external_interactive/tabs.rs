//! One supervised Chrome process, one CDP connection and one foreground renderer.
//! Command-line tabs are materialized on first use. Live tabs retain their own
//! document and history in Chrome and only lightweight panel state in the client.

use std::collections::VecDeque;

use serde_json::json;
use tg_core::{Cancellation, SystemClock};
use tg_network::{CdpError, CdpEvent, CdpSession};
use tg_terminal::{
    InputEvent, KeyCode, KeyEventKind, Modifiers, MouseButton, TerminalTransactionControl,
};
use url::Url;

use super::controls::{self, Action, Controls, View};
use super::tab_ui::{self, Command, Palette, PaletteAction};
use super::{
    ABOUT_BLANK, ExternalInteractiveError as Error, ExternalInteractiveState as State,
    RunningExternalEngine as Engine, ZoomDirection, apply_zoom, page_rows,
};

const LIMIT: usize = 16;

#[derive(Default)]
pub(super) struct Tabs {
    entries: Vec<Tab>,
    freeze_background: bool,
    active: usize,
    closed: VecDeque<Url>,
    pub(super) palette: Option<Palette>,
    // Targets for which closeTarget succeeded can remain discoverable until
    // Chrome finishes its asynchronous teardown.
    closing: VecDeque<String>,
}

struct Tab {
    url: Url,
    title: String,
    id: Option<String>,
    // A target ID survives index shifts. Never restore a page from an old URL
    // or pick another tab just because it now occupies the opener's slot.
    opener: Option<String>,
    session: Option<String>,
    saved: Option<Controls>,
    zoom: Option<super::LayoutDensity>,
    frozen: bool,
    // This belongs to the tab itself so reordering and lazy reloads preserve
    // the last viewed tab even when there is no live Chrome target.
    visited: u64,
}

impl Tab {
    fn pending(url: Url) -> Self {
        Self {
            url,
            title: String::new(),
            id: None,
            opener: None,
            session: None,
            saved: None,
            zoom: None,
            frozen: false,
            visited: 0,
        }
    }
    fn label(&self, ui: crate::UiLanguage) -> String {
        let title = self.display_name(ui);
        if self.id.is_none() {
            format!("{title} ({})", ui.pick("idle", "대기"))
        } else if self.frozen {
            format!("{title} ({})", ui.pick("paused", "정지"))
        } else {
            title
        }
    }

    fn display_name(&self, ui: crate::UiLanguage) -> String {
        let host = self.url.host_str().unwrap_or_default();
        if !self.title.is_empty()
            && (host.is_empty() || !self.title.starts_with(host))
            && !self.title.contains('?')
            && !self.title.contains('#')
            && !["data:", "file:", "http:", "https:", "about:"]
                .iter()
                .any(|prefix| self.title.starts_with(prefix))
        {
            return self.title.clone();
        }
        self.url
            .host_str()
            .unwrap_or(match self.url.scheme() {
                "data" => ui.label("Data page"),
                "file" => ui.label("Local file"),
                _ => ui.label("New tab"),
            })
            .to_owned()
    }
}

fn permitted(raw: &str) -> Option<Url> {
    if raw.len() > tg_url::MAX_ADDRESS_BYTES {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.scheme(),
            "http" | "https" | "data" | "file" | "about" | "blob"
        ))
    .then_some(url)
}

fn reload_url(info: &serde_json::Value, expected_id: &str) -> Option<Url> {
    if info["type"] != "page" || info["targetId"].as_str() != Some(expected_id) {
        return None;
    }
    permitted(info["url"].as_str()?)
        .filter(|url| matches!(url.scheme(), "http" | "https" | "file" | "data"))
}

impl Tabs {
    pub(super) fn full(&self) -> bool {
        self.entries.len() >= LIMIT
    }
    pub(super) fn multiple(&self) -> bool {
        self.entries.len() > 1
    }
    pub(super) fn new(
        first: &Url,
        others: &[String],
        freeze_background: bool,
    ) -> Result<Self, Error> {
        if others.len() >= LIMIT {
            return Err(Error::InvalidRequest { field: "tab count" });
        }
        let mut entries = vec![Tab::pending(first.clone())];
        entries[0].visited = 1;
        for raw in others {
            let url = permitted(raw).ok_or(Error::InvalidRequest { field: "tab URL" })?;
            entries.push(Tab::pending(url));
        }
        Ok(Self {
            freeze_background,
            entries,
            ..Self::default()
        })
    }

    pub(super) fn bind(&mut self, id: String, session: String) {
        // Recovery can replace the browser. Other tabs will reopen lazily and
        // stale session IDs must never cross into the replacement process.
        for tab in &mut self.entries {
            tab.id = None;
            tab.opener = None;
            tab.session = None;
            tab.frozen = false;
        }
        self.closing.clear();
        self.entries[self.active].id = Some(id);
        self.entries[self.active].session = Some(session);
    }

    pub(super) fn rows(&self, screen_rows: u16) -> u16 {
        screen_rows - u16::from(self.entries.len() > 1 && screen_rows >= 4)
    }

    fn titles(&self, ui: crate::UiLanguage) -> Vec<String> {
        self.entries.iter().map(|tab| tab.label(ui)).collect()
    }

    fn recent(&self) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(i, tab)| *i != self.active && tab.visited > 0)
            .max_by_key(|(_, tab)| tab.visited)
            .map(|(i, _)| i)
    }

    fn record_visit(&mut self, index: usize) {
        let last = self
            .entries
            .iter()
            .map(|t| t.visited)
            .max()
            .unwrap_or_default();
        self.entries[index].visited = last.saturating_add(1);
        self.active = index;
    }

    fn move_active(&mut self, delta: isize) -> bool {
        let Some(destination) = self
            .active
            .checked_add_signed(delta)
            .filter(|n| *n < self.entries.len())
        else {
            return false;
        };
        self.entries.swap(self.active, destination);
        self.active = destination;
        true
    }

    pub(super) fn strip(
        &self,
        out: &mut Vec<u8>,
        columns: u16,
        screen_rows: u16,
        ui: crate::UiLanguage,
    ) -> std::io::Result<()> {
        if self.rows(screen_rows) < screen_rows {
            tab_ui::strip(out, &self.titles(ui), self.active, columns, screen_rows)?;
        }
        Ok(())
    }

    fn retire(&mut self, id: String) {
        self.closing.push_back(id);
        if self.closing.len() > LIMIT {
            self.closing.pop_front();
        }
    }

    // Invoked only after confirmation. Read each target just before closing it:
    // another tab may have navigated while an earlier close was in flight.
    async fn unload_inactive(&mut self, cdp: &mut CdpSession) -> Result<&'static str, Error> {
        let mut released = 0;
        let mut skipped = false;
        for index in 0..self.entries.len() {
            if index == self.active {
                continue;
            }
            let tab = &mut self.entries[index];
            let Some(id) = tab.id.clone() else {
                continue;
            };
            let info = match cdp
                .send("Target.getTargetInfo", json!({"targetId":id}))
                .await
            {
                Ok(reply) => reply.result,
                Err(CdpError::Protocol(_)) => {
                    skipped = true;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let Some(url) = reload_url(&info["targetInfo"], &id) else {
                skipped = true;
                continue;
            };
            match cdp.close_page(&id).await {
                Ok(()) => {
                    let title = std::mem::take(&mut tab.title);
                    let visited = tab.visited;
                    *tab = Tab::pending(url);
                    tab.title = title;
                    tab.visited = visited;
                    self.retire(id);
                    released += 1;
                }
                Err(CdpError::Protocol(_)) => skipped = true,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(match (released, skipped) {
            (0, _) => "No inactive pages unloaded",
            (_, true) => "Some inactive pages unloaded",
            _ => "Inactive pages unloaded",
        })
    }

    fn remember(&mut self, url: Url) {
        if !matches!(url.scheme(), "https" | "http" | "file" | "data") {
            return;
        }
        if self.closed.len() == LIMIT {
            self.closed.pop_front();
        }
        self.closed.push_back(url);
    }

    fn id_index(&self, id: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|tab| tab.id.as_deref() == Some(id))
    }

    // Called only after the closing target has been removed. If the parent
    // was itself closed or unloaded, prefer the adjacent tab as before.
    fn after_close(&self, old: usize, opener: Option<&str>) -> usize {
        opener
            .and_then(|id| self.id_index(id))
            .unwrap_or_else(|| old.min(self.entries.len().saturating_sub(1)))
    }
}

impl State {
    pub(super) fn palette_visible(&self) -> bool {
        self.tabs.palette.is_some()
    }
    pub(super) fn shows_page(&self) -> bool {
        !self.palette_visible() && matches!(self.controls.view, View::Page)
    }

    fn update_tab(&mut self, index: usize, title: &str, raw: &str) {
        let tab = &mut self.tabs.entries[index];
        tab.title = title.chars().take(256).collect();
        if let Some(url) = permitted(raw) {
            tab.url = url.clone();
            if index == self.tabs.active {
                self.target = url;
            }
        }
    }

    // Chromium can send targetInfoChanged before the document sets its
    // title, and omit the later notification entirely. Sample the browser's
    // own metadata at navigation boundaries, never on every painted frame.
    pub(super) async fn refresh_location(
        &mut self,
        cdp: &mut CdpSession,
        session: &str,
    ) -> Result<(), Error> {
        let Some(index) = self
            .tabs
            .entries
            .iter()
            .position(|tab| tab.session.as_deref() == Some(session))
        else {
            return Ok(());
        };
        let Some(id) = self.tabs.entries[index].id.as_deref() else {
            return Ok(());
        };
        let reply = match cdp
            .send("Target.getTargetInfo", json!({"targetId":id}))
            .await
        {
            Ok(reply) => reply,
            Err(CdpError::Protocol(_) | CdpError::Timeout) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let info = &reply.result["targetInfo"];
        if info["targetId"].as_str() == Some(id) && info["type"] == "page" {
            self.update_tab(
                index,
                info["title"].as_str().unwrap_or_default(),
                info["url"].as_str().unwrap_or_default(),
            );
        }
        Ok(())
    }

    pub(super) fn metadata(&mut self, event: &CdpEvent, session_id: &str) -> bool {
        if event.method == "Target.targetInfoChanged" || event.method == "Target.targetCreated" {
            let info = &event.params["targetInfo"];
            if info["type"] != "page" {
                return false;
            }
            if let Some(index) = info["targetId"]
                .as_str()
                .and_then(|id| self.tabs.id_index(id))
            {
                self.update_tab(
                    index,
                    info["title"].as_str().unwrap_or_default(),
                    info["url"].as_str().unwrap_or_default(),
                );
            } else if event.method == "Target.targetCreated" {
                return true;
            }
        } else if event.method == "Target.targetDestroyed" {
            if let Some(id) = event.params["targetId"].as_str() {
                self.tabs.closing.retain(|i| i != id);
                return self.tabs.id_index(id).is_some();
            }
        } else if event.method == "Page.frameNavigated"
            && event.session_id.as_deref() == Some(session_id)
        {
            let frame = &event.params["frame"];
            if frame.get("parentId").is_none()
                && let Some(url) = frame["url"].as_str().and_then(permitted)
            {
                self.target = url.clone();
                self.tabs.entries[self.tabs.active].url = url;
            }
        }
        false
    }

    pub(super) async fn sync_tabs(
        &mut self,
        engine: &mut Engine,
        cancel: &Cancellation,
        clock: &SystemClock,
    ) -> Result<Action, Error> {
        let had_hints = self.hints.is_some();
        self.cancel_hints(engine).await?;
        let pages = engine.cdp.page_targets().await?;
        let active_id = self.tabs.entries[self.tabs.active].id.clone();
        let opener = self.tabs.entries[self.tabs.active].opener.clone();
        let old_index = self.tabs.active;
        self.tabs.entries.retain(|t| {
            t.id.as_ref()
                .is_none_or(|id| pages.iter().any(|p| p.target_id == *id))
        });
        let current = active_id.and_then(|id| self.tabs.id_index(&id));
        // An earlier tab may have disappeared. Restore the active identity
        // before assigning titles and URLs to the remaining tab indices.
        self.tabs.active = current.unwrap_or(0);
        let mut added = None;
        for page in pages {
            if let Some(index) = self.tabs.id_index(&page.target_id) {
                self.update_tab(index, &page.title, &page.url);
                continue;
            }
            if self.tabs.closing.contains(&page.target_id) {
                continue;
            }
            if self.tabs.entries.len() >= LIMIT {
                let _ = engine.cdp.close_page(&page.target_id).await;
                self.controls.notice = Some("Tab limit reached");
                continue;
            }
            let Some(url) = permitted(&page.url).or_else(|| {
                page.url
                    .is_empty()
                    .then(|| Url::parse(ABOUT_BLANK).ok())
                    .flatten()
            }) else {
                continue;
            };
            let mut tab = Tab::pending(url);
            tab.id = Some(page.target_id);
            tab.opener = page.opener_id;
            tab.title = page.title.chars().take(256).collect();
            added = Some(self.tabs.entries.len());
            self.tabs.entries.push(tab);
        }
        if self.tabs.entries.is_empty() {
            return Ok(Action::Quit);
        }
        let index = added
            .or(current)
            .unwrap_or_else(|| self.tabs.after_close(old_index, opener.as_deref()));
        // A background page may close itself without changing the tab strip's
        // height. Discard the palette's old index mapping in that case too.
        let dismissed = self.tabs.palette.take().is_some();
        if !had_hints
            && !dismissed
            && current == Some(index)
            && self.rows == self.tabs.rows(self.screen_rows)
        {
            return Ok(Action::Controls);
        }
        self.select_tab(engine, index, current.is_some(), cancel, clock)
            .await
    }

    async fn select_tab(
        &mut self,
        engine: &mut Engine,
        index: usize,
        save: bool,
        cancel: &Cancellation,
        clock: &SystemClock,
    ) -> Result<Action, Error> {
        if index >= self.tabs.entries.len() {
            return Ok(Action::Ignore);
        }
        self.find = None;
        engine.stop_feed().await?;
        let old = self.tabs.active;
        let changed = old != index || !save;
        if save && changed {
            let tab = &mut self.tabs.entries[old];
            tab.url = self.target.clone();
            tab.zoom = self.layout_density;
            let next = self.controls.fresh(false);
            tab.saved = Some(std::mem::replace(&mut self.controls, next));
        }
        let tab = &mut self.tabs.entries[index];
        let created = tab.id.is_none();
        if created {
            tab.id = Some(engine.cdp.create_page().await?);
        }
        let id = tab.id.as_deref().ok_or(Error::StateUnavailable)?;
        if tab.session.is_none() {
            let mut target = engine.cdp.attach_page(id).await?;
            target.page_enable().await?;
            tab.session = Some(target.session_id().to_string());
        }
        if tab.frozen {
            let session = tab.session.as_deref().ok_or(Error::StateUnavailable)?;
            engine
                .cdp
                .send_in_session(
                    session,
                    "Page.setWebLifecycleState",
                    json!({"state":"active"}),
                )
                .await?;
            tab.frozen = false;
        }
        engine.cdp.activate_page(id).await?;
        engine.target_session_id = tab.session.clone().ok_or(Error::StateUnavailable)?;
        if changed {
            let home = created && matches!(tab.url.as_str(), ABOUT_BLANK | "about:newtab");
            self.controls = tab
                .saved
                .take()
                .unwrap_or_else(|| self.controls.fresh(home));
            self.target = if home {
                Url::parse(ABOUT_BLANK)?
            } else {
                tab.url.clone()
            };
            self.layout_density = tab.zoom.or(self.default_density);
        }
        self.tabs.record_visit(index);
        // Chrome freezes only background targets. Keep a single active renderer
        // and resume a frozen page before requesting a new screenshot from it.
        if save && changed && self.tabs.freeze_background {
            let previous = &mut self.tabs.entries[old];
            if let Some(session) = &previous.session {
                match engine
                    .cdp
                    .send_in_session(
                        session,
                        "Page.setWebLifecycleState",
                        json!({"state":"frozen"}),
                    )
                    .await
                {
                    Ok(_) => previous.frozen = true,
                    Err(CdpError::Protocol(_)) => {
                        self.tabs.freeze_background = false;
                        self.controls.notice = Some("Background pause unavailable");
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let rows = self.tabs.rows(self.screen_rows);
        let (viewport, input) = self.prepare_resize(self.columns, rows)?;
        let mut target = engine.cdp.session(engine.target_session_id.clone())?;
        target
            .set_device_metrics(viewport.width(), viewport.height(), self.device_scale)
            .await?;
        let control = TerminalTransactionControl::new(cancel, clock, None);
        self.commit_resize(viewport, input, self.columns, rows, &control)?;
        self.frame.reset_controlled(&control)?;
        self.invalidate_image();
        if created && self.target.as_str() != ABOUT_BLANK {
            let url = self.target.clone();
            // Navigation clears old notices. Preserve the result of this switch
            // unless the navigation itself failed and needs the user's attention.
            let switch_notice = self.controls.notice.take();
            controls::navigate(engine, self, url).await?;
            self.controls.notice = self.controls.notice.or(switch_notice);
        }
        Ok(Action::Render)
    }

    pub(super) async fn new_tab(
        &mut self,
        engine: &mut Engine,
        url: Url,
        cancel: &Cancellation,
        clock: &SystemClock,
    ) -> Result<Action, Error> {
        if self.tabs.entries.len() >= LIMIT {
            self.controls.notice = Some("Tab limit reached (16)");
            return Ok(Action::Controls);
        }
        let next = self.tabs.entries.len();
        let mut tab = Tab::pending(url);
        tab.opener = self.tabs.entries[self.tabs.active].id.clone();
        self.tabs.entries.push(tab);
        self.select_tab(engine, next, true, cancel, clock).await
    }

    async fn close_tab(
        &mut self,
        engine: &mut Engine,
        cancel: &Cancellation,
        clock: &SystemClock,
    ) -> Result<Action, Error> {
        if self.tabs.entries.len() == 1 {
            return Ok(Action::Quit);
        }
        self.find = None;
        engine.stop_feed().await?;
        let old = self.tabs.active;
        let id = self.tabs.entries[old]
            .id
            .clone()
            .ok_or(Error::StateUnavailable)?;
        engine.cdp.close_page(&id).await?;
        self.tabs.retire(id);
        self.tabs.remember(self.target.clone());
        let tab = self.tabs.entries.remove(old);
        let index = self.tabs.after_close(old, tab.opener.as_deref());
        self.select_tab(engine, index, false, cancel, clock).await
    }
}

pub(super) async fn discover(cdp: &mut CdpSession) -> Result<(), CdpError> {
    // Only receive top-level pages. Worker and subframe targets cannot become tabs.
    cdp.send(
        "Target.setDiscoverTargets",
        json!({"discover":true,"filter":[{"type":"page"}]}),
    )
    .await?;
    Ok(())
}

fn key_command(input: &InputEvent) -> Option<Command> {
    let InputEvent::Key {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        ..
    } = input
    else {
        return None;
    };
    if *code == KeyCode::Function(7) && modifiers.is_empty() {
        return Some(Command::Demo);
    }
    if modifiers.contains(Modifiers::CONTROL) {
        return match code {
            KeyCode::Character('t' | 'T') if modifiers.contains(Modifiers::SHIFT) => {
                Some(Command::Reopen)
            }
            KeyCode::PageUp if modifiers.contains(Modifiers::SHIFT) => Some(Command::MoveLeft),
            KeyCode::PageDown if modifiers.contains(Modifiers::SHIFT) => Some(Command::MoveRight),
            KeyCode::Character('t' | 'T') => Some(Command::New),
            KeyCode::Character('w' | 'W') => Some(Command::Close),
            KeyCode::Character('n' | 'N') | KeyCode::PageDown => Some(Command::Next),
            KeyCode::Character('p' | 'P') | KeyCode::PageUp => Some(Command::Previous),
            KeyCode::Tab if modifiers.contains(Modifiers::SHIFT) => Some(Command::Previous),
            KeyCode::Tab => Some(Command::Next),
            _ => None,
        };
    }
    if modifiers.contains(Modifiers::ALT) {
        return match code {
            KeyCode::Character('0') => Some(Command::Recent),
            KeyCode::Character(c @ '1'..='9') => Some(Command::Switch((*c as u8 - b'1') as usize)),
            KeyCode::Character('u' | 'U') => Some(Command::Reopen),
            _ => None,
        };
    }
    None
}

fn toggle_palette(input: &InputEvent) -> bool {
    matches!(input,InputEvent::Key{code:KeyCode::Character('k'|'K'),modifiers,kind:KeyEventKind::Press,..} if modifiers.contains(Modifiers::CONTROL))
        || matches!(
            input,
            InputEvent::Key {
                code: KeyCode::Function(4),
                kind: KeyEventKind::Press,
                ..
            }
        )
}

pub(super) fn is_shortcut(input: &InputEvent) -> bool {
    key_command(input).is_some() || toggle_palette(input)
}

pub(super) async fn route(
    running: &mut Option<Engine>,
    state: &mut State,
    input: &InputEvent,
    cancel: &Cancellation,
    clock: &SystemClock,
) -> Result<Option<Action>, Error> {
    let rows = page_rows(state.rows);
    if toggle_palette(input) {
        state.tabs.palette = if state.palette_visible() {
            None
        } else {
            if let Some(engine) = running.as_mut() {
                let pages = match engine.cdp.page_targets().await {
                    Ok(pages) => pages,
                    Err(CdpError::Timeout | CdpError::Protocol(_)) => Vec::new(),
                    Err(error) => return Err(error.into()),
                };
                for page in pages {
                    if let Some(index) = state.tabs.id_index(&page.target_id) {
                        state.update_tab(index, &page.title, &page.url);
                    }
                }
            }
            Some(
                Palette::new(
                    &state.tabs.titles(state.language),
                    state.tabs.active,
                    !state.tabs.closed.is_empty(),
                    state.language,
                )
                .with_hosts(state.tabs.entries.iter().map(|tab| tab.url.host_str())),
            )
        };
        return Ok(Some(Action::Render));
    }
    let strip_hit = match input {
        InputEvent::Mouse {
            button: MouseButton::Left,
            column,
            row,
            pressed: true,
            ..
        } if state.rows < state.screen_rows && *row == state.rows => tab_ui::hit(
            &state.tabs.titles(state.language),
            state.tabs.active,
            state.columns,
            *column,
        ),
        _ => None,
    };
    let command = if let Some(command) = key_command(input).or(strip_hit) {
        command
    } else if let Some(palette) = &mut state.tabs.palette {
        match palette.input(input, rows) {
            PaletteAction::Ignore => return Ok(Some(Action::Ignore)),
            PaletteAction::Redraw => return Ok(Some(Action::Render)),
            PaletteAction::Cancel => {
                state.tabs.palette = None;
                return Ok(Some(Action::Render));
            }
            PaletteAction::Run(command) => command,
        }
    } else {
        return Ok(None);
    };
    let from_palette = state.tabs.palette.take().is_some();
    let engine = running.as_mut().ok_or(Error::StateUnavailable)?;
    let count = state.tabs.entries.len();
    let active = state.tabs.active;
    let action = match command {
        Command::New => {
            state
                .new_tab(engine, Url::parse(ABOUT_BLANK)?, cancel, clock)
                .await?
        }
        Command::Close => state.close_tab(engine, cancel, clock).await?,
        Command::Duplicate => {
            state
                .refresh_location(&mut engine.cdp, &engine.target_session_id)
                .await?;
            if matches!(state.target.scheme(), "http" | "https" | "file" | "data") {
                state
                    .new_tab(engine, state.target.clone(), cancel, clock)
                    .await?
            } else {
                state.controls.notice = Some("This page has no reusable address");
                Action::Controls
            }
        }
        Command::Recent => {
            if let Some(index) = state.tabs.recent() {
                state.select_tab(engine, index, true, cancel, clock).await?
            } else {
                state.controls.notice = Some("No previous tab yet");
                Action::Controls
            }
        }
        Command::MoveLeft | Command::MoveRight => {
            let moved = state
                .tabs
                .move_active(if command == Command::MoveLeft { -1 } else { 1 });
            state.controls.notice = if moved {
                None
            } else {
                Some("Tab is already at the edge")
            };
            Action::Controls
        }
        Command::Reopen => {
            if count < LIMIT
                && let Some(url) = state.tabs.closed.pop_back()
            {
                state.new_tab(engine, url, cancel, clock).await?
            } else {
                state.controls.notice = Some(if count >= LIMIT {
                    "Tab limit reached (16)"
                } else {
                    "No closed tabs"
                });
                Action::Controls
            }
        }
        Command::Next | Command::Previous | Command::Switch(_) => {
            let index = match command {
                Command::Next => (active + 1) % count,
                Command::Previous => (active + count - 1) % count,
                Command::Switch(index) => index,
                _ => active,
            };
            if index == active || index >= count {
                Action::Ignore
            } else {
                state.select_tab(engine, index, true, cancel, clock).await?
            }
        }
        Command::Unload => {
            if tab_ui::can_show_warning(state.columns, rows, state.language) {
                state.controls.notice = Some(state.tabs.unload_inactive(&mut engine.cdp).await?);
            } else {
                state.controls.notice = Some("Enlarge the terminal to unload tabs");
            }
            Action::Render
        }
        Command::Language => {
            state.language.toggle();
            state.controls.notice = None;
            Action::Render
        }
        Command::Quit => Action::Quit,
        Command::Address => {
            state.controls.address = Some(super::location::Location::current(&state.target));
            Action::Controls
        }
        Command::Help => {
            state.controls.address = None;
            state.controls.show(View::Help);
            Action::Render
        }
        Command::Reader => {
            state.controls.address = None;
            state.open_reader(engine).await;
            Action::Render
        }
        Command::Find => {
            state.controls.show(View::Page);
            state.start_find()
        }
        Command::Hints => state.open_hints(engine).await?,
        Command::Demo => {
            let url = Url::parse(&crate::demo_url())?;
            if state.target.as_str() == ABOUT_BLANK {
                state.controls.address = None;
                controls::navigate(engine, state, url).await?
            } else {
                state.new_tab(engine, url, cancel, clock).await?
            }
        }
        Command::Links => {
            state.controls.address = None;
            controls::open_links(engine, state).await?
        }
        Command::Back | Command::Forward => {
            controls::history(engine, state, if command == Command::Back { -1 } else { 1 }).await?
        }
        Command::Reload => {
            state.controls.show(View::Page);
            state.controls.address = None;
            controls::reload(engine).await?
        }
        Command::ZoomIn | Command::ZoomOut => {
            state.controls.address = None;
            state.controls.show(View::Page);
            apply_zoom(
                running,
                state,
                if command == Command::ZoomIn {
                    ZoomDirection::In
                } else {
                    ZoomDirection::Out
                },
                cancel,
                clock,
            )
            .await?;
            Action::Render
        }
    };
    Ok(Some(if from_palette && !matches!(action, Action::Quit) {
        Action::Render
    } else {
        action
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_tabs_follow_the_document_across_reordering_and_close() -> Result<(), Error> {
        let first = Url::parse("https://a.test/")?;
        let mut tabs = Tabs::new(
            &first,
            &["https://b.test".into(), "https://c.test".into()],
            false,
        )?;
        assert_eq!(tabs.recent(), None);
        assert!(!tabs.move_active(-1));
        tabs.record_visit(2);
        assert_eq!(tabs.recent(), Some(0));
        assert!(tabs.move_active(-1));
        assert!(tabs.move_active(-1));
        assert_eq!(tabs.entries[tabs.active].url.host_str(), Some("c.test"));
        assert_eq!(tabs.recent(), Some(1));
        tabs.record_visit(1);
        assert_eq!(tabs.recent(), Some(0));
        tabs.entries.remove(0);
        tabs.active = 0;
        assert_eq!(tabs.recent(), None);
        Ok(())
    }

    #[test]
    fn returning_to_an_opener_uses_its_live_id_or_an_adjacent_tab() -> Result<(), Error> {
        let url = Url::parse("https://example.org")?;
        let mut tabs = Tabs::new(&url, &[url.to_string(), url.to_string()], false)?;
        tabs.entries[0].id = Some("one".into());
        tabs.entries[1].id = Some("two".into());
        tabs.entries[2].id = Some("three".into());
        assert_eq!(tabs.after_close(3, Some("two")), 1);
        tabs.entries.remove(0);
        assert_eq!(tabs.after_close(2, Some("two")), 0);
        assert_eq!(tabs.after_close(2, Some("one")), 1);
        assert_eq!(tabs.after_close(0, None), 0);
        Ok(())
    }

    #[test]
    fn unload_keeps_only_a_matching_and_reloadable_page_url() {
        let mut info =
            json!({"type":"page","targetId":"a","url":"https://example.org/new#section"});
        assert_eq!(
            reload_url(&info, "a").as_ref().map(Url::as_str),
            Some("https://example.org/new#section")
        );
        assert!(reload_url(&info, "different").is_none());
        for unsupported in [
            "blob:https://example.org/id",
            "about:blank",
            "https://user:pass@example.org",
        ] {
            info["url"] = json!(unsupported);
            assert!(reload_url(&info, "a").is_none());
        }
    }
}
