# ADR-0096: agy 내장 manage_task의 목록 조회 허용

- 날짜: 2026-11-29
- 상태: 채택, 구현·실제 모델 검증 완료(Linux, agy 1.5.18, `gemini-3.8-flash-low`)
- 범위: 실험용 agy transport([ADR-0090](0090-experimental-agy-provider.md))가 관찰한 native step의 판정.
  모델 요청, journal 계약, OpenAI 호환 provider는 바꾸지 않는다.

## 배경

agy transport는 native tool·subagent step을 관찰하면 process group을 중단하고
`native_tool_observed`로 실패 처리한다. journal에는 모델 호출 Unknown(`transport_unavailable`)으로
남고 Run은 복구 지점에서 멈춘다.

agy는 planner-only agent(`tools: []`, `excludeDefaultComponents: true`)와 모든 도구를 막는 deny
설정에서도 내장 `manage_task`를 실행한다. agy 1.5.18에서 끄는 방법을 시험했지만 모두 실패했다.
유도 프롬프트를 썼고, 각 행은 6회 중 호출 횟수다.

| 방법 | 결과 |
|---|---|
| agent frontmatter `disabledTools: [manage_task]` | 무시, 3/6 호출 |
| settings `disabledTools` | `unknown setting` 오류로 실행 불가 |
| permissions deny `manage_task(*)` | 설정은 수용, 5/6 호출, 실제로 실행되어 목록 출력 |
| `--mode plan` | slash 명령 비활성 상태에서는 효과 없음(agy 경고) |

관찰한 호출은 모두 `Action=list`였고 최종 응답은 정상 SUCCESS 제안이었다. Terminal-Bench 2.1을
같은 설정의 agy로 돌린 연구 측정에서 정상 응답 701개 중 96개(14%)가 이 호출을 포함했다.
그때마다 Run이 복구 지점에서 멈췄고, 사용자가 `recover`로 호출을 폐기하고 재개해야 했다.

## 결정

1. native step 중 다음을 모두 만족하는 것만 허용한다.
   - `tool_info.name`이 `manage_task`이고, `tool_name`은 없거나 `manage_task`다.
   - `tool_info.parameters`가 정확히 `{"Action":"list"}`다.
   - `subagent_info`가 없다.
2. 그 밖의 native step은 지금처럼 실패한다. `kill`·`send_input` 같은 다른 action, 다른 parameter가
   붙은 list, parameter 없는 호출, 다른 도구, subagent가 여기에 해당한다.
3. 허용 근거: settings가 command·파일·URL·MCP 도구를 모두 막아 백그라운드 작업을 만들 수 없다.
   그래서 list는 빈 목록만 돌려주고 host 상태나 제안 내용에 영향을 주지 않는다.
4. 허용한 step은 사용자 출력이나 journal에 따로 남기지 않는다. 최종 응답 검증(init identity, 단일
   SUCCESS result, JSON 형식)은 그대로다.

## 검증

- 단위 테스트: agy 1.5.18 stream-json에서 기록한 ACTIVE·DONE 모양은 허용하고, 위 2번의 7가지
  모양은 실패하는지 확인한다.
- 실제 모델 비교: 백그라운드 작업 목록을 먼저 확인하라는 목표로 대화형 응답 Run을 돌렸다.
  - 기존 바이너리: 8회 중 2회 `native_tool_observed`로 멈춤(rc=30)
  - 수정 바이너리: 10회 모두 완료
  - `calc.py` 수정·검증 과업에서는 두 바이너리 모두 4/4 완료였다(이 도구가 나오지 않음).

## 한계

- agy가 다른 내장 도구를 같은 방식으로 실행하면 계속 실패로 닫힌다. 허용 목록을 넓히지 않는다.
- 관찰 후 판정이라는 ADR-0090의 성격은 같다. list가 실행된 뒤에 허용 여부를 정한다.
- agy가 이 도구를 끄는 설정을 제공하면 그 설정으로 막고 이 허용을 제거한다.
