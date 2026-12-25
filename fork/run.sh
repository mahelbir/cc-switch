#!/bin/bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly ROOT_DIR
readonly UPSTREAM_REPO="farion1231/cc-switch"
readonly FORK_BRANCH="fork-me"
readonly APP_NAME="CC Switch.app"
readonly APP_ID="com.ccswitch.desktop"
readonly APP_BUILT="${ROOT_DIR}/src-tauri/target/release/bundle/macos/${APP_NAME}"
readonly APP_INSTALLED="/Applications/${APP_NAME}"
readonly APP_QUIT_SECONDS=30
readonly DATA_DIR="${HOME}/.cc-switch"
readonly BACKUPS_DIR="${HOME}/.cc-switch-backups"
readonly TEST_BUILD_DIR="${ROOT_DIR}/src-tauri/target/debug"
readonly PROMPT_FILES=(
  ".claude/CLAUDE.md"
  ".codex/AGENTS.md"
  ".config/opencode/AGENTS.md"
  ".gemini/config/AGENTS.md"
)

fail() {
  echo "error: $*" >&2
  exit 1
}

fork_sync() {
  local base_tag release_tag

  [[ "$(git branch --show-current)" == "${FORK_BRANCH}" ]] \
    || fail "switch to the ${FORK_BRANCH} branch first"
  [[ -z "$(git status --porcelain)" ]] \
    || fail "commit or stash your changes first"

  git remote get-url upstream >/dev/null 2>&1 \
    || git remote add upstream "https://github.com/${UPSTREAM_REPO}.git"
  git config rerere.enabled true

  release_tag="$(gh release view --repo "${UPSTREAM_REPO}" --json tagName --jq .tagName)"
  git fetch --quiet --tags upstream main:main
  base_tag="$(git describe --tags --abbrev=0 --match 'v[0-9]*')"

  if [[ "${base_tag}" == "${release_tag}" ]]; then
    echo "already on ${release_tag}"
    return
  fi

  echo "moving ${FORK_BRANCH} from ${base_tag} to ${release_tag}"
  git rebase --onto "${release_tag}" "${base_tag}" "${FORK_BRANCH}" \
    || fail "resolve the conflict, run 'git rebase --continue', then 'fork/run.sh build'"
}

fork_build() {
  local sign_identity

  sign_identity="$(security find-identity -v -p codesigning \
    | awk '/Developer ID Application/ && !found++ { print $2 }')"

  pnpm install --frozen-lockfile
  pnpm typecheck
  APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:-${sign_identity:--}}" \
    pnpm tauri build --bundles app --config fork/tauri.conf.json
  codesign --verify --deep --strict "${APP_BUILT}"
  echo "built ${APP_BUILT}"
}

back_up_installed() {
  local app_version backup_dir prompt_file

  app_version="$(defaults read "${APP_INSTALLED}/Contents/Info" \
    CFBundleShortVersionString 2>/dev/null || echo unknown)"
  backup_dir="${BACKUPS_DIR}/$(date +%Y%m%d-%H%M%S)_v${app_version}"
  mkdir -p "${BACKUPS_DIR}"
  chmod 700 "${BACKUPS_DIR}"
  mkdir "${backup_dir}"

  if [[ -d "${DATA_DIR}" ]]; then
    cp -a "${DATA_DIR}" "${backup_dir}/data"
  fi
  for prompt_file in "${PROMPT_FILES[@]}"; do
    if [[ -f "${HOME}/${prompt_file}" ]]; then
      mkdir -p "${backup_dir}/prompts/$(dirname "${prompt_file}")"
      cp -p "${HOME}/${prompt_file}" "${backup_dir}/prompts/${prompt_file}"
    fi
  done
  if [[ -d "${APP_INSTALLED}" ]]; then
    mv "${APP_INSTALLED}" "${backup_dir}/${APP_NAME}"
  fi
}

fork_prune() {
  local backup_dirs backup_index

  ! pgrep -x cargo >/dev/null || fail "a cargo build is running, try again when it ends"

  backup_dirs=("${BACKUPS_DIR}"/*_v*)
  for ((backup_index = 0; backup_index < ${#backup_dirs[@]} - 1; backup_index++)); do
    rm -rf "${backup_dirs[backup_index]}"
    echo "deleted ${backup_dirs[backup_index]}"
  done

  if [[ -d "${TEST_BUILD_DIR}" ]]; then
    rm -rf "${TEST_BUILD_DIR}" 2>/dev/null || rm -rf "${TEST_BUILD_DIR}"
    echo "deleted ${TEST_BUILD_DIR}"
  fi
}

fork_install() {
  local app_pid waited_seconds=0

  [[ -d "${APP_BUILT}" ]] || fail "run 'fork/run.sh build' first"
  codesign --verify --deep --strict "${APP_BUILT}"

  app_pid="$(pgrep -f "^${APP_INSTALLED}/Contents/MacOS/" || true)"
  if [[ -n "${app_pid}" ]]; then
    osascript -e "tell application id \"${APP_ID}\" to quit"
    while kill -0 "${app_pid}" 2>/dev/null; do
      ((waited_seconds < APP_QUIT_SECONDS)) || fail "${APP_NAME} did not quit"
      sleep 1
      waited_seconds=$((waited_seconds + 1))
    done
  fi

  back_up_installed
  ditto "${APP_BUILT}" "${APP_INSTALLED}"
  open "${APP_INSTALLED}"
  echo "installed, backups:"
  du -sh "${BACKUPS_DIR}"/*_v*
}

main() {
  cd "${ROOT_DIR}"
  case "${1:-}" in
    sync) fork_sync ;;
    build) fork_build ;;
    install) fork_install ;;
    prune) fork_prune ;;
    watch) exec fork/watch.sh "${UPSTREAM_REPO}" ;;
    update)
      fork_sync
      fork_build
      ;;
    *) fail "usage: fork/run.sh sync|build|update|install|prune|watch" ;;
  esac
}

main "$@"
