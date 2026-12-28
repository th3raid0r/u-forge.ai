SHELL := /usr/bin/env bash

CARGO ?= cargo
WORKSPACE_TESTS = $(CARGO) test --workspace \
	--config 'target."cfg(all())".runner = ["bash", "$(CURDIR)/scripts/test-lanes.sh"]' \
	-- --test-threads=$(TEST_THREADS)
FABRIC_CONFIG ?= benchmarks/inference-fabric-cpu.toml
CARGO_CLIPPY_FLAGS := --workspace --no-deps
CI_LEMONADE_TEST_FILTERS := \
	--skip lemonade \
	--skip startup_tests::fresh_start_measures_until_setup_is_painted \
	--skip startup_tests::configured_start_measures_metadata_before_activation \
	--skip via_provider_factory
CI_OFFLINE_ENV := env \
	-u LEMONADE_URL \
	-u LEMONADE_API_KEY \
	-u LEMONADE_ADMIN_API_KEY \
	-u UFORGE_LEMOND_PATH \
	-u UFORGE_REQUIRE_EMBEDDED_LEMONADE \
	UFORGE_SKIP_EMBEDDED_LEMONADE=1 \
	UFORGE_INTEGRATION_TESTS=skip

ifeq ($(V),1)
define run_silent
@printf '%s\n' '$(1): starting'
$(2)
@printf '%s\n' '$(1): succeeded'
endef
define run_tests
@printf '%s\n' '$(1): starting'
$(2)
@printf '%s\n' '$(1): succeeded'
endef
else
define run_silent
@printf '%s\n' '$(1): starting'
@log_file="$$(mktemp)"; \
trap 'rm -f "$$log_file"' EXIT; \
if $(2) >"$$log_file" 2>&1; then \
	printf '%s\n' '$(1): succeeded'; \
else \
	cat "$$log_file" >&2; \
	exit 1; \
fi
endef
# Each extra lane repeats the entire binary count as run or filtered tests.
define run_tests
@printf '%s\n' '$(1): starting'
@log_file="$$(mktemp)"; \
trap 'rm -f "$$log_file"' EXIT; \
if $(2) >"$$log_file" 2>&1; then \
	awk '/^test lanes:/ { extra = ($$3>0) + ($$5>0) + ($$7>0) - 1 } \
	/^test result:/ { \
		suites++; passed += $$4; failed += $$6; ignored += $$8; \
		measured += $$10; filtered += $$12; \
		if (extra > 0) { \
			filtered -= $$4 + $$6 + $$8 + $$10 + $$12; suites--; extra-- \
		} \
	} END { \
		printf "$(1): %d passed; %d failed; %d ignored; %d measured; %d filtered out across %d suites\n", \
			passed, failed, ignored, measured, filtered, suites \
	}' "$$log_file"; \
	printf '%s\n' '$(1): succeeded'; \
else \
	cat "$$log_file" >&2; \
	exit 1; \
fi
endef
endif

.PHONY: help build release clean check test test-ci _test-with-embedded-lemonade fmt fmt-check clippy startup-profile-fresh startup-profile-configured inference-fabric inference-fabric-test

