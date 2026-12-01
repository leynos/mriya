.PHONY: help all clean test build release lint fmt check-fmt markdownlint nixie \
	typecheck scaleway-test scaleway-boot-test scaleway-janitor \
	test-workflow-contracts spelling install-build-tools check-build-tools \
	lint-clippy lint-whitaker bench-validate bench-report bench-campaign


TARGET ?= mriya

CARGO ?= cargo
BUILD_JOBS ?=
RUST_FLAGS ?= -D warnings
RUSTDOC_FLAGS ?= --cfg docsrs -D warnings
# `--workspace` matters: with a root package, Cargo otherwise selects only
# that package and the `crates/` members escape every gate.
CARGO_FLAGS ?= --workspace --all-targets --all-features
CLIPPY_FLAGS ?= $(CARGO_FLAGS) -- $(RUST_FLAGS)
TEST_FLAGS ?= $(CARGO_FLAGS)
# What the nested-build warm-up builds with: CARGO_FLAGS, the build shape every
# cargo gate here shares (packages, features, profile, target), without
# `--all-targets`, which would select every test target. Build options belong in
# CARGO_FLAGS. TEST_FLAGS only selects tests (`-E`, `--no-fail-fast`, a name,
# `--`), and a selection must not reach the warm-up: it would fail it or select
# nothing.
WARM_FLAGS ?= $(filter-out --all-targets,$(CARGO_FLAGS))
MDLINT ?= markdownlint-cli2
# `make fmt` and `make check-fmt` call mdtablefix directly. `--git` selects the
# Markdown files Git tracks and `--include-untracked` adds the untracked files
# Git does not ignore, so a new document is formatted before it is staged.
# Both modes need mdtablefix 0.6.0 or later; CI pins the version at the
# install-mdtablefix step.
MDTABLEFIX ?= mdtablefix
MDTABLEFIX_SELECT = --git --include-untracked
MDTABLEFIX_RULES = --wrap --renumber --breaks --ellipsis --fences
NIXIE ?= nixie
WHITAKER ?= whitaker
# Every uv route goes through the vendored helper, which runs uv from a
# cleaned environment and the global cache, offline first. The one exception
# is `spelling`: see TYPOS_CONFIG_BUILDER below.
UV_GATE ?= python3 scripts/uv_gate.py
UV ?= uv
RUFF_VERSION ?= 0.15.12
# The CV-005 CodeScene contracts live in shared-actions and run from a full
# commit, so a fix is a pin bump. `.github/cv005.toml` holds this repository's
# only parameters.
CV005_CONTRACTS_REF ?= 3754876bc4e94dc65c83af3def37828934f8f65e
CV005_CONTRACTS = $(UV_GATE) tool --python 3.13 \
	--from 'git+https://github.com/leynos/shared-actions@$(CV005_CONTRACTS_REF)\#subdirectory=packages/cv005-contracts' \
	-- cv005-contracts
# The pytest contracts that stay: the mutation-testing caller workflow.
WORKFLOW_CONTRACT_TESTS = tests/workflow_contracts
PYTEST_VERSION ?= 9.2.0
PYYAML_VERSION ?= 6.0.3
HYPOTHESIS_VERSION ?= 6.170.15
# The builder runs directly at a release tag, not through $(UV_GATE): the
# spelling-config-baseline rule requires that shape, and the helper refuses a
# Git spec that is not a full commit (the uv-gate-baseline release-tag exception).
TYPOS_CONFIG_BUILDER_VERSION ?= v0.1.3
TYPOS_CONFIG_BUILDER = $(UV) tool run --python 3.14 --from \
	"git+https://github.com/leynos/typos-config-builder.git@$(TYPOS_CONFIG_BUILDER_VERSION)" \
	typos-config-builder

