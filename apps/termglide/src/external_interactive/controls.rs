//! Terminal-owned views and shortcuts. Never send an address edit or reader input to a site.

use std::io::Write;

use tg_core::{Cancellation, SystemClock};
use tg_terminal::{InputEvent, KeyCode, KeyEventKind, Modifiers, TerminalTransactionControl};
use tg_url::resolve_address;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use url::Url;

use super::location::Location;
use super::{
    ExternalInteractiveError, ExternalInteractiveState, InteractiveOptions, RunningExternalEngine,
    ZoomDirection, apply_zoom,
};
use crate::address_bar::Edit;
use crate::external::visible_text;
use crate::links::{LinkAction, Links};
use crate::reader::Reader;

pub(super) enum View {
    Page,
    Help,
    Reader(Reader),
    Links(Links),
}

pub(super) struct Controls {
    pub(super) view: View,
    panels: Vec<View>,
    pub(super) address: Option<Location>,
    pub(super) notice: Option<&'static str>,
    pub(super) search_template: String,
}

// A second shortcut can be pressed before the first release, even across a
// tab switch. Terminals that emit only presses must not grow this indefinitely.
#[derive(Default)]
pub(super) struct LocalKeys(Vec<KeyCode>);

impl LocalKeys {
    pub(super) fn consume(&mut self, code: &KeyCode) {
        self.remove(code);
        if self.0.len() == 64 {
            self.0.remove(0);
        }
        self.0.push(code.clone());
    }

    fn remove(&mut self, code: &KeyCode) -> bool {
        if let Some(index) = self.0.iter().position(|entry| entry == code) {
            self.0.remove(index);
            return true;
        }
        false
    }
}

impl Controls {
    // Each tab retains at most one instance of each local panel. Jumping
    // back to an earlier one restores its query and discards panels above it.
    pub(super) fn show(&mut self, next: View) {
        use std::mem::discriminant;
        if matches!(next, View::Page) {
            self.panels.clear();
            self.view = next;
        } else if discriminant(&next) == discriminant(&self.view) {
            self.view = next;
        } else if let Some(index) = self
            .panels
            .iter()
            .position(|view| discriminant(view) == discriminant(&next))
        {
            self.view = self.panels.remove(index);
            self.panels.truncate(index);
        } else {
            let previous = std::mem::replace(&mut self.view, next);
            if !matches!(previous, View::Page) {
                self.panels.push(previous);
            }
        }
    }

    fn back(&mut self) {
        self.view = self.panels.pop().unwrap_or(View::Page);
    }

    pub(super) fn resize(&mut self, columns: u16, rows: u16) {
        for view in self
            .panels
            .iter_mut()
            .chain(std::iter::once(&mut self.view))
        {
            match view {
                View::Reader(reader) => reader.resize(columns, rows),
                View::Links(links) => links.reset_pointer(),
                _ => {}
            }
        }
    }

    pub(super) fn fresh(&self, home: bool) -> Self {
        Self::new(
            InteractiveOptions {
                search_template: self.search_template.clone(),
                ..Default::default()
            },
            home,
        )
    }
    pub(super) fn new(options: InteractiveOptions, home: bool) -> Self {
        Self {
            view: if home { View::Help } else { View::Page },
            panels: Vec::new(),
            address: home.then(Location::default),
            notice: None,
            search_template: options.search_template,
        }
    }
}

pub(super) enum Action {
    Quit,
    Forward,
    Ignore,
    Controls,
    Render,
}

impl ExternalInteractiveState {
    pub(super) async fn open_reader(&mut self, engine: &mut RunningExternalEngine) {
        let Ok(mut target) = engine.cdp.session(engine.target_session_id.clone()) else {
            self.controls.notice = Some("Reader unavailable");
            return;
        };
        let budget = self.frame.max_ansi_bytes.min(128 * 1024);
        match visible_text(&mut target, budget, true).await {
            Ok(snapshot) if !snapshot.text.trim().is_empty() => {
                let mut reader =
                    Reader::new(&snapshot.text, self.columns, self.rows.saturating_sub(1));
                reader.set_headings(&snapshot.headings);
                if let Some(article) = snapshot.article_start {
                    reader.jump_to_article(&article);
                }
                self.controls.show(View::Reader(reader));
            }
            _ => self.controls.notice = Some("No readable text on this page"),
        }
    }