help:
	@printf '%s\n' 'u-forge.ai development targets'
	@printf '%s\n' '  make build      Build the workspace and stage native Pi Code Mode on Linux'
	@printf '%s\n' '  make pi-plugin  Refresh the native Code Mode library for debug binaries'
	@printf '%s\n' '  make author-mcp                Build the world authoring server and print its path'
	@printf '%s\n' '  make test-author-mcp           Run the offline Pi smoke with PI_SDK=/path/to/pi-coding-agent'
	@printf '%s\n' '  make ui-driver                 Drive the headless desktop over stdin'
	@printf '%s\n' '  make ui-driver-live            Drive the desktop with an owned Lemonade runtime'
	@printf '%s\n' '  make test-ui-driver            Check controls and capture desktop PNGs'
	@printf '%s\n' '  make test-ui-wayland           Open a native Wayland window and capture its chrome'
	@printf '%s\n' '  make test-ui-avatar            Capture local canvas avatar and reset'
	@printf '%s\n' '  make test-ui-viewpoint         Capture pinned canvas evidence and unlink'
	@printf '%s\n' '  make test-ui-saved-chat        Capture a reopened Assistant encounter'
	@printf '%s\n' '  make test-ui-streaming-chat    Capture Assistant selection during streaming'
	@printf '%s\n' '  make lint-ui-driver            Lint the development driver'
	@printf '%s\n' '  make release    Build the x86_64 AppImage and checksum in dist/'
	@printf '%s\n' '  make test-appdir  Load native Code Mode and run the Linux x86_64 helper offline'
	@printf '%s\n' '  make clean      Remove workspace build outputs'
	@printf '%s\n' '  make check      Check required targets and run workspace clippy'
	@printf '%s\n' '  make test       Test in parallel with one pinned embedded Lemonade server'
	@printf '%s\n' '  make test TEST_FILTER=substring  Focus owned tests and speech preparation'
	@printf '%s\n' '  make test-flm-preparation        Check speech fixtures offline'
	@printf '%s\n' '  make test-benches  Smoke-test layout and inference lifecycle without a model'
	@printf '%s\n' '  make test-canvas  Test graph view and desktop canvas offline'
	@printf '%s\n' '  make test-ci    Test in parallel without provisioning or Lemonade tests'
	@printf '%s\n' '  make test-js-worker lint-js-worker  Verify isolated JavaScript offline'
	@printf '%s\n' '  make test-documents  Check PDF passage extraction and lint without models'
	@printf '%s\n' '  make test-document-pdfs  Exercise staged Docling lookup with DOCLING_LAYOUT_ONNX'
	@printf '%s\n' '  make test-owned-document-pdfs  Compare Standard and held-generation Words (Linux; see documents README)'
	@printf '%s\n' '  make inspect-pdf DOCUMENT_ID=uuid PDF=path  Print cited passages as JSON Lines'
	@printf '%s\n' '  make test-model-policy  Run offline catalog, routing and recorded chat fixtures'
	@printf '%s\n' '  make test-backend-settings  Run offline GPUI, startup and provisioning fixtures'
	@printf '%s\n' '  make check-lemonade-routes       Check the owned runtime pin (see BUILD.md)'
	@printf '%s\n' '  make test-route-contract         Test pin comparison offline'
	@printf '%s\n' '  make graph-checkpoint            ACTION=backup|restore|restore-original SOURCE_DIR=... DEST_DIR=... (see docs/graph-checkpoint.md)'
	@printf '%s\n' '  make test-handoff                Verify offline world handoff and MCP'
	@printf '%s\n' '  make test-graph-checkpoint       Drill offline recovery in disposable directories'
	@printf '%s\n' '  make fmt        Format the workspace'
	@printf '%s\n' '  make fmt-check  Verify workspace formatting'
	@printf '%s\n' '  make clippy     Run strict workspace clippy'
	@printf '%s\n' '  Add V=1 to show full command output'
	@printf '%s\n' '  make startup-profile-fresh       Profile isolated first launch'
	@printf '%s\n' '  make startup-profile-configured  Profile configured metadata readiness'
	@printf '%s\n' '  make inference-fabric            Run live inference baseline (see docs/inference-fabric.md)'
	@printf '%s\n' '  make inference-fabric-test       Test baseline measurement logic offline'
	@printf '%s\n' '  make test-owned-embedding        Run private cached CPU embedding proof (see BUILD.md)'
	@printf '%s\n' '  make test-desktop-cpu-search     Run the private staged desktop Rig search proof'
	@printf '%s\n' '  make test-desktop-cpu-chat       Run private cached desktop CPU routing proof (see BUILD.md)'
	@printf '%s\n' '  make test-desktop-cpu-embedding  Run the combined private cached desktop CPU proof'
	@printf '%s\n' '  make test-native-cpu-turn-seam  Test staged CPU chat and tool/search framing offline'
	@printf '%s\n' '  make test-pi-code-mode        Test embedded Pi and native Code Mode offline'
	@printf '%s\n' '  make test-owned-pi            Run a native Pi read on the owned Lemonade fixture'
	@printf '%s\n' '  make test-owned-pi-asterion   Run native Pi Asterion turns on the owned Lemonade fixture'
	@printf '%s\n' '  make test-owned-pi-search     Run Pi through the private staged CPU search fixture'
	@printf '%s\n' '  make test-rig-code-mode       Test isolated Assistant scripts and real graph writes offline'
	@printf '%s\n' '  make test-native-rig-search    Test the staged Rig/GraphAgent and its owned transport offline'
	@printf '%s\n' '  make test-owned-rig-search     Run the private cached CPU Rig proof (see BUILD.md)'
	@printf '%s\n' '  make test-isolated-retirement    Test exact retirement and snapshot lifetime offline'