# The development build standard (concordat rule `rust-build-defaults`):
# the parallel rustc frontend and, on Linux, the mold linker. There are three
# separate layers, and this file owns only the second:
#
# 1. Bare Cargo. `.cargo/config.toml` carries the flags, so `cargo build` gets
#    them with no Make involved.
# 2. Make's restatement. An assigned RUSTFLAGS replaces every `rustflags` table
#    in that file, so each development recipe composes these flags onto any
#    inherited value (CI's setup-rust exports one) itself.
# 3. The explicit non-development routes, which stay off the standard:
#    `release` assigns RUSTFLAGS without the flags; coverage (in CI) assigns its
#    own; and the Whitaker command in `lint` clears CARGO_ENCODED_RUSTFLAGS and
#    assigns the warning policy alone.
#
# The development routes (`build`, `test`, `lint`, `typecheck` and the Scaleway
# targets) depend on `check-build-tools`, which stops with an installation hint
# when `mold` or a C compiler that accepts -fuse-ld=mold is missing. It never falls
# back to another linker. `make install-build-tools` provides the pinned `mold` and
# toolchain. `release` needs neither, so it has no preflight.
BUILD_HOST_OS := $(shell uname -s)
STANDARD_RUSTFLAGS := -Zthreads=8$(if $(filter Linux,$(BUILD_HOST_OS)), -Clink-arg=-fuse-ld=mold)

# `-fuse-ld=mold` resolves the linker by PATH order, so the prefix `make
# install-build-tools` unpacks the pinned release into leads PATH for every
# recipe and outranks a distribution `mold`. A bare `cargo` outside Make needs
# the same directory on PATH.
BUILD_TOOLS_PREFIX ?= $(HOME)/.local
export BUILD_TOOLS_PREFIX
export PATH := $(BUILD_TOOLS_PREFIX)/bin:$(PATH)

build: target/debug/$(TARGET) ## Build debug binary
release: target/release/$(TARGET) ## Build release binary

all: check-fmt lint test spelling test-workflow-contracts ## Perform a comprehensive check of code and prose

clean: ## Remove build artefacts
	$(CARGO) clean

install-build-tools: ## Install the pinned mold linker and Rust toolchain
	@scripts/install-build-tools.sh

check-build-tools: ## Check the `mold` linker, C compiler and toolchain prerequisites
	@scripts/check-build-tools.sh

test: check-build-tools ## Run tests with warnings treated as errors
	$(CARGO) fetch --locked
	# Pay for the nested builds before the timed run: build the test binaries with
	# the same flags as the run, then run the trybuild binary once under nextest, so
	# the per-test limits still bound it, because a plain `--no-run` leaves the
	# trybuild build tree (target/tests/trybuild) empty.
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) nextest run --no-run --all-targets $(WARM_FLAGS) $(BUILD_JOBS)
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) nextest run --test ui $(WARM_FLAGS) $(BUILD_JOBS)
	# The CLI tests build the ordinary binary themselves
	# (tests/common/test_binary.rs, BUILD_ARGS): a binary-only build with no
	# features and no dev-dependencies, whose unit differs from the workspace
	# test build, so no other line produces it.
	# Build exactly that here, with the flags the tests inherit, so the timed
	# allowance does not pay for it. Keep the two in step.
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) build --bin mriya $(BUILD_JOBS)
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) nextest run $(TEST_FLAGS) $(BUILD_JOBS)
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" RUSTDOCFLAGS="$(RUSTDOC_FLAGS)" $(CARGO) test --doc --workspace --all-features $(BUILD_JOBS)

test-workflow-contracts: ## Validate the CV-005 coverage contracts and the mutation-testing contract
	$(CV005_CONTRACTS) check --repository .
	$(UV_GATE) tool --python 3.13 --from 'pytest==$(PYTEST_VERSION)' --with 'pyyaml==$(PYYAML_VERSION)' \
		--with 'hypothesis==$(HYPOTHESIS_VERSION)' -- pytest $(WORKFLOW_CONTRACT_TESTS) -q

# The benchmark's paid route is deliberately absent from `all`, `test`, and
# every CI job: a default goal that can spend money is a hazard regardless of
# how it is guarded. Only `bench-campaign` allocates, and it refuses unless the
# operator has set MRIYA_BENCH_ENABLE_PAID_RUNS=1 and declared the limits in
# the campaign file.
BENCH_RECORDS ?= src/bench/fixtures/valid-campaign.jsonl
BENCH_PRICE_SHEET ?= benchmarks/price-sheet.example.toml
BENCH_CAMPAIGN ?=
BENCH_RESULTS ?= benchmarks/results.jsonl