    pub(super) fn draw_controls(&self, out: &mut Vec<u8>) -> std::io::Result<()> {
        let controls = &self.controls;
        let language = self.language;
        self.tabs
            .strip(out, self.columns, self.screen_rows, language)?;
        let text = if let Some(palette) = &self.tabs.palette {
            if palette.confirming() {
                language
                    .pick(" Esc Cancel   Ctrl-C Quit ", " Esc 취소   Ctrl-C 종료 ")
                    .to_owned()
            } else {
                language
                    .pick(
                        " Commands   Enter Run   Esc Back   Ctrl-C Quit ",
                        " 명령   Enter 실행   Esc 뒤로   Ctrl-C 종료 ",
                    )
                    .to_owned()
            }
        } else if controls.address.is_some() && controls.notice == Some("Tab limit reached (16)") {
            language
                .pick(
                    " Tab limit (16)   Ctrl-W Close   Esc Cancel ",
                    " 탭 한도 16개   Ctrl-W 닫기   Esc 취소 ",
                )
                .to_owned()
        } else if let Some(bar) = &controls.address {
            return bar.draw(out, self.rows, self.columns, language);
        } else if let Some(find) = &self.find {
            return find.draw(out, self.rows, self.columns, language);
        } else if let Some(hints) = &self.hints {
            hints.status(self.columns, language)
        } else if let Some(notice) = controls.notice {
            format!(
                " {}   {}",
                language.label(notice),
                language.pick(
                    "g URL   ? Help   Ctrl-C Quit ",
                    "g 주소   ? 도움말   Ctrl-C 종료 "
                )
            )
        } else {
            match &controls.view {
                View::Reader(reader) => reader.status(language),
                View::Links(links) => links.status(language),
                View::Help => language
                    .pick(
                        " g URL or search   Esc Close   Ctrl-C Quit ",
                        " g 주소 또는 검색어   Esc 닫기   Ctrl-C 종료 ",
                    )
                    .to_owned(),
                View::Page => page_status(&self.target, self.columns, language),
            }
        };
        let mut remaining = usize::from(self.columns);
        let mut width = 0;
        for g in text.graphemes(true) {
            if g.width() > remaining {
                break;
            }
            remaining -= g.width();
            width += g.len();
        }
        write!(
            out,
            "\x1b[{};1H\x1b[0m\x1b[2K\x1b[7m{}\x1b[0m",
            self.rows,
            &text[..width]
        )
    }
}

fn page_status(url: &Url, columns: u16, language: crate::UiLanguage) -> String {
    let hint = if language == crate::UiLanguage::Ko {
        match columns {
            0..=24 => " g 주소  r 읽기  ^C 종료",
            25..=39 => " g 주소  r 읽기  ? 도움말  ^C 종료 ",
            40..=74 => " g 주소  r 읽기  f 링크  ?  ^C 종료 ",
            75..=109 => " g 주소  r 읽기  f 링크  h 표식  ^K 명령  ? 도움말  Ctrl-C 종료 ",
            _ => {
                " g 주소  r 읽기  f 링크  h 표식  ^F 찾기  [ ] 기록  ^K 명령  ? 도움말  Ctrl-C 종료 "
            }
        }
    } else {
        match columns {
            0..=24 => " g URL  r Read  ^C Quit",
            25..=39 => " g URL  r Read  ? Help  ^C Quit ",
            40..=74 => " g URL  r Read  f Links  ?  Ctrl-C Quit ",
            75..=109 => " g URL  r Read  f Links  h Hints  ^K Menu  ? Help  Ctrl-C Quit ",
            _ => {
                " g URL  r Read  f Links  h Hints  ^F Find  [ ] History  ^K Menu  ? Help  Ctrl-C Quit "
            }
        }
    };
    let origin = match url.scheme() {
        "http" | "https" => url.origin().ascii_serialization(),
        "file" => language.label("Local file").to_owned(),
        "data" => language.label("Data page").to_owned(),
        _ => "TermGlide".to_owned(),
    };
    // Preserve the complete origin or omit it. Never echo paths, credentials or search terms.
    if origin.width() + 3 + hint.width() <= usize::from(columns) {
        format!(" {origin} |{hint}")
    } else {
        hint.to_owned()
    }
}

