# ADR-0098: 형식 거절의 구체 이유를 다음 요청에 전달하기

- 날짜: 2026-11-29
- 상태: 1번 구현(2026-11-30, 사용자 승인). 2번(문자열 보정)은 1번 실측 뒤 별도 판단. 실측 대기.
- 변경 분류: 범용 provider 응답 해석·planning feedback. 특정 과업·언어·모델 규칙 없음.
- 기존 경계: ADR-0061(거절 응답 2회 재시도), ADR-0064(`previousResponseRejection`), ADR-0068(닫는 괄호 보정)
- protocol·journal 변경: `Rejected` settlement와 `previousResponseRejection`에 선택 필드 `responseDefect`
  (고정 code)가 붙는다. 없으면 직렬화하지 않는다. 거절이 없던 요청은 바이트가 같다.

## 문제

약한 모델 하네스 연구(Terminal-Bench 2.1, agy `gemini-3.8-flash-low`, 89과업 기준선 34개 통과)에서 bridge가
받은 정상 응답 1,482개 중 146개(9.9%)가 `planner_invalid_response`로 거절됐다. 8과업은 3연속 거절로
Run이 끝났다.

거절된 응답을 xgen과 같은 규칙으로 다시 분류했다(`bench/harbor/classify_responses.py --repair`).

| 갈래 | 세부 | 건수 |
|---|---|---|
| 문자열 escape | 문자열 안 날 줄바꿈·제어 문자 | 28 |
| | 잘못된 escape(`\d`, `\s` 등) | 17 |
| | escape 안 한 `"`로 문법 깨짐(`,` 기대) | 14 |
| | 끝 잘림·뒤에 남은 데이터 | 3 |
| 봉투 구조 | Step 필드를 봉투 최상위에 펼침(`steps` 없음) | 46 |
| | 봉투 없이 Step 하나만 | 14 |
| | `plan`인데 `summary` 없음 | 9 |
| | 기타 필드 누락·알 수 없는 필드 | 2 |
| JSON 아님 | 모델 쪽 안전 필터 문구 | 13 |

- 문자열 escape 오류는 거의 모두 `bash -c` 인자에 여러 줄 코드를 넣을 때 났다.
- 봉투 구조 오류는 내용은 맞는데 감싸는 모양이 틀렸다.

거절된 다음 응답은 대부분 정상이었다(구조 56/71, escape 44/60). 같은 갈래를 다시 틀린 건 23건이다.
3연속 거절로 끝난 8과업을 보면 4과업은 세 번 모두 같은 갈래였다(escape 2, 구조 1, 필터 1). 나머지 4과업은 escape와
구조 오류가 섞였다.

지금 모델이 받는 건 고정 문장 하나뿐이다. "contract에 안 맞거나 completion check에 실패했다." 무엇이 틀렸는지
모르니, 같은 모양을 다시 내면 고칠 단서가 없다.

## 결정 (제안)

### 1. 거절 이유를 고정 code로 분류해 전달

Provider가 응답 해석에 실패하면 이유를 고정 code `responseDefect`로 낸다. 응답 내용(경로, 인자, 위치)은 담지
않는다. ADR-0064와 같이 code마다 고정 영어 문장 `meaning`이 붙는다.

| code | 판정 | meaning 요지 |
|---|---|---|
| `not_json` | JSON으로 시작하지 않음 | 응답 전체가 JSON 객체 하나여야 한다 |
| `json_control_character` | 문자열 안 날 제어 문자 | 줄바꿈·탭은 `\n`, `\t`로 escape |
| `json_invalid_escape` | 허용 안 된 escape | 역슬래시 자체는 `\\`로 |
| `json_syntax` | 그 밖의 문법 오류 | 문자열 안 `"`는 `\"`로. 긴 여러 줄 내용은 escape 실수를 늘린다 |
| `json_truncated` | 끝나기 전에 끊김 | 응답을 끝까지 닫을 것 |
| `envelope_missing_field` | 봉투 필드 누락 | `formatVersion`, `kind`, `steps`, `summary` 네 필드가 모두 있어야 한다 |
| `step_fields_at_top_level` | Step 필드가 봉투 최상위에 있음 | Step은 `steps` 배열 안에 넣는다 |
| `envelope_unknown_field` | 알 수 없는 필드 | 계약에 있는 필드만 |
| `step_shape` | Step·dependency 모양 위반 | Step 필드 목록 |
| `kind_shape` | `plan`에 summary, candidate에 steps | kind별 필드 규칙 |
| `completion_check_failed` | 형식은 맞으나 host completion check 실패 | 기존 문장 유지 |

필드 이름은 계약 상수라 응답을 되돌려 보내는 게 아니다. 분류는 serde 오류 범주와 계약 검사 순서로 정한다.
특정 모델 출력 모양에 맞춘 문자열 비교는 하지 않는다.

**구현**
- `PlannerPortFailure::InvalidResponse(ResponseDefect)`가 code를 싣는다.
- runtime이 `ModelCallSettlement::Rejected.response_defect`로 journal에 남기고, 다음 context의
  `previousResponseRejection.responseDefect`와 code별 `meaning`으로 넘긴다.
