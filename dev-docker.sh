#!/usr/bin/env bash
# Helper for the Navop Linux development container (Dockerfile.dev).
# Defaults to host Clash HTTP proxy http://127.0.0.1:7897; override or disable:
#   NAVOP_PROXY_URL=http://127.0.0.1:7890 ./dev-docker.sh build
#   NAVOP_PROXY_URL= ./dev-docker.sh build
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
IMAGE="${NAVOP_DOCKER_IMAGE:-navop-dev:local}"
CONTAINER="${NAVOP_DOCKER_CONTAINER:-navop-dev}"
PROXY_URL="${NAVOP_PROXY_URL-http://127.0.0.1:7897}"
# Mirrors from https://github.com/dongyubin/DockerHub (first reachable wins).
BASE_MIRRORS=(docker.1panel.live docker.m.daocloud.io docker.1ms.run dockerproxy.link proxy.vvvv.ee)
BASE_REGISTRY="${NAVOP_DOCKER_BASE_REGISTRY:-}"

usage() {
  cat <<'EOF'
Usage: ./dev-docker.sh <command> [args...]

Commands:
  build                   Build the navop-dev image
  shell                   Start an interactive shell in the container
  run <command...>         Run one command in the container
  fetch                   Run `cargo fetch --locked` in the container
  gui                     Start the app from /workspace/target/debug/navop on Xvfb + VNC
  clean                   Remove the container and cargo cache volumes

Environment:
  NAVOP_PROXY_URL         Host HTTP proxy (default http://127.0.0.1:7897; empty disables)
  NAVOP_DOCKER_BASE_REGISTRY  Override the Docker Hub mirror used for ubuntu:24.04
  NAVOP_DOCKER_IMAGE      Image tag (default navop-dev:local)
EOF
}

proxy_args() {
  [ -n "$PROXY_URL" ] || return 0
  local no_proxy="mirrors.nju.edu.cn,mirror.nju.edu.cn,localhost,127.0.0.1"
  printf '%s\n' \
    -e "HTTP_PROXY=$PROXY_URL" \
    -e "HTTPS_PROXY=$PROXY_URL" \
    -e "http_proxy=$PROXY_URL" \
    -e "https_proxy=$PROXY_URL" \
    -e "ALL_PROXY=$PROXY_URL" \
    -e "all_proxy=$PROXY_URL" \
    -e "NO_PROXY=$no_proxy" \
    -e "no_proxy=$no_proxy"
}

ensure_base() {
  if [ -n "$BASE_REGISTRY" ]; then
    echo "[dev-docker] using base registry: $BASE_REGISTRY"
    return
  fi
  for mirror in "${BASE_MIRRORS[@]}"; do
    echo "[dev-docker] pulling base image via $mirror ..."
    if timeout 120 docker pull "$mirror/library/ubuntu:24.04" >/dev/null 2>&1; then
      BASE_REGISTRY="$mirror"
      echo "[dev-docker] base registry ready: $BASE_REGISTRY"
      return
    fi
  done
  echo "[dev-docker] all mirrors failed; set NAVOP_DOCKER_BASE_REGISTRY" >&2
  exit 1
}

cmd_build() {
  ensure_base
  local -a build_args=(
    -f "$ROOT/Dockerfile.dev"
    -t "$IMAGE"
    --build-arg "BASE_REGISTRY=$BASE_REGISTRY"
  )
  if [ -n "$PROXY_URL" ]; then
    local no_proxy="mirrors.nju.edu.cn,mirror.nju.edu.cn,localhost,127.0.0.1"
    build_args+=(
      --build-arg "HTTP_PROXY=$PROXY_URL"
      --build-arg "HTTPS_PROXY=$PROXY_URL"
      --build-arg "http_proxy=$PROXY_URL"
      --build-arg "https_proxy=$PROXY_URL"
      --build-arg "NO_PROXY=$no_proxy"
      --build-arg "no_proxy=$no_proxy"
    )
  fi
  docker build --network host "${build_args[@]}" "$ROOT"
}

run_container() {
  local -a args=(-it)
  if [ "${NAVOP_DOCKER_NO_TTY:-0}" = "1" ]; then
    args=()
  fi
  local -a env_args=()
  while IFS= read -r line; do env_args+=("$line"); done < <(proxy_args)
  docker run --rm "${args[@]}" --network host \
    --name "${CONTAINER}-$$" \
    -v "$ROOT:/workspace" \
    -v navop-dev-cargo:/home/ubuntu/.cargo \
    -v navop-dev-rustup:/home/ubuntu/.rustup \
    "${env_args[@]}" \
    "$IMAGE" "$@"
}

cmd_gui() {
  local binary="${NAVOP_BINARY:-/workspace/target/debug/navop}"
  run_container bash -lc "
    set -euo pipefail
    if [ ! -x '$binary' ]; then
      echo 'missing binary: $binary (build with: ./dev-docker.sh run cargo build -p navop)' >&2
      exit 1
    fi
    export DISPLAY=:99
    mkdir -p /home/ubuntu/.vnc
    Xvfb :99 -screen 0 1440x900x24 +extension GLX +render -noreset &
    sleep 1
    VK_ICD_FILENAMES=\$(ls /usr/share/vulkan/icd.d/lvp_icd*.json | head -1) '$binary' &
    APP_PID=\$!
    x11vnc -display :99 -forever -nopw -rfbport 5900 -shared >/home/ubuntu/x11vnc.log 2>&1 &
    wait \$APP_PID
  "
}

cmd="${1:-}"
[ -n "$cmd" ] || { usage; exit 1; }
shift || true
case "$cmd" in
  build) cmd_build ;;
  shell) run_container bash ;;
  run) run_container "$@" ;;
  fetch) run_container cargo fetch --locked ;;
  gui) cmd_gui ;;
  clean) docker ps -aq --filter "name=$CONTAINER-" | xargs -r docker rm -f >/dev/null 2>&1 || true; docker volume rm navop-dev-cargo navop-dev-rustup >/dev/null 2>&1 || true ;;
  -h|--help|help) usage ;;
  *) echo "unknown command: $cmd" >&2; usage >&2; exit 1 ;;
esac
