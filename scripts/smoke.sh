#!/usr/bin/env bash
# Runs the programs that scripts/build-linux.sh built against each other as
# people would use them, on two Linux PCs (containers with a desktop), and
# clicks through their windows:
#   scripts/smoke.sh          # the programs in dist/
#   scripts/smoke.sh DIR
# The screens at each click are in DIR/smoke afterwards. It needs Docker (as a
# user who may use it) and Python 3 with venv. SMOKE_KEEP=1 leaves the PCs
# running for a look: docker rm -f $(docker ps -aqf label=newhelp-smoke)
set -euo pipefail
bin=$(realpath -- "${1:-$(dirname -- "${BASH_SOURCE[0]}")/../dist}")
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

venv=${SMOKE_VENV:-$bin/smoke-venv}
if ! cmp -s linux-pc/requirements.txt "$venv/installed.txt"; then
    python3 -m venv "$venv"
    "$venv/bin/pip" install --quiet --disable-pip-version-check --no-deps -r linux-pc/requirements.txt
    cp linux-pc/requirements.txt "$venv/installed.txt"
fi
if [ -z "${SMOKE_IMAGE:-}" ]; then
    export SMOKE_IMAGE=newhelp-linux-pc
    docker build --quiet --tag "$SMOKE_IMAGE" linux-pc
fi
exec "$venv/bin/python" -u smoke.py "$bin"
