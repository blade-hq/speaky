#!/bin/bash
set -eu
pack=sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20
dest="${SPEAKY_CONFIG_DIR:-$HOME/Library/Application Support/speaky}/wake/zh-en-3M"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ "$#" -gt 0 ]; then
  cp "$1" "$tmp/model.tar.bz2"
else
  curl -fLsS --retry 2 "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/$pack.tar.bz2" -o "$tmp/model.tar.bz2"
fi
cd "$tmp"
echo '68447f4fbc67e70eee3a93961f36e81e98f47aef73ce7e7ca00885c6cd3616a6  model.tar.bz2' | shasum -a 256 -c -
tar xjf model.tar.bz2
mkdir -p "$dest"
cp "$pack/decoder-epoch-13-avg-2-chunk-8-left-64.onnx" "$dest/decoder.onnx"
for component in encoder joiner; do
  cp "$pack/$component-epoch-13-avg-2-chunk-8-left-64.int8.onnx" "$dest/$component.onnx"
done
cp "$pack/tokens.txt" "$dest/"
echo "$dest"