bench-validate: check-build-tools ## Check a benchmark campaign file without spending
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" \
		$(CARGO) run --quiet --bin mriya-bench -- validate "$(BENCH_RECORDS)"

bench-report: check-build-tools ## Price a benchmark campaign against a dated price sheet
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" \
		$(CARGO) run --quiet --bin mriya-bench -- report "$(BENCH_RECORDS)" \
		--price-sheet "$(BENCH_PRICE_SHEET)"

bench-campaign: check-build-tools ## Run a PAID benchmark campaign (requires explicit opt-in and limits)
	@test -n "$(BENCH_CAMPAIGN)" || \
		(echo "set BENCH_CAMPAIGN to a campaign file; see benchmarks/campaign.example.toml" && exit 1)
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" \
		$(CARGO) run --quiet --bin mriya-bench -- run \
		--campaign "$(BENCH_CAMPAIGN)" --out "$(BENCH_RESULTS)"

scaleway-janitor: check-build-tools ## Delete test-run Scaleway resources (requires MRIYA_TEST_RUN_ID)
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor

scaleway-boot-test: check-build-tools ## Run the opt-in boot-volume live check with janitor sweep
	@command -v uuidgen >/dev/null 2>&1 || { echo "uuidgen is required" >&2 ; exit 1; }
	@command -v scw >/dev/null 2>&1 || { echo "scw is required" >&2 ; exit 1; }
	@test -n "$(MRIYA_TEST_BOOT_CASES)" || \
		(echo "MRIYA_TEST_BOOT_CASES must list instance_type:volume_type:size_gb cases" && exit 1)
	@MRIYA_TEST_RUN_ID="$$(uuidgen | tr '[:upper:]' '[:lower:]')" ; \
	echo "MRIYA_TEST_RUN_ID=$$MRIYA_TEST_RUN_ID" ; \
	trap 'rc=$$?; MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor > /dev/null || { echo "final janitor sweep failed" >&2; rc=1; }; exit $$rc' EXIT ; \
	MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor ; \
	MRIYA_RUN_SCALEWAY_BOOT_TESTS=1 MRIYA_TEST_BOOT_CASES="$(MRIYA_TEST_BOOT_CASES)" MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) test --test scaleway_boot_volume -- --test-threads=1

