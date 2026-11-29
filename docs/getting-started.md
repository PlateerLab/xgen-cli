# XGEN 설치와 첫 실행

이 문서는 Developer Preview `v0.1.0-rc.10` release artifact가 게시된 뒤 binary 하나를 설치하고
OpenAI-compatible model에 연결해 파일 읽기부터 프로젝트 탐색·수정·test/build까지 실행하는 최소
절차다. 현재 preview는 exact
`--allow-file`, `--allow-dir` workspace discovery, atomic write/patch와 host-catalogued shell-free
process 실행을 포함한다. Native installer 경로는 소스 개발 절차와 달리 Rust, C compiler, Python,
Node.js, SQLite 실행 파일, Docker 또는 XGEN state용 별도 daemon이 필요하지 않다. npm 경로만
launcher용 Node.js 22.14 이상이 필요하다. 사용할 model endpoint 자체는 로컬 또는 원격에 별도로 실행
중이어야 한다.

## 5분 빠른 시작

먼저 사용할 OpenAI-compatible endpoint URL, served model ID와 필요한 경우 API key를 준비한다. Node.js
22.14 이상이 있는 지원 OS에서는 아래 순서가 가장 짧다.

```bash
npm install --global --include=optional @xgen-ai/cli
xgen --version
xgen model setup
xgen model check --compatibility
cd my-project
xgen
```

대화형 화면에서 `/status`로 선택 model과 idle 상태를 확인하고, 작은 읽기 전용 작업으로 첫 승인을
확인한 뒤 `/exit`으로 종료한다. Model egress와 file read는 서로 다른 승인이다. Node.js를 설치하지
않으려면 아래 checksum installer를 사용한 뒤 `xgen model setup`부터 같은 순서로 진행한다. API key를
명령행 인자, shell history 또는 일반 설정 파일에 넣지 않는다.

첫 수정은 작은 범위로 요청한다. 예를 들어 `README의 실행 예시 한 곳을 고치고 변경 내용을 보여줘`처럼
대상을 지정하고, 다음 요청에서 프로젝트의 테스트 명령을 실행한다. 실행 도구는 승인 화면의
`/allow-executable` 안내를 따라 등록한다. 끝난 뒤 diff와 테스트 결과를 직접 확인한다.

