# TermGlide 한국어 안내서

[English](README.md) · [릴리스 목록](https://github.com/DAWNCR0W/TermGlide/releases) · [변경 내역](CHANGELOG.md)

TermGlide는 터미널에서 웹페이지를 보고 조작하는 브라우저입니다. 로컬 Chrome이나
Chromium이 페이지를 열고, TermGlide가 화면을 터미널에 맞게 그립니다.

## 첫 실행

이 안내서는 1.3 버전 기준입니다. 1.2.0에는 한국어 메뉴와 내장 데모가 없습니다.
1.3.0 배포 전에는 Rust 1.92로 이 소스를 빌드해 `target/release`에서 실행하세요.

```console
cargo build --locked --release -p termglide
```

1.3.0 배포 후에는 [릴리스 목록](https://github.com/DAWNCR0W/TermGlide/releases)에서
운영체제에 맞는 압축 파일과 같은 플랫폼의 `SHA256SUMS-*` 파일을 받으세요.

| 환경 | 압축 파일 |
| --- | --- |
| Apple Silicon Mac | `termglide-macos-aarch64.tar.gz` |
| Linux x86-64 | `termglide-linux-x86_64.tar.gz` |
| Windows x86-64 | `termglide-windows-x86_64.zip` |

macOS 배포본은 Apple 공증을 받지 않았습니다. 압축을 풀고 실행 파일이 있는 폴더에서
Mac과 Linux는 `./termglide`, Windows PowerShell은 `.\termglide.exe`로 실행합니다.
아래 예시는 실행 파일이 PATH에 있다고 가정합니다.

```console
termglide doctor
termglide --ui-language ko --demo
```

1. `doctor`의 `external_chrome.status`가 `ready`인지 확인하세요.
2. 데모에서 `h`를 누르세요. **Change sky** 옆에 표시된 글자를 입력하면 하늘이 바뀝니다.
3. `Ctrl-F`로 `한글`을 찾고 `Enter`를 누르세요. `Esc`로 검색을 닫습니다.
4. `r`로 본문을 읽고 `o`로 목차를 엽니다. `Esc`를 누르면 한 화면씩 돌아갑니다.
5. `Ctrl-C`로 종료합니다. 데모에서 외부 링크를 열지 않으면 인터넷 연결이 필요 없습니다.

시작 화면에서 `F7`을 눌러도 데모가 열립니다. `Ctrl-K`를 누르고 `한국어` 또는
`English`를 검색하면 실행 중에도 언어를 전환할 수 있습니다. 환경 변수
`TERMGLIDE_UI_LANGUAGE`를 `ko`로 지정하면 매번 한국어로 시작합니다.
언어 설정은 터미널의 안내 문구에만 적용됩니다.

Chrome을 찾지 못하면 `--browser-executable`에 실행 파일의 절대 경로를 전달하세요.
`TERMGLIDE_BROWSER` 환경 변수로도 지정할 수 있습니다. 두 설정이 모두 있으면 명령줄이
우선합니다. TermGlide는 평소 쓰는 브라우저 프로필과 분리된 임시 프로필을 만듭니다.
같은 실행 세션의 탭은 이 프로필을 공유합니다.

## 키보드로 탐색하기

```console
termglide --ui-language ko https://github.com/DAWNCR0W/TermGlide --tab https://example.com
```

| 하고 싶은 일 | 조작 |
| --- | --- |
| 주소나 검색어 입력 | `g`로 빈 주소창 열기, `Ctrl-L`로 현재 웹 주소 선택 |
| 이전 주소 불러오기 | 주소창에서 `↑`로 이전 주소, `↓`로 작성 중이던 내용 복원 |
| 주소 편집 | `Home`, `End`, 방향키, `Ctrl-A` 전체 선택, `Ctrl-U` 비우기 |
| 뒤로 가기와 앞으로 가기 | `[`, `]` 또는 `Alt-Left`, `Alt-Right` |
| 화면 확대와 축소 | 기본 화면 크기에서 `+`, `-` |
| 페이지 새로고침 | `l` 또는 `Ctrl-R` |
| 버튼이나 입력칸 클릭 | `h` 또는 `F6`을 누른 다음 표식의 글자 입력 |
| 링크 찾기 | `f` 또는 `F3`을 누르고 링크 이름, 호스트명, 경로로 검색 |
| 본문 읽기 | `r` 또는 `F2`, `j`와 `k`로 한 줄씩 이동 |
| 페이지에서 찾기 | `Ctrl-F`, 검색어 입력, `Enter`로 다음 결과, `↑`로 이전 결과 |
| 읽기 모드에서 찾기 | `/`로 검색, `n`과 `N`으로 다음과 이전 결과 |
| 긴 문서의 제목 사이 이동 | 읽기 모드에서 `Tab`으로 다음 제목, `Shift-Tab`으로 이전 제목 |
| 목차 열기 | 읽기 모드에서 `o`를 누르고 방향키로 제목을 고른 뒤 `Enter`로 이동 |
| 변경된 본문 가져오기 | 읽기 모드에서 `Ctrl-R`로 열린 문서의 텍스트만 다시 읽기 |
| 도움말과 취소 | `?` 또는 `F1`, `Esc`로 이전 화면 |
| 종료 | `Ctrl-C` |

폼에 글을 쓰는 동안 일반 문자 단축키는 페이지로 전달됩니다. 이때는 기능 키를 쓰세요.
웹 입력칸에 붙여넣는 내용이 UTF-8 기준 64 KiB를 넘거나 NUL 문자를 포함하면
붙여넣기를 거부하고 기존 입력과 탭을 유지합니다.
주소창에 붙여넣기만 해서는 이동하지 않습니다. 표식이 가리키던 항목이 이동하거나 바뀌었으면
`h`를 다시 누르세요. 프레임이나 캔버스 안의 버튼은 마우스가 필요할 수 있습니다.

## 탭과 메모리

- `Ctrl-T`로 열고 `Ctrl-W`로 닫습니다. `Alt-U`로 다시 열면 주소만 복원됩니다.
- `Ctrl-N`과 `Ctrl-P`로 이동하고, `Alt-0`으로 직전 탭과 현재 탭을 번갈아 봅니다.
- `Alt-1`부터 `Alt-9`까지 번호로 선택하거나 탭 이름을 클릭하세요.
- `Ctrl-Shift-PageUp`과 `Ctrl-Shift-PageDown`으로 순서를 바꿉니다.
- `Ctrl-K`로 탭 제목이나 호스트를 검색하고, `탭 복제`로 같은 주소를 새로 열 수 있습니다.
- 주소창이나 링크 목록에서 `Alt-Enter`를 누르면 새 탭에 열립니다.

최대 16개 탭을 열 수 있습니다. `--tab`으로 추가한 탭은 첫 선택 때 불러옵니다.
`--freeze-background`를 사용하면 비활성 탭의 타이머와 업데이트가 멈출 수 있습니다.
상태를 버려도 되는 탭은 `Ctrl-K`에서 `메모리 해제`를 검색하세요.
**Y로 확인하면 비활성 탭에서 저장하지 않은 내용과 방문 기록이 사라집니다.**

## 화면 방식 선택

보통은 기본값인 `auto`로 충분합니다. `--renderer hybrid`는 웹페이지 글자를 터미널
글꼴로 그립니다. 16색 터미널은 `--color 16`, 흑백 화면은 `--color mono`로 지정할 수
있습니다. 두 설정 모두 글자 표시를 지원합니다. 지원 터미널에서는 `--renderer kitty` 또는
`--renderer sixel`로 브라우저 화면을 이미지로 표시합니다. 글자나 그림이 잘 맞지 않으면
`--renderer quadrant` 또는 읽기 모드를 사용해 보세요.

연결이 느리면 `--max-fps 12`로 자동 화면 갱신을 줄이세요. 기본 설정은 입력 직후 빠르게
반응하고, 계속되는 애니메이션은 초당 약 30회로 제한합니다. 실제 속도와 메모리 사용량은
페이지, Chrome과 터미널에 따라 달라집니다.

## 명령줄에서 문서 저장하기

```console
termglide inspect https://example.com
termglide dump --format text https://example.com
termglide dump --format markdown --select article https://github.com/DAWNCR0W/TermGlide > guide.md
termglide dump --format links --select body https://example.com > links.json
termglide snapshot --format png --wait-for h1 --full-page --output page.png https://example.com
```

`--select`는 CSS 선택자와 일치하는 요소 중 화면에 표시되는 첫 번째 요소를 고릅니다. `dom`, `text`, `markdown`, `links`에서
사용할 수 있습니다. 동적으로 나타나는 요소를 기다리려면 `--wait-for`를 지정하세요.
기본 대기 시간은 초기 페이지 로딩 후 10초이며 `--wait-timeout-ms`로 조절합니다.

문서 추출과 PNG의 기본 뷰포트는 1280×800입니다. `--viewport`로 크기를 바꾸세요.
`--full-page`는 현재 불러온 페이지 전체를 저장하며 스크롤해야 나타나는 내용은 빠질 수
있습니다. 캡처와 추출 결과에는 주소, 개인 정보나 화면 내용이 담길 수 있으니 공유 전에
확인하세요. 자세한 제한과 설정은 [영문 안내서](README.md#automation)를 참고하세요.