scaleway-test: check-build-tools ## Run Scaleway integration tests with janitor sweep
	@command -v uuidgen >/dev/null 2>&1 || { echo "uuidgen is required" >&2 ; exit 1; }
	@command -v scw >/dev/null 2>&1 || { echo "scw is required" >&2 ; exit 1; }
	@command -v "$${SETSID_BIN:-setsid}" >/dev/null 2>&1 || { echo "setsid is required" >&2 ; exit 1; }
	@MRIYA_TEST_RUN_ID="$$(uuidgen | tr '[:upper:]' '[:lower:]')" ; \
	echo "MRIYA_TEST_RUN_ID=$$MRIYA_TEST_RUN_ID" ; \
		interrupt_status=0 ; interrupts=0 ; phase_status=0 ; phase_pid='' ; phase_status_file='' ; phase_stop_file='' ; phase_stopped=0 ; phase_confirmed=0 ; cleanup_unsafe=0 ; \
	on_signal() { interrupt_status=$$1; interrupts=$$((interrupts + 1)); if [ -n "$$phase_pid" ]; then stop_phase || cleanup_unsafe=1; fi; } ; \
	group_alive() { kill -0 -"$$phase_pid" 2>/dev/null; } ; \
	wait_group_end() { ticks=0 ; while group_alive && [ "$$ticks" -lt 30 ]; do ticks=$$((ticks + 1)); sleep 0.1; done ; group_alive ; } ; \
	stop_phase() { if [ -z "$$phase_pid" ]; then phase_stopped=1 ; phase_confirmed=1 ; return 0; fi ; if [ "$$phase_stopped" -ne 0 ]; then return 0; fi ; : > "$$phase_stop_file" 2>/dev/null || { phase_stopped=1 ; phase_confirmed=0 ; return 1; } ; phase_stopped=1 ; if wait_group_end; then leader_stat=$$(ps -o stat= -p "$$phase_pid" 2>/dev/null) ; case "$$leader_stat" in Z*) wait "$$phase_pid" 2>/dev/null || true ;; esac ; fi ; if wait_group_end; then phase_confirmed=0 ; return 1; fi ; phase_confirmed=1 ; return 0 ; } ; \
	wait_phase() { while [ "$$phase_stopped" -eq 0 ] && kill -0 "$$phase_pid" 2>/dev/null && [ ! -s "$$phase_status_file" ]; do sleep 0.5; done ; if [ "$$phase_stopped" -eq 0 ]; then stop_phase || cleanup_unsafe=1; fi ; if [ -s "$$phase_status_file" ]; then phase_status=$$(cat "$$phase_status_file") ; rm -f "$$phase_status_file" ; else phase_status="$$interrupt_status" ; if [ "$$phase_status" -eq 0 ]; then phase_status=1; fi ; fi ; if [ "$$phase_confirmed" -ne 0 ]; then wait "$$phase_pid" 2>/dev/null || true ; phase_pid='' ; fi ; phase_status_file='' ; phase_stop_file='' ; } ; \
	run_phase() { setup_interrupts="$${phase_interrupt_baseline:-$$interrupts}" ; phase_interrupt_baseline='' ; phase_status_file=$$(mktemp "$${TMPDIR:-/tmp}/mriya-phase.XXXXXX") || { echo "cannot create a phase status file; manual cleanup may be required" >&2 ; phase_status=1 ; cleanup_unsafe=1 ; return 1; } ; phase_stop_file=$$(mktemp -u "$${TMPDIR:-/tmp}/mriya-stop.XXXXXX") || { echo "cannot create a phase stop path; manual cleanup may be required" >&2 ; phase_status=1 ; cleanup_unsafe=1 ; return 1; } ; phase_stopped=0 ; phase_confirmed=0 ; "$${SETSID_BIN:-setsid}" bash -c 'status_file=$$1 ; stop_file=$$2 ; shift 2 ; trap ":" TERM ; sleep 0.2 ; if [ -e "$$stop_file" ]; then printf "%s" 143 > "$$status_file" || exit 1 ; exec >/dev/null 2>&1 ; exit 0 ; fi ; "$$@" & child=$$! ; status_written=0 ; while :; do if [ -e "$$stop_file" ]; then kill -TERM -- -$$$$ 2>/dev/null || true ; sleep 1 ; kill -KILL -- -$$$$ 2>/dev/null || true ; fi ; if [ "$$status_written" -eq 0 ] && ! kill -0 "$$child" 2>/dev/null; then wait "$$child" ; phase_status=$$? ; printf "%s" "$$phase_status" > "$$status_file" || exit 1 ; exec >/dev/null 2>&1 ; status_written=1 ; fi ; sleep 0.1 ; done' bash "$$phase_status_file" "$$phase_stop_file" "$$@" & phase_pid=$$! ; disown 2>/dev/null || true ; if [ "$$interrupts" -ne "$$setup_interrupts" ]; then stop_phase || cleanup_unsafe=1 ; fi ; wait_phase ; } ; \
	report_incomplete() { rm -f "$$phase_status_file" "$$phase_stop_file" ; if [ -n "$$phase_pid" ] && [ "$$phase_confirmed" -eq 0 ]; then echo "cleanup remains incomplete: phase process group $$phase_pid may still be running; identify and stop its remaining processes, confirm they have exited, then run the janitor manually with MRIYA_TEST_RUN_ID=$$MRIYA_TEST_RUN_ID" >&2 ; else echo "cleanup remains incomplete; run the janitor manually with MRIYA_TEST_RUN_ID=$$MRIYA_TEST_RUN_ID" >&2 ; fi ; } ; \
	require_cleanup() { if [ "$$cleanup_unsafe" -ne 0 ] || [ -n "$$phase_pid" ]; then report_incomplete; exit 1; fi ; } ; \
	trap 'on_signal 130' INT ; trap 'on_signal 143' TERM ; \
	prior_interrupts="$$interrupts" ; \
	run_phase env MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor ; \
	require_cleanup ; \
	if [ "$$interrupts" -ne "$$prior_interrupts" ]; then retry_interrupts="$$interrupts" ; run_phase env MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor; require_cleanup; if [ "$$interrupts" -ne "$$retry_interrupts" ] || [ "$$phase_status" -ne 0 ]; then report_incomplete; exit "$$interrupt_status"; fi ; fi ; \
	phase_interrupt_baseline="$$interrupts" ; \
	if [ "$$interrupt_status" -ne 0 ]; then exit "$$interrupt_status"; fi ; \
	if [ "$$phase_status" -ne 0 ]; then echo "pre-test janitor sweep failed with status $$phase_status" >&2; exit "$$phase_status"; fi ; \
	run_phase env MRIYA_RUN_SCALEWAY_TESTS=1 MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) test --test scaleway_backend --test scaleway_cloud_init --test scaleway_cache_volume -- --test-threads=1 ; \
	require_cleanup ; \
	test_status="$$phase_status" ; \
	if [ "$$interrupt_status" -ne 0 ]; then test_status="$$interrupt_status"; fi ; \
	prior_interrupts="$$interrupts" ; \
	run_phase env MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor ; \
	require_cleanup ; \
	if [ "$$interrupts" -ne "$$prior_interrupts" ]; then retry_interrupts="$$interrupts" ; run_phase env MRIYA_TEST_RUN_ID="$$MRIYA_TEST_RUN_ID" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) run --bin mriya-janitor; require_cleanup; if [ "$$interrupts" -ne "$$retry_interrupts" ] || [ "$$phase_status" -ne 0 ]; then report_incomplete; exit "$$interrupt_status"; fi ; fi ; \
	final_status="$$phase_status" ; \
	if [ "$$final_status" -ne 0 ]; then echo "post-test janitor sweep failed with status $$final_status" >&2; report_incomplete; fi ; \
	if [ "$$interrupt_status" -ne 0 ]; then exit "$$interrupt_status"; fi ; \
	if [ "$$test_status" -ne 0 ]; then exit "$$test_status"; fi ; \
	exit "$$final_status"

