# ADR-0097: 요청 한도 안에서 도구 출력 전달하기

- 날짜: 2026-11-29
- 상태: 1단계 구현(2026-11-29). 실측 진행 중. 2단계는 측정 뒤 별도 결정.
- 변경 분류: 범용 planning context. 특정 과업·언어·모델 규칙 없음.
- protocol·journal 변경: 없음. 한도 안의 요청은 바이트가 그대로다. 한도를 넘던 요청만 바뀐다.

## 문제

약한 모델 하네스 연구(Terminal-Bench 2.1, agy `gemini-3.8-flash-low`)에서 끝난 73과업 중 47개가 실패했다.
그중 27개(57%)는 Run이 `model_rejected.request_too_large`로 끝났다. 모델이 일을 계속할 수 있었는데도 host가
요청을 보내지 못해 멈췄다.

27개 요청의 평균 구성:

| 부분 | 평균 크기 |
|---|---|
| `toolOutputs` (지난 도구 출력 원문) | 74 KB |
| `capabilities` (도구 설명, Run 동안 같음) | 22 KB |
| `steps` | 14 KB |
| system prompt | 3 KB |

원인은 두 가지다.

1. **한도가 두 곳에 따로 있다.**
   - planning context 예산은 manifest의 `max_context_bytes`(512 KiB)다.
   - transport 한도는 따로 있다. HTTP provider는 요청 1 MiB라 예산과 맞는다. agy transport는 prompt 100,000바이트다.
   - context builder는 512 KiB 안이면 괜찮다고 보고 만들고, agy transport가 그 요청을 거절한다. 거절은 결정적이라
     재시도해도 같고 Run이 끝난다.
2. **도구 출력은 줄일 수 없는 항목이다.**
   - `steps`와 `capabilities`는 예산에 맞춰 round-robin으로 넣고, 못 넣은 개수를 `omitted*`로 남긴다.
   - `toolOutputs`는 항상 전부 원문이다. 출력이 쌓이면 다른 항목을 다 빼도 넘친다.

## 선례: 출력을 숨기면 회귀가 난다

ADR-0069는 나중에 바뀐 자원의 옛 관찰을 숨겼다가 held-out에서 회귀를 봤다. 첫 패키지 검색 결과를 할 일 목록으로
쓰던 모델이 그 결과를 잃고 일부만 다시 찾은 뒤 완료를 선언했다. 그래서 0069는 출력을 남기고 표시만 붙였다.

이번 제안도 같은 위험이 있다. 다만 지금은 한도를 넘는 순간 Run이 끝난다. 그래서 1단계는 "Run을 끝내는 대신
일부를 생략"으로 한정한다. 한도 안의 요청은 건드리지 않는다.

## 결정 (제안)

### 1단계: 한도를 한 곳에서 정하고, 넘칠 때만 오래된 출력 본문을 생략

1. **예산의 단일 출처.** Planner port가 한 요청에 담을 수 있는 최대 바이트를 알린다.
   - agy: transport의 prompt 한도(Unix 100,000바이트)
   - HTTP: 기본은 알리지 않는다(요청 1 MiB가 예산 512 KiB보다 커서 지금처럼 동작). Context window가 작은
     model이나 앞단 gateway가 있으면 `XGEN_OPENAI_MAX_PROMPT_BYTES`(16 KiB~1 MiB, 범위 밖이면 설정 오류)로 알린다.
   - Planner는 `prompt 한도 − system prompt 실제 길이 − envelope 여유 2,048바이트`를 port 한도로 낸다.
     Envelope(`callId`, `requestDigest`, agy 머리말·맺음말)는 수백 바이트라 고정 여유로 둔다.
   - context builder는 `min(manifest max_context_bytes, MAX_PLANNING_CONTEXT_BYTES, port 한도)`를 예산으로 쓴다.
2. **넘칠 때만 생략.** `toolOutputs`·`steps`·`capabilities`를 모두 넣어 예산 안이면 지금과 바이트가 같다. 넘치면:
   - 가장 오래된 출력부터 본문(`output`)을 빼고 stub을 남긴다.
   - stub 필드: `stepId`, `capability`, `outputDigest`, `canonicalSizeBytes`, `elided: true`, 고정 문장
     `elidedMeaning` ("This output was omitted to fit the request limit. Run an equivalent read again if you need
     its current content.")
   - 최근 출력 3개는 생략하지 않는다.
   - 출력을 다 줄여도 넘치면 기존 `steps`·`capabilities` packing으로 넘어간다. 그래도 넘치면 지금처럼 거절한다.
3. **prefix cache.** 생략은 앞쪽 항목을 바꾼다(ADR-0036, 0072). 넘친 양을 예산의 1/4 단위로 올림해 그만큼
   생략한다. 넘친 양이 같은 1/4 구간에 있는 동안 생략되는 앞부분이 같아서 cache를 다시 쓴다.
4. **journal·Receipt.** 원문은 journal과 tool_outputs 저장소에 그대로 있다. 생략은 모델에 보내는 view에서만
   일어난다. context digest는 실제로 보낸 payload의 digest다.
5. **resume.** 한도는 request profile digest에 넣지 않는다. Run 중간에 한도를 바꾸면 그 뒤 요청의 생략 범위만
   달라지고, 이미 settle된 호출에는 영향이 없다.

### 2단계(실험, 1단계 측정 뒤 별도 결정): 생략 순서

1단계 기본은 오래된 순서다. 비교할 후보는 다음과 같다.

- A: 오래된 순서(1단계 기본)
- B: `supersededBy`가 붙은 출력 먼저, 그다음 오래된 순서
- C: 큰 출력 먼저

ADR-0069의 회귀를 보면 넓은 검색 결과를 잃는 게 위험하다. 그래서 순서는 측정으로 고른다.

### 범위 밖

- HTTP provider에서 한도보다 훨씬 작은 "주의 예산"을 둘지는 별도 연구 질문이다. 약한 모델에 74 KB 출력이
  도움이 되는지 해가 되는지는 아직 데이터가 없다. 1단계 뒤 같은 과업으로 측정한다.
- 출력 요약(모델 호출이 하나 더 필요함)은 하지 않는다.

## 측정 계획

- **설계·held-out 분리:** `request_too_large`로 끝난 27과업을 이름 해시로 둘로 나눈다(설계 14, held-out 13).
  설계 쪽으로만 세부를 고르고, held-out에서 개선이 유지돼야 채택한다.
- **회귀 확인:** 한도를 넘지 않은 과업은 모델 요청 비교(`scripts/diff-model-requests.py`)로 바이트 동일을 확인한다.
- **지표:**
  - 통과율
  - 종료 이유 분포
  - 과업당 모델 호출 수·입력 토큰
  - 생략이 일어난 호출 비율
  - 생략 뒤 같은 read를 다시 한 횟수
- 같은 과업을 2회 반복해 흔들림을 본다.

## 예상 한계

- 생략된 출력이 할 일 목록 역할을 했다면 ADR-0069처럼 일찍 완료를 선언할 수 있다. 1단계에서는 원래 Run이 끝나던
  경우에만 생기는 변화라 통과율이 내려갈 수는 없다. 대신 "완료 주장 후 검증 실패"로 옮겨 갈 수 있으니 따로 센다.
- `capabilities` 22 KB도 매 요청 들어간다. 줄이는 건 이 ADR 범위가 아니다.