UI_DRIVER := --locked -p u-forge --features ui-driver --bin ui-driver
UI_RUNNERS := ui-driver ui-driver-live test-ui-driver test-ui-wayland test-ui-avatar test-ui-viewpoint test-ui-saved-chat test-ui-streaming-chat
.PHONY: $(UI_RUNNERS) lint-ui-driver pi-plugin

# Cargo publishes the cdylib beside executables only as an explicit root.
# --workspace rejects external -p specs; the quoted glob selects all members.
ifeq ($(shell uname -s),Linux)
WORKSPACE_ROOTS := -p '*' -p rpi-codemode
$(UI_RUNNERS): pi-plugin
else
WORKSPACE_ROOTS := --workspace
endif

pi-plugin:
	@$(CARGO) build --quiet --locked -p rpi-codemode

ui-driver:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER)

ui-driver-live:
	@env -u UFORGE_SKIP_EMBEDDED_LEMONADE UFORGE_REQUIRE_EMBEDDED_LEMONADE=1 $(CARGO) build -q $(UI_DRIVER)
	@env -u UFORGE_LEMOND_PATH -u LEMONADE_API_KEY -u LEMONADE_ADMIN_API_KEY \
		$(CARGO) run -q --locked -p u-forge-core --example with_embedded_lemonade -- \
		$(CARGO) run -q $(UI_DRIVER) -- --live

test-ui-driver:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER) -- --smoke

test-ui-wayland:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER) -- --wayland

test-ui-avatar:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER) -- --avatar

test-ui-viewpoint:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER) -- --viewpoint

test-ui-saved-chat:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER) -- --saved-chat

test-ui-streaming-chat:
	@$(CI_OFFLINE_ENV) $(CARGO) run -q $(UI_DRIVER) -- --streaming-chat

lint-ui-driver:
	$(call run_silent,UI driver lint,$(CI_OFFLINE_ENV) $(CARGO) clippy $(UI_DRIVER) --no-deps -- -D warnings)

build:
	$(call run_silent,workspace build,$(CARGO) build --locked $(WORKSPACE_ROOTS))

# Reserve stdout for the executable path, including with a custom Cargo target directory.
.PHONY: author-mcp test-author-mcp
author-mcp:
	@set -o pipefail; $(CARGO) build --locked -p u-forge-author --bin u-forge-author-mcp --message-format=json-render-diagnostics | \
		jq -ser 'first(.[] | select(.target.name == "u-forge-author-mcp" and .executable) | .executable)'

test-author-mcp:
	@set -eu; : "$${PI_SDK:?Set PI_SDK to the Pi SDK directory}"; \
		server="$$($(MAKE) --no-print-directory author-mcp)"; \
		env -i PATH=/usr/bin:/bin node scripts/scratch-pi.mjs "$$PI_SDK" "$$server"