typecheck: check-build-tools ## Typecheck the workspace
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(RUST_FLAGS) $(STANDARD_RUSTFLAGS)" $(CARGO) check $(CARGO_FLAGS) $(BUILD_JOBS)

# The preflight is order-only and debug-only: it must not rebuild the binary, and
# a release build uses neither `mold` nor the frontend flag. The pattern rule below
# supplies the recipe.
target/debug/$(TARGET): | check-build-tools

target/%/$(TARGET): ## Build binary in debug or release mode
	$(if $(findstring release,$(@)),RUSTFLAGS="$${RUSTFLAGS-}",RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)") $(CARGO) build $(BUILD_JOBS) $(if $(findstring release,$(@)),--release) --bin $(TARGET)

# The repository's Python is the uv gate helper under scripts/ and the
# workflow contract tests under tests/. Interrogate scans each target
# recursively, subject to its default exclusions.
INTERROGATE_VERSION ?= 1.7.0
INTERROGATE_TARGETS ?= scripts tests
# Level 2 prints a MISSED row per undocumented definition, which the
# `interrogate` target fails on: the rounded percentage alone can pass a lone gap.
INTERROGATE_FLAGS ?= -vv --fail-under 100
INTERROGATE ?= $(UV_GATE) tool --python 3.13 --from 'interrogate==$(INTERROGATE_VERSION)' -- interrogate

# Interrogate rounds its percentage to one decimal, so `--fail-under 100` alone
# can pass a lone gap in a large repository; fail on any MISSED row as well.
.PHONY: interrogate
interrogate: ## Enforce complete Python docstring coverage
	@report="$$($(INTERROGATE) $(INTERROGATE_FLAGS) $(INTERROGATE_TARGETS))"; \
	  status=$$?; \
	  printf '%s\n' "$$report"; \
	  test "$$status" -eq 0 || exit "$$status"; \
	  if printf '%s\n' "$$report" | grep -q '| *MISSED *|'; then \
	    printf '%s\n' 'interrogate: undocumented definitions remain; see the MISSED rows above' >&2; \
	    exit 1; \
	  fi

