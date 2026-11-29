# nagent — Makefile
# Convenience targets for the Rust workspace + packaging.
# All targets are phony.

SHELL := /usr/bin/env bash
BIN        := nagent-server
IMAGE_NAME := nagent/nagent-server
IMAGE      := $(IMAGE_NAME):dev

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
run: ## Run the server locally with the real Whisper backend on CPU, TTS, and chat agents (requires WHISPER_MODEL_PATH + espeak-ng for TTS).
	cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-backend

.PHONY: run-vulkan
run-vulkan: ## Run with the Vulkan GPU backend, TTS, and chat agents (requires libvulkan-dev + espeak-ng for TTS at build time).
	cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-vulkan

.PHONY: run-hipblas
run-hipblas: ## Run with the HIP/ROCm GPU backend, TTS, and chat agents (requires ROCm toolchain + espeak-ng for TTS at build time).
	cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-hipblas

.PHONY: run-cuda
run-cuda: ## Run with the CUDA GPU backend, TTS, and chat agents (requires CUDA toolkit + espeak-ng for TTS at build time).
	cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-cuda

.PHONY: run-mock
run-mock: ## Run the server locally with the in-process mock backend, TTS, and chat agents (no Whisper model needed; espeak-ng still required for TTS).
	cargo run -p nagent-server --release \
	    --features tts,all-agents

.PHONY: run-llm
run-llm: ## Run with the real Whisper backend on CPU, the LLM proxy, TTS, and chat agents (LLM_ENABLED=true, TTS_ENABLED=true).
	cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-backend

.PHONY: run-mistral
run-mistral: ## Run with the real Whisper backend on CPU, TTS, chat agents, and the LLM proxy pointed at the Mistral API (requires WHISPER_MODEL_PATH + MISTRAL_API_KEY; LLM_PROVIDER=mistral LLM_ENABLED=true).
	LLM_ENABLED=true LLM_PROVIDER=mistral \
	    cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-backend

.PHONY: run-tts
run-tts: ## Run with the real Whisper backend on CPU, TTS, and chat agents but no LLM proxy (TTS_ENABLED=true, LLM_ENABLED=false).
	cargo run -p nagent-server --release \
	    --features real-backend,tts,all-agents,stt-core/whisper-rs-backend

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
test: ## cargo test --workspace
	cargo test --workspace --all-features

.PHONY: clean
clean: ## cargo clean
	cargo clean

# ---- Docker -----------------------------------------------------------------

.PHONY: docker-build
docker-build: ## Build the Docker image with the CPU backend (override BACKEND=).
	docker build -f Dockerfile --build-arg BACKEND=cpu -t $(IMAGE) .

.PHONY: docker-build-vulkan
docker-build-vulkan: ## Build the Docker image with the Vulkan backend.
	docker build -f Dockerfile --build-arg BACKEND=vulkan -t $(IMAGE) .

.PHONY: docker-build-cuda
docker-build-cuda: ## Build the Docker image with the CUDA backend.
	docker build -f Dockerfile --build-arg BACKEND=cuda -t $(IMAGE) .

.PHONY: docker-build-hipblas
docker-build-hipblas: ## Build the Docker image with the HIP/ROCm backend.
	docker build -f Dockerfile --build-arg BACKEND=hipblas -t $(IMAGE) .

.PHONY: docker-build-mistral
docker-build-mistral: ## Build the headless image for the Mistral k8s overlay (mock STT, no Whisper compiled in, all agents).
	docker build -f Dockerfile --build-arg BACKEND=mock --build-arg AGENTS=all -t $(IMAGE_NAME):mistral .

# Multi-arch (amd64 + arm64) buildx targets. `--load` cannot be combined
# with multiple platforms, so `docker-buildx-mistral` only builds (CI/release
# pushes); use `docker-push-mistral` to publish. arm64 is emulated via QEMU
# (`docker run --privileged --rm tonistiigi/binfmt --install all` first).
PLATFORMS ?= linux/amd64,linux/arm64

