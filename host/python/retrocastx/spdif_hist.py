"""S/PDIF のパルス幅の分布を読む(ゲートウェアを --spdif-hist でビルドしたとき)。

192kHz のように受信モジュールの仕様外のレートで取りこぼすとき、原因が

- 受信モジュールの歪み(1UI と 2UI の山が、デコーダの判定の境目を越えて重なる)
- デコーダ(山は離れているのに落とす)

のどちらなのかを分けるための道具。ボードは「数え直す → 262143 本のエッジを
レベル別・幅別に数える → 止まる」を CONFIG キー 0xC0〜0xC6 で行う
(gateware/retrocastx_audio.py の _SpdifHist)。

使い方:

    python -m retrocastx.spdif_hist                 # 1窓を数えて表示
    python -m retrocastx.spdif_hist --windows 20    # 20窓を足し合わせる
    python -m retrocastx.spdif_hist --json out.json # 生の数も保存

幅は "spdif" ドメイン(135MHz = 7.41ns)のサイクル数。デコーダは、同じレベルの
最長パルス(3UI)を t として、幅 w を 2w < t なら 1UI、6w < 5t なら 2UI、
それ以外を 3UI と判定する。表の ─── がその境目。
"""
import argparse
import json
import time

from . import netutil
from . import protocol as proto
from .cfg import Cfg

K_STAT, K_IDX, K_COUNT = 0xC0, 0xC1, 0xC2
K_NPRE, K_NSUB, K_ECELL, K_EPRE = 0xC3, 0xC4, 0xC5, 0xC6
NS_PER_CYCLE = 1e9 / 135e6


def _must(v, what):
    if v is None:
        raise SystemExit("%s の応答がありません(--spdif-hist で焼いたゲートウェアか?)"
                         % what)
    return v


def capture(c: Cfg, timeout=2.0):
    """1窓を数え直して、止まったら全部読む。"""
    c.set(K_STAT, 1)                       # 書けば数え直す(値は何でもよい)
    end = time.monotonic() + timeout
    time.sleep(0.05)
    while True:
        st = _must(c.get(K_STAT), "0xC0")
        if st & 1:
            break
        if time.monotonic() > end:
            raise SystemExit("止まりません(S/PDIF のエッジが来ていない?)")
        time.sleep(0.02)
    bins = []
    for i in range(128):
        _must(c.set(K_IDX, i), "0xC1")
        bins.append(_must(c.get(K_COUNT), "0xC2"))
    return dict(bins=bins, t_h=(st >> 8) & 0xFF, t_l=(st >> 16) & 0xFF,
                n_pre=_must(c.get(K_NPRE), "0xC3"),
                n_sub=_must(c.get(K_NSUB), "0xC4"),
                e_cell=_must(c.get(K_ECELL), "0xC5"),
                e_pre=_must(c.get(K_EPRE), "0xC6"))


def show(windows):
    bins = [sum(w["bins"][i] for w in windows) for i in range(128)]
    tot = {k: sum(w[k] for w in windows) for k in ("n_pre", "n_sub", "e_cell", "e_pre")}
    ths = sorted({w["t_h"] for w in windows})
    tls = sorted({w["t_l"] for w in windows})
    edges = sum(bins)
    lost = tot["n_pre"] - tot["n_sub"]
    print("窓 %d 個 / エッジ %d 本 / 3UI(High) %s / 3UI(Low) %s [サイクル]"
          % (len(windows), edges, ths, tls))
    print("プリアンブル %d / 復号し切ったサブフレーム %d / 落とした %d (%.2f%%)"
          % (tot["n_pre"], tot["n_sub"], lost,
             100.0 * lost / tot["n_pre"] if tot["n_pre"] else 0.0))
    print("  内訳: 1UI の後半が 1UI でない %d / プリアンブル2本目が 3UI %d / "
          "その他(早すぎるプリアンブル)%d"
          % (tot["e_cell"], tot["e_pre"], lost - tot["e_cell"] - tot["e_pre"]))
    for lvl, name, ts in ((1, "High", ths), (0, "Low", tls)):
        part = bins[lvl * 64:(lvl + 1) * 64]
        n = sum(part)
        if not n:
            print("\n%s: 0 本" % name)
            continue
        t = ts[len(ts) // 2]
        b1 = t / 2.0              # 2w < t
        b2 = 5.0 * t / 6.0        # 6w < 5t
        print("\n%s(%d 本)  1UI|2UI の境目 %.2f / 2UI|3UI の境目 %.2f [サイクル]"
              % (name, n, b1, b2))
        lo = min(i for i, v in enumerate(part) if v)
        hi = max(i for i, v in enumerate(part) if v)
        peak = max(part)
        drawn1 = drawn2 = False
        for w in range(lo, hi + 1):
            if not drawn1 and w >= b1:
                print("        ─── 1UI | 2UI ───")
                drawn1 = True
            if not drawn2 and w >= b2:
                print("        ─── 2UI | 3UI ───")
                drawn2 = True
            v = part[w]
            bar = "#" * (0 if not v else max(1, round(50 * v / peak)))
            sat = "+" if w == 63 else " "
            print("  %2d%s %5.1fns %9d %s" % (w, sat, w * NS_PER_CYCLE, v, bar))


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--board", default=netutil.LIMITED)
    ap.add_argument("--port", type=int, default=proto.DEFAULT_PORT)
    ap.add_argument("--bind", default="0.0.0.0")
    ap.add_argument("--windows", type=int, default=1, help="足し合わせる窓の数")
    ap.add_argument("--json", help="生の数を保存するファイル")
    args = ap.parse_args()
    c = Cfg(args.board, args.port, bind=args.bind)
    ws = [capture(c) for _ in range(args.windows)]
    if args.json:
        with open(args.json, "w") as f:
            json.dump(ws, f)
    show(ws)


if __name__ == "__main__":
    main()
