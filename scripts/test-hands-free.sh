#!/bin/bash
# Local model replay by default. --cloud also streams synthetic speech to the configured ASR.
set -eu
profile="${SPEAKY_CONFIG_DIR:-$HOME/Library/Application Support/speaky}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export SPEAKY_CONFIG_DIR="$tmp"
export SPEAKY_SAMPLES="$tmp"
ln -s "$profile/wake" "$tmp/wake"
sample() {
  say -v Tingting -r 170 -o "$tmp/sample.aiff" "$2"
  ffmpeg -loglevel error -y -i "$tmp/sample.aiff" -ar 16000 -ac 1 -f s16le "$tmp/0-170-$1.pcm"
}
sample 0 '卡巴斯基'
sample 8 '卡巴斯基，帮我检查一下最近三天的提交，先不要修改代码，完毕卡巴斯基'
sample 9 '卡巴斯基打开浏览器说完了卡巴斯基'
sample 10 '卡巴斯基，先别发送，取消卡巴斯基'
sample 13 '卡巴斯基，明天上午开会，卡巴斯基'
sample 14 '卡巴斯基打开浏览器卡巴斯基'
cargo test --locked -p speaky-core hands_free::tests::replay -- --ignored
if [ "${1:-}" = --whisper ]; then
  export SPEAKY_PACKS_DIR="${SPEAKY_PACKS_DIR:-$profile/packs}"
  cargo test --locked -p speaky-core --features local-packs hands_free::tests::local_pack_replay -- --ignored --nocapture
elif [ "${1:-}" = --cloud ]; then
  ln -s "$profile/config.yaml" "$tmp/config.yaml"
  sample 11 '卡巴斯基，控制提交，完毕卡巴斯基'
  sample 12 '卡巴斯基，确认提交，完毕卡巴斯基'
  cargo test --locked -p speaky-core hands_free::tests::cloud_replay -- --ignored
fi