# `lint` is the composite gate: preflight, YAML and workflow lint, docstring gate,
# rustdoc and Clippy, then the Whitaker Dylint suite last. A bare prerequisite list
# is no ordering guarantee under `make -j`. With GNU Make 4.4 or later,
# `.NOTPARALLEL` with a target adds an implicit `.WAIT` between that target's own
# prerequisites, in listed order; it does not reach their prerequisites. `lint`
# therefore orders Clippy before Whitaker, and `lint-clippy` orders the preflight,
# the YAML and workflow lint and the docstring gate. The leaf targets stay runnable
# alone: `make lint-clippy` and `make lint-whitaker`. Every recipe is a plain
# command, so the gate's failure is the recipe's exit status, with no guard,
# ignored-error prefix or masking pipeline.
.NOTPARALLEL: lint
.NOTPARALLEL: lint-clippy
.PHONY: lint-clippy lint-whitaker
lint: lint-clippy lint-whitaker ## Run Clippy, the Whitaker Dylint suite and the docstring gate

lint-clippy: check-build-tools yamllint actionlint interrogate ## Run the YAML and workflow lint, the docstring gate, rustdoc and Clippy
	RUSTDOCFLAGS="$(RUSTDOC_FLAGS)" RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) doc --workspace --no-deps
	RUSTFLAGS="$${RUSTFLAGS:+$$RUSTFLAGS }$(STANDARD_RUSTFLAGS)" $(CARGO) clippy $(CLIPPY_FLAGS)

# Whitaker runs on its installer-managed toolchain, so it takes the warning policy
# alone and none of the development flags (ADR-001 addendum). `unset` clears
# `CARGO_ENCODED_RUSTFLAGS`, which Cargo reads in preference to `RUSTFLAGS`; it
# precedes the gate with `&&` instead of `env -u` so the Concordat rule
# `rust-makefile-baseline` can prove the gate is the recipe's command word.
# `CARGO_FLAGS` selects every workspace package: no member needs `rustc_private`
# plumbing.
lint-whitaker: ## Run the Whitaker Dylint suite over the workspace
	unset CARGO_ENCODED_RUSTFLAGS && RUSTFLAGS="$(RUST_FLAGS)" $(WHITAKER) --all -- $(CARGO_FLAGS)

fmt: ## Format Rust and Markdown sources
	$(CARGO) fmt --all
	$(MDTABLEFIX) --in-place $(MDTABLEFIX_SELECT) $(MDTABLEFIX_RULES)
	$(MDLINT) --fix "**/*.md"

check-fmt: ## Verify formatting
	$(CARGO) fmt --all -- --check
	$(MDTABLEFIX) --check $(MDTABLEFIX_SELECT) $(MDTABLEFIX_RULES)

markdownlint: spelling ## Lint Markdown files and enforce spelling
	$(MDLINT) '**/*.md'

spelling: ## Enforce en-GB-oxendict spelling
	$(TYPOS_CONFIG_BUILDER) gate --repository . --scope all

nixie: ## Validate Mermaid diagrams
	$(NIXIE) --no-sandbox

help: ## Show available targets
	@grep -E '^[a-zA-Z_-]+:.*?##' $(MAKEFILE_LIST) | \
	awk 'BEGIN {FS=":"; printf "Available targets:\n"} {printf "  %-20s %s\n", $$1, $$2}'

YAMLLINT ?= yamllint
ACTIONLINT ?= actionlint

.PHONY: yamllint actionlint

# yamllint reads `.yamllint.yml`, which extends `.yamllint-estate.yml`, and
# resolves that path against the current directory, so run it from the root.
yamllint: SHELL := bash
yamllint: .SHELLFLAGS := -eo pipefail -c
yamllint: ## Lint every tracked YAML file strictly
	git ls-files -z '*.yml' '*.yaml' | xargs -0 -r $(YAMLLINT) --strict --

actionlint: ## Lint the GitHub Actions workflows (and their shell scripts when ShellCheck is on PATH)
	$(ACTIONLINT)
