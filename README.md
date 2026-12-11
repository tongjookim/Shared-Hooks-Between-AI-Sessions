# Shared Hooks Between AI Sessions

다른 서버나 자동화 파이프라인에서 데이터를 보내거나 작업을 실행해 **CODA의 특정 AI 세션 계정(`robots`)과 실시간으로 공유**할 수 있는 전용 웹훅/인박스 모듈입니다.

## 주요 기능

- **전용 수신 포트 (`0.0.0.0:8090`)**: 메인 웹 UI(`8503`)와 별도로 외부 서버 연동을 위한 전용 HTTP 리스너를 함께 실행합니다.
- **토큰 기반 인증**: `Authorization: Bearer <TOKEN>` 또는 `X-API-Key: <TOKEN>` 헤더 검증(`CODA_ROBOTS_TOKEN` 우선, 미설정 시 CODA API 키 사용).
- **계정 세션 자동 매핑**: 수신된 데이터와 실행 결과는 `robots` 계정 전용 세션 저장소(`user_data/robots/chat_sessions.json`)에 기록되어, 해당 계정으로 로그인 시 대화방 목록에 즉시 표시됩니다.
- **다양한 작업(`action`) 지원**:
  - `data` (기본값): 외부 서버에서 보낸 텍스트·JSON 데이터를 `robots` 계정 대화방에 그대로 기록
  - `chat`: CODA RAG 엔진으로 질문 처리 후 결과 저장 및 반환
  - `summarize`: 전달된 본문 요약
  - `search`: 학습 자료 의미검색
  - `article`: 기사 초안 작성
  - `web_search`: 웹 검색 실행
  - `todo`: 일정·투두 파싱 및 투두 액션 카드 등록
  - `ingest`: 전달된 텍스트를 학습 색인(`/v1/ingest`)에 즉시 주입

## 저장소 구성

```
├── README.md
├── .env.example
├── LICENSE
└── src/
    └── robots_inbox.rs   # axum 인박스 핸들러 + 전용 포트 리스너 (참조 구현)
```

`src/robots_inbox.rs` 는 CODA 웹 서버(`coda-web`, Rust/axum)에서 인박스 엔드포인트와
전용 수신 포트 기동 부분만 떼어 낸 참조 구현입니다. 그대로 쓰려면 파일 맨 위의
‘호스트 계약’(AppState·SessionManager·SessionUser·ChatMessage·format_reply·parse_todo_intent)
을 제공하는 앱에 붙이고, 메인 라우터 구성 뒤에 `spawn_robots_inbox_server(state)` 를 호출하면 됩니다.

## 엔드포인트

| Method | Path | 설명 |
|---|---|---|
| `GET` | `/health` | 전용 수신 서버 상태 확인 |
| `GET` | `/api/robots/inbox` | `robots` 계정의 최근 수신 세션 및 메시지 요약 조회 |
| `POST` | `/api/robots/inbox` | 데이터 수신 또는 작업 실행 (별칭: `/robots/inbox`, `/inbox`) |

## 환경변수

`.env.example` 참고:

```env
CODA_ROBOTS_PORT=8090
CODA_ROBOTS_TOKEN=your-secret-token-here
CODA_API_BASE=http://127.0.0.1:8510
```

## 호출 예시

### 1. 외부 서버 데이터 수신
```bash
curl -X POST http://<SERVER_HOST>:8090/api/robots/inbox \
  -H "Authorization: Bearer <TOKEN>" \
  -H "Content-Type: application/json" \
  -d '{
    "action": "data",
    "source": "ai-hub-api",
    "title": "수집 알림",
    "message": "신규 데이터 수신 완료",
    "data": {"count": 5}
  }'
```

### 2. 작업 실행 후 결과 공유 (`summarize` / `chat` 등)
```bash
curl -X POST http://<SERVER_HOST>:8090/api/robots/inbox \
  -H "X-API-Key: <TOKEN>" \
  -H "Content-Type: application/json" \
  -d '{
    "action": "summarize",
    "source": "batch-worker",
    "message": "요약할 원문 텍스트..."
  }'
```

### 3. 최근 수신 내역 조회
```bash
curl -H "Authorization: Bearer <TOKEN>" \
  http://<SERVER_HOST>:8090/api/robots/inbox
```