release:
	$(call run_silent,u-forge release build,env -u UFORGE_SKIP_EMBEDDED_LEMONADE -u UFORGE_LEMOND_PATH UFORGE_REQUIRE_EMBEDDED_LEMONADE=1 $(CARGO) build --locked --release -p u-forge -p u-forge-js-worker -p rpi-codemode)
	$(call run_silent,u-forge AppImage package,bash ./scripts/package-appimage.sh)

clean:
	$(call run_silent,workspace clean,$(CARGO) clean)

check:
	$(call run_silent,u-forge-core check,$(CARGO) check -p u-forge-core)
	$(call run_silent,u-forge-core benchmark check,$(CARGO) check -p u-forge-core --benches --example inference_fabric)
	$(call run_silent,u-forge-graph-view benchmark check,$(CARGO) check -p u-forge-graph-view --benches)
	$(call run_silent,workspace clippy check,$(CARGO) clippy $(CARGO_CLIPPY_FLAGS))

.PHONY: test-benches
test-benches: export UFORGE_SKIP_EMBEDDED_LEMONADE := 1
test-benches:
	$(call run_silent,benchmark smoke tests,$(CARGO) test --locked -p u-forge-core -p u-forge-graph-view --bench inference_lifecycle --bench layout)

test: override export UFORGE_SPEECH_TEST_FILTER := $(if $(filter command line,$(origin TEST_FILTER)),$(value TEST_FILTER))
test:
	$(call run_silent,workspace test build,env -u UFORGE_SKIP_EMBEDDED_LEMONADE -u UFORGE_LEMOND_PATH UFORGE_REQUIRE_EMBEDDED_LEMONADE=1 $(CARGO) test --workspace --no-run)
	@env -u UFORGE_LEMOND_PATH $(CARGO) run --quiet -p u-forge-core --example with_embedded_lemonade -- --prepare-speech $(MAKE) --no-print-directory _test-with-embedded-lemonade

.PHONY: test-js-worker lint-js-worker test-appdir
test-appdir:
	@[[ "$$(uname -sm)" == "Linux x86_64" ]] || { echo 'test-appdir requires Linux x86_64' >&2; exit 1; }
	$(call run_tests,AppDir Pi staging,$(CI_OFFLINE_ENV) bash scripts/test-pi-appdir.sh $(CARGO) build --offline --locked -p u-forge-agent -p rpi-codemode --lib --test pi_appdir)
	$(call run_tests,AppDir worker staging,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-js-worker --test appdir)

test-js-worker:
	$(call run_tests,native JS worker,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-js-worker)

lint-js-worker:
	$(call run_silent,native JS worker lint,$(CI_OFFLINE_ENV) $(CARGO) clippy --offline --locked -p u-forge-js-worker --all-targets --no-deps -- -D warnings)

.PHONY: test-documents
test-documents:
	$(call run_tests,document passages,$(CI_OFFLINE_ENV) $(CARGO) test --locked -p u-forge-documents)
	$(call run_silent,document lint,$(CI_OFFLINE_ENV) $(CARGO) clippy --locked -p u-forge-documents --all-targets --no-deps -- -D warnings)

.PHONY: inspect-pdf test-document-pdfs
inspect-pdf: override export PDF := $(value PDF)
inspect-pdf: override export DOCUMENT_ID := $(value DOCUMENT_ID)
inspect-pdf:
	@$(CI_OFFLINE_ENV) $(CARGO) run --locked --quiet -p u-forge-documents --example inspect_pdf -- \
		"$${DOCUMENT_ID:?set DOCUMENT_ID to a library UUID}" "$${PDF:?set PDF to a PDF path}"

