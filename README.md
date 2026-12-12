# Disk Sweeper AI

**처음 보는 폴더도 AI가 무엇인지 판단하고 이유를 알려 주는 Windows 디스크 정리 도구.**

![Stage 0 화면](docs/images/stage0.png)

보통의 정리 도구는 미리 아는 캐시·임시 파일만 다룹니다. Disk Sweeper AI는 C: 드라이브 전체를 훑어 AppData에 남은
잔여물, 사용자 폴더의 도구 폴더, 프로젝트 빌드 산출물까지 후보로 보여 주고, 항목마다 판정(삭제/보류/유지)과 한 문장 이유를 붙입니다.

- **AI 판정**: 규칙과 참조 목록으로 확신할 수 없는 항목만 로컬 Claude Code(`claude -p`)에 묻습니다. 보내는 것은 경로·크기·날짜·매칭
  정보뿐이고 파일 내용은 보내지 않으며, API 키도 필요 없습니다. 판정은 캐시되어 바뀌지 않고, AI가 규칙과 다르게 보면 **보류**가 됩니다.
- **이유 표시**: 모든 항목에 왜 지워도 되는지, 왜 확인이 필요한지 한 문장으로 보여 줍니다.
- **AI 에이전트가 직접 사용**: Claude Code 같은 에이전트가 `disk-sweeper-ai scan --json`으로 목록을 받아 사용자에게 보여 주고,
  **사용자가 고른 id만** 휴지통으로 옮길 수 있습니다. 에이전트용 규칙은 [`CLAUDE.md`](CLAUDE.md)에 있습니다.
- **안전**: 체크하고 확인한 항목만 삭제합니다. Windows, Program Files, 문서·사진 같은 개인 폴더, `.ssh` 같은 비밀 폴더는 후보로도 나오지 않습니다.

## 개요

C: 드라이브를 무엇이 차지하는지 빠르게 찾고, **단계(Stage 0–3)별로** 정리 후보를 보여 주며,
**사용자가 체크하고 확인한 항목만** 삭제하는 Windows 11 x64용 단일 exe 도구입니다. (Rust + egui)

판정 순서: **규칙 + 참조 목록 → (애매한 것만) AI**. 내가 지우거나 체크를 해제한 항목은 기억해서 다음에 우선 적용합니다.

## 언어

- 현재 지원: **한국어, English**. 기본값은 Windows 표시 언어(한국어 Windows → 한국어, 그 외 → English),
  **Settings 탭**에서 바로 바꿀 수 있고 `data\settings.json`에 저장됩니다.
- 모든 화면 문구는 `locales/app.yml`(rust-i18n)에 있습니다. 경로·폴더 이름은 번역하지 않습니다.
- 글꼴은 exe에 넣지 않고 실행 시 Windows 시스템 글꼴(맑은 고딕, Microsoft YaHei, Yu Gothic)을 대체 글꼴로 불러옵니다.
- AI 판정 이유도 현재 화면 언어로 받습니다. 언어를 바꾸면 이유만 다시 받고, 캐시된 판정 자체는 바뀌지 않습니다.
- **추후 지원 예정**: 중국어, 일본어, 스페인어, 프랑스어, 독일어, 러시아어, 브라질 포르투갈어.
  (`locales/app.yml`에 언어 줄을 추가하고 `src/settings.rs`의 `LANGS`에 등록하면 됩니다. 키 누락은 테스트가 잡습니다.)

## 빌드

```powershell
cd C:\disk-sweeper
cargo build --release
```

결과물: `C:\disk-sweeper\target\release\disk-sweeper-ai.exe` (단일 파일)

- 아이콘: 원본 로고 `assets\disk-sweeper2.png` → `python tools/make_icon.py`(Pillow)로 모서리를 투명하게 한
  `assets\icon.ico`(16/24/32/48/64/256)와 `assets\icon.png`를 만듭니다. `build.rs`가 ico를 exe 아이콘으로 넣고,
  png는 창/작업 표시줄 아이콘과 상단 로고로 씁니다. exe 아이콘을 넣으려면 리소스 컴파일러가 필요합니다
  (gnu 툴체인: windres(WinLibs/MinGW), msvc: rc.exe). 없으면 경고만 나오고 아이콘 없이 빌드됩니다.

