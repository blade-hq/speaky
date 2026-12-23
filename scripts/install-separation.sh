#!/bin/bash
set -euo pipefail
umask 077
dir="${SPEAKY_CONFIG_DIR:-$HOME/Library/Application Support/speaky}/speaker"
mkdir -p "$dir"
cd "$dir"
hash=54f956bd96736b6f8713d6d31599c31f12cfe591875768088cbe893193f7f1b6
if ! test -f mossformer.onnx; then
    tmp=$(mktemp ./model.XXXXXX)
    trap 'if test -f "$tmp"; then unlink "$tmp"; fi' EXIT
    curl -fLsS --retry 2 https://huggingface.co/mhavo/mossformer2-ss-16k-onnx/resolve/main/mossformer2_ss_16k.onnx -o "$tmp"
    echo "$hash  $tmp" | shasum -a 256 -c -
    mv "$tmp" mossformer.onnx
fi
echo "$hash  mossformer.onnx" | shasum -a 256 -c -
test -x separation/bin/python || uv venv --python 3.12 separation
uv pip install --python separation/bin/python numpy==2.5.5 onnxruntime==1.32.0 sherpa-onnx==2.0.4
if [[ "$(uname -m)" == arm64 && "$(uname -s)" == Darwin ]]; then
    uv pip install --python separation/bin/python mlx==0.33.0 onnx==1.24.0
    touch separation/mlx-ready
fi
