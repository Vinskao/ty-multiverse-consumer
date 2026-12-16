#!/bin/sh
# Post-deploy smoke check: every named queue must have at least one consumer attached.
# Reads `rabbitmqctl list_queues name consumers` output on stdin; arguments are the required queue names.
# Exit 0 = all consumed, 1 = a queue has no consumer (or is missing), 2 = usage.
[ $# -ge 1 ] || { echo "usage: rabbitmqctl list_queues name consumers | smoke_queues.sh QUEUE..." >&2; exit 2; }
listing="$(tr -d '\r')"
bad=""
for queue in "$@"; do
  count="$(printf '%s\n' "$listing" | awk -F'\t' -v q="$queue" '$1 == q { print $2; exit }')"
  case "$count" in
    ''|*[!0-9]*) bad="$bad $queue(missing)" ;;
    0) bad="$bad $queue(0 consumers)" ;;
  esac
done
if [ -n "$bad" ]; then echo "FAIL queues without a consumer:$bad" >&2; exit 1; fi
echo "ok   $# queues all have a consumer"
