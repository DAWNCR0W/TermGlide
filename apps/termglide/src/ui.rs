//! Local browser strings. Page content, URLs, DOM titles and machine-readable
//! outputs are never translated. The language belongs to the current session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum UiLanguage {
    #[default]
    En,
    Ko,
}

impl UiLanguage {
    pub(crate) fn toggle(&mut self) {
        *self = match self {
            Self::En => Self::Ko,
            Self::Ko => Self::En,
        };
    }

    pub(crate) fn pick<'a>(self, english: &'a str, korean: &'a str) -> &'a str {
        match self {
            Self::En => english,
            Self::Ko => korean,
        }
    }

    // The static lifetime restricts this lookup to application-owned labels.
    pub(crate) fn label(self, english: &'static str) -> &'static str {
        if self == Self::En {
            return english;
        }
        match english {
            "BROWSE" => "탐색",
            "TABS" => "탭",
            "READER" => "읽기",
            "CONTROLS" => "조작",
            "F7   Try the offline demo" => "F7   오프라인 데모 열기",
            "Type an address or search below. Press Enter to go." => {
                "아래에 주소나 검색어를 입력하고 Enter를 누르세요."
            }
            "Press Esc to return to the page." => "Esc를 누르면 이전 화면으로 돌아갑니다.",
            "New URL or search" | "URL or search" => "주소 또는 검색어",
            "Edit current URL" => "현재 주소 편집",
            "Click by label" | "Click labels" => "표식으로 클릭",
            "Find links" | "Browse links" | "Links" => "링크 찾기",
            "Back / forward" => "뒤로 / 앞으로",
            "Zoom in / out" => "확대 / 축소",
            "Reload page" | "Reload" => "새로고침",
            "Tabs and commands" => "탭과 명령 찾기",
            "New tab" => "새 탭",
            "Close tab" => "탭 닫기",
            "Next / previous" => "다음 / 이전 탭",
            "Go to a tab" => "탭으로 이동",
            "Last viewed tab" => "직전 탭",
            "Open in new tab" => "새 탭에서 열기",
            "Reopen last URL" => "닫은 주소 다시 열기",
            "Read page text" | "Read text" | "Read page" => "본문 읽기",
            "Find and cycle hits" => "찾기와 결과 이동",
            "Section outline" => "목차",
            "Next heading" => "다음 제목",
            "Scroll down / up" => "아래로 / 위로",
            "Refresh text" => "본문 갱신",
            "Find on page" => "페이지에서 찾기",
            "Focus next control" => "다음 항목",
            "Activate control" => "항목 실행",
            "Show shortcuts" => "단축키 안내",
            "Close panel" => "화면 닫기",
            "Quit" => "종료",
            "Try demo" => "데모 열기",
            "Commands" => "명령",
            "Open address" | "Edit address" => "주소 편집",
            "History" => "방문 기록",
            "Zoom" => "확대/축소",
            "Focus" => "선택",
            "Back" | "Go back" => "뒤로",
            "^C  Quit" => "^C  종료",
            "Next tab" => "다음 탭",
            "Previous tab" => "이전 탭",
            "Duplicate tab" => "탭 복제",
            "Move tab left" => "탭을 왼쪽으로 이동",
            "Move tab right" => "탭을 오른쪽으로 이동",
            "Reopen closed tab" => "닫은 탭 다시 열기",
            "Unload inactive tabs" => "비활성 탭 메모리 해제",
            "Show click hints" => "클릭 표식 보기",
            "Go forward" => "앞으로",
            "Zoom in" => "확대",
            "Zoom out" => "축소",
            "Try the offline demo" => "오프라인 데모 열기",
            "Quit TermGlide" => "TermGlide 종료",
            "Unload inactive tabs?" => "비활성 탭의 메모리를 해제할까요?",
            "Unsaved work and page history will be lost." => {
                "미저장 내용과 방문 기록이 사라집니다."
            }
            "Only URLs remain until you select a tab." => "다시 열 때까지 주소만 남습니다.",
            "Y  Unload     Esc  Cancel" => "Y  해제     Esc  취소",
            "Resize to show warning" => "창을 키워 경고를 확인하세요",
            "Esc  Cancel" => "Esc  취소",
            "Local file" => "로컬 파일",
            "Data page" => "데이터 페이지",
            "Reader unavailable" => "읽기 모드를 열 수 없습니다",
            "Paste rejected (over 64 KiB)" => "붙여넣기 거부 (64 KiB 초과)",
            "Paste rejected (NUL byte)" => "붙여넣기 거부 (NUL 문자 포함)",
            "No readable text on this page" => "읽을 본문이 없습니다",
            "Invalid address" => "주소를 확인하세요",
            "Could not load page" => "페이지를 불러오지 못했습니다",
            "Tab limit reached" => "탭 수 제한에 도달했습니다",
            "Tab limit reached (16)" => "탭은 16개까지 열 수 있습니다",
            "Could not refresh reader" => "본문을 갱신하지 못했습니다",
            "Zoom limit" => "화면 배율 한계에 도달했습니다",
            "No web links" => "열 수 있는 링크가 없습니다",
            "Links unavailable" => "링크를 가져오지 못했습니다",
            "No earlier page" => "이전 페이지가 없습니다",
            "No later page" => "다음 페이지가 없습니다",
            "No visible controls" => "화면에 클릭할 항목이 없습니다",
            "Hints unavailable" => "클릭 표식을 표시하지 못했습니다",
            "Only web links can open in another tab" => "웹 링크만 새 탭에서 열 수 있습니다",
            "Control unavailable" => "항목을 실행할 수 없습니다",
            "Page changed. Press h to try again" => "페이지가 바뀌었습니다. h로 다시 선택하세요",
            "Page dialog dismissed" => "페이지 대화상자를 닫았습니다",
            "No inactive pages unloaded" => "해제할 비활성 탭이 없습니다",
            "Some inactive pages unloaded" => "일부 비활성 탭의 메모리를 해제했습니다",
            "Inactive pages unloaded" => "비활성 탭의 메모리를 해제했습니다",
            "Background pause unavailable" => "비활성 탭을 일시 정지할 수 없습니다",
            "This page has no reusable address" => "이 주소는 복제할 수 없습니다",
            "No previous tab yet" => "직전에 본 탭이 없습니다",
            "Tab is already at the edge" => "더 이동할 수 없습니다",
            "Enlarge the terminal to unload tabs" => "메모리를 해제하려면 창을 키우세요",
            "No closed tabs" => "닫은 탭이 없습니다",
            _ => english,
        }
    }
}