- JSON 문법 오류는 serde가 멈춘 위치와, 문자열 상태만 추적하는 스캔이 찾은 첫 결함 위치가 같을 때만
  제어 문자·escape로 본다. 그래서 escape 안 한 `"`가 문자열을 일찍 닫은 경우는 뒤에 있는 줄바꿈 때문에
  잘못 분류되지 않는다.
- 봉투 오류는 Step 필드가 최상위에 있는지 먼저 보고, 그다음 봉투 필드 누락, 알 수 없는 필드,
  kind·formatVersion 순으로 본다.
- agy transport는 응답을 미리 JSON 검사하던 단계를 뺐다. 이제 HTTP와 같은 decoder가 판정하고 분류한다.
  그 결과 agy 응답도 ADR-0068 닫는 괄호 보정을 받는다(전에는 사전 검사에서 먼저 거절됐다).
- provider 응답 봉투 자체의 결함과 그 밖의 경우는 `unclassified`이고, 기존 문장을 쓴다.

**검증**
- 기준선 bridge 응답 1,511개에 Rust decoder를 직접 돌렸다. 거절 146건이 모두 구체 code로 분류됐고
  `unclassified`는 0건이다. Python 분석과 갈래가 일치한다. 빈 응답 2건은 `not_json`이다.
- `diff-model-requests`: 8개 사례 중 거절 재시도 사례만 `meaning`이 바뀌고 `responseDefect`가 붙었다.
  다른 요청은 같다(`durationMs` 실행 시간 차이 제외).

### 2. 뜻이 하나뿐인 문자열 보정 (선택, 별도 판단)

ADR-0068(닫는 괄호 보정)과 같은 성격의 보정이다. 문자열 안의 두 경우는 뜻이 하나뿐이다.

- **날 제어 문자:** 그 문자를 쓰려던 것밖에 없다. escape해서 넣는다.
- **허용 안 된 `\x`:** 역슬래시 글자를 쓰려던 것밖에 없다. `\\x`로 바꾼다.

이 보정은 기존 해석이 실패했을 때 한 번만 시도한다. 보정 결과도 같은 계약 검사를 모두 통과해야 받는다.

오프라인 재분류에서는 escape 갈래 62건 중 22건(문자열 오류 146건의 15%)이 그대로 유효한 plan이 됐다. escape
안 한 `"`는 어디서 문자열이 끝났는지 모호하다. 그래서 보정하지 않고, 1번의 이유 전달에 맡긴다.

### 범위 밖

- **안전 필터 문구**(13건)는 모델이 아니라 provider 쪽 거절이다. transport가 이를 구분할 수 있는지는 별도
  과제다(agy 쪽).
- **3연속 한도(ADR-0061) 조정**은 하지 않는다. 이유를 준 뒤에도 같은 갈래가 이어지는지 먼저 본다.
- **Structured output(json_schema)으로 강제하기:** 지원하는 HTTP provider는 이미 쓸 수 있다. agy처럼 강제할
  수 없는 transport를 위한 결정이다.

## 측정 계획

**설계와 held-out 분리**
- 위 분류는 ADR-0097 이전 기준선 bridge 기록(1,482응답)으로 만들었다. 이게 설계 데이터다.
- held-out 1: ADR-0097 실측(설계 16·held-out 16과업)에서 새로 쌓이는 응답에 같은 분류기를 돌린다. 같은 code
  집합이 거절의 95% 이상을 덮는지 본다.
- held-out 2(실측): 3연속으로 끝난 8과업은 설계 쪽이다. held-out은 기준선에서 invalid가 많았던 다른 과업 8개다.
  결과를 보기 전에 고정했다.
  - 설계: break-filter-js-from-html, circuit-fibsqrt, feal-differential-cryptanalysis,
    feal-linear-cryptanalysis, gcode-to-text, headless-terminal, protein-assembly, write-compressor
  - held-out: large-scale-text-editing, extract-elf, vulnerable-secret, crack-7z-hash,
    llm-inference-batching-scheduler, extract-moves-from-video, gpt2-codegolf, path-tracing-reverse
  - 비교는 ADR-0097만 적용한 바이너리와 ADR-0097+0098 바이너리다(요청 크기로 일찍 멈추는 효과를 빼려고).

**지표**
- 호출당 invalid 비율
- 거절 뒤 같은 갈래 반복률(지금 23/131)
- 3연속 종료 과업 수
- 통과율
- 과업당 호출 수

**회귀 확인**
- 거절이 없는 요청은 `diff-model-requests` 바이트 동일
- 거절 뒤 요청은 `meaning`과 `responseDefect`만 달라야 한다

## 예상 한계

- 이유를 알아도 약한 모델이 긴 코드를 JSON 문자열에 넣는 한 escape 실수는 남는다. 근본적으로 줄이려면 여러 줄
  내용을 escape 없이 전달하는 경로가 필요하다. 예: 파일 쓰기 capability를 쓰도록 유도하기. 이건 측정 뒤 다음
  후보로 본다.
- code 집합은 이 모델의 오류 분포에서 나왔다. 다른 provider에서 다른 갈래가 많으면 `json_syntax`로 모인다.
  그래도 지금보다 나빠지지는 않는다.