test-document-pdfs:
	@set -euo pipefail; : "$${DOCLING_LAYOUT_ONNX:?set DOCLING_LAYOUT_ONNX to layout_heron_int8.onnx}"; \
		bin="$$($(CI_OFFLINE_ENV) $(CARGO) test --locked --quiet -p u-forge-documents --test corpus --no-run --message-format=json-render-diagnostics | \
			jq -ser 'first(.[] | select(.target.name == "corpus" and .executable) | .executable)')"; \
		stage="$$(mktemp -d)"; trap 'rm -rf "$$stage"' EXIT; \
		mkdir -p "$$stage/bin/.models" "$$stage/work"; cp "$$bin" "$$stage/bin/corpus"; \
		run_case() ( \
			cd "$$stage/work"; \
			env -i DOCLING_RS_PDF_WORKERS=1 ../bin/corpus --ignored --exact "$$1" --nocapture | tee result; \
			grep -Fxq "test $$1 ... ok" result || { echo "Expected staged test $$1 to pass" >&2; exit 1; }; \
		); \
		run_case missing_layout; \
		cp "$$DOCLING_LAYOUT_ONNX" "$$stage/bin/.models/layout_heron_int8.onnx"; \
		run_case packaged_import

# The asset-dependent comparison stays ignored in ordinary workspace runs.
# Require an exact listing *and* the completed comparison, not just Cargo exit 0.
DOCUMENT_PROOF := owned::document_evidence_via_provider_factory
DOCUMENT_TEST := $(CARGO) test --offline --locked -p u-forge-documents --test corpus -- --ignored --exact --test-threads=1
.PHONY: check-owned-document-pdfs test-owned-document-pdfs
check-owned-document-pdfs:
	@set -euo pipefail; \
		: "$${DOCLING_LAYOUT_ONNX:?set DOCLING_LAYOUT_ONNX to layout_heron_int8.onnx}"; \
		[[ -f "$$DOCLING_LAYOUT_ONNX" && -s "$$DOCLING_LAYOUT_ONNX" ]] || { echo 'Missing Docling layout model' >&2; exit 1; }; \
		$(CI_OFFLINE_ENV) $(DOCUMENT_TEST) --list -- "$(DOCUMENT_PROOF)" | grep -Fx "$(DOCUMENT_PROOF): test" || \
			{ echo 'Expected the owned document comparison to be selected' >&2; exit 1; }

test-owned-document-pdfs: check-owned-document-pdfs
	@set -euo pipefail; log="$$(mktemp)"; trap 'rm -f "$$log"' EXIT; \
		export DOCLING_LAYOUT_ONNX="$$(realpath "$$DOCLING_LAYOUT_ONNX")" DOCLING_RS_PDF_WORKERS=1; \
		$(MAKE) --no-print-directory test TEST_FILTER=$(DOCUMENT_PROOF) TEST_THREADS=1 V=1 \
			WORKSPACE_TESTS='$(DOCUMENT_TEST) --nocapture' 2>&1 | tee "$$log"; \
		grep -Fq 'owned documents: 7 semantic queries; 7 held-grant Words comparisons; zero fallback requests' "$$log" || \
			{ echo 'Owned document comparison did not complete' >&2; exit 1; }

.PHONY: test-model-policy
test-model-policy:
	$(call run_tests,model policy,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib -- lemonade::chat_selection:: lemonade::selector:: lemonade::provider_factory:: lemonade::catalog::tests::projected_artifact_and_device_evidence_comes_from_discovery)

.PHONY: test-managed-demand
test-managed-demand:
	$(call run_tests,desktop managed model demand,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge --lib app_view::lemonade:: -- --test-threads=1)

.PHONY: test-canvas
test-canvas:
	$(call run_tests,graph viewport and snapshots,$(CI_OFFLINE_ENV) $(CARGO) test --locked --offline -p u-forge-graph-view --lib)
	$(call run_tests,desktop graph canvas,$(CI_OFFLINE_ENV) $(CARGO) test --locked --offline -p u-forge --lib graph_canvas::)

