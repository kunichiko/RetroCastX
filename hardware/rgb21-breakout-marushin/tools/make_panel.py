#!/usr/bin/env python3
"""rgb21_breakout_marushin.kicad_pcb を面付けする(KiKit を Python から使う)。

三角形の基板を 180° 回した2枚1組で、J1 の差し込む辺(斜めの長辺)どうしを向かい
合わせると、ほぼ平行四辺形にまとまる。この組を縦横に並べ、基板の周りはすべて
2mm の溝(ルーター)で切り、残りは捨て板で埋める。基板はタブとミシン目で捨て板か
隣の基板につなぐ。KiKit 標準のグリッド(`kikit panelize`)は外接矩形で並べるので
この噛み合わせができず、配置とタブはここで自前で決めている。

★タブを付けない辺(README「面付け」):
  - J1 の端子が挟む斜めの長辺。割った跡が残ると端子が奥まで入らない
  - 右に突き出た2本の脚(幅 1.5mm)。割るときに折れる
  タブは底辺に2つ、右の縦辺に1つ、左下の短い辺に1つ。

使い方(KiKit は KiCad 同梱の Python に入れる。README「面付け」):

    <KiKit を入れた python> tools/make_panel.py [組の列数] [組の行数]

既定は 1 列 × 2 行 = 4 枚(100 × 100mm に収まる)。出力は layouts/panel/。
★発注に使ったパネルを上書きするので、作り直したら発注データ(production/)も作り直す。
"""

import math
import sys
from pathlib import Path

import pcbnew
import shapely.ops
from kikit.common import fromDegrees, fromMm, toKiCADPoint
from kikit.panelize import Origin, Panel
from shapely.geometry import LineString, Polygon, box

HERE = Path(__file__).resolve().parent.parent
SRC = HERE / "rgb21_breakout_marushin.kicad_pcb"
OUT = HERE / "layouts" / "panel" / "rgb21_breakout_marushin_panel.kicad_pcb"

GAP = 2.0  # 基板の周りの溝の幅(ルーターの径)
FRAME = 5.0  # 外枠の幅(溝の外側)
SLIVER = 1.0  # これより細い捨て板(幅 2×SLIVER 未満)は残さない
MB_DIA = 0.5  # ミシン目の穴径
MB_SPACING = 0.8  # ミシン目の穴の中心間隔
MB_OFFSET = 0.25  # ミシン目の列を基板の内側へずらす量(割った跡が外へ出にくい)

# 元の PCB 上の座標(mm)。外形を変えたらここも直す。
SOURCE_AREA = ((85.0, 10.0), (155.0, 60.0))  # 基板全体を含む範囲(回転の中心はこの中央)
HYP = ((95.0, 41.25), (132.24, 19.75))  # J1 の差し込む辺(斜めの長辺)の両端
# タブ: (辺上の点, 外向きの方向, 幅)。点は元の PCB の座標。
_SHORT = (98.56 - 95.0, 47.48 - 41.25)
_SHORT_N = (-_SHORT[1] / math.hypot(*_SHORT), _SHORT[0] / math.hypot(*_SHORT))
# 底辺のタブは、下の段の組(180° 回った基板)の底辺と向かい合う範囲に置く。
# 2枚の底辺が重なる範囲の中心 BOTTOM_MID から左右に BOTTOM_SPREAD ずつ離すと、
# 回った基板のタブとちょうど同じ位置になり、段の間はこの2本のタブでつながる。
# BOTTOM_MID = 回転の中心 x + 組のずれ x / 2(GAP や外形を変えたら直す。ずれると「届かない」と出る)
BOTTOM_MID = 113.12
BOTTOM_SPREAD = 5.12
TABS = [
    ((BOTTOM_MID - BOTTOM_SPREAD, 50.0), (0.0, 1.0), 5.0),  # 底辺
    ((BOTTOM_MID + BOTTOM_SPREAD, 50.0), (0.0, 1.0), 5.0),  # 底辺
    ((135.5, 31.5), (1.0, 0.0), 5.0),  # 右の縦辺(J3 の脇)
    (((95.0 + 98.56) / 2, (41.25 + 47.48) / 2), _SHORT_N, 4.0),  # 左下の短い辺
]