pub(super) fn address_url(text: &str, template: &str) -> Option<Url> {
    let input = resolve_address(text, template).ok()?;
    let url = Url::parse(input.serialized()).ok()?;
    (url.username().is_empty() && url.password().is_none()).then_some(url)
}

// Back/forward cache restores can briefly leave Chrome without an active
// compositor. Wait for a commit signal before the first capture. A cached
// or same-document navigation may never send it, so always cap the wait.
async fn settle_navigation(
    target: &mut tg_network::CdpTargetSession<'_>,
) -> Result<(), ExternalInteractiveError> {
    if let Ok(event) = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        target.wait_for_event("Page.frameStoppedLoading"),
    )
    .await
    {
        event?;
    }
    Ok(())
}

async fn submit(
    engine: &mut RunningExternalEngine,
    state: &mut ExternalInteractiveState,
    bar: Location,
) -> Result<Action, ExternalInteractiveError> {
    if bar.text().trim().is_empty() {
        return Ok(Action::Controls);
    }
    let Some(url) = address_url(bar.text(), &state.controls.search_template) else {
        state.controls.notice = Some("Invalid address");
        return Ok(Action::Controls);
    };
    navigate(engine, state, url).await
}

pub(super) async fn navigate(
    engine: &mut RunningExternalEngine,
    state: &mut ExternalInteractiveState,
    url: Url,
) -> Result<Action, ExternalInteractiveError> {
    state.controls.notice = None;
    let mut target = engine.cdp.session(engine.target_session_id.clone())?;
    // The live loop follows subsequent load/paint events. A fragment-only change
    // doesn't fire Page.loadEventFired and must never hold up the event stream.
    match target.navigate(url.as_str()).await {
        Ok(nav) if nav.error_text.as_deref().is_none_or(str::is_empty) => {
            if nav.loader_id.is_some() {
                settle_navigation(&mut target).await?;
            }
            state.target = url;
            state.controls.show(View::Page);
        }
        Ok(_) | Err(tg_network::CdpError::Protocol(_) | tg_network::CdpError::Timeout) => {
            state.controls.notice = Some("Could not load page");
        }
        Err(error) => return Err(error.into()),
    }
    Ok(Action::Render)
}

pub(super) async fn handle_input(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    input: &InputEvent,
    cancellation: &Cancellation,
    clock: &SystemClock,
) -> Result<Action, ExternalInteractiveError> {
    if let InputEvent::Key {
        code,
        kind: KeyEventKind::Release,
        ..
    } = input
    {
        if state.local_keys.remove(code) {
            return Ok(Action::Ignore);
        }
        return Ok(
            if state.controls.address.is_none()
                && state.shows_page()
                && state.hints.is_none()
                && state.find.is_none()
            {
                Action::Forward
            } else {
                Action::Ignore
            },
        );
    }
    let was_page = state.shows_page();
    let had_overlay = state.hints.is_some() || state.find.is_some();
    let local_action = if state.find.is_some() {
        let engine = running
            .as_mut()
            .ok_or(ExternalInteractiveError::StateUnavailable)?;
        state.find_input(engine, input).await?
    } else if state.hints.is_some() {
        let engine = running
            .as_mut()
            .ok_or(ExternalInteractiveError::StateUnavailable)?;
        state.hint_input(engine, input, cancellation, clock).await?
    } else {
        None
    };
    let action = if let Some(action) = local_action {
        action
    } else if let Some(action) =
        super::tabs::route(running, state, input, cancellation, clock).await?
    {
        action
    } else if matches!(input,InputEvent::Mouse{row,column,..} if *row>=state.rows.saturating_sub(1)||*column>=state.columns)
    {
        Action::Ignore
    } else {
        route_input(running, state, input, cancellation, clock).await?
    };
    let action = if had_overlay
        && state.hints.is_none()
        && state.find.is_none()
        && matches!(action, Action::Ignore | Action::Controls)
    {
        Action::Render
    } else {
        action
    };
    if let InputEvent::Key { code, .. } = input {
        if matches!(action, Action::Forward) {
            state.local_keys.remove(code);
        } else {
            state.local_keys.consume(code);
        }
    }
    if !was_page && state.shows_page() {
        state.invalidate_image();
        state
            .frame
            .reset_controlled(&TerminalTransactionControl::new(cancellation, clock, None))?;
    }
    Ok(action)
}

