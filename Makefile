CARGO ?= cargo
PLATFORM ?= macos-arm64

.PHONY: test build scrub lint-boundary contract-update clean version check-version sync-version release-artifacts e2e

test:
	AIRSHIP_TEST_NO_SERVICES=1 $(CARGO) test --workspace --locked < /dev/null

build:
	$(CARGO) build --workspace --locked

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
	$(CARGO) xtask scrub --tree --history

lint-boundary:
	$(CARGO) xtask contract --check < /dev/null

contract-update:
	$(CARGO) xtask contract --write < /dev/null

e2e:
	AIRSHIP_TEST_NO_SERVICES=1 $(CARGO) xtask phase-b < /dev/null

clean:
	$(CARGO) clean