def mm(v):
    return fromMm(v)


def vec(x, y):
    return pcbnew.VECTOR2I(int(round(x)), int(round(y)))


def main():
    cols = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    rows = int(sys.argv[2]) if len(sys.argv) > 2 else 2
    OUT.parent.mkdir(parents=True, exist_ok=True)

    (x0, y0), (x1, y1) = SOURCE_AREA
    area = pcbnew.BOX2I(vec(mm(x0), mm(y0)), pcbnew.VECTOR2L(mm(x1 - x0), mm(y1 - y0)))
    cx, cy = mm((x0 + x1) / 2), mm((y0 + y1) / 2)

    # 組の2枚目(180° 回転)の置き場所: 差し込む辺どうしを重ね、法線方向に GAP だけ離す
    (hx0, hy0), (hx1, hy1) = HYP
    mx, my = mm((hx0 + hx1) / 2), mm((hy0 + hy1) / 2)
    ux, uy = hx1 - hx0, hy1 - hy0
    L = math.hypot(ux, uy)
    nx, ny = uy / L, -ux / L  # 差し込む辺の法線
    if nx * 1 + ny * 1 > 0:  # 1枚目の本体(右下)と反対の向き(左上)にする
        nx, ny = -nx, -ny
    pair_dx = 2 * (mx - cx) + mm(GAP) * nx
    pair_dy = 2 * (my - cy) + mm(GAP) * ny

    def place(dx, dy, rotated):
        """元の座標 → パネルの座標。appendBoard と同じ変換。"""
        s = -1 if rotated else 1
        return lambda x, y: (dx + s * (mm(x) - cx), dy + s * (mm(y) - cy)), s

    # 組の外接矩形を求めるため、いったん原点に置いた2枚の外形から寸法を出す
    panel = Panel(str(OUT))
    placements = []  # (変換, 向きの符号)
    # 組の大きさ(外形の外接矩形)を、元の外形の外接矩形から計算する
    probe = pcbnew.LoadBoard(str(SRC))
    bb = probe.GetBoardEdgesBoundingBox()
    bx0, by0, bx1, by1 = bb.GetX(), bb.GetY(), bb.GetRight(), bb.GetBottom()
    a_box = (bx0 - cx, by0 - cy, bx1 - cx, by1 - cy)  # 1枚目(中心を原点に)
    b_box = (-a_box[2] + pair_dx, -a_box[3] + pair_dy, -a_box[0] + pair_dx, -a_box[1] + pair_dy)
    px0, py0 = min(a_box[0], b_box[0]), min(a_box[1], b_box[1])
    px1, py1 = max(a_box[2], b_box[2]), max(a_box[3], b_box[3])
    pitch_x, pitch_y = (px1 - px0) + mm(GAP), (py1 - py0) + mm(GAP)

    n = 0
    for r in range(rows):
        for c in range(cols):
            ox, oy = c * pitch_x - px0, r * pitch_y - py0  # 組の左上を (c,r) の升目に
            for rotated, (dx, dy) in ((False, (ox, oy)), (True, (ox + pair_dx, oy + pair_dy))):
                panel.appendBoard(
                    str(SRC),
                    vec(dx, dy),
                    sourceArea=area,
                    origin=Origin.Center,
                    rotationAngle=fromDegrees(180 if rotated else 0),
                    tolerance=mm(1),
                    netRenamer=lambda i, name: f"Board_{i}-{name}",
                    inheritDrc=(n == 0),
                )
                placements.append(place(dx, dy, rotated))
                n += 1

    boards = [s.exterior() for s in panel.substrates]

    # 捨て板: 外枠の矩形から、基板 + 溝を抜いたもの。細すぎるかけらは捨てる
    mill = shapely.ops.unary_union([b.buffer(mm(GAP)) for b in boards])
    mx0, my0, mx1, my1 = mill.bounds
    outer = box(mx0 - mm(FRAME), my0 - mm(FRAME), mx1 + mm(FRAME), my1 + mm(FRAME))
    filler = outer.difference(mill).buffer(-mm(SLIVER)).buffer(mm(SLIVER))
    panel.appendSubstrate(filler)

    # タブとミシン目
    cuts = []
    problems = []
    tabs = []
    for bi, (to_panel, s) in enumerate(placements):
        for ti, ((tx, ty), (dx, dy), width) in enumerate(TABS):
            px, py = to_panel(tx, ty)
            ddx, ddy = s * dx, s * dy
            ex, ey = -ddy, ddx  # 辺の向き
            w, back, fwd = mm(width) / 2, mm(0.5), mm(GAP + 1.0)
            tab = Polygon([
                (px - ddx * back + ex * w, py - ddy * back + ey * w),
                (px + ddx * fwd + ex * w, py + ddy * fwd + ey * w),
                (px + ddx * fwd - ex * w, py + ddy * fwd - ey * w),
                (px - ddx * back - ex * w, py - ddy * back - ey * w),
            ])
            # 段の間のタブは、上下の基板が同じ位置に出すので1本にまとめる(穴が二重になる)
            if any(t.intersection(tab).area > 0.5 * tab.area for t in tabs):
                continue
            tabs.append(tab)
            # タブの先(溝の向こう側)が捨て板か別の基板に届いているか
            far = Polygon([
                (px + ddx * mm(GAP) + ex * w, py + ddy * mm(GAP) + ey * w),
                (px + ddx * fwd + ex * w, py + ddy * fwd + ey * w),
                (px + ddx * fwd - ex * w, py + ddy * fwd - ey * w),
                (px + ddx * mm(GAP) - ex * w, py + ddy * mm(GAP) - ey * w),
            ])
            reach = filler.intersection(far).area + sum(o.intersection(far).area for o in boards)
            if reach < far.area * 0.5:
                problems.append(f"board {bi} tab {ti}: 先が {reach / far.area:.0%} しか届かない")
            panel.appendSubstrate(tab)
            for b in boards:  # タブが触れる基板すべての縁にミシン目(隣の基板に渡すタブもある)
                edge = b.exterior.intersection(tab)
                for seg in getattr(edge, "geoms", [edge]):
                    if not isinstance(seg, LineString) or seg.length < mm(1):
                        continue
                    # parallel_offset は線の左へずらす。左が基板の内側になる向きにそろえる
                    probe_pt = seg.parallel_offset(mm(MB_OFFSET), "left").interpolate(0.5, normalized=True)
                    if not b.contains(probe_pt):
                        seg = LineString(list(seg.coords)[::-1])
                    cuts.append(seg)
    panel.makeMouseBites(cuts, mm(MB_DIA), mm(MB_SPACING), mm(MB_OFFSET), prolongation=0)

    # パネルが1枚につながっているか(浮いた捨て板のかけらは加工中に飛ぶ)
    pieces = getattr(panel.boardSubstrate.substrates, "geoms", [panel.boardSubstrate.substrates])
    if len(pieces) != 1:
        problems += [f"離れたかけら: {p.area / 1e12:.1f} mm² @ {p.centroid.x / 1e6:.1f},{p.centroid.y / 1e6:.1f}"
                     for p in pieces]
    for p in problems:
        print("NG:", p)

    panel.addText(
        f"RGB21 breakout x{n}", toKiCADPoint((mx0 + (mx1 - mx0) / 2, my1 + mm(FRAME / 2))),
        width=mm(1.5), height=mm(1.5), thickness=mm(0.2),
    )
    panel.inheritDesignSettings(probe)
    panel.inheritProperties(probe)
    panel.inheritCopperLayers(probe)
    # ゾーンを塗り直して、ミシン目の穴の周りから銅を引かせる
    panel.save(reconstructArcs=True, refillAllZones=True)
    w, h = (outer.bounds[2] - outer.bounds[0]) / 1e6, (outer.bounds[3] - outer.bounds[1]) / 1e6
    print(f"wrote {OUT.relative_to(HERE)}: {n} boards, {w:.1f} x {h:.1f} mm, {len(cuts)} mouse-bite lines")
    return 0


if __name__ == "__main__":
    sys.exit(main())
