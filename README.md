# disk-sweeper

C: 드라이브를 무엇이 차지하는지 빠르게 찾고, 정리 후보마다 AI(로컬 Claude Code CLI)가 판정을 달아 주며,
**사용자가 체크하고 확인한 항목만** 삭제하는 Windows 11용 단일 exe 도구입니다. (Rust + egui)

## 빌드

```powershell
cd C:\disk-sweeper
cargo build --release
```

결과물: `C:\disk-sweeper\target\release\disk-sweeper.exe` (단일 파일, 다른 곳으로 복사해서 써도 됩니다)

## 실행

- 일반 실행: exe 더블클릭 → 병렬 디렉터리 탐색(walk) 모드로 스캔
- **MFT 모드(가장 빠름)**: exe 우클릭 → **"관리자 권한으로 실행"**.
  NTFS 마스터 파일 테이블($MFT)을 직접 읽습니다. 관리자가 아니면 자동으로 walk 모드로 전환되며,
  앱 상단의 "Restart as administrator (MFT)" 버튼으로 다시 띄울 수도 있습니다.
  MFT 결과가 이상하면(파일 수/용량 검증 실패) 자동으로 walk 모드로 돌아갑니다.
- 옵션
  - `--dry-run` : 모든 흐름은 그대로지만 실제로는 아무것도 지우지 않음 (로그에 `dry run` 기록)
  - `--tab candidates` : 후보 탭으로 시작
  - `--smoke [--walk] [--top N] [--ai N]` : GUI 없이 스캔 → 후보 목록 출력 (삭제 기능 없음)
    예) `.\disk-sweeper.exe --smoke --top 20 | Out-String`

## 화면

- **Folder tree**: 크기순 폴더 트리 (크기, 디스크 대비 %, 파일 수, 최근 수정일). 스캔 시간·모드 표시.
- **Candidates**: 정리 후보
  - 알려진 캐시: Temp, 크래시 덤프, cargo/rustup 캐시, Rust `target` 폴더, npm/bun/yarn/pnpm, pip/uv/conda,
    `.cache\huggingface`, torch, Gradle/Maven/NuGet/Go, Playwright, 앱 캐시 폴더 등
  - 잔여물 추정: AppData(Local/Roaming/LocalLow)·ProgramData 폴더 중 설치된 프로그램
    (레지스트리 Uninstall HKLM/HKCU/WOW6432Node, Appx, winget, 개발도구, 실행 중 프로세스, 시작 메뉴)과 일치하지 않는 것
  - 표시만(flag only): Downloads의 30일 지난 설치 파일, WSL/Docker `.vhdx`(체크 불가), `C:\Windows.old`
  - **Run AI judgment**: 임계값(기본 100 MB) 이상 후보를 `claude -p`로 일괄 판정 → delete / hold / keep + 한 줄 한국어 이유.
    경로·크기·수정일·매칭 결과만 보내며 파일 내용은 보내지 않습니다. API 키 불필요(로컬 Claude Code 로그인 사용).
    결과는 `C:\disk-sweeper\cache\ai-cache.json`에 캐시됩니다.
- 체크 → **Delete selected…** → 확인 창에서 전체 목록 확인 → 영구 삭제(휴지통 아님).
  사용 중(잠긴) 파일은 건너뛰고 보고합니다. 예약 이름(nul, con…)은 `\\?\` 경로로 처리합니다.
  로그: `C:\disk-sweeper\logs\delete-날짜-시간.log` (경로, 크기, 시간, AI 판정, 결과)

## 안전 규칙 (코드에 고정)

- 목록에도 표시하지 않고 절대 삭제하지 않음: `C:\Windows`, `Program Files`, `Program Files (x86)`,
  `System Volume Information`, pagefile/hiberfil/swapfile, `$Recycle.Bin`, 모든 사용자의 Documents·Pictures·Desktop·
  Videos·Music·OneDrive, `C:\disk-sweeper`
- `C:\marmot`, `C:\lantern-festival`은 트리에는 보이지만 삭제 후보로 제시하지 않음
- 삭제 직전 한 번 더 경로 검사(보호 경로 및 그 상위 폴더, 프로필/AppData 같은 컨테이너 폴더 거부)
- 정션/심볼릭 링크는 따라가지 않고 링크 자체만 제거
- 체크 + 확인한 항목 외에는 아무것도 삭제하지 않음

## 테스트

```powershell
cargo test --release
```

삭제 테스트는 `%TEMP%\disk-sweeper-test-*` 임시 폴더를 만들어 그 안에서만 수행합니다
(예약 이름, 읽기 전용, 잠긴 파일, 외부를 가리키는 정션 포함).
