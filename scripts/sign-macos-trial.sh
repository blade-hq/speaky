#!/bin/bash
# Run on a development Mac. Sign the staged copy, never the running app.
set -euo pipefail
fail() { printf '%s\n' "$1" >&2; exit 1; }
[[ $# -ge 1 && $# -le 2 ]] || fail '用法：sign-macos-trial.sh 待签名.app [已安装.app]'
staged=$1
installed=${2:-}
[[ -d "$staged" && ! -L "$staged" ]] || fail '找不到待签名的应用包。'
bundle_id() { /usr/bin/plutil -extract CFBundleIdentifier raw "$1/Contents/Info.plist"; }
requirement() {
    /usr/bin/codesign -d -r- "$1" 2>&1 | /usr/bin/sed -n 's/^designated => //p'
}
id=$(bundle_id "$staged")
[[ -n "$id" ]] || fail '应用缺少 Bundle ID。'
if [[ -n "$installed" ]]; then
    [[ -d "$installed" && ! "$installed" -ef "$staged" ]] || fail '请分别指定待签名副本和已安装应用。'
    [[ $(bundle_id "$installed") == "$id" ]] || fail '新旧应用的 Bundle ID 不同。'
    /usr/bin/codesign --verify --deep --strict "$installed"
fi

# A local development identity is sufficient. Never silently switch to an
# ad-hoc signature or a distribution identity when the keychain is locked.
available=$(/usr/bin/security find-identity -v -p codesigning |
    /usr/bin/awk '/"Apple Development:/ {print $2}')
identity=${SPEAKY_DEVELOPMENT_IDENTITY:-$available}
[[ "$identity" =~ ^[A-Fa-f0-9]{40}$ ]] &&
    /usr/bin/grep -Fxiq "$identity" <<<"$available" ||
    fail '需要唯一的 Apple Development 身份。有多个时用 SPEAKY_DEVELOPMENT_IDENTITY 指定证书指纹。'
/usr/bin/codesign --force --sign "$identity" --timestamp=none "$staged"
/usr/bin/codesign --verify --strict --deep "$staged"
next=$(requirement "$staged")
[[ -n "$next" && "$next" != *cdhash* ]] || fail '签名身份随二进制文件变化，停止更新。'
if [[ -n "$installed" ]]; then
    # Test the actual signatures in both directions. Matching names or
    # bundle identifiers alone do not establish continuity for macOS.
    current=$(requirement "$installed")
    [[ -n "$current" ]] || fail '旧版没有稳定的签名。首次迁移请单独签名并重新授权。'
    /usr/bin/codesign --verify -R="$current" "$staged"
    /usr/bin/codesign --verify -R="$next" "$installed"
    printf '%s\n' '新旧应用已通过双向签名要求验证。'
fi