test-ci _test-with-embedded-lemonade: TEST_THREADS ?= $(shell nproc)
test-ci:
	$(call run_tests,workspace,$(CI_OFFLINE_ENV) $(WORKSPACE_TESTS) $(CI_LEMONADE_TEST_FILTERS))

# Keep focused shared-fixture targets serial by default.
test-backend-settings test-native-cpu-turn-seam test-isolated-retirement: TEST_THREADS ?= 1
.PHONY: test-backend-settings
test-backend-settings:
ifndef TEST_FILTER
	$(call run_tests,portable cache,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib -- lemonade::embedded::tests::owned_restart lemonade::embedded::tests::private_root_seeds --test-threads=$(TEST_THREADS))
endif
	$(call run_tests,backend settings,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge --lib -- $(if $(TEST_FILTER),$(TEST_FILTER),settings_view:: setup_panel:: startup_tests:: app_view::lemonade::provisioning:: app_view::cpu_routing::tests::opted_profile) --test-threads=$(TEST_THREADS))

.PHONY: test-flm-preparation
test-flm-preparation:
	$(call run_tests,offline speech preparation,$(CI_OFFLINE_ENV) $(CARGO) test --locked --offline -p u-forge-core --example with_embedded_lemonade)
	$(call run_tests,offline speech selection,$(CI_OFFLINE_ENV) $(CARGO) test --locked --offline -p u-forge-core --lib -- lemonade::transcription::tests lemonade::selector::tests::test_select_stt lemonade::topology::tests test_helpers::live_speech reject_llamacpp_chat_as_standalone_transcription)
	$(call run_silent,owned runner lint,$(CI_OFFLINE_ENV) $(CARGO) clippy --locked --offline -p u-forge-core --example with_embedded_lemonade -- -D warnings)

.PHONY: test-handoff compare-handoff
compare-handoff:
	$(CI_OFFLINE_ENV) $(CARGO) run --quiet --locked -p u-forge-core --example handoff_comparison

test-handoff:
	$(call run_tests,world handoff,$(CI_OFFLINE_ENV) $(CARGO) test --locked -p u-forge-core --lib graph::handoff::)
	$(call run_tests,MCP handoff,$(CI_OFFLINE_ENV) $(CARGO) test --locked -p u-forge-author --test stdio handoff::)

.PHONY: graph-checkpoint test-graph-checkpoint
# Export literal paths: recursive Make expansion would turn Campaign$2 into Campaign.
graph-checkpoint: override export SOURCE_DIR := $(value SOURCE_DIR)
graph-checkpoint: override export DEST_DIR := $(value DEST_DIR)
graph-checkpoint:
	@$(CI_OFFLINE_ENV) $(CARGO) run --offline --locked --quiet -p u-forge-core --example graph_checkpoint -- "$${ACTION:?set ACTION=backup or restore}" "$${SOURCE_DIR:?set SOURCE_DIR}" "$${DEST_DIR:?set DEST_DIR}"

test-graph-checkpoint:
	@args="$$( $(MAKE) --no-print-directory graph-checkpoint ACTION=backup \
		SOURCE_DIR='Campaign$$2' DEST_DIR='Backup $$1' "CARGO=printf '%s\n'" )" && \
		test "$$(tail -n 2 <<<"$$args")" = "$$(printf '%s\n' 'Campaign$$2' 'Backup $$1')"
	$(call run_tests,offline graph checkpoint,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --example graph_checkpoint)
	$(call run_silent,graph checkpoint lint,$(CI_OFFLINE_ENV) $(CARGO) clippy --offline --locked -p u-forge-core --example graph_checkpoint -- -D warnings)

.PHONY: check-lemonade-routes test-route-contract
test-route-contract:
	$(call run_tests,offline route contracts,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib test_helpers::route_contract)

check-lemonade-routes:
	@test "$$(uname -sm)" = "Linux x86_64" || { echo 'Requires x86_64 Linux' >&2; exit 2; }
	@test -d "$${UFORGE_ROUTE_RUNTIME:?set the pinned runtime directory (see BUILD.md)}"
	@$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked --quiet -p u-forge-core --lib lemonade::management::route_contract::owned_pin -- --ignored --exact --nocapture

