#!/usr/bin/env bash
# Tests for scripts/smoke_queues.sh. Run: bash scripts/test_smoke_queues.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"; SCRIPT="$HERE/smoke_queues.sh"; fails=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1 (got $2, want $3)"; fails=$((fails+1)); fi; }
run() { printf "$1" | sh "$SCRIPT" "${@:2}" >/dev/null 2>&1; echo $?; }
OUT=$'Listing queues for vhost / ...\nname\tconsumers\npeople-get-all\t1\nweapon-save\t2\nretry.5s\t0\n'
check "all required queues have a consumer" "$(run "$OUT" people-get-all weapon-save)" 0
check "a queue with no consumer fails" "$(run "$OUT" people-get-all retry.5s)" 1
check "a queue that does not exist fails" "$(run "$OUT" people-get-all missing)" 1
check "empty broker output fails" "$(run "" people-get-all)" 1
check "no queue names is a usage error" "$(run "$OUT")" 2
printf "$OUT" | sh "$SCRIPT" people-get-all retry.5s weapon-save 2>&1 | grep -q "retry.5s" && echo "ok   the failing queue is named" || { echo "FAIL the failing queue is named"; fails=$((fails+1)); }
check "CRLF output (kubectl exec through a tty) still parses" "$(run "people-get-all\t1\r\n" people-get-all)" 0
[ $fails -eq 0 ] && echo "all passed" || { echo "$fails failed"; exit 1; }
