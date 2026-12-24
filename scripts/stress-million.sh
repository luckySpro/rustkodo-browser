#!/bin/bash
# 百万级压测：中途 kill -9 两次，再续传至完成
B="$(cd "$(dirname "$0")/.." && pwd)/target/release"
export BUCKETFERRY_AK=mock-ak BUCKETFERRY_SK=mock-sk BUCKETFERRY_UC_URL=http://127.0.0.1:9124 BUCKETFERRY_DATA_DIR=/tmp/stress/data
rm -rf /tmp/stress/data /tmp/stress/out
$B/kodo-mock --port 9124 --files 1000000 --size 512 --per-dir 1000 > /tmp/stress/mock.log 2>&1 &
MOCK=$!
until grep -q listening /tmp/stress/mock.log; do sleep 1; done
echo "mock ready $(date +%T)"
peak=0
monitor() { while kill -0 $1 2>/dev/null; do r=$(awk '/VmRSS/{print $2}' /proc/$1/status 2>/dev/null); [ -n "$r" ] && [ "$r" -gt "$peak" ] && peak=$r && echo $peak > /tmp/stress/peak; sleep 0.5; done; }
T0=$(date +%s)
for round in 1 2; do
  if [ $round -eq 1 ]; then
    $B/bucketferry download test data/ -d /tmp/stress/out --domain http://127.0.0.1:9124/dl/test --concurrency 64 > /tmp/stress/dl$round.log 2>&1 &
  else
    ID=$($B/bucketferry tasks | awk 'NR==1{print $1}')
    $B/bucketferry resume $ID > /tmp/stress/dl$round.log 2>&1 &
  fi
  P=$!
  ( monitor $P ) &
  sleep 25
  kill -9 $P; echo "round $round killed at $(date +%T)"
  sleep 1
done
ID=$($B/bucketferry tasks | awk 'NR==1{print $1}')
echo "task $ID after kills: $($B/bucketferry tasks | head -1)"
$B/bucketferry resume $ID > /tmp/stress/resume.log 2>&1 &
P=$!
monitor $P
T1=$(date +%s)
echo "total wall $((T1-T0)) s"
echo "peak rss KB $(cat /tmp/stress/peak)"
tail -3 /tmp/stress/resume.log
echo "files on disk: $(find /tmp/stress/out -type f -name '*.bin' | wc -l)"
echo "tmp files: $(find /tmp/stress/out -name '*.kodotmp' | wc -l)"
ls -la /tmp/stress/data/tasks/
kill $MOCK
echo DONE
