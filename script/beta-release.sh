#!/usr/bin/env bash
set -Eeuo pipefail

# 用法：
#   script/beta-release.sh            # 在 main 上为当前已合入的 beta 版本打 tag
#   script/beta-release.sh --dry-run  # 只打印将要发布的 tag
#
# 作用：beta 与稳定版一样，只能在 main 上发布。
# 前置条件：
#   1. beta 版本与发布说明已经随 dev -> main 发布 PR 合入 main：
#      - crates/navop_app/Cargo.toml 与 apps/navop、apps/navop-shell、apps/navop-data、
#        apps/navop-server 的 [package].version 统一为 X.Y.Z-beta.N；
#      - Cargo.lock 已同步；
#      - CHANGELOG.md 已写入该 tag 的双语条目。
#   2. 当前在 main 分支且工作区干净；
#   3. 本地 main 与 origin/main 一致。
#
# 本脚本不再修改版本、写入 CHANGELOG、提交或推送 dev；只读取 main 上已有的
# beta 版本，校验后委托 script/release-tag.sh 创建并推送 tag。
#
# 版本线约定：beta 的 base 是「下一个稳定版」，例如 0.23.0-beta.N -> 0.23.0，
# 不新开 0.22.1-beta 这类补丁线。

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(git -C "${SCRIPT_DIR}" rev-parse --show-toplevel)"
cd "${REPO_ROOT}"

DRY_RUN="false"
MAIN_MANIFEST="${MAIN_MANIFEST:-${REPO_ROOT}/crates/navop_app/Cargo.toml}"

usage() {
  cat <<'EOF'
用法：
  script/beta-release.sh [--dry-run]

前置流程：
  先在 dev 准备发布 PR：统一 5 个 manifest 与 Cargo.lock 版本为 X.Y.Z-beta.N，
  写入 CHANGELOG.md 双语条目；PR 合入 main 后，在 main 上运行本脚本打 tag。

参数：
  --dry-run          只打印将要发布的 tag，不打 tag、不推送
  -h, --help         显示本帮助

环境变量：
  MAIN_MANIFEST      Cargo.toml 路径，默认 crates/navop_app/Cargo.toml
EOF
}

die() {
  echo "错误：$*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run)
      DRY_RUN="true"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "错误：未知参数 $1。beta 版本号与发布说明必须随 dev -> main 发布 PR 预先合入；本脚本不再在 dev 上 bump、写 CHANGELOG 或提交。" >&2
      usage >&2
      exit 1
      ;;
  esac
done

BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [[ "${BRANCH}" != "main" ]]; then
  die "beta 发布只能在 main 上打 tag（当前：${BRANCH}）。请先在 dev 准备发布 PR 并合入 main。"
fi

if [[ -n "$(git status --porcelain)" ]]; then
  die "工作区不干净，请先提交或暂存变更（git status --porcelain 必须为空）。"
fi

current_version="$(
  awk -F'"' '
    /^\[package\]$/ { in_package = 1; next }
    /^\[/ { in_package = 0 }
    in_package && /^version = "/ { print $2; exit }
  ' "${MAIN_MANIFEST}"
)"
if [[ -z "${current_version}" ]]; then
  die "无法从 ${MAIN_MANIFEST} 读取 [package].version。"
fi
if [[ ! "${current_version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+-beta\.[0-9]+$ ]]; then
  die "main 当前版本 ${current_version} 不是 X.Y.Z-beta.N；请先在 dev -> main 发布 PR 中更新版本与 CHANGELOG 并合入。"
fi
TAG="v${current_version}"

echo "本次 beta 发布：${current_version}（tag ${TAG}）"

if [[ "${DRY_RUN}" == "true" ]]; then
  echo ""
  echo "== --dry-run：以下操作不会执行 =="
  echo "  1. 校验 main 分支、工作区、manifest 统一版本与 origin/main 同步"
  echo "  2. 校验 CHANGELOG.md 中 ${TAG} 的双语条目与 tag 唯一性"
  echo "  3. git tag -a ${TAG} -m ${TAG}"
  echo "  4. git push origin ${TAG}"
  echo ""
  echo "通道：beta"
  echo "R2 更新清单将写到：updates/beta/latest.json"
  echo "稳定清单 updates/latest.json 不会受影响。"
  exit 0
fi

exec "${SCRIPT_DIR}/release-tag.sh" "${TAG}"