async fn route_input(
    running: &mut Option<RunningExternalEngine>,
    state: &mut ExternalInteractiveState,
    input: &InputEvent,
    cancellation: &Cancellation,
    clock: &SystemClock,
) -> Result<Action, ExternalInteractiveError> {
    let engine = running
        .as_mut()
        .ok_or(ExternalInteractiveError::StateUnavailable)?;
    let in_new_tab = matches!(input,InputEvent::Key{code:KeyCode::Enter,kind:KeyEventKind::Press,modifiers,..} if modifiers.intersects(Modifiers::ALT|Modifiers::CONTROL));
    if let Some(bar) = &mut state.controls.address {
        state.controls.notice = None;
        if in_new_tab {
            if state.tabs.full() {
                state.controls.notice = Some("Tab limit reached (16)");
                return Ok(Action::Controls);
            }
            if let Some(url) = address_url(bar.text(), &state.controls.search_template) {
                state.controls.address = None;
                return state.new_tab(engine, url, cancellation, clock).await;
            }
            return Ok(Action::Ignore);
        }
        if let InputEvent::Key {
            code: code @ (KeyCode::Up | KeyCode::Down),
            modifiers,
            ..
        } = input
            && modifiers.is_empty()
        {
            let mut target = engine.cdp.session(engine.target_session_id.clone())?;
            bar.recall(&mut target, *code == KeyCode::Up).await?;
            return Ok(Action::Controls);
        }
        return match bar.edit(input) {
            Edit::Submit => {
                let bar = state.controls.address.take().unwrap_or_default();
                submit(engine, state, bar).await
            }
            Edit::Cancel => {
                state.controls.address = None;
                Ok(Action::Controls)
            }
            Edit::Redraw => Ok(Action::Controls),
            Edit::None => Ok(Action::Ignore),
        };
    }
    if matches!(input, InputEvent::Key {
        code: KeyCode::Character('r' | 'R'), modifiers, kind: KeyEventKind::Press, ..
    } if *modifiers == Modifiers::CONTROL)
        && let View::Reader(reader) = &mut state.controls.view
    {
        let mut target = engine.cdp.session(engine.target_session_id.clone())?;
        let budget = state.frame.max_ansi_bytes.min(128 * 1024);
        match visible_text(&mut target, budget, true).await {
            Ok(snapshot) if !snapshot.text.trim().is_empty() => {
                reader.refresh(&snapshot.text, &snapshot.headings);
                state.controls.notice = None;
            }
            _ => state.controls.notice = Some("Could not refresh reader"),
        }
        return Ok(Action::Render);
    }
    if matches!(input, InputEvent::Key { code:KeyCode::Character('f' | 'F'), modifiers,kind:KeyEventKind::Press,.. } if *modifiers == Modifiers::CONTROL)
    {
        if let View::Reader(reader) = &mut state.controls.view {
            reader.start_search();
            return Ok(Action::Render);
        }
        if state.shows_page() {
            return Ok(state.start_find());
        }
    }
    // Leave printable keys to the active panel (including its search field),
    // while keeping terminal-level navigation available from every panel.
    let global = match input {
        InputEvent::Key {
            code: KeyCode::Left | KeyCode::Right,
            modifiers,
            ..
        } => modifiers.contains(Modifiers::ALT),
        InputEvent::Key {
            code: KeyCode::Character('l' | 'L'),
            modifiers,
            ..
        } => modifiers.contains(Modifiers::CONTROL),
        InputEvent::Key {
            code: KeyCode::Function(1..=3),
            ..
        } => true,
        _ => false,
    };
    if !global && let View::Links(links) = &mut state.controls.view {
        state.controls.notice = None;
        let enter = InputEvent::Key {
            code: KeyCode::Enter,
            kind: KeyEventKind::Press,
            modifiers: Modifiers::empty(),
            shifted_key: None,
            base_layout_key: None,
            text: None,
        };
        return match links.handle_input(
            if in_new_tab { &enter } else { input },
            state.rows.saturating_sub(1),
        ) {
            LinkAction::Close => {
                state.controls.back();
                Ok(Action::Render)
            }
            LinkAction::Open(url) if in_new_tab => {
                state.new_tab(engine, url, cancellation, clock).await
            }
            LinkAction::Open(url) => navigate(engine, state, url).await,
            LinkAction::Redraw => Ok(Action::Render),
            LinkAction::Ignore => Ok(Action::Ignore),
        };
    }
    if !global
        && let View::Reader(reader) = &mut state.controls.view
        && reader.handle_input(input)
    {
        state.controls.notice = None;
        return Ok(Action::Render);
    }
    let on_page = matches!(state.controls.view, View::Page);
    if on_page && matches!(input, InputEvent::Paste(_)) {
        state.controls.notice = None;
    }
    let fallback = if on_page {
        Action::Forward
    } else {
        Action::Ignore
    };
    let InputEvent::Key {
        code, modifiers, ..
    } = input
    else {
        return Ok(fallback);
    };
    let ctrl = modifiers.contains(Modifiers::CONTROL);
    let alt = modifiers.contains(Modifiers::ALT);
    let plain = !modifiers.intersects(
        Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER | Modifiers::META | Modifiers::HYPER,
    );
    let shortcut = matches!(
        code,
        KeyCode::Character('g' | 'r' | 'f' | 'h' | 'l' | '+' | '-' | '?' | '[' | ']')
    );
    if plain && on_page && shortcut {
        let mut target = engine.cdp.session(engine.target_session_id.clone())?;
        if target.focused_editable().await.unwrap_or(true) {
            return Ok(Action::Forward);
        }
    }

    state.controls.notice = None;
    match code {
        KeyCode::Function(6) | KeyCode::Character('h') if plain && on_page => {
            state.open_hints(engine).await
        }
        KeyCode::Character('g') if plain => {
            state.controls.address = Some(Location::default());
            Ok(Action::Controls)
        }
        KeyCode::Character('l' | 'L') if ctrl => {
            state
                .refresh_location(&mut engine.cdp, &engine.target_session_id)
                .await?;
            state.controls.address = Some(Location::current(&state.target));
            Ok(Action::Controls)
        }
        KeyCode::Escape if !on_page => {
            state.controls.back();
            Ok(Action::Render)
        }
        KeyCode::Function(1) | KeyCode::Character('?') if plain => {
            if matches!(state.controls.view, View::Help) {
                state.controls.back();
            } else {
                state.controls.show(View::Help);
            }
            Ok(Action::Render)
        }
        KeyCode::Function(2) | KeyCode::Character('r') if plain => {
            if matches!(state.controls.view, View::Reader(_)) {
                state.controls.back();
            } else {
                state.open_reader(engine).await;
            }
            Ok(Action::Render)
        }
        KeyCode::Function(3) | KeyCode::Character('f') if plain => {
            if matches!(state.controls.view, View::Links(_)) {
                state.controls.back();
                return Ok(Action::Render);
            }
            open_links(engine, state).await
        }
        KeyCode::Left | KeyCode::Right | KeyCode::Character('[' | ']')
            if (alt && matches!(code, KeyCode::Left | KeyCode::Right))
                || (plain && matches!(code, KeyCode::Character('[' | ']'))) =>
        {
            let delta = if matches!(code, KeyCode::Left | KeyCode::Character('[')) {
                -1
            } else {
                1
            };
            history(engine, state, delta).await
        }
        KeyCode::Character('+' | '-') if plain && on_page => {
            let direction = if *code == KeyCode::Character('+') {
                ZoomDirection::In
            } else {
                ZoomDirection::Out
            };
            if apply_zoom(running, state, direction, cancellation, clock).await? {
                Ok(Action::Render)
            } else {
                state.controls.notice = Some("Zoom limit");
                Ok(Action::Controls)
            }
        }
        KeyCode::Character('l') if plain && on_page => reload(engine).await,
        KeyCode::Character('r' | 'R') if ctrl && on_page => reload(engine).await,
        _ => Ok(fallback),
    }
}