.PHONY: docker-buildx-mistral
docker-buildx-mistral: ## Build the headless Mistral image for all PLATFORMS with buildx (no push).
	docker buildx build --platform $(PLATFORMS) -f Dockerfile \
	    --build-arg BACKEND=mock --build-arg AGENTS=all \
	    -t $(IMAGE_NAME):mistral .

.PHONY: docker-push-mistral
docker-push-mistral: ## Build and push the multi-arch headless Mistral image (amd64+arm64).
	docker buildx build --platform $(PLATFORMS) -f Dockerfile \
	    --build-arg BACKEND=mock --build-arg AGENTS=all \
	    --push -t $(IMAGE_NAME):mistral -t $(IMAGE_NAME):mistral-$(shell git describe --tags --always 2>/dev/null || echo dev) .

.PHONY: docker-run-cpu
docker-run-cpu: ## Run on CPU with a model bind-mounted.
	docker run --rm -p 8080:8080 \
	  -v $$(realpath $${WHISPER_MODEL_PATH:-./ggml-base.bin}):/models/ggml-base.bin:ro \
	  -e WHISPER_MODEL_PATH=/models/ggml-base.bin \
	  $(IMAGE)

.PHONY: docker-run-gpu-vulkan
docker-run-gpu-vulkan: ## Run with Vulkan GPU passthrough.
	docker run --rm -p 8080:8080 --device /dev/dri:/dev/dri \
	  -v $$(realpath $${WHISPER_MODEL_PATH:-./ggml-base.bin}):/models/ggml-base.bin:ro \
	  -e WHISPER_MODEL_PATH=/models/ggml-base.bin \
	  $(IMAGE)

.PHONY: docker-run-gpu-nvidia
docker-run-gpu-nvidia: ## Run with NVIDIA GPU via nvidia-container-toolkit.
	docker run --rm -p 8080:8080 --runtime=nvidia --gpus all \
	  -v $$(realpath $${WHISPER_MODEL_PATH:-./ggml-base.bin}):/models/ggml-base.bin:ro \
	  -e WHISPER_MODEL_PATH=/models/ggml-base.bin \
	  $(IMAGE)

# ---- Kustomize --------------------------------------------------------------

# Standalone kustomize binary (not `kubectl kustomize`). Override with
# `make KUSTOMIZE=/path/to/kustomize ...`. The `apply-*` / `kustomize-dry-*`
# targets pipe `kustomize build` into `kubectl apply`, because the
# standalone binary has no `apply` command.
KUSTOMIZE   ?= kustomize
K8S_BASE    := deploy/k8s/base
K8S_DEV     := deploy/k8s/overlays/dev
K8S_PROD    := deploy/k8s/overlays/prod
K8S_MISTRAL := deploy/k8s/overlays/mistral

.PHONY: kustomize-build-base
kustomize-build-base: ## Render the base manifests.
	$(KUSTOMIZE) build $(K8S_BASE)

.PHONY: kustomize-build-dev
kustomize-build-dev: ## Render the dev overlay.
	$(KUSTOMIZE) build $(K8S_DEV)

.PHONY: kustomize-build-prod
kustomize-build-prod: ## Render the prod overlay.
	$(KUSTOMIZE) build $(K8S_PROD)

.PHONY: kustomize-dry-prod
kustomize-dry-prod: ## Server-side dry-run apply of the prod overlay.
	$(KUSTOMIZE) build $(K8S_PROD) | kubectl apply --dry-run=server -f -

.PHONY: apply-prod
apply-prod: ## Apply the prod overlay to the current kube-context.
	$(KUSTOMIZE) build $(K8S_PROD) | kubectl apply -f -

.PHONY: kustomize-build-mistral
kustomize-build-mistral: ## Render the headless Mistral overlay (no Whisper, Traefik HTTPRoute).
	$(KUSTOMIZE) build $(K8S_MISTRAL)

.PHONY: kustomize-dry-mistral
kustomize-dry-mistral: ## Server-side dry-run apply of the Mistral overlay.
	$(KUSTOMIZE) build $(K8S_MISTRAL) | kubectl apply --dry-run=server -f -

.PHONY: apply-mistral
apply-mistral: ## Apply the headless Mistral overlay to the current kube-context.
	$(KUSTOMIZE) build $(K8S_MISTRAL) | kubectl apply -f -