# airship developer targets (docs/spec/testing.md §1). Stdlib Python 3.12+ only.

PYTHON ?= $(shell for p in python3 python3.14 python3.13 python3.12; do \
	command -v $$p >/dev/null 2>&1 && $$p -c 'import sys; sys.exit(sys.version_info < (3, 12))' 2>/dev/null \
	&& { echo $$p; break; }; done)

.PHONY: test zipapp scrub lint-boundary contract-update clean check-python version check-version sync-version release-artifacts

check-python:
	@test -n "$(PYTHON)" || { echo "need Python 3.12+ (set PYTHON=/path/to/python3.12)" >&2; exit 1; }

test: check-python
	$(PYTHON) -m unittest discover -s tests -t . < /dev/null

zipapp: check-python
	$(PYTHON) packaging/build_zipapp.py

# The version has one source, airship/__init__.py (packaging/version.py).
version: check-python
	@$(PYTHON) packaging/version.py

# `make check-version TAG=v1.2.3`: the first step of a tagged release.
check-version: check-python
	@test -n "$(TAG)" || { echo "usage: make check-version TAG=vX.Y.Z" >&2; exit 2; }
	$(PYTHON) packaging/version.py --check "$(TAG)"

sync-version: check-python
	$(PYTHON) packaging/version.py --sync

# The CLI release contract (consumed by .github/workflows/release.yml and install.sh):
#   dist/airship.pyz   the zipapp
#   dist/SHA256SUMS    `<sha256>  airship.pyz` and `<sha256>  install.sh`
#   dist/install.sh    the installer, which downloads the two files above from the release
# All three are scrubbed; a tag must match VERSION (`make check-version TAG=...`) first.
release-artifacts: check-python
	$(PYTHON) packaging/build_zipapp.py --with-installer
	$(PYTHON) tests/scrub/scan.py --paths dist/

scrub: check-python
	$(PYTHON) tests/scrub/scan.py --tree --history

lint-boundary: check-python
	$(PYTHON) -m unittest tests.test_boundary -v < /dev/null

contract-update: check-python
	$(PYTHON) -m tests.test_contract --update

clean:
	rm -rf dist
	find . -name __pycache__ -type d -prune -exec rm -rf {} +

.PHONY: e2e

e2e: check-python
	$(PYTHON) tests/e2e/run.py < /dev/null
