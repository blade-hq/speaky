#!/bin/bash
set -eu
pack=sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01
dest="${SPEAKY_CONFIG_DIR:-$HOME/Library/Application Support/speaky}/wake"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ "$#" -gt 0 ]; then
  cp "$1" "$tmp/model.tar.bz2"
else
  curl -fLsS --retry 2 "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/$pack.tar.bz2" -o "$tmp/model.tar.bz2"
fi
cd "$tmp"
echo 'b2f7c89690dc8ce4c6ed6afeab7cd800c36ad1421fb6b6302b4a4b194cf7f35f  model.tar.bz2' | shasum -a 256 -c -
tar xjf model.tar.bz2
mkdir -p "$dest"
for component in encoder decoder joiner; do
  cp "$pack/$component-epoch-12-avg-2-chunk-16-left-64.int8.onnx" "$dest/$component.onnx"
done
cp "$pack/tokens.txt" "$dest/"
echo "$dest"
