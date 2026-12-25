#!/bin/bash
set -uo pipefail
export LC_ALL=C

readonly REPO="$1"
readonly INTERVAL_SECONDS=300
readonly FAILED_ROUNDS_MAX=24
readonly PULL_EVENT="com.github.pull_request"
readonly PULL_EVENTS="${PULL_EVENT}.review.submitted.v1,${PULL_EVENT}.comment.created.v1,${PULL_EVENT}.state.changed.v1,${PULL_EVENT}.merge_conflict.v1,${PULL_EVENT}.check_suite.status.changed.v1"
STATE_DIR="$(git rev-parse --absolute-git-dir)/fork-watch"
readonly STATE_DIR
readonly ERRORS_FILE="${STATE_DIR}/errors.log"
readonly EVENTS_PIPE="${STATE_DIR}/events"

mkdir -p "${STATE_DIR}"
exec 2>>"${ERRORS_FILE}"
rm -f "${EVENTS_PIPE}"
mkfifo "${EVENTS_PIPE}"
exec 4<>"${EVENTS_PIPE}"
listener_pids=()
trap 'kill $(jobs -p) 2>/dev/null' EXIT

LOGIN="$(timeout 30 gh api user --jq .login)" || {
  echo "STOPPED: gh could not read the signed-in user"
  exit 1
}
readonly LOGIN

read_api() {
  timeout 30 gh api "repos/${REPO}/$1" --jq "$2"
}

list_threads() {
  local role
  for role in author commenter; do
    timeout 30 gh api -X GET search/issues -f q="repo:${REPO} ${role}:${LOGIN}" -f per_page=100 \
      --jq '.items[] | "\(.number) \(if .pull_request then "pull" else "issue" end) \(.state)"' || return 1
  done | sort -u
}

start_listeners() {
  local number kind state listener_pid
  while read -r number kind state; do
    [[ "${kind} ${state}" == "pull open" ]] || continue
    listener_pid="${listener_pids[number]:-}"
    [[ -n "${listener_pid}" ]] && kill -0 "${listener_pid}" && continue
    gh event listen --resource "https://github.com/${REPO}/pull/${number}" \
      --event "${PULL_EVENTS}" --follow --jq .type >&4 &
    listener_pids[number]=$!
  done <<<"$1"
}

wait_for_event() {
  local event
  read -r -t "${INTERVAL_SECONDS}" event <&4 || return 0
  while read -r -t 5 event <&4; do :; done
}

read_messages() {
  local path="$1" label="$2"
  read_api "${path}?per_page=100" ".[] | select(.user.login != \"${LOGIN}\")
    | \"${label} \(.id) by \(.user.login) \(.state // \"\") \(.updated_at // .submitted_at): \(.body // \"\" | gsub(\"\\\\s+\"; \" \") | .[0:240])\""
}

read_pull_state() {
  local number="$1" try
  for try in 1 2 3; do
    read_api "pulls/${number}" 'if .state == "open" and .mergeable == null then error("mergeable is not ready") else
      "merged: \(.merged)", "draft: \(.draft)", "conflict: \(.state == "open" and .mergeable == false)" end' 2>/dev/null && return 0
    sleep 5
  done
  return 1
}

read_checks() {
  local number="$1" head_sha
  head_sha="$(read_api "pulls/${number}" .head.sha)" || return 1
  read_api "actions/runs?event=pull_request&head_sha=${head_sha}&per_page=100" '.workflow_runs[]
    | "workflow \(.name) \(.id) attempt \(.run_attempt): \(.conclusion // "started")"' || return 1
  read_api "commits/${head_sha}/check-runs?per_page=100" '.check_runs[]
    | select(.conclusion == "failure" or .conclusion == "timed_out" or .conclusion == "action_required")
    | "failed check \(.id): \(.name) \(.conclusion)"'
}

read_thread() {
  local number="$1" kind="$2"
  read_api "issues/${number}" '"state: \(.state) \(.state_reason // "")", "title: \(.title)", "locked: \(.locked)",
    "labels: \([.labels[].name] | sort | join(", "))"' || return 1
  read_messages "issues/${number}/comments" comment || return 1
  [[ "${kind}" == pull ]] || return 0
  read_pull_state "${number}" || return 1
  read_messages "pulls/${number}/reviews" review || return 1
  read_messages "pulls/${number}/comments" "review comment" || return 1
  read_checks "${number}"
}

failed_rounds=0
while true; do
  is_round_ok=1
  is_changed=0
  : >"${ERRORS_FILE}"
  if threads="$(list_threads)" && [[ -n "${threads}" ]]; then
    start_listeners "${threads}"
    while read -r number kind _ <&3; do
      snapshot="${STATE_DIR}/${number}.txt"
      if ! read_thread "${number}" "${kind}" | sort >"${snapshot}.new"; then
        is_round_ok=0
        continue
      fi
      if [[ ! -f "${snapshot}" ]]; then
        echo "watching ${kind} ${number}"
      else
        changes="$(comm -13 "${snapshot}" "${snapshot}.new")"
        if [[ -n "${changes}" ]]; then
          is_changed=1
          printf 'CHANGED %s https://github.com/%s/issues/%s\n%s\n' "${kind}" "${REPO}" "${number}" "${changes}"
        fi
      fi
      mv "${snapshot}.new" "${snapshot}"
    done 3<<<"${threads}"
  else
    is_round_ok=0
  fi
  ((is_changed)) && exit 0

  if ((is_round_ok)); then
    failed_rounds=0
  elif ((++failed_rounds >= FAILED_ROUNDS_MAX)); then
    echo "STOPPED: ${failed_rounds} rounds in a row could not read GitHub"
    exit 1
  fi
  wait_for_event
done
