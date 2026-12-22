#!/bin/bash
set -euo pipefail
umask 077
dir="${SPEAKY_CONFIG_DIR:-$HOME/Library/Application Support/speaky}/speaker"
run=(cargo run --quiet --locked -p speaky-core --example speaker_profile --)
case "${1:-}" in
  forget) "${run[@]}" forget ;;
  enroll)
    test -f "${2:?provide an audio file}"
    mkdir -p "$dir"
    chmod 700 "$dir"
    hash=e6af4d4c444f3dab01d991bb9b7d5af98eb979e329f6c8880a19d5553561ed25
    if ! test -f "$dir/campplus.onnx"; then
      tmp=$(mktemp "$dir/model.XXXXXX")
      trap 'if test -f "$tmp"; then unlink "$tmp"; fi' EXIT
      curl --retry 2 -fsSL https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx -o "$tmp"
      echo "$hash  $tmp" | shasum -a 256 -c -
      mv "$tmp" "$dir/campplus.onnx"
    fi
    echo "$hash  $dir/campplus.onnx" | shasum -a 256 -c -
    ffmpeg -nostdin -v error -i "$2" -t 180 -ac 1 -ar 16000 -f s16le - | "${run[@]}" enroll
    ;;
  *) echo 'usage: scripts/speaker-profile.sh enroll audio.m4a | forget' >&2; exit 2 ;;
esac
