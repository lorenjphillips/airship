CARGO ?= cargo
PLATFORM ?= macos-arm64
export CARGO_BUILD_JOBS ?= 4
export RUST_TEST_THREADS ?= 8

-include local.mk
export DEPLOY_HOSTS

.PHONY: check check-full lint check-app test build app app-mock deploy scrub lint-boundary clean version check-version sync-version release-artifacts

check:
	sh scripts/test-test-settings.sh
	$(MAKE) lint
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings
	$(MAKE) test
	$(CARGO) xtask lint-boundary
	$(CARGO) xtask docs --check
	$(CARGO) xtask scrub --tree

check-full: check
	AIRSHIP_TEST_NO_SERVICES=1 $(CARGO) test --workspace --test suite --test soak -- --ignored < /dev/null

lint:
	$(CARGO) xtask lint < /dev/null

check-app:
	./app/Tests/check.sh harnesses

test:
	@limit=$$(ulimit -Sn); \
	if [ "$$limit" != unlimited ] && [ "$$limit" -lt 4096 ]; then ulimit -Sn 4096 || exit; fi; \
	AIRSHIP_TEST_NO_SERVICES=1 $(CARGO) test --workspace --lib --bins --tests < /dev/null

build:
	$(CARGO) build --workspace --locked

app:
	./app/dev.sh

app-mock:
	MOCK=1 ./app/dev.sh

deploy:
	@CARGO="$(CARGO)" sh scripts/deploy.sh

version:
	@$(CARGO) xtask release version

check-version:
	@test -n "$(TAG)" || { echo "usage: make check-version TAG=vX.Y.Z" >&2; exit 2; }
	$(CARGO) xtask release version --check "$(TAG)"

sync-version:
	$(CARGO) xtask release version --sync

release-artifacts:
	$(CARGO) xtask release build $(PLATFORM) dist
	$(CARGO) xtask scrub --paths dist/

scrub:
	$(CARGO) xtask scrub --tree

lint-boundary:
	$(CARGO) xtask lint-boundary < /dev/null

clean:
	$(CARGO) clean