모델 연결에 실패하면 `reason` 뒤의 `recovery:` 안내를 따른다. 저장된 설정은 `xgen model list`, 실제
요청 호환성은 `xgen model check --compatibility`로 확인한다. 자세한 오류별 조치는
[모델 온보딩](development/model-onboarding.md#연결-실패-후-복구)에 있다.
작업 실행 도중 승인 때문에 멈춘 Run은 같은 세션의 `/resume RUN_ID`로 이어간다. 불확정 model 호출은
자동 재시도하지 않으므로 `xgen recover RUN_ID`로 먼저 상태를 확인한다.

작업 뒤 `/usage`를 입력하면 추가 API 호출 없이 입력·출력·cached input 토큰을 확인할 수 있다.
`xgen usage RUN_ID`는 별도 터미널에서도 상세 JSON을 출력한다. 사용량 기록이 없는 이전 Run이나
provider가 수치를 보내지 않은 호출은 미상이며, 부분 합계는 실제 총비용으로 해석하지 않는다.
별도 사용량 설정은 필요 없다. 비용을 추정할 때만 현재 계약의 USD/백만 토큰 단가를
`--input-price`, `--cached-input-price`, `--output-price` 세 옵션으로 함께 지정한다.

## 게시 target과 CI 검증 OS

| CI runner OS | Architecture | Release asset |
| --- | --- | --- |
| Ubuntu 24.04 | x86-64 | `xgen-x86_64-unknown-linux-musl` |
| Ubuntu 24.04 ARM (public preview runner) | ARM64 | `xgen-aarch64-unknown-linux-musl` |
| macOS 15 | Intel | `xgen-x86_64-apple-darwin` |
| macOS 15 | Apple Silicon | `xgen-aarch64-apple-darwin` |
| Windows Server 2025 + Visual Studio 2026 | x86-64 | `xgen-x86_64-pc-windows-msvc.exe` |

Linux binary는 musl target, Windows binary는 static CRT로 빌드한다. macOS와 Windows artifact는
현재 prototype 단계에서 OS code signing/notarization이 없으므로 Gatekeeper 또는 SmartScreen
경고가 나타날 수 있다. GitHub build attestation은 build provenance를 검증하지만 OS code signing을
대신하지 않는다. 표보다 오래된 OS version은 아직 설치 E2E를 통과했다고 주장하지 않는다.

## 설치

Node.js 22.14 이상이 이미 있는 개발자는 release가 npm에 게시된 뒤 다음처럼 exact version을 설치한다.
`@xgen-ai/cli`에는 lifecycle script가 없고 현재 OS/CPU용 native optional package 하나를 registry에서 함께
설치한다. 설치 중 GitHub download나 source compile을 하지 않는다.

```bash
npm install --global @xgen-ai/cli@0.1.0-rc.10
xgen --version
xgen licenses
```

Prerelease 최신 채널은 `@xgen-ai/cli@next`다. 최초 stable 게시 전에는 `latest`도 검증된 preview를
가리킨다. Stable 게시 뒤에는 `latest`가 stable을 유지한다. 재현 가능한 설치와 검증에는 exact version을 사용한다. `npm install --omit=optional`은 실행 binary package를 제거하므로 지원하지
않는다. npm 경로에서 platform package를 찾지 못하면 launcher는 다른 binary를 내려받지 않고 종료한다.

Node.js를 설치하고 싶지 않거나 GitHub attestation까지 직접 확인하려면 아래 checksum installer 경로를
사용한다.

Installer를 먼저 파일로 받은 뒤 검토·실행한다. Installer는 shell profile이나 user PATH를 자동으로
수정하지 않고 관리자 권한을 요청하지 않는다. 현재 version은 prerelease이므로 stable release만 가리키는
`releases/latest` 대신 아래 exact tag를 사용한다. 후보 version PR의 merge만으로 artifact가 생기지는
않으므로 GitHub Release에 `v0.1.0-rc.10`가 게시된 것을 확인한 뒤 실행한다.

Linux/macOS:

```bash
installer=$(mktemp "${TMPDIR:-/tmp}/xgen-installer.XXXXXX")
curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 \
  --connect-timeout 15 --max-time 60 --max-filesize 1048576 -fsSLo "$installer" \
  https://github.com/PlateerLab/xgen-cli/releases/download/v0.1.0-rc.10/xgen-installer.sh
sh "$installer" --version v0.1.0-rc.10
rm -f "$installer"
export PATH="$HOME/.local/bin:$PATH"
```

Windows PowerShell:

```powershell
$installer = Join-Path ([System.IO.Path]::GetTempPath()) "xgen-installer-$([Guid]::NewGuid().ToString('N')).ps1"
curl.exe -q --proto "=https" --proto-redir "=https" --tlsv1.2 --connect-timeout 15 --max-time 60 --max-filesize 1048576 -fsSLo $installer "https://github.com/PlateerLab/xgen-cli/releases/download/v0.1.0-rc.10/xgen-installer.ps1"
if ($LASTEXITCODE -ne 0) { throw "XGEN installer download failed" }
& $installer -Version v0.1.0-rc.10
Remove-Item -LiteralPath $installer
$env:Path = "$env:LOCALAPPDATA\XGEN\bin;$env:Path"
```

Windows client의 effective execution policy가 `Restricted`면 `& $installer`가 차단될 수 있다. 내용을
검토한 뒤에만 현재 process 한정으로
`powershell.exe -NoProfile -ExecutionPolicy Bypass -File $installer`를 사용할 수 있다. 서명된
installer/winget 경로는 prototype 이후 범위다.

기본 위치는 Linux/macOS의 `$HOME/.local/bin/xgen`, Windows의
`%LOCALAPPDATA%\XGEN\bin\xgen.exe`다. 다른 user-owned 위치는 각각 `--install-dir` 또는
`-InstallDir`로 지정한다. 설치기는 다음 순서를 fail-closed로 수행한다.

1. OS와 architecture에 맞는 raw binary 하나 및 `checksums.sha256`을 같은 exact release에서 받는다.
2. SHA-256이 일치하는지 확인한다.
3. 받은 binary의 `--version`이 요청 tag와 일치하는지 확인한다.
4. `xgen protocol check`를 외부 network 없이 실행한다.
5. symbolic link/reparse point가 아닌 regular destination에 같은-directory rename으로 설치한다.

Project, Cargo dependency, Rust standard library, Linux musl과 LLVM libunwind의 고지는 설치된
binary에 포함된다. 확인 명령은 runtime state를 만들거나 network를 사용하지 않는다.

```bash
xgen licenses
```

재현 가능한 설치에는 `latest` 대신 exact tag를 지정한다.

```bash
installer=$(mktemp "${TMPDIR:-/tmp}/xgen-installer.XXXXXX")
curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 \
  --connect-timeout 15 --max-time 60 --max-filesize 1048576 -fsSLo "$installer" \
  https://github.com/PlateerLab/xgen-cli/releases/download/v0.1.0-rc.10/xgen-installer.sh
sh "$installer" --version v0.1.0-rc.10
rm -f "$installer"
```

```powershell
$installer = Join-Path ([System.IO.Path]::GetTempPath()) "xgen-installer-$([Guid]::NewGuid().ToString('N')).ps1"
curl.exe -q --proto "=https" --proto-redir "=https" --tlsv1.2 --connect-timeout 15 --max-time 60 --max-filesize 1048576 -fsSLo $installer "https://github.com/PlateerLab/xgen-cli/releases/download/v0.1.0-rc.10/xgen-installer.ps1"
if ($LASTEXITCODE -ne 0) { throw "XGEN installer download failed" }
& $installer -Version v0.1.0-rc.10
Remove-Item -LiteralPath $installer
```

Release asset을 직접 받은 경우 GitHub CLI로 build provenance를 추가 확인할 수 있다.

```bash
gh attestation verify ./xgen-x86_64-unknown-linux-musl \
  --repo PlateerLab/xgen-cli
```

Checksum은 전송 손상을 탐지하지만 같은 release publisher 자체를 독립적으로 인증하지는 않는다.
자동 update와 silent downgrade는 현재 지원하지 않는다.

## 로컬 모델 연결

로컬·원격 OpenAI-compatible Chat Completions endpoint를 연결한다. 다음 조건을 모두 만족해야
실제 planner call이 통과한다. Provider별 검증 범위는 아래 표를 따른다.

- base URL이 bare host가 아니라 API root를 가리킨다. 대부분 `/v1`이지만 provider가 자기 API를
  다르게 번호 붙이면 그 경로를 쓴다(예: `/api/paas/v4`). 끝에 `/`가 붙어도 같게 취급한다.
- plaintext HTTP는 `127.0.0.1` 또는 `::1` literal loopback만 사용한다.
- server가 선택한 response format(`json_schema` 또는 `json_object`)을 지원하고 production proposal을 반환한다.
- response의 `model` 문자열이 설정한 served model ID와 정확히 같다.
- custom CA, ambient proxy, redirect와 자동 retry에 의존하지 않는다.

일반 사용자는 대화형 온보딩을 한 번 실행한다. 누락된 URL과 API key를 묻고 catalog에서 model을
선택한다. API key는 숨김 입력이며 일반 config나 SQLite가 아니라 OS 보안 저장소에만 보관한다.

```bash
xgen model setup
xgen model list
xgen model check --compatibility
```

`model setup`이 provider를 물을 때 고르는 preset은 base URL과 wire 설정만 채워 주는 기본값이다.
명시한 option, `XGEN_OPENAI_*` 환경변수, 이미 있는 같은 이름의 profile이 preset보다 우선한다.
`--provider <id>`로 대화 없이 지정할 수도 있다.

| id | provider | base URL | 검증 |
| --- | --- | --- | --- |
| `deepseek` | DeepSeek | `https://api.deepseek.com/v1` | 실제 호출로 확인 |
| `openai` | OpenAI | `https://api.openai.com/v1` | 실제 호출로 확인(gpt-6-luna, gpt-5.5-2026-04-23, gpt-4.1-2025-04-14). 별칭 model은 날짜 붙은 snapshot ID를 고른다 |
| `openrouter` | OpenRouter | `https://openrouter.ai/api/v1` | 미확인, provider 문서 기준 |
| `glm` | GLM / Zhipu (z.ai) | `https://api.z.ai/api/paas/v4` | 미확인, provider 문서 기준. Coding Plan 계정은 `https://api.z.ai/api/coding/paas/v4`이므로 `--base-url`로 지정한다 |
| `local` | 로컬 model (Ollama 기본 port) | `http://127.0.0.1:11434/v1` | loopback fixture로 확인 |
| `custom` | 그 밖의 OpenAI-compatible endpoint | 직접 입력 | — |

preset에서 가장 중요한 값은 `response_format`이다. planner는 구조화된 JSON으로 답하므로 이 설정을
무시하는 provider는 `model setup`은 통과하고 Run은 전부 실패한다. 그래서 Anthropic Claude는
preset에 없다. Claude의 OpenAI 호환 layer는 `response_format`을 무시한다고 문서에 적혀 있어서,
preset으로 넣으면 설정은 깨끗하게 끝나고 매 턴이 깨진다. 이 설정을 지키는 gateway(예: OpenRouter)
를 통하면 사용할 수 있다.

OpenAI preset은 `json_object`와 `--parameter-style openai`를 쓴다. OpenAI 추론 model은 `max_tokens`와
`temperature: 0`을 거절하므로 이 style은 출력 한도를 `max_completion_tokens`로 보내고 `temperature`를
생략한다. 다른 provider는 기본값 `compatible`(기존 `max_tokens`, `temperature: 0`)을 그대로 쓴다.
OpenAI의 별칭 model(`gpt-5.5` 등)은 응답에 날짜 붙은 snapshot ID를 돌려주므로 model 일치 검사에서
닫힌다. catalog에 함께 나오는 `gpt-5.5-2026-04-23` 같은 snapshot ID를 고른다.

```bash
xgen model setup --provider openai --model gpt-5.5-2026-04-23
```

인증 없는 loopback vLLM을 non-interactive하게 지정할 수도 있다. Tokenizer를 생략하면 model ID를
tokenizer/profile identity로 사용한다.

```bash
xgen model setup \
  --base-url http://127.0.0.1:8000/v1 \
  --model qwen3.8-27b \
  --tokenizer Qwen/Qwen3.8-27B-FP8
```

Loopback HTTP에는 ambient `XGEN_OPENAI_API_KEY`가 있더라도 전송하지 않는다.

Planner 호출의 wall-clock 예산과 출력 token 예산은 프로필 설정이다. 기본값은 300초와 1024 token이며
`--inference-timeout <초>`, `--max-output-tokens <토큰>` 또는 `XGEN_OPENAI_INFERENCE_TIMEOUT`,
`XGEN_OPENAI_MAX_OUTPUT_TOKENS`로 바꾼다. 로컬 27B 급 model은 planning context prefill만 30초
이상 걸릴 수 있으므로 timeout을 줄일 때는 `model_call_unknown`이 늘어난다. 두 값은 Run의 request
profile에 묶이므로 Run 시작 뒤 프로필에서 바꾸면 그 Run의 resume은 `configuration_mismatch`로
닫힌다.

Context window가 작은 model이나 요청 크기 제한이 있는 gateway는 `XGEN_OPENAI_MAX_PROMPT_BYTES`(16 KiB~1 MiB)로
한 요청의 prompt 바이트 상한을 알린다. Planning context가 이 상한을 넘을 때만 오래된 도구 출력 본문을 생략하고
stub을 남긴다(ADR-0097). 상한 안의 요청은 바뀌지 않는다. agy transport는 자체 prompt 한도를 쓴다.

```bash
xgen model setup --name qwen38 --base-url http://127.0.0.1:11434/v1 \
  --model qwen3.8:27b-q4_K_M --inference-timeout 300 --max-output-tokens 1024
```

원격 provider는 HTTPS를 사용한다. Interactive setup은 macOS Keychain, Windows Credential Manager 또는
Linux Secret Service에 key를 저장한다. Headless/CI는 secret manager 출력을 stdin으로 전달한다.
`--store-token`을 생략하면 현재 setup 검증에만 사용하고 저장하지 않는다.

```bash
secret-manager-command | xgen model setup \
  --name qwen-xgen \
  --base-url https://provider.example/v1 \
  --model served-model-id \
  --token-stdin \
  --store-token
```

OS 보안 저장소가 없는 Linux server에서는 평문 파일로 fallback하지 않고
`credential_store_unavailable`로 실패한다. 이 경우 환경변수나 stdin을 매 실행에 주입한다.

```bash
XGEN_OPENAI_API_KEY="$(secret-manager-command)" xgen model check --compatibility
```

일반 설정 우선순위는 명시적 option, `XGEN_OPENAI_*` 환경변수, selected/active profile 순서다.
Credential은 `--token-stdin`, `XGEN_OPENAI_API_KEY`, profile secure store 순서다. Stored credential은
profile URL과 최종 URL이 정확히 같을 때만 쓴다.

`xgen model setup`은 bounded `GET /v1/models` 뒤 profile의 response format·parameter style로
`POST /v1/chat/completions`를 보내 두 요청이 모두 성공한 profile만 commit한다. Workspace, SQLite 또는
Run state를 만들지 않는다. `model check` 기본형은 기존 자동화 호환성을 위해 catalog GET만 수행하고,
`--compatibility`를 지정하면 같은 inference probe를 추가한다. Redirect, retry와 ambient proxy는
사용하지 않는다. 일부 compatible server는 catalog를 제공하지 않거나 alias를 다르게 광고하므로
`model_not_advertised`는 catalog에서 확인되지 않았다는 뜻이다. Setup probe 통과도 전체 coding loop
품질을 보장하지는 않으며 실제 workspace E2E는 별도 release gate다.

Profile 관리는 다음 명령으로 한다.

```bash
xgen model list
xgen model use qwen-xgen
xgen model logout qwen-xgen
xgen model remove qwen-xgen
```

세부 보안·headless 동작은 [모델 프로필과 최초 온보딩](development/model-onboarding.md)을 따른다.
전송 여부가 불확정한 inference transport 실패는 자동 재시도하지 않고 해당 Run을
`model_call_unknown` recovery 상태로 남길 수 있다.

## 기본 대화형 사용

프로젝트 root에서 `xgen`만 실행하면 가벼운 REPL이 열린다. TTY에서 active profile이 없으면 URL, 숨김
API key와 model 선택 온보딩을 먼저 수행한다. Pipe/headless 입력에서는 prompt를 자동으로 열지 않는다.

```bash
cd my-project
xgen
```

기본값은 model egress, read, write, execute를 각각 `ask`로 묻는다. 현재 directory는 탐색 가능한
workspace scope지만 승인이 없으면 실제 I/O를 수행하지 않는다. PATH에서 고정 allowlist에 해당하는 공통
개발 executable을 logical catalog로 발견하되 catalog 등록은 실행 승인이 아니다.
승인 prompt에 `a`로 답하면 그 종류를 이 REPL session 동안 다시 묻지 않는다.
처음부터 묻지 않으려면 `xgen --trust`로 시작한다.

```text
xgen> 프로젝트를 탐색하고 실패한 테스트를 수정해줘.
Allow sending the goal, session context, and tool observations to the model? [y/a/N] y
progress: model_call_starting
```

명령은 `/model`, `/status`, `/permissions`, `/resume`, `/clear`, `/exit`이다. 줄 끝 `\`는 multiline
continuation이다. 직전 durable completion summary만 다음 goal에 비신뢰 context로 이어지며 `/clear`는
연결을 제거하지만 Run state를 삭제하지 않는다. 상세 동작과 Ctrl+C 복구 의미는
[대화형 REPL](development/interactive-repl.md)을 따른다.

모델 응답 거절 뒤 `/resume RUN_ID`가 `configuration_mismatch`로 막히면 추가로 표시되는
`configuration`과 `changed_items`를 확인한다. `workspace`는 원래 디렉터리, `file_catalog`는 원래
`--allow-file`/`--allow-dir`, `model_profile`은 원래 모델·추론 옵션을 복원해야 한다. `execution_profile`에서
`environment:LANG` 같은 항목은 원래 셸 환경을, `executable:git` 같은 항목은 원래 실행 파일 선택·경로·내용을
복원한다. 값·경로는 출력하지 않으며 binding을 무시하는 강제 재개는 제공하지 않는다.

새 Run에는 항목별 fingerprint를 저장한다. 기존 Run에 이 정보가 없거나 실행 profile 정의 자체가 달라졌다면
항목 이름까지는 알 수 없고 설정 종류만 안내한다. 이미 완료한 Run의 최종 응답 replay에는 이 설정 복원이 필요하지 않다.

## 첫 실행과 재개

현재 directory를 workspace로 열고 model이 선택할 수 있는 상대 파일을 명시한다. Model egress와 실제
file read는 서로 다른 동의다.

```bash
xgen run \
  --allow-file README.md \
  --allow-remote-model-egress \
  --allow-read \
  'README를 읽고 핵심을 요약해줘.'
```

Windows PowerShell에서도 active profile을 사용해 같은 명령을 실행한다.

```powershell
xgen run `
  --allow-file README.md `
  --allow-remote-model-egress `
  --allow-read `
  "README를 읽고 핵심을 요약해줘."
```

Workspace mode에서는 사용자가 파일명을 미리 나열하지 않고 선택한 workspace directory를 탐색하고 별도 승인 아래
atomic write할 수 있다.

```bash
xgen run \
  --workspace . \
  --allow-dir . \
  --allow-remote-model-egress \
  --allow-read \
  --allow-write \
  '프로젝트 구조를 확인하고 필요한 파일을 안전하게 수정해줘.'
```

이 mode는 `list-directory`, `stat`, case-sensitive literal `search-text`, bounded UTF-8
`read-text`, 큰 파일용 줄 범위 `read-text-lines`, `write-atomic`, `apply-patch`를 제공한다. `--allow-write`는 read/model egress와 독립된 동의다. 더 좁게
허용하려면 `--allow-dir src --allow-dir tests`처럼 반복하고,
directory 밖의 exact file만 `--allow-file Cargo.toml`로 추가한다. 미완료 재개에는 원래와 동일한
`--allow-dir`/`--allow-file` 집합을 다시 제공해야 한다.
경로는 workspace 기준 상대 경로가 기본이다. workspace 안의 절대 경로(`--allow-dir "$PWD/src"`)도
받아 같은 상대 경로로 바꾸므로, 원래 Run과 재개가 서로 다른 표기를 써도 같은 집합이다. workspace 밖이거나
존재하지 않는 절대 경로는 `configuration=allow_path_outside_workspace` 또는 `allow_path_unresolvable`과
고치는 법을 출력하고 모델 호출 전에 멈춘다.

Workspace mode에서는 test/build용 executable도 absolute path로 명시할 수 있다. 경로를 model에 보내지는 않으며
logical ID만 planning constraint에 노출한다.

```bash
xgen run \
  --workspace . \
  --allow-dir . \
  --allow-executable cargo="$(command -v cargo)" \
  --allow-remote-model-egress \
  --allow-read \
  --allow-write \
  '프로젝트를 탐색하고 수정한 뒤 테스트해줘.'
```

Process 실행은 file read/write와 별도 승인이다. `--allow-execute`가 없으면 실제 실행 전에
`execute_approval_required`로 pause하며, 동일한 scope와 executable catalog를 다시 제공해 승인한다.

```bash
xgen resume run-0123456789abcdef0123456789abcdef \
  --workspace . \
  --allow-dir . \
  --allow-executable cargo="$(command -v cargo)" \
  --allow-read \
  --allow-write \
  --allow-execute
```

매번 경로를 적지 않으려면 `--allow-path-executables`로 PATH에서 찾은 개발 도구(git, cargo, node,
npm, python3, go, make, java 등)를 한 번에 catalog에 넣는다. 대화형 REPL은 매 세션 이렇게 동작하지만
`run`은 기본값이 아니다. 발견 결과는 그 실행의 PATH에 달려 있어서 Run의 execution profile이
머신마다 달라지고, 그러면 `resume`이 프로필 불일치로 닫힌다. 그래서 opt-in이고, `resume`에도 같은
플래그를 다시 줘야 한다. `--allow-executable`로 적은 항목은 그대로 유지되며 이름이 겹치면 이긴다.

```bash
xgen run \
  --workspace . \
  --allow-dir . \
  --allow-path-executables \
  --allow-remote-model-egress \
  --allow-read \
  --allow-write \
  --allow-execute \
  '테스트를 돌리고 실패를 고쳐줘.'
```

자동 발견은 shell을 catalog에 넣지 않는다. 항목 하나가 executable 하나이므로 Receipt에 실제로 실행된
것이 남는다(ADR-0049). `sh -c "<명령>"`은 실제 명령을 argument 안에 숨기므로, shell이 필요한 host는
`--allow-executable sh=/bin/sh`처럼 이름을 직접 적어 함께 넣는다.

`--allow-execute`는 승인이고 catalog는 나머지 한쪽이다. catalog 없이 `--allow-execute`만 주면
`configuration_mismatch`로 닫히며, 어느 쪽이 빠졌고 어떻게 채우는지 함께 출력한다.

실행은 shell을 사용하지 않지만 OS sandbox도 아니다. 허용한 compiler, package manager, interpreter와
그 하위 process는 현재 사용자 권한으로 project code를 실행할 수 있다. CLI는 ambient 환경 전체를
상속하지 않고 제한된 host 환경만 전달하며 API key와 proxy/클라우드 credential은 child에 전달하지
않는다. Top-level executable catalog는 해당 도구가 실행하는 하위 프로그램의 allow-list가 아니다.
미완료 재개 시 executable 내용, workspace 또는 safe environment binding이 달라지면 자동 대체나 재실행
없이 `configuration_mismatch`로 닫는다.

상태가 pause되면 stderr의 `run_id`를 사용한다. 미완료 Run은 workspace와 원래 사용한 동일한
allow-file/allow-dir catalog를 다시 제공하고 필요한 동의를 명시한다. Base URL은 위 environment에서
다시 읽는다.

```bash
xgen resume run-0123456789abcdef0123456789abcdef \
  --workspace . \
  --allow-file README.md \
  --allow-remote-model-egress \
  --allow-read
```

완료된 Run만 model과 workspace 없이 다음처럼 offline replay할 수 있다.

```bash
xgen resume run-0123456789abcdef0123456789abcdef
```

상세 재개 절차는 [Public local run/resume prototype](development/public-local-run-resume.md)을 따른다.
현재 preview는 workspace discovery, bounded atomic text write/patch와 명시적 shell-free process 실행을
제공한다. Browser와 MCP는 후속 범위이므로 현 상태를 Claude Code/Codex 전체 기능과 동일하다고 해석하지
않는다. Discovery 경계는
[Workspace filesystem discovery](development/workspace-filesystem-discovery.md), write 경계는
[Workspace atomic write](development/workspace-atomic-write.md)를 따른다.

## 업데이트와 RC2 rollback

npm 설치본은 새 exact version을 다시 설치해 업데이트한다. `next`는 시간이 지나면 다른 prerelease를
가리킬 수 있으므로 파일럿과 장애 재현에는 사용하지 않는다.

```bash
npm install --global --include=optional @xgen-ai/cli@0.1.0-rc.10
xgen --version
```

Native 설치본은 위 installer를 같은 install directory에 exact tag로 다시 실행한다. Installer는 새
binary의 checksum, version과 protocol을 먼저 확인하고 성공한 파일만 같은 directory rename으로 교체한다.
실행 중인 `xgen`를 교체하지 말고 모든 session을 종료한 뒤 업데이트한다.

npm package만 문제가 있고 같은 version의 GitHub Release가 정상이라면 npm 설치본을 제거하고 동일
version의 native installer로 전환할 수 있다. 두 채널은 같은 release binary를 담으므로 이는 제품 version
rollback이 아니라 설치 채널 전환이다.

이전 RC3→RC2 전환 예시: 제품 version을 RC2로 되돌려야 하면 기존 RC3 binary와 state를 지우거나 덮어쓰지 말고 RC2를 별도
user-owned directory에 설치한다. RC3가 만든 Run을 RC2로 열거나 resume하는 것은 지원하지 않는다.
RC2에서 시작해 아직 model egress가 필요한 Run은 원래 RC2 binary로 마치고, 새 작업은 RC3에서 새 Run으로
시작한다. 완료된 RC2 Run은 RC3에서 offline replay할 수 있다.

RC2는 이름 변경 전 release이므로 아래 historical installer와 실행 파일은 `xgeny` 이름을 사용한다.

```bash
rollback_dir="$HOME/.local/xgen-rc2/bin"
installer=$(mktemp "${TMPDIR:-/tmp}/xgen-installer.XXXXXX")
curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 \
  --connect-timeout 15 --max-time 60 --max-filesize 1048576 -fsSLo "$installer" \
  https://github.com/PlateerLab/xgen-cli/releases/download/v0.1.0-rc.2/xgeny-installer.sh
sh "$installer" --version v0.1.0-rc.2 --install-dir "$rollback_dir"
rm -f "$installer"
"$rollback_dir/xgeny" --version
```

Immutable GitHub Release나 npm version에 치명적 문제가 있으면 기존 tag나 package를 이동·교체·재사용하지
않는다. 수정은 더 높은 새 version으로 게시하고, 영향을 받은 exact version과 우회 방법을 release note에
남긴다.

## 삭제

npm 설치본은 launcher와 현재 platform package를 함께 제거한다.

```bash
npm uninstall --global @xgen-ai/cli
```

Native installer는 runtime state를 삭제하지 않는다. Binary만 제거하려면 설치한 exact regular file을
지운다.

```bash
rm "$HOME/.local/bin/xgen"
```

```powershell
Remove-Item -LiteralPath "$env:LOCALAPPDATA\XGEN\bin\xgen.exe"
```

Run state는 별도로 보존된다. Linux는 `$XDG_STATE_HOME/xgen-cli` 또는 `$HOME/.local/state/xgen-cli`,
macOS는 `$HOME/Library/Application Support/XGEN CLI`, Windows는 `%LOCALAPPDATA%\XGEN CLI`를 사용한다.
State 삭제는 Run 기록과 durable recovery 정보를 잃으므로 uninstall에 자동 포함하지 않는다.

Model profile 설정 파일(`model-profiles.json`)도 남는다. 위치는 platform config directory로, Linux는
`$XDG_CONFIG_HOME/xgen-cli` 또는 `$HOME/.config/xgen-cli`, macOS는 `$HOME/Library/Application Support/XGEN CLI`,
Windows는 `%APPDATA%\XGEN CLI`다. `XGEN_STATE_HOME`은 Run state만 옮기고 profile 위치는 바꾸지 않으며,
profile 저장소를 격리하려면 `XGEN_CONFIG_HOME`을 따로 설정한다. OS 보안 저장소의 credential까지
지우려면 삭제 전에 `xgen model remove <name>`을 실행한다.

## 문제 해결과 지원 정보

| 증상 | 확인과 조치 |
| --- | --- |
| `xgen: command not found` | npm global bin 또는 native install directory가 현재 `PATH`에 있는지 확인하고 새 terminal에서 다시 실행한다. |
| `unsupported_platform` 또는 platform package 없음 | 지원 OS/architecture와 Node.js version을 확인하고 `--omit=optional` 없이 exact package를 재설치한다. |
| Installer가 destination을 거부 | 관리자 공용 경로 대신 user-owned directory를 사용하고 symbolic link/reparse point나 broadly writable directory를 제거하지 말고 다른 빈 경로를 선택한다. |
| PowerShell에서 installer 차단 | Script를 먼저 검토한다. 현재 process 한정 execution-policy 예외는 조직 정책이 허용할 때만 사용한다. 현재 preview에는 Authenticode가 없어 SmartScreen 경고가 나타날 수 있다. |
| `base_url_must_name_the_api_root` | base URL이 host만 있고 경로가 없다. `https://api.openai.com`이 아니라 `https://api.openai.com/v1`처럼 API root까지 적는다. 어떤 경로인지는 provider 문서가 정한다. |
| `credential_store_unavailable` | 평문 저장 fallback은 없다. Secret manager 출력을 `--token-stdin`이나 현재 process의 `XGEN_OPENAI_API_KEY`로 전달한다. |
| `chat_completions_incompatible` | 선택한 response format·parameter style과 응답의 exact model ID를 확인한다. `json_schema`에서는 strict enforcement도 검사한다. 기존 OpenAI profile은 `xgen model setup --response-format json_object --parameter-style openai`로 갱신하고 compatibility를 다시 검사한다. |
| `model_not_advertised` 또는 compatibility 실패 | URL이 bare host가 아니라 provider의 API root인지, exact served model ID와 선택한 structured response format 지원을 확인한다. Redirect나 자동 retry에 의존하지 않는다. |
| `model setup`/`model check`의 `timeout` | Inference probe는 production planner와 같은 wall-clock 예산을 쓴다. 로컬 model은 첫 로드가 크기와 disk cache 상태에 따라 수십 초 걸릴 수 있으므로 endpoint에서 model을 한 번 warm-up한 뒤 재시도한다. |
| `provider_output_truncated` | Probe나 planner 응답이 출력 token 예산에서 잘렸다. Reasoning을 많이 쓰는 model은 최종 JSON 전에 예산을 소진할 수 있으므로 model의 thinking 설정이나 profile의 출력 예산을 조정한다. Rate limit이 아니므로 재시도로 해결되지 않는다. |
| `proposal_rejected.*` | 뒤의 class가 Core가 제안을 거부한 이유다. `capability_unavailable`/`capability_unsupported`는 허용하지 않은 capability 선택, `invocation_invalid`는 scope 밖 인자나 스키마 위반, `tool_call_budget_exhausted`는 예산 소진, `repeated_finished_action`은 방금 끝난 읽기를 같은 인자로 다시 제안한 경우다. 예산 소진이 아닌 거절은 연속 2번까지 자동으로 다시 묻고 세 번째에 멈추며, 다시 물을 때 거절 이유를 함께 준다. `repeated_finished_action`만은 따로 연속 8번까지 다시 묻는다([ADR-0061](adr/0061-rejected-response-retry.md), [ADR-0064](adr/0064-planning-feedback.md), [ADR-0067](adr/0067-step-arguments-and-repeat-limit.md)). Class는 Core 판정이며 model 출력 원문이 아니다. |
| `model_rejected.*` | 뒤의 class는 journal의 model call settlement와 같은 값이다. `planner_invalid_response`는 provider가 strict JSON Schema를 지키지 않은 응답(문법 미지원·미적용), `provider_limit`은 출력 예산·요청 크기 초과, `provider_rejected`는 4xx 거부다. `planner_invalid_response`와 출력이 잘린 응답은 연속 2번까지 자동으로 다시 묻는다(ADR-0061, ADR-0073). Class는 Core 판정이며 model 출력 원문이 아니다. |
| `provider:` / `Provider said:` 줄 | Provider가 4xx로 거절하며 보낸 이유를 정리한 요약이다. Key·긴 token은 지워지고 300자에서 잘린다. 401/403은 key, 404는 model ID, 429는 한도 문제다. xAI·Google처럼 잘못된 key에 400을 주는 provider도 있으니 메시지를 먼저 읽는다. 화면 전용이라 journal에 남지 않고 resume 뒤에는 다시 보이지 않는다([ADR-0093](adr/0093-provider-rejection-display.md)). |
| `configuration_mismatch` | 원래 workspace, file/directory scope, executable와 model profile binding(inference timeout·출력 예산 포함)으로 resume한다. 자동 대체하지 말고 필요하면 새 Run을 시작한다. |
| `model_call_unknown.timeout`이 planner 호출마다 반복 | 프로필의 inference timeout이 model·hardware에 비해 짧다. 로컬 27B는 호출당 60초 안팎이 걸리므로 `--inference-timeout`을 올린다. |
| `model_call_unknown.transport_unavailable` / `.interrupted` | 요청이 전송됐을 수 있으나 결과를 못 받았다(연결 끊김) 또는 process가 응답 전에 끝났다. 자동 replay하지 않으므로 endpoint 상태를 확인한 뒤 `resume`한다. |
| `model_call_unknown.*` 또는 `effect_outcome_unknown` | 불확정 작업을 자동 반복하지 않는다. `/status`와 `/resume`의 고정 진단을 확인하고 외부 상태를 별도로 검증한다. |

지원 요청에는 `xgen --version`, OS/architecture, 설치 채널, 종료 코드와 고정된 오류 코드만 우선 제공한다.
API key, endpoint 전체 URL, prompt, model 원문 응답, 검토하지 않은 `provider:` 줄, source, process stdout/stderr, state DB와 Run ID는 공개
issue에 첨부하지 않는다. 일반 버그는
[GitHub Issues](https://github.com/PlateerLab/xgen-cli/issues), 보안 취약점은 공개 issue가 아닌
[비공개 취약점 신고](https://github.com/PlateerLab/xgen-cli/security/advisories/new)를 사용한다. 재현용
project는 민감정보가 없는 최소 fixture로 새로 만든다. 세부 범위는 [보안 정책](../SECURITY.md)을 따른다.

## 보안 경계

- XGEN는 model egress, read, write와 execute를 독립적으로 승인한다. 한 승인이 다른 권한을 포함하지 않는다.
- `process.execute`는 shell injection을 줄이지만 OS sandbox가 아니다. 허용한 compiler, package manager와
  child process는 현재 사용자 권한으로 project code를 실행한다.
- Run state에는 goal과 bounded tool output이 포함될 수 있으므로 state root 전체를 민감 데이터로 취급한다.
- SQLite는 binary에 내장된 local library다. SQLite server나 별도 database 설치가 필요하지 않다.
- 전송 여부가 불확정한 model/effect는 Unknown으로 보존하며 자동 replay하지 않는다.
- macOS/Windows preview binary에는 OS code signing/notarization이 없다. Checksum과 GitHub attestation은
  전송 무결성과 build provenance를 확인하지만 OS publisher 서명을 대신하지 않는다.
