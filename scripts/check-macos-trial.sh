#!/bin/bash
# Run on the target Mac before and after updating an authorized trial.
# Use Launch Services to check the app's own permissions, not the shell's.
set -euo pipefail
fail() { printf '%s\n' "$1" >&2; exit 1; }
[[ $# == 1 && -d "$1" && "$1" == *.app ]] || fail '请指定已安装的 Speaky 应用包。'
app=$1
/usr/bin/codesign --verify --deep --strict "$app"
requirement=$(/usr/bin/codesign -d -r- "$app" 2>&1 | /usr/bin/sed -n 's/^designated => //p')
[[ -n "$requirement" && "$requirement" != *cdhash* ]] || fail '签名随构建变化，无法保证更新后保留授权。'
umask 077
report=$(mktemp "$HOME/Library/Caches/speaky-permissions.XXXXXX")
trap 'rm -f "$report"' EXIT
/usr/bin/open -n -g --stdout "$report" "$app" --args --check-permissions
for ((i=0; i<100; i++)); do
    if [[ $(wc -l < "$report") -ge 2 ]]; then
        cat "$report"
        grep -Fxq '辅助功能已授权' "$report" && grep -Fxq '麦克风已授权' "$report" || exit 1
        exit 0
    fi
    sleep 0.05
done
fail '应用未返回完整的权限状态。'
