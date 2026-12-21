#!/usr/bin/env bash
# 用法: scripts/checkpoint.sh "<阶段>" "<完成了什么>" "<下一步>"
set -euo pipefail
[ $# -eq 3 ] || { echo "用法: $0 <阶段> <完成了什么> <下一步>" >&2; exit 2; }
branch=$(git rev-parse --abbrev-ref HEAD)
[ "$branch" != "main" ] || { echo "拒绝在 main 上运行" >&2; exit 1; }
progress="docs/v1/PROGRESS.md"
echo "| $(date -u '+%Y-%m-%d %H:%M') | $1 | $2 | $3 |" >> "$progress"
git add -A
git commit -m "checkpoint($1): $2" -m "下一步: $3" ${CHECKPOINT_TRAILER:+-m "$CHECKPOINT_TRAILER"}
for i in 1 2 3; do
  if git push -u origin "$branch"; then break; fi
  [ $i -eq 3 ] && { echo "推送失败，只保存在本地" >&2; exit 1; }
  sleep $((i * 5))
done
local_sha=$(git rev-parse HEAD)
remote_sha=$(git ls-remote origin "refs/heads/$branch" | cut -f1)
[ "$local_sha" = "$remote_sha" ] || { echo "远端分支未指向新提交: $remote_sha" >&2; exit 1; }
echo "已存档 $local_sha"