_test-with-embedded-lemonade:
	@test "$${UFORGE_INTEGRATION_TESTS:-}" = require || { printf '%s\n' 'internal test target requires the embedded Lemonade runner' >&2; exit 2; }
	$(call run_tests,workspace,$(WORKSPACE_TESTS) $${UFORGE_SPEECH_TEST_FILTER:+-- "$${UFORGE_SPEECH_TEST_FILTER}"})

fmt:
	$(call run_silent,workspace format,$(CARGO) fmt --all)

fmt-check:
	$(call run_silent,workspace format check,$(CARGO) fmt --all -- --check)

clippy:
	$(call run_silent,workspace clippy,$(CARGO) clippy $(CARGO_CLIPPY_FLAGS) -- -D warnings)

# Keep JSONL on stdout and build/runtime diagnostics on stderr.
inference-fabric:
	@test -n "$$UFORGE_LEMOND_PATH" -a -n "$$XDG_CACHE_HOME" -a -n "$$XDG_DATA_HOME" || { printf '%s\n' 'Set UFORGE_LEMOND_PATH and isolated XDG_CACHE_HOME/XDG_DATA_HOME (see docs/inference-fabric.md)' >&2; exit 2; }
	@$(CARGO) run --locked --quiet --release -p u-forge-core --example inference_fabric -- "$(FABRIC_CONFIG)"

inference-fabric-test:
	$(call run_tests,inference fabric fixture,$(CARGO) test --locked -p u-forge-core --example inference_fabric)
	$(call run_silent,inference fabric lint,$(CARGO) clippy --locked -p u-forge-core --example inference_fabric -- -D warnings)

.PHONY: test-desktop-cpu-chat
test-desktop-cpu-chat:
	$(call run_tests,desktop private CPU chat,bash scripts/test-desktop-cpu-chat.sh $(CARGO) test --offline --locked -p u-forge-core -p u-forge --lib desktop_native_cpu_chat -- --ignored --test-threads=1)
	$(call run_tests,first-send routing rejection,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib lemonade::chat::direct_admission::tests::policy)
	$(call run_tests,legacy desktop startup,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge --lib startup_tests:: -- --test-threads=1)

.PHONY: test-desktop-cpu-search
test-desktop-cpu-search:
	$(call run_tests,desktop private staged CPU search,bash scripts/test-desktop-cpu-chat.sh $(CARGO) test --offline --locked -p u-forge --lib desktop_staged_cpu_search -- --ignored --test-threads=1)

.PHONY: test-desktop-cpu-embedding
test-desktop-cpu-embedding: test-isolated-retirement
	@test -f "$${UFORGE_CPU_EMBEDDING_GGUF:?set the cached EmbeddingGemma Q8_0 GGUF}"
	$(call run_tests,desktop private CPU chat and embeddings,bash scripts/test-desktop-cpu-chat.sh $(CARGO) test --offline --locked -p u-forge-core -p u-forge --lib desktop_native_cpu_embedding -- --ignored --test-threads=1)
	$(call run_tests,native CPU embedding qualification,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib lemonade::cpu_chat::standard::tests)
	$(call run_tests,joint mode and embedding admission,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib lemonade::embedding::admitted::tests::joint_tests)

.PHONY: test-native-cpu-turn-seam
test-native-cpu-turn-seam:
	$(call run_tests,native CPU chat and awaited tool search,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib lemonade::chat::direct_admission::tests -- --test-threads=$(TEST_THREADS))
	$(call run_tests,owned admission,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib -- queue::admission lemonade::serving_admission::transport --test-threads=$(TEST_THREADS))

