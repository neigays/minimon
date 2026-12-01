#!/bin/sh
# scripts/check-version.sh、scripts/check-size.sh 与 deploy/update-server.sh（清理备份）的测试
set -u
DIR=$(cd "$(dirname "$0")" && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
FAIL=0

ok() { echo "PASS: $1"; }
bad() { echo "FAIL: $1"; FAIL=1; }

# 与根 Cargo.toml 一致的 tag 应通过
V=$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version *= *"\(.*\)"/\1/p;}' "$DIR/../Cargo.toml" | head -n1)
if sh "$DIR/check-version.sh" "v$V" >/dev/null 2>&1; then ok "check-version 匹配 v$V"; else bad "check-version 匹配 v$V"; fi

OUT=$(sh "$DIR/check-version.sh" v9.9.9 2>&1); RC=$?
if [ "$RC" -eq 1 ] && echo "$OUT" | grep -q "不一致"; then ok "check-version 不匹配"; else bad "check-version 不匹配 (rc=$RC)"; fi

printf '0123456789' > "$TMP/f"
OUT=$(sh "$DIR/check-size.sh" "$TMP/f" 5 2>&1); RC=$?
if [ "$RC" -eq 1 ] && echo "$OUT" | grep -q "$TMP/f"; then ok "check-size 超限"; else bad "check-size 超限 (rc=$RC)"; fi
if sh "$DIR/check-size.sh" "$TMP/f" 100 >/dev/null 2>&1; then ok "check-size 未超限"; else bad "check-size 未超限"; fi

# update-server.sh prune：只保留最近 KEEP 份，不碰其它文件
UP="$DIR/../deploy/update-server.sh"
B="$TMP/bk"; mkdir -p "$B"
for t in 20260101-000000 20260102-000000 20260103-000000 20260104-000000; do : > "$B/minimon-data-$t.tar.gz"; done
: > "$B/notes.txt"; : > "$B/minimon-data-manual.tar.gz"
BACKUP_DIR="$B" KEEP=2 sh "$UP" prune >/dev/null 2>&1
names() { find "$B" -type f -exec basename {} \; | sort | tr '\n' ' '; }
count() { find "$B" -type f | wc -l | tr -d ' '; }
LEFT=$(names)
if [ "$LEFT" = "minimon-data-20260103-000000.tar.gz minimon-data-20260104-000000.tar.gz minimon-data-manual.tar.gz notes.txt " ]; then ok "update-server prune 保留最近 2 份"; else bad "update-server prune 保留最近 2 份（剩余：$LEFT）"; fi
BACKUP_DIR="$B" KEEP=5 sh "$UP" prune >/dev/null 2>&1
if [ "$(count)" = 4 ]; then ok "update-server prune 不足 KEEP 份时不删"; else bad "update-server prune 不足 KEEP 份时不删"; fi
for k in 0 abc; do
    if BACKUP_DIR="$B" KEEP="$k" sh "$UP" prune >/dev/null 2>&1; then bad "update-server 拒绝 KEEP=$k"; else ok "update-server 拒绝 KEEP=$k"; fi
done
if [ "$(count)" = 4 ]; then ok "update-server 非法 KEEP 不删文件"; else bad "update-server 非法 KEEP 不删文件"; fi
if BACKUP_DIR="$TMP/none" sh "$UP" prune >/dev/null 2>&1; then ok "update-server prune 目录不存在"; else bad "update-server prune 目录不存在"; fi

exit "$FAIL"
