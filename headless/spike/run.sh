#!/usr/bin/env bash
# usage: run.sh NAME [rustudio args...]  — measures wall time + peak RSS
name=$1; shift
cd /home/user/spike
export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json RUSTUDIO_HEADLESS_CHILD=1 RUSTUDIO_NO_AUDIO=1 DISPLAY=:99
pgrep -x Xvfb >/dev/null || { Xvfb :99 -screen 0 1280x1400x24 >/dev/null 2>&1 & sleep 1; }
s=$(date +%s.%N)
( ${TASKSET:-} timeout ${TO:-300} /home/user/rustudio-headless/target/release/rustudio "$@" > $name.out 2>&1; echo "exit $?" >> $name.out ) & pid=$!
peak=0; while kill -0 $pid 2>/dev/null; do r=$(ps -C rustudio -o rss= | sort -n | tail -1); [ -n "$r" ] && [ "$r" -gt "$peak" ] && peak=$r; sleep 0.3; done
echo "$name: $(echo "$(date +%s.%N)-$s" | bc)s, peak RSS $((peak/1024)) MB, $(tail -1 $name.out)"
