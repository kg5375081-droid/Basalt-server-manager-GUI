Basalt 0.7.3 프리셋 모음 / Windows x64 / Blackwell sm_120
Basalt-Presets.html을 브라우저에서 여세요. 네트워크 연결은 필요 없습니다.
profiles에는 모델별 설정 JSON이, catalog.json에는 분류와 모든 설정 원문이 들어 있습니다.
선택한 설정을 내려받기 전에 대상 팩과 models[0].model 경로를 확인하세요. 가중치는 포함하지 않습니다.
설정 파일에 적힌 상대 경로는 설정 파일의 위치가 기준입니다. 예를 들어 models/xxx.basalt는 Basalt 설치 폴더 바로 아래에 설정을 둘 때의 경로입니다.
현재 서버 설정을 먼저 백업하세요. 각 파일은 모델 하나를 포함하는 구성 예시입니다. 기존 다중 모델 구성을 유지하려면 필요한 값만 해당 모델에 병합하세요.
기존 앱 1.1.2에는 이 모음을 가져오는 메뉴가 없습니다. 모델별 값은 공통 engine 옵션보다 우선합니다.
목표 사양은 최소 사양이나 속도 보장이 아닙니다. 여유 RAM과 VRAM, 양자화, 비전 프로젝터, GPU 번호와 모드를 확인하세요.
문서의 GPU 표와 모델별 설명이 다른 경우 보수적으로 조합을 제한했습니다. RAM 미지정은 메모리 요구량을 판정하지 못한 경우입니다.
공식 예제는 Qwen4 STQ 3종입니다. 나머지 설계안은 문서를 참고해 만든 시험용 설정입니다. 현 PC 설정 1개는 기존 설정에서 가져왔습니다.
검증 범위는 설치본 serve.config.load_config_file 파싱까지입니다. 실제 엔진 로딩과 성능은 검증하지 않았습니다.
참조 문서는 Basalt 0.7.3의 docs/models/models.json, docs/models/index.md, docs/models/ 내 각 가이드, docs/configuration/index.md, gpus.md, examples.md, docs/platforms.md입니다.
공식 저장소 https://github.com/jesdga95/basalt
