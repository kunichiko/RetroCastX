#!/bin/bash
# 論理シミュレーションをまとめて並列に回す。CI(gateware-release.yml)と手元の両方で使う。
#
#   bash tools/run_sims.sh                 # 既定の一式
#   bash tools/run_sims.sh sim_arp.py ...  # 指定したものだけ
#   JOBS=2 PYTHON=.venv/bin/python bash tools/run_sims.sh
#
# ★**1本ずつ順に回すと CI で22分かかっていた**(gw-v1.9.0)。中身は Migen の
#   Python シミュレーションで1本が CPU 1個しか使わないので、並列にすると
#   いちばん長い1本(sim_vtotal_glitch.py / sim_dualport.py の6〜7分)まで縮む。
#
# 出力は1本ずつ終わった順にまとめて出す(混ぜると読めない)。1本でも落ちたら
# 全部終わるのを待ってから 1 で抜ける(どれが落ちたかを一度に見るため)。
set -u

cd "$(dirname "$0")/.."
PYTHON="${PYTHON:-python}"
if [ -z "${JOBS:-}" ]; then
    JOBS=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)
fi

if [ $# -gt 0 ]; then
    SIMS="$*"
else
    # ★長いものを先に並べる。xargs は並べた順に始めるので、長い1本が最後に
    #   残って全体が伸びるのを避けられる
    SIMS="sim_vtotal_glitch.py sim_dualport.py sim_audio.py sim_spdif_gen.py sim_capture_csync.py sim_stream.py
          sim_drgb_capture.py sim_eeprom_cfg.py sim_capture_frameclk.py sim_status.py
          sim_capture_meas.py sim_capture_syncwidth.py sim_arp.py sim_ethled.py sim_mdio.py
          sim_capture_jumbo.py sim_capture_bundle.py"
fi

# SHARD=k/n なら、並べた順に n 個ずつ配ったうちの k 番目(1始まり)だけを回す。
# ★CI は3台のランナーに分けている。1台(4 vCPU)で12本を並列に回すと1本ずつが
#   倍近く遅くなり、シミュレーションの方がビルドより長くなった(18分)。一覧を
#   ワークフローに書き写さずに分けるためのもの。長い順に並べてあるので、
#   順に配ると重さがおおむね揃う
if [ -n "${SHARD:-}" ]; then
    k=${SHARD%/*}; n=${SHARD#*/}
    i=0; picked=""
    for f in $SIMS; do
        [ $(( i % n + 1 )) -eq "$k" ] && picked="$picked $f"
        i=$(( i + 1 ))
    done
    SIMS="$picked"
    echo "シャード ${SHARD}:${SIMS}"
fi

OUT=$(mktemp -d "${TMPDIR:-/tmp}/run_sims.XXXXXX")
trap 'rm -rf "$OUT"' EXIT
export PYTHON OUT

one() {
    local f="$1" t0 rc
    t0=$(date +%s)
    "$PYTHON" "$f" > "$OUT/$f.log" 2>&1
    rc=$?
    echo "$rc" > "$OUT/$f.rc"
    {
        echo "=== $f ($(( $(date +%s) - t0 )) 秒、終了コード $rc) ==="
        cat "$OUT/$f.log"
    }
}
export -f one

echo "並列 ${JOBS} 本で回す: $(echo $SIMS)"
t0=$(date +%s)
# ★出力が混ざらないよう、1本分を書き終えてから次を出す(echo/cat の塊を
#   xargs の子ごとにまとめ、flock は macOS に無いので一時ファイル経由で出す)
printf '%s\n' $SIMS | xargs -P "$JOBS" -I{} bash -c 'one "$1" > "$OUT/$1.out"; cat "$OUT/$1.out"' _ {}

failed=""
for f in $SIMS; do
    rc=$(cat "$OUT/$f.rc" 2>/dev/null || echo "?")
    [ "$rc" = 0 ] || failed="$failed $f($rc)"
done
echo "=== 全体 $(( $(date +%s) - t0 )) 秒 ==="
if [ -n "$failed" ]; then
    echo "失敗:$failed" >&2
    exit 1
fi
echo "全部通りました"