## 실행

- 일반 실행: exe 더블클릭 → 관리자가 아니면 시작할 때 **"관리자로 다시 시작"을 한 번 묻습니다**.
  거절하면 병렬 디렉터리 탐색(walk) 모드로 계속합니다. "다시 묻지 않기"는 Settings 탭에서 되돌릴 수 있습니다.
  다시 시작하면 같은 옵션(`--dry-run` 등)으로 관리자 창이 열리고 기존 창은 바로 종료됩니다. UAC를 거절하면 기존 창이 그대로 남습니다.
  AI 확인·삭제·Windows 도구 실행 중에는 다시 시작할 수 없습니다.
- **창은 하나만**: 이미 실행 중이면 새로 실행해도 기존 창을 앞으로 가져오고 종료합니다.
- **MFT 모드(가장 빠름)**: 위 질문에서 다시 시작, 또는 exe 우클릭 → **"관리자 권한으로 실행"**.
  [ntfs-reader](https://crates.io/crates/ntfs-reader) 크레이트로 $MFT를 직접 읽습니다. 결과 검증(파일 수/용량)에
  실패하면 자동으로 walk 모드로 돌아갑니다. 관리자 권한이면 `C:\Windows` 정리 항목(Stage 0 tier a)도 체크할 수 있습니다.
- 옵션
  - `--dry-run` : 흐름은 그대로, 실제로는 아무것도 지우지 않음 (로그에 `dry run` 기록)
  - `--tab start|stage0|stage1|stage2|stage3|info|tree|env|settings|log` : 해당 탭으로 시작
  - `--no-admin-prompt` : 시작 시 관리자 질문을 건너뜀
  - `--lang ko|en` : 이번 실행만 이 언어로(설정은 바뀌지 않음)
  - `--theme dark|light` : 이번 실행만 어두운/밝은 테마로(평소 테마는 설정 탭 "테마": Windows 설정 따름 / 밝게 / 어둡게,
    `data\settings.json`에 저장. 어두운 테마면 창 제목 표시줄도 어둡게 바뀝니다)
  - `--smoke [--walk] [--top N] [--ai N] [--lang ko|en]` : GUI 없이 스캔 → 단계별 회수 가능 용량/상위 항목 출력
    (삭제 없음, 기본 English)
  - 모르는 옵션이나 잘못된 값(예: `--dryrun` 오타)은 오류 상자만 띄우고 **창을 열지 않습니다**
    (오타 때문에 실제 삭제 모드로 열리는 일이 없도록).

## 화면

- **위쪽(항상 보임)**: 로고, 스캔 버튼, 관리자 상태, **C: 사용량 막대**(90% 이상 빨강, 80% 이상 노랑)와 **확보 가능 용량**.
- **왼쪽 메뉴**: 시작 · Stage 0–3(단계별 권장 용량과 개수) · 정보 전용, 아래에 도구(폴더 트리, 환경, 설정, 로그).
- **오른쪽 내용**: 항목은 카드 한 줄씩. 첫 줄은 이름과 크기(크게), 둘째 줄은 경로와 이유(작게).
  종류 아이콘(캐시, 브라우저, 빌드 산출물, 앱 잔여물, 도구 체인, 임시 파일, 로그, 휴지통, Windows, 큰 파일 —
  [Phosphor](https://phosphoricons.com) 아이콘, egui-phosphor 크레이트에 포함)과 판정 색:
  **삭제 = 초록, 보류 = 노랑, 유지 = 파랑, 정보 = 회색**. 카드마다 체크 칸·아이콘·이름·판정 배지·크기가 같은 폭의
  열에 놓여 위아래로 줄이 맞습니다(정보 카드는 체크 칸이 비어 있음). 카드에 마우스를 올리면 대상 경로·파일 수·소유·규칙 판정이 보입니다.
- **정렬**(Stage 0–3, 정보 전용): 목록 위 `정렬: 이름 · 크기 · 판정 · 분류 · 날짜`. 누를 때마다 내림 ↔ 올림 두 가지만 바뀝니다.
  기본은 크기 큰 순. 처음 누르면 크기·날짜는 큰 것/최근 것부터, 이름·분류는 가나다순, 판정은 삭제 → 보류 → 유지 순.
  같은 값은 크기 큰 순. 단계마다 마지막 정렬을 `data\settings.json`에 기억합니다.
- 스크린샷: `C:\disk-sweeper\screenshots\`(검토용, git에는 넣지 않음). 한국어 밝은 테마는 `01-…08-…`,
  영어는 `en-…`, 어두운 테마는 `dark-…`.

## 탭

- **Start**: 단계별 회수 가능 용량(권장 / 전체), Windows tier (b) 크기, 정보 전용 합계.
  **권장**은 최종 판정이 delete이고 그 판정이 확인된 항목만입니다: 내 결정, 확실한 규칙, 또는 규칙과 AI가 같은 의견.
  AI에게 묻지 않은 규칙의 짐작(rule_unconfirmed)은 판정이 delete여도 권장에 넣지 않습니다.
  "권장 항목 체크" 버튼은 **휴지통 비우기를 체크하지 않습니다**(직접 체크해야 함).
- **Stage 0 · 기본 정리** (규칙만, AI 없음, 영구 삭제)
  - 휴지통 비우기, 사용자 Temp(`TEMP`가 표준 `AppData\Local\Temp`나 `C:\Windows\Temp`가 아니면 hold·휴지통으로만),
    Edge/Chrome/Firefox **캐시만**(Cache, Code Cache, GPUCache / cache2 —
    쿠키·비밀번호·기록·프로필은 절대 건드리지 않음), 썸네일 캐시, 크래시 덤프, 30일 지난 로그, 중단된 다운로드.
  - Windows (a) 내용 삭제 가능(관리자 필요): `C:\Windows\Temp`, `SoftwareDistribution\Download`
    (wuauserv 중지 → 삭제 → 재시작), 배달 최적화 캐시, `Windows\Logs`, `Panther`, `Minidump`, `MEMORY.DMP`,
    `LiveKernelReports`, `ProgramData\Microsoft\Windows\WER`.
  - Windows (b) **공식 도구 버튼만**: 저장소 설정(Windows.old / $WINDOWS.~BT), 디스크 정리,
    `DISM /AnalyzeComponentStore`, `DISM /StartComponentCleanup`, `powercfg -h off`(hiberfil 크기 표시).
  - Windows (c) 그 외 `C:\Windows`(Installer, System32, DriverStore, Prefetch…), pagefile은 표시하지 않음.
- **Stage 1 · AppData** (휴지통으로): Local/Roaming/LocalLow 하위 폴더.
  참조 목록의 알려진 캐시 → BCU 방식 점수(설치된 프로그램과 이름·게시자·설치 경로 매칭) → 애매한 것만 AI.
  설치된 프로그램은 캐시 하위 폴더만 제시하고 폴더 전체는 제시하지 않음.
- **Stage 2 · 프로필 도구 폴더** (휴지통으로): `C:\Users\<나>` 바로 아래 `.cargo .rustup .npm .cache .gradle .nuget .vscode…`.
  도구가 없으면 폴더 전체 후보, 사용 중이면 캐시 부분만. `.ssh .aws .gnupg` 등은 절대 제시하지 않음.
- **Stage 3 · 프로젝트 빌드 산출물** (영구 삭제, 다시 빌드 가능): `Cargo.toml` 옆 `target`, `package.json` 옆
  `node_modules`, `pyvenv.cfg`가 있는 `.venv/venv`, `__pycache__`. 프로젝트 경로와 마지막 빌드 시각 표시
  (30일 이내 빌드는 hold).
- **Info only** (체크 불가): WSL/Docker `.vhdx`, 모델 가중치(huggingface, torch, .ollama), Downloads의 오래된 설치 파일.
- **Folder tree / Environment / Settings / Log**
  - Settings: 언어, 시작 시 관리자 질문, AI 모델, **"다시 보지 않기" 목록**(항목별 복원 버튼), 데이터 폴더 위치.

## AI 에이전트용 명령줄 (자세한 내용: `CLAUDE.md`)

GUI와 같은 엔진·같은 판정입니다. **영구 삭제는 GUI에서만** 가능하고, 명령줄은 휴지통으로만 옮깁니다.

```
disk-sweeper-ai scan --json [--stage 0|1|2|3|info]     # 후보 목록(JSON, 경로별로 항상 같은 id)
disk-sweeper-ai delete --ids a,b,... [--dry-run]       # 고른 id만 휴지통으로
disk-sweeper-ai exclude --ids a,b | --list | --remove a,b   # 다시 보지 않기 목록
```

- 에이전트 규칙: 목록을 사용자에게 보여 주고, **사용자가 고른 id만** 삭제합니다(먼저 `--dry-run`).
- 거부: Windows 폴더 항목, 휴지통 비우기, 정보 전용, 다시 보지 않기 항목, 관리자 필요 항목, 모르는 id,
  그리고 **스캔 뒤 바뀐 항목**: `delete`는 다시 스캔해 `scan`이 보여 준 것(`cache\cli-last-scan.json`, 24시간)과 비교하고,
  대상 폴더가 달라졌거나 10% 넘게(1 MB 이상) 커졌으면 `changed`, 최근 스캔에 없던 id는 `not_scanned`로 거부합니다.
- 종료 코드: 0 완료, 1 사용법 오류(아무것도 안 함), 2 일부 id 거부, 3 일부 실패/부분 완료(잠긴 파일 등).
- GUI 프로그램이라 출력을 받아야 셸이 기다립니다: Git Bash는 그대로, PowerShell은 `| Out-String`.

## 삭제 흐름

1. 행 우클릭 메뉴: 탐색기에서 열기 / **다시 보지 않기**(`data\excluded.json`에 영구 제외, Settings에서 복원) / 내 결정 잊기.
2. 확인 창: 모드별(영구 삭제 / 휴지통 / 휴지통 비우기) 개수와 용량. 체크한 캐시를 쓰는 **실행 중인 프로그램**
   (Edge, Chrome, Firefox, Brave, VS Code와 포크(Cursor, Windsurf, Antigravity, VSCodium), Discord, Slack, Teams,
   Spotify, JetBrains 등)을 찾아 닫으라고 안내합니다. "다시 확인" 버튼. 그대로 진행하면 사용 중인 파일은 건너뜁니다.
3. 진행 창: 진행 막대, 현재 항목, **취소** 버튼(현재 파일까지 하고 멈추며 남은 항목은 손대지 않음).
4. 결과 창: 확보한 용량, **삭제 전/후 C: 사용률**(예: 92% → 80%)과 남은 공간, **완전히 끝나지 않은 항목만**
   이유별로(잠긴 파일, 권한 거부, 취소, 거부) 표시, 로그 경로.

hold 항목에는 한 줄 이유가 붙습니다(규칙과 AI가 다를 때는 어느 쪽이 무엇을 말했는지 포함).

## 판정과 AI

- 판정 우선순위: **내 결정(참조 목록의 user 항목) > 확실한 규칙 > 규칙 + AI**.
- AI(`claude -p`, 로컬 Claude Code 로그인, API 키 없음)는 규칙이 확신하지 못한 항목에만, 버튼을 눌렀을 때만 호출됩니다.
  경로·크기·날짜·매칭 정보·규칙의 의견만 보내며 파일 내용은 보내지 않습니다.
- 결과는 `C:\disk-sweeper\cache\ai-cache.json`에 **경로 + 크기 구간** 단위로 캐시되어 다시 묻지 않으므로 판정이 뒤집히지 않습니다.
- AI와 규칙이 다르면 **hold**로 표시하고 두 이유를 모두 보여 줍니다.
- 삭제를 확인하면 `delete`, 체크를 해제하면 `keep`을 `C:\disk-sweeper\data\reference.json`에 기록합니다.
  (행 우클릭 → "Forget my decision"으로 취소)

## 참조 목록 (`data\reference.json`, 편집 가능)

`reference/seed.json`(빌드에 포함)에서 시작합니다. 새 시드 항목은 자동 병합되고 내가 고친 항목은 유지됩니다.
- BleachBit CleanerML(cleaners/*.xml)의 Windows 캐시/로그/임시 위치 — 데이터로만 사용 (`tools/gen_seed.py`로 생성)
- czkawka의 임시 파일 확장자와 기본 제외 목록
- disk-sweeper 직접 작성 항목(개발 도구 루트/캐시, 모델, 비밀 폴더)

참조 목록은 힌트일 뿐이며, 모든 삭제는 아래 안전 규칙을 다시 통과해야 합니다.

## 안전 규칙 (코드에 고정)

- 표시도 삭제도 하지 않음: `C:\Windows`(tier a 허용 목록 제외), `Program Files`, `Program Files (x86)`,
  `System Volume Information`, pagefile/hiberfil/swapfile, `$Recycle.Bin` 내부, 모든 사용자의
  Documents·Pictures·Desktop·Videos·Music·OneDrive, `C:\disk-sweeper`
- `C:\marmot`, `C:\lantern-festival`, `.ssh` 등 비밀 폴더는 삭제 후보로 제시하지 않음
- 삭제 직전 대상 경로마다 한 번 더 검사(보호 경로·상위 폴더·프로필/AppData 컨테이너·브라우저 프로필 거부).
  하나라도 거부되면 그 항목 전체를 거부
- 그리고 **실제 디스크에서** 한 번 더(항목 시작 전과 대상마다 지우기 직전):
  - 경로의 어느 부분이든(대상 자신 포함) 정션·심볼릭 링크면 거부 — 스캔 뒤 폴더가 정션으로 바뀐 경우도 포함
  - 실제 최종 경로(8.3 짧은 이름 등을 푼 경로)로 위 검사를 다시 통과해야 함
  - 안에 브라우저 프로필(`User Data\Local State`, `Login Data`, `profiles.ini`, `cookies.sqlite` 등)이 있으면 거부.
    `AppData\Local\Google`, `Roaming\Mozilla`처럼 브라우저 프로필을 담은 상위 폴더는 이름만으로도 거부
- 이 프로그램 자신의 exe 폴더와 데이터 폴더(logs, cache, data)는 어디에 있든 보호
- 정션/심볼릭 링크는 따라가지 않음, 잠긴 파일은 건너뛰고 보고, `\\?\` 경로 사용
- 체크 + 확인한 항목 외에는 아무것도 삭제하지 않음. 레지스트리 정리 없음
- 로그: `C:\disk-sweeper\logs\delete-날짜-시간-밀리초-pid.log` (단계, 모드, 판정, 크기, 대상 경로, 건너뛴 파일, 취소).
  항목마다 **지우기 전에** START 줄을 디스크에 기록하고, 로그를 만들거나 쓸 수 없으면 아무것도 지우지 않습니다
- 오류 로그: 패닉이나 창 생성 실패는 `C:\disk-sweeper\logs\error.log`에 기록

## 테스트

```powershell
cargo test --release
```

삭제 테스트는 `%TEMP%\disk-sweeper-test-*` 임시 폴더 안에서만 수행합니다(예약 이름, 읽기 전용, 잠긴 파일,
외부를 가리키는 정션, 스캔 뒤 정션으로 바뀐 폴더, 경로 중간의 정션, 가짜 브라우저 프로필, 로그 실패,
확장자/기간 필터, 휴지통 이동 — 휴지통 테스트 파일은 실제 휴지통에 들어갑니다).

## 가져온 것 (재구현, 코드 복사 없음)

- **ntfs-reader** (MIT/Apache-2.0): MFT 읽기 크레이트를 그대로 의존성으로 사용
- **Bulk Crap Uninstaller** (Apache-2.0): 잔여물 판정 점수 체계(ConfidenceRecords 점수, 등급 기준, Sift4 이름 매칭,
  게시자 폴더 처리, 디렉터리 블랙리스트)를 Rust로 이식
- **BleachBit** (GPL): CleanerML의 캐시 위치를 데이터로만 추출
- **czkawka** (MIT): 임시 파일 확장자 목록, 기본 제외 목록

## 라이선스

MIT — [`LICENSE`](LICENSE)