PI_PLUGIN = $(CARGO) test --locked -p u-forge-agent --lib --no-run --message-format=json-render-diagnostics | jq -ser 'first(.[] | select(.target.name == "rpi_codemode") | .filenames[] | select(endswith(".so")))'
.PHONY: test-pi-code-mode test-owned-pi test-owned-pi-asterion test-owned-pi-search
test-owned-pi-search:
	$(call run_tests,private owned Pi search,bash scripts/test-desktop-cpu-chat.sh $(CARGO) test --offline --locked -p u-forge-agent --lib pi::staged::private_cached_pi_search -- --exact --ignored --nocapture)

test-owned-pi: PI_CASE = embedded_read_via_provider_factory
test-owned-pi-asterion: PI_CASE = asterion_via_provider_factory
test-owned-pi test-owned-pi-asterion:
	$(call run_silent,stage pinned runtime,env -u UFORGE_SKIP_EMBEDDED_LEMONADE -u UFORGE_LEMOND_PATH UFORGE_REQUIRE_EMBEDDED_LEMONADE=1 $(CARGO) build --locked -p u-forge --lib)
	$(call run_tests,owned Pi $(PI_CASE),set -o pipefail; plugin="$$($(PI_PLUGIN))" && env -u UFORGE_LEMOND_PATH UFORGE_TEST_PI_PLUGIN="$$plugin" $(CARGO) run -q --locked -p u-forge-core --example with_embedded_lemonade -- $(CARGO) test --locked -p u-forge-agent --lib pi::live::$(PI_CASE) -- --exact --ignored --nocapture)

test-pi-code-mode:
	$(call run_tests,embedded Pi Code Mode,set -o pipefail; plugin="$$($(PI_PLUGIN))" && $(CI_OFFLINE_ENV) UFORGE_TEST_PI_PLUGIN="$$plugin" $(CARGO) test --locked -p u-forge-agent --lib pi::tests:: -- --include-ignored --test-threads=1)

.PHONY: test-native-rig-search test-owned-rig-search test-rig-code-mode
test-rig-code-mode:
	$(call run_tests,isolated Rig graph turns,set -o pipefail; helper="$$($(CI_OFFLINE_ENV) $(CARGO) build --offline --locked -p u-forge-js-worker --message-format=json-render-diagnostics | jq -ser 'first(.[] | select(.target.name == "u-forge-js-worker" and .executable) | .executable)')" && $(CI_OFFLINE_ENV) UFORGE_TEST_JS_WORKER="$$helper" $(CARGO) test --offline --locked -p u-forge-agent --lib tests::ordinary::code_mode:: -- --ignored --test-threads=1)

test-native-rig-search: test-rig-code-mode
	$(call run_tests,staged native Rig search,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-agent)

test-owned-rig-search:
	$(call run_tests,private owned Rig search,bash scripts/test-desktop-cpu-chat.sh $(CARGO) test --offline --locked -p u-forge-agent --lib native_search::tests::private_cached_native_rig_search -- --exact --ignored)

.PHONY: test-isolated-retirement
test-isolated-retirement:
	$(call run_tests,isolated serving tree lifecycle,$(CI_OFFLINE_ENV) $(CARGO) test --offline --locked -p u-forge-core --lib lemonade::embedded::tests::isolated:: -- --test-threads=$(TEST_THREADS))

.PHONY: test-owned-chat
test-owned-chat:
	$(call run_silent,private owned CPU chat proof,bash scripts/test-owned-chat.sh $(CARGO) test --offline --locked -p u-forge-core --lib private_pinned_owned_chat_proof -- --ignored --nocapture --test-threads=1)

.PHONY: test-owned-embedding
test-owned-embedding:
	$(call run_silent,private owned CPU embedding proof,bash scripts/test-owned-embedding.sh $(CARGO) test --offline --locked -p u-forge-core --lib)

startup-profile-fresh:
	bash ./scripts/profile-startup.sh fresh

startup-profile-configured:
	bash ./scripts/profile-startup.sh configured
