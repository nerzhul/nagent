# nagent — Makefile
# Convenience targets for the Rust workspace + packaging.
# All targets are phony.

SHELL := /usr/bin/env bash
BIN        := nagent-server
IMAGE_NAME := nagent/nagent-server
IMAGE      := $(IMAGE_NAME):dev
VOICE_IMAGE_NAME := nagent/nagent-voice-service
VOICE_IMAGE      := $(VOICE_IMAGE_NAME):dev

.DEFAULT_GOAL := help

.PHONY: help
help: ## Show this help.
	@awk 'BEGIN {FS = ":.*?## "} /^[a-zA-Z_-]+:.*?## / {printf "  \033[36m%-22s\033[0m %s\n", $$1, $$2}' $(MAKEFILE_LIST)

# ---- Rust workspace ---------------------------------------------------------

.PHONY: build
build: ## cargo build --workspace --release
	cargo build --workspace --release

.PHONY: debug
debug: ## cargo build --workspace
	cargo build --workspace

.PHONY: run
run: ## Run the main server locally (web UI + LLM proxy + agents; voice comes from the external voice service).
	cargo run -p nagent-server --release --features all-agents

.PHONY: run-debug
run-debug: ## Run the main server locally in debug mode (web UI + LLM proxy + agents; voice comes from the external voice service).
	cargo run -p nagent-server --features all-agents

.PHONY: voice-run
voice-run: ## Run the voice service with the real Whisper backend on CPU + Piper TTS (backends are always compiled; needs cmake/libclang + espeak-ng at build time and a whisper model at runtime).
	cargo run -p nagent-voice-service --release

.PHONY: voice-run-vulkan
voice-run-vulkan: ## Voice service with the Vulkan GPU backend (requires libvulkan-dev at build time).
	cargo run -p nagent-voice-service --release --features whisper-rs-vulkan

.PHONY: voice-run-hipblas
voice-run-hipblas: ## Voice service with the HIP/ROCm GPU backend (requires ROCm toolchain at build time).
	cargo run -p nagent-voice-service --release --features whisper-rs-hipblas

.PHONY: voice-run-cuda
voice-run-cuda: ## Voice service with the CUDA GPU backend (requires CUDA toolkit at build time).
	cargo run -p nagent-voice-service --release --features whisper-rs-cuda

.PHONY: voice-run-mock
voice-run-mock: ## Voice service with the mock STT backend and TTS off, selected at runtime (no model needed — backends are always compiled).
	VOICE_STT_BACKEND=mock VOICE_TTS_ENABLED=false cargo run -p nagent-voice-service --release

.PHONY: voice-build
voice-build: ## Release-build the voice service (CPU backend + TTS always compiled).
	cargo build -p nagent-voice-service --release

.PHONY: smoke-llm
smoke-llm: ## Smoke-test the LLM proxy: POST a single prompt and check the response stream contains `data:`.
	@curl -sS -N -X POST "$${NAGENT_URL:-http://localhost:8080}/v1/chat/completions" \
	    -H "Content-Type: application/json" \
	    -d '{"messages":[{"role":"user","content":"hello"}],"stream":true}' \
	    | grep -q '^data:' && echo "llm proxy: OK (streamed `data:` frames received)"

.PHONY: fmt
fmt: ## cargo fmt --all
	cargo fmt --all

.PHONY: fmt-check
fmt-check: ## cargo fmt --all -- --check
	cargo fmt --all -- --check

.PHONY: clippy
clippy: ## cargo clippy --workspace --all-targets -- -D warnings
	cargo clippy --workspace --all-targets -- -D warnings

.PHONY: test
test: ## cargo test --workspace (voice backends are always compiled; GPU variants are opt-in features and not part of this run)
	cargo test --workspace

.PHONY: clean
clean: ## cargo clean
	cargo clean

# ---- Docker -----------------------------------------------------------------

.PHONY: docker-build
docker-build: ## Build the main-server Docker image (voice-less; pair with docker-build-voice).
	docker build -f Dockerfile -t $(IMAGE) .

# Voice service images. BACKEND = cpu|vulkan|cuda|hipblas (the whisper
# backend and Piper TTS are always compiled — no mock build variant;
# run with VOICE_STT_BACKEND=mock / VOICE_TTS_ENABLED=false instead).
.PHONY: docker-build-voice
docker-build-voice: ## Build the voice-service Docker image with the CPU backend + TTS.
	docker build -f Dockerfile.voice --build-arg BACKEND=cpu -t $(VOICE_IMAGE) .

.PHONY: docker-build-voice-vulkan
docker-build-voice-vulkan: ## Voice-service image, Vulkan backend.
	docker build -f Dockerfile.voice --build-arg BACKEND=vulkan -t $(VOICE_IMAGE) .

.PHONY: docker-build-voice-cuda
docker-build-voice-cuda: ## Voice-service image, CUDA backend.
	docker build -f Dockerfile.voice --build-arg BACKEND=cuda -t $(VOICE_IMAGE) .

.PHONY: docker-build-voice-hipblas
docker-build-voice-hipblas: ## Voice-service image, HIP/ROCm backend.
	docker build -f Dockerfile.voice --build-arg BACKEND=hipblas -t $(VOICE_IMAGE) .

.PHONY: docker-run-voice
docker-run-voice: ## Run the voice service on CPU with a model bind-mounted (needs VOICE_AUTH_SHARED_SECRET).
	docker run --rm -p 8081:8081 \
	  -v $$(realpath $${WHISPER_MODEL_PATH:-./ggml-base.bin}):/models/ggml-base.bin:ro \
	  -e VOICE_BIND_ADDR=0.0.0.0:8081 \
	  -e VOICE_STT_WHISPER_MODEL_PATH=/models/ggml-base.bin \
	  -e VOICE_AUTH_SHARED_SECRET=$${VOICE_AUTH_SHARED_SECRET:?set VOICE_AUTH_SHARED_SECRET} \
	  $(VOICE_IMAGE)

# ---- Kustomize --------------------------------------------------------------

# Standalone kustomize binary (not `kubectl kustomize`). Override with
# `make KUSTOMIZE=/path/to/kustomize ...`. The `apply-*` / `kustomize-dry-*`
# targets pipe `kustomize build` into `kubectl apply`, because the
# standalone binary has no `apply` command.
KUSTOMIZE   ?= kustomize
K8S_BASE    := deploy/k8s/base
K8S_DEV     := deploy/k8s/overlays/dev
K8S_PROD    := deploy/k8s/overlays/prod
.PHONY: kustomize-build-base
kustomize-build-base: ## Render the base manifests.
	$(KUSTOMIZE) build $(K8S_BASE)

.PHONY: kustomize-build-dev
kustomize-build-dev: ## Render the dev overlay.
	$(KUSTOMIZE) build $(K8S_DEV)

.PHONY: kustomize-build-prod
kustomize-build-prod: ## Render the prod overlay (includes the voice service + its HTTPRoute on the Traefik Gateway).
	$(KUSTOMIZE) build $(K8S_PROD)

.PHONY: kustomize-build-voice-split
kustomize-build-voice-split: ## Render the base with the voice-service split (server + nagent-voice-service).
	$(KUSTOMIZE) build $(K8S_BASE)

.PHONY: kustomize-dry-prod
kustomize-dry-prod: ## Server-side dry-run apply of the prod overlay.
	$(KUSTOMIZE) build $(K8S_PROD) | kubectl apply --dry-run=server -f -

.PHONY: apply-prod
apply-prod: ## Apply the prod overlay to the current kube-context.
	$(KUSTOMIZE) build $(K8S_PROD) | kubectl apply -f -

