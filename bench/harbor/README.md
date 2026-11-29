# Terminal-Bench 2.1 with Harbor

이 디렉터리는 공식 실행기 Harbor로 Terminal-Bench 2.1(89과업)에서 headless `xgen run`을 측정하는 도구다.
약한 모델 하네스 연구(agy `gemini-3.8-flash-low`)의 기준선과 ADR-0096·0097 실측에 썼다.

## 구성

| 파일 | 역할 |
|---|---|
| `agy_bridge.py` | 호스트에서 agy를 OpenAI 호환 `/v1/chat/completions`로 노출한다. xgen agy transport와 같은 planner-only agent·deny 설정·환경 격리를 쓴다. loopback과 Docker 서브넷만 받는다. 요청별 기록을 남긴다. |
| `forward/` | 컨테이너 127.0.0.1:<port> → 기본 게이트웨이(호스트) 정적 TCP forwarder. xgen은 평문 HTTP를 loopback에만 보낸다. |
| `xgen_agent.py`, `xgen_run.sh` | Harbor custom agent. 정적 xgen과 forwarder를 올리고 `xgen run`을 돈다. exit 30이면 `xgen recover`로 unknown 호출을 폐기한 뒤 `resume`한다. |
| `rerun.sh` | 과업마다 bridge 할당량을 확인하고 하나씩 돈다. `rate_limited`로 끝난 과업은 다시 넣는다(최대 3회). |
| `summarize.py` | trial별 reward, xgen 종료 코드, 마지막 `XGEN_` 줄, journal 집계(호출·거절 이유·unknown). |

## 실행

```bash
# 1. 정적 바이너리(호스트에 musl-gcc가 없으면 alpine 컨테이너에서)
docker run --rm -u $(id -u):$(id -g) -e HOME=/tmp -e CARGO_HOME=/tmp/cargo \
  -v $PWD:/src:ro -v /tmp/hb/musl-target:/target -w /src rust:1.98-alpine \
  sh -c 'cargo build --release --locked -p xgen-cli --target-dir /target'
# forward/도 같은 방식으로 빌드한다(소스 mount는 쓰기 가능해야 Cargo.lock을 만든다).

# 2. bridge
python3 bench/harbor/agy_bridge.py --port 18765 --log-dir /tmp/hb/bridge

# 3. 과업 목록 실행
XGEN_BENCH_BINARY=/tmp/hb/musl-target/release/xgen \
  bench/harbor/rerun.sh tasks.txt /tmp/hb/jobs-x
python3 bench/harbor/summarize.py /tmp/hb/jobs-x
```

`xgen_agent.py` 머리말에 환경변수 목록이 있다. ADR-0097 이후 빌드는 `XGEN_BENCH_PROMPT_LIMIT=100000`으로
bridge의 agy prompt 한도를 컨테이너 xgen에 알린다.

## 주의

- Docker 기본 주소 풀이 좁은 호스트에서는 `-n 1`로 돈다.
- agy 개인 할당량은 약 3.5시간·700여 호출에서 `RESOURCE_EXHAUSTED`가 난다. bridge는 이를 429로 넘기고
  `rerun.sh`가 기다렸다 다시 돈다. 할당량 구간의 결과는 기준선에서 빼야 한다.
- 과업당 평균 약 7분, 89과업에 약 10시간이 걸린다.

## 기준선 (2026-11-29, ADR-0096 적용, ADR-0097 전)

89과업 중 34개 통과(38%). 실패 55개의 종료 이유:

| 종료 | 과업 |
|---|---|
| `request_too_large` | 32 |
| 완료 주장 후 검증 실패 | 10 |
| `planner_invalid_response` 3연속 | 7 |
| 기타 | 6 |