pub(super) async fn open_links(
    engine: &mut RunningExternalEngine,
    state: &mut ExternalInteractiveState,
) -> Result<Action, ExternalInteractiveError> {
    let mut target = engine.cdp.session(engine.target_session_id.clone())?;
    match Links::load(&mut target).await {
        Ok(Some(links)) => {
            state.controls.show(View::Links(links));
            Ok(Action::Render)
        }
        result => {
            state.controls.notice = Some(if result.is_ok() {
                "No web links"
            } else {
                "Links unavailable"
            });
            Ok(Action::Controls)
        }
    }
}

pub(super) async fn history(
    engine: &mut RunningExternalEngine,
    state: &mut ExternalInteractiveState,
    delta: i32,
) -> Result<Action, ExternalInteractiveError> {
    state.controls.address = None;
    let mut target = engine.cdp.session(engine.target_session_id.clone())?;
    if target.try_navigate_history_delta(delta).await? {
        settle_navigation(&mut target).await?;
        state.controls.show(View::Page);
        Ok(Action::Render)
    } else {
        state.controls.notice = Some(if delta < 0 {
            "No earlier page"
        } else {
            "No later page"
        });
        Ok(Action::Controls)
    }
}

pub(super) async fn reload(
    engine: &mut RunningExternalEngine,
) -> Result<Action, ExternalInteractiveError> {
    let mut target = engine.cdp.session(engine.target_session_id.clone())?;
    target.reload().await?;
    settle_navigation(&mut target).await?;
    Ok(Action::Render)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_nested_panels_restores_search_without_growing_history() {
        let mut controls = Controls::new(InteractiveOptions::default(), false);
        let mut reader = Reader::new("start\n마지막\nend", 36, 2);
        reader.start_search();
        reader.handle_input(&InputEvent::Paste("마지막".into()));
        controls.show(View::Reader(reader));
        for _ in 0..32 {
            controls.show(View::Help);
            controls.resize(20, 3);
            controls.back();
            assert!(
                matches!(&controls.view,View::Reader(reader) if reader.status(crate::UiLanguage::En).starts_with("Find /마지막"))
            );
            assert!(controls.panels.is_empty());
        }
        controls.show(View::Help);
        controls.show(View::Page);
        controls.back();
        assert!(matches!(controls.view, View::Page));
    }

    #[test]
    fn local_keys_keep_overlapping_releases_and_press_only_terminals_bounded() {
        let mut local = LocalKeys::default();
        let first = KeyCode::Character('a');
        let second = KeyCode::Character('s');
        local.consume(&first);
        local.consume(&second);
        local.consume(&second);
        assert!(local.remove(&first));
        assert!(local.remove(&second));
        assert!(!local.remove(&second));
        for n in 0..1000 {
            local.consume(&KeyCode::Functional(n));
        }
        assert!(local.0.len() <= 64);
        assert!(local.remove(&KeyCode::Functional(999)));
    }

    #[test]
    fn address_entry_shares_cli_resolution_and_rejects_credentials() {
        let template = "https://example.org/find?q={query}";
        assert_eq!(
            address_url("localhost:8080", template)
                .as_ref()
                .map(Url::as_str),
            Some("http://localhost:8080/")
        );
        assert_eq!(
            address_url("a + b", template).as_ref().map(Url::as_str),
            Some("https://example.org/find?q=a+%2B+b")
        );
        assert!(address_url("https://user:pass@example.org", template).is_none());
    }

    #[test]
    fn footer_omits_queries_and_keeps_shortcuts_in_narrow_windows() -> Result<(), url::ParseError> {
        let url = Url::parse("https://example.org/path?hidden")?;
        assert!(page_status(&url, 100, crate::UiLanguage::En).contains("https://example.org"));
        assert!(!page_status(&url, 100, crate::UiLanguage::En).contains("hidden"));
        assert!(page_status(&url, 40, crate::UiLanguage::En).contains("Ctrl-C Quit"));
        Ok(())
    }
}
