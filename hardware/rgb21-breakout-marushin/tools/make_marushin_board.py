#!/usr/bin/env python3
"""マル信 MRS-671J 向け2枚分割基板の KiCad PCB を生成する。

基板ごとに独立したKiCadプロジェクトに分ける(2026-12-24 くにちこ決定。
KiCadは1 board file = 1 PCBが基本で、1ファイルに2外形を置くと
基板間ネット(R/G/GND同名)のラッツネストが残るため):
  board-a/rgb21_breakout_marushin_a.kicad_pcb (奇数列 1..21)
  board-b/rgb21_breakout_marushin_b.kicad_pcb (偶数列 2..20)
各フォルダに .kicad_pro と fp-lib-table(共有ライブラリは
${KIPRJMOD}/../rgb21_breakout_marushin.pretty を相対参照)を置く。
生成時は内部座標でA(100,100)/B(152,100)と離して配線・検証し、
書き出し時にBをAと同じ原点へ平行移動するので、両基板とも
同じ相対座標系でヘッダ位置が一致する。
外形は元の rgb21-breakout の三角形(斜めのカードエッジ辺・右の縦辺・
ケーブル溝の張り出し・底辺)を、マル信シェル内幅45.6mm実測と縦約30mm
写真推測に合わせ45.0x30.0mmの外接矩形へ縮小した形。両基板は同じ
相対座標系で、ピンヘッダ J4A/J4B は相対位置が一致するので重ねて連結できる。
ミニDIN8芯線パッドはコネクターパッドと同じ面(くにちこ指摘で反転):
基板Aはコネクター奇数列=B.CuなのでDIN1-4もB.Cu(裏面)、
基板Bはコネクター偶数列=F.CuなのでDIN5-8もF.Cu(表面)。DIN1-8は右のケーブルタブから入るケーブルに
真正面を向くよう、斜め並びをやめてケーブル方向(水平)に垂直な
垂直一列(x=29.5一定、ピッチ2.54mm、パッド長辺3.0mmをケーブル方向)に配置。
外形は写真から読んだ狭いシェル(底辺が長く右壁が短い・ケーブル出口に
段差/切欠き・奥行きは内幅45.6mmの約0.57倍)に合わせ45.0x26.0mmへ縮小
(奥行き26mmとタブ高さは写真推測、実測は内幅45.6mmのみ)。
R(15)/G(19)は奇数列=基板Aからヘッダ経由で
基板BのDIN8/7へ、B(20)は偶数列=基板B内でDIN6へ直結。
  J4: 1=R, 2=GND, 3=G (2.54mmピッチ1列3端子、信号方向はA->B)
FGは旧ヘッダ位置(33.0,10.54)、タイラップはタブ内、どちらも基板A。
ヘッダはくにちこ指定で左下へ移動しDIN列左下(x=22.5,y=16.8/19.34/21.88)。
FGはピン21(B.Cu)からJ3へ同面B.Cuで直接接続(ビア・F.Cu経由なし)。他の偶数ピンは未接続パッドのみ。
カードエッジパッド 2.0x6.0mm、奇数=B.Cu / 偶数=F.Cu(既存踏襲)。
パッド自体も元基板どおり30度回転し、長辺を斜辺に垂直へ向ける
(フットプリント回転だけではKiCad上でパッドが垂直になるため、
pad の at にも角度30を明記。パッド中心は配線端点T(pin,3.3)と一致)。
板厚は general thickness 1.0(発注時にも1.0mm指定)。

実行: python3 tools/make_marushin_board.py
生成後に接続グラフと同層交差の簡易検証を行い、結果を表示する。
KiCadでのDRC・実物合わせは未実施(READMEの未確定点参照)。
"""
import math
import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT_A = ROOT / "board-a" / "rgb21_breakout_marushin_a.kicad_pcb"
OUT_B = ROOT / "board-b" / "rgb21_breakout_marushin_b.kicad_pcb"

W, D = 45.0, 26.0          # 外形外接矩形(シェル内幅45.6以内 x 奥行き約26写真推測)
A = (100.0, 100.0)         # 基板A 外接矩形左上
B = (152.0, 100.0)         # 基板B 外接矩形左上(間隔7mm)
PITCH_HALF = 1.905
PAD_W, PAD_L, EDGE_GAP = 2.0, 6.0, 0.3
# 配置はカードエッジ沿い u / 基板内側へ v の局所座標で書く。
# 元基板はカードエッジが-30度斜め。T()で元の外形を45x30へ縮小した
# 絶対座標へ写す(x方向 45/50.5、y方向 30/30.25 の非一様縮小、仮置き)。
# ヘッダ/DIN/FG/タイラップは絶対相対座標(右ケーブルタブ基準)
HDR_X = 22.5           # くにちこ指定でさらに左下へ(旧25.0/15.5〜、DIN列左下)
HDR_Y = [16.8, 19.34, 21.88]   # J4 1=R, 2=GND, 3=G (垂直一列、カードパッド回避)
DIN_X = 29.5                   # DIN1-8共通x(ケーブルに垂直な一列)
DIN_Y = [14.19, 16.73, 19.27, 21.81]  # 1-4(A B.Cu=コネクター同面)/5-8(B F.Cu=同面)ピッチ2.54
FG_POS = (33.0, 10.54)         # ヘッダ移動で空いた旧ヘッダ位置(シールド)
TIE_POS = (42.3, 18.4)
# 元外形を45x26へ縮小した多角形(相対座標)。写真の狭いシェルに合わせ
# 奥行きとケーブルタブ高さ(14.8..22.1)を詰めた仮置き
# ケーブル溝(y16.9..19.93、x36.1まで)は元基板と同様に外形の切り欠きとして
# 多角形に組み込む。Edge.Cutsに開いた線として別に引くと外形が閉じず
# KiCadが malformed outline になる(2026-12-24 DRCで確認)。
OUTLINE = [(0.0, 18.46), (33.2, 0.0), (35.7, 4.25), (36.1, 5.55),
           (36.1, 14.82), (45.0, 14.82), (45.0, 16.9), (36.1, 16.9),
           (36.1, 19.93), (45.0, 19.93), (45.0, 22.1), (36.1, 22.1),
           (33.4, 26.0), (7.0, 26.0), (3.2, 23.83)]


def T(org, u_, v_):
    """局所(u=カードエッジ沿い, v=内側) -> 絶対座標。"""
    return (org[0] + (u_ * 0.8660254 + v_ * 0.5) * (45.0 / 50.5),
            org[1] + 18.46 + (-u_ * 0.5 + v_ * 0.8660254) * (26.0 / 30.25))

NETS = {0: "", 1: "AUDIO_L", 2: "AUDIO_R", 3: "B", 4: "CSYNC",
        5: "FG", 6: "G", 7: "GND", 8: "R"}
NET_ID = {v: k for k, v in NETS.items()}
# RGB21ピン -> ネット(既存結線踏襲。無いピンは未接続)
PIN_NET = {1: "AUDIO_L", 3: "GND", 4: "GND", 5: "AUDIO_R", 7: "GND",
           8: "GND", 9: "CSYNC", 13: "GND", 14: "GND", 15: "R",
           17: "GND", 18: "GND", 19: "G", 20: "B", 21: "FG"}
DIN_SIDE = {1: "B", 2: "B", 3: "B", 4: "B",  # 基板Aコネクター(B.Cu)と同面
            5: "F", 6: "F", 7: "F", 8: "F"}  # 基板Bコネクター(F.Cu)と同面
DIN_NET = {1: "AUDIO_R", 2: "AUDIO_L", 3: "CSYNC", 4: "GND",
           5: None, 6: "B", 7: "G", 8: "R"}

segments = []   # (x1,y1,x2,y2,width,layer,net)
vias = []       # (x,y,net)
pads_abs = []   # (x,y,net,label) 検証用
card_pad_angles = []  # カードエッジパッド角度(検証用、全て30のはず)


def pin_x(n):
    return W / 2 - 19.05 + (n - 1) * PITCH_HALF


def seg(org, x1, y1, x2, y2, layer, net, width=0.35):
    ax, ay = T(org, x1, y1); bx, by = T(org, x2, y2)
    segments.append((ax, ay, bx, by, width, layer, net))


def via(org, x, y, net):
    ax, ay = T(org, x, y)
    vias.append((ax, ay, net))


def seg_abs(org, x1, y1, x2, y2, layer, net, width=0.35):
    segments.append((org[0] + x1, org[1] + y1, org[0] + x2, org[1] + y2,
                     width, layer, net))


def via_abs(org, x, y, net):
    vias.append((org[0] + x, org[1] + y, net))


def route_signal_a(pin, din_idx, channel_y):
    """基板A: 奇数パッド(B.Cu) -> ビア -> F.Cu -> ビア -> B.Cuチャネル
    -> B.Cu斜め -> DIN1-4(B.Cu、コネクターと同面、垂直一列)"""
    net = PIN_NET[pin]
    px = pin_x(pin)
    seg(A, px, 3.3, px, 6.9, "B.Cu", net)
    via(A, px, 6.9, net)
    seg(A, px, 6.9, px, channel_y, "F.Cu", net)
    via(A, px, channel_y, net)
    u_end = (26.0 / (45.0 / 50.5) - 0.5 * channel_y) / 0.8660254
    seg(A, px, channel_y, u_end, channel_y, "B.Cu", net)
    ex, ey = T(A, u_end, channel_y)
    segments.append((ex, ey, A[0] + DIN_X, A[1] + DIN_Y[din_idx],
                     0.35, "B.Cu", net))


def build_routes():
    # 基板A DIN1-4(裏面B.Cu=コネクター同面、垂直一列): チャネル順をDIN順に合わせ交差回避
    route_signal_a(5, 0, 8.4)     # AUDIO_R -> DIN1
    route_signal_a(1, 1, 9.0)     # AUDIO_L -> DIN2
    route_signal_a(9, 2, 9.6)     # CSYNC   -> DIN3
    # 基板A R -> ヘッダ1: ビア -> F.Cu斜め -> DIN列左のヘッダ
    seg(A, pin_x(15), 3.3, pin_x(15), 6.9, "B.Cu", "R")
    via(A, pin_x(15), 6.9, "R")
    rx, ry = T(A, pin_x(15), 6.9)
    segments.append((rx, ry, A[0] + HDR_X, A[1] + HDR_Y[0], 0.35, "F.Cu", "R"))
    # 基板A G -> ヘッダ2: B.Cuスタブはv6.9まで(FGのB.Cu直接配線と
    # 交差しないため) -> ビア -> F.Cuでv12.7チャネルへ
    # (DIN1-3へのB.Cu斜めと交差しないようチャネルはF.Cuへ逃がす)
    seg(A, pin_x(19), 3.3, pin_x(19), 6.9, "B.Cu", "G")
    via(A, pin_x(19), 6.9, "G")
    seg(A, pin_x(19), 6.9, pin_x(19), 12.7, "F.Cu", "G")
    gu = (HDR_X / (45.0 / 50.5) - 0.5 * 12.7) / 0.8660254
    seg(A, pin_x(19), 12.7, gu, 12.7, "F.Cu", "G")
    gx, gy = T(A, gu, 12.7)
    segments.append((gx, gy, A[0] + HDR_X, A[1] + HDR_Y[1], 0.35, "F.Cu", "G"))
    # 基板A GNDバス(B.Cu v7.9): 奇数GND 3,7,13,17。pin17からビアで
    # F.Cu v11.5チャネルへ(DIN1-3のB.Cu斜めと交差回避)しヘッダ3へ
    for n in (3, 7, 13, 17):
        seg(A, pin_x(n), 3.3, pin_x(n), 7.9, "B.Cu", "GND")
    seg(A, pin_x(3), 7.9, pin_x(17), 7.9, "B.Cu", "GND", 0.5)
    seg(A, pin_x(17), 7.9, pin_x(17), 11.5, "B.Cu", "GND")
    via(A, pin_x(17), 11.5, "GND")
    nu = (21.0 / (45.0 / 50.5) - 0.5 * 11.5) / 0.8660254
    seg(A, pin_x(17), 11.5, nu, 11.5, "F.Cu", "GND")
    nx, ny = T(A, nu, 11.5)
    segments.append((nx, ny, A[0] + 21.0, A[1] + HDR_Y[2], 0.35, "F.Cu", "GND"))
    seg_abs(A, 21.0, HDR_Y[2], HDR_X, HDR_Y[2], "F.Cu", "GND")
    # DIN4 GND(基板A裏面B.Cu) -> 左へ -> 下がってヘッダ3
    seg_abs(A, DIN_X, DIN_Y[3], HDR_X, DIN_Y[3], "B.Cu", "GND")
    seg_abs(A, HDR_X, DIN_Y[3], HDR_X, HDR_Y[2], "B.Cu", "GND")
    # FG: ピン21(B.Cu) -> J3へ同面B.Cuで直接接続(くにちこ指摘。
    # スルーホールJ3なので赤F.Cu経由・ビアは不要)
    fx, fy = T(A, pin_x(21), 3.3)
    segments.append((fx, fy, A[0] + FG_POS[0], A[1] + FG_POS[1], 0.35, "B.Cu", "FG"))
    # 基板B DIN5-8(表面F.Cu=コネクター同面、垂直一列): DIN5=未接続、DIN6=B、DIN7=G、DIN8=R
    # B: ピン20(F.Cu、基板B内で完結) -> F.Cu右チャネル -> DIN6(F.Cu)
    seg(B, pin_x(20), 3.3, pin_x(20), 6.9, "F.Cu", "B")
    bx, by = T(B, pin_x(20), 6.9)
    segments.append((bx, by, B[0] + 35.0, B[1] + 8.5, 0.35, "F.Cu", "B"))
    seg_abs(B, 35.0, 8.5, 35.0, DIN_Y[1], "F.Cu", "B")
    seg_abs(B, 35.0, DIN_Y[1], DIN_X, DIN_Y[1], "F.Cu", "B")
    # R: ヘッダ1 -> F.Cu斜め -> DIN8(F.Cu)
    seg_abs(B, HDR_X, HDR_Y[0], DIN_X, DIN_Y[3], "F.Cu", "R")
    # G: ヘッダ2 -> B.Cu斜め(RのF.Cu斜めと交差回避) -> ビア -> F.Cu -> DIN7
    seg_abs(B, HDR_X, HDR_Y[1], 32.0, DIN_Y[2], "B.Cu", "G")
    via_abs(B, 32.0, DIN_Y[2], "G")
    seg_abs(B, 32.0, DIN_Y[2], DIN_X, DIN_Y[2], "F.Cu", "G")
    # 基板B GND: 偶数GND 4,8,14はバス(F.Cu v7.9)、18はスタブ先から。
    # どちらもビアでB.Cuへ落とし、左チャネルx=21.0 -> 底辺 -> ヘッダ3
    for n in (4, 8, 14, 18):
        seg(B, pin_x(n), 3.3, pin_x(n), 7.9, "F.Cu", "GND")
    seg(B, pin_x(4), 7.9, pin_x(14), 7.9, "F.Cu", "GND", 0.5)
    via(B, pin_x(14), 7.9, "GND")
    ex, ey = T(B, pin_x(14), 7.9)
    segments.append((ex, ey, B[0] + 21.0, ey, 0.35, "B.Cu", "GND"))
    via(B, pin_x(18), 7.9, "GND")
    ex2, ey2 = T(B, pin_x(18), 7.9)
    segments.append((ex2, ey2, B[0] + 21.0, ey2, 0.35, "B.Cu", "GND"))
    seg_abs(B, 21.0, ey2 - B[1], 21.0, 24.5, "B.Cu", "GND")
    seg_abs(B, 21.0, 24.5, HDR_X, 24.5, "B.Cu", "GND")
    seg_abs(B, HDR_X, 24.5, HDR_X, HDR_Y[2], "B.Cu", "GND")


# ---------- KiCad S式生成 ----------
def u():
    return str(uuid.uuid4())


def net_ref(net):
    return f' (net {NET_ID[net]} "{net}")' if net else ""


def footprint(name, ref, org, rx, ry, descr, attr, body, rot=0, absolute=False):
    x, y = (org[0] + rx, org[1] + ry) if absolute else T(org, rx, ry)
    at = f"{x:.3f} {y:.3f}" + (f" {rot}" if rot else "")
    # カードエッジは元基板どおり文字も30度(他は水平のまま)
    trot = rot if name.startswith("RGB21_CardEdge") else 0
    return (f'\t(footprint "rgb21_breakout_marushin:{name}"\n'
            f'\t\t(layer "F.Cu")\n\t\t(uuid "{u()}")\n'
            f'\t\t(at {at})\n\t\t(descr "{descr}")\n'
            f'\t\t(attr {attr})\n'
            f'\t\t(property "Reference" "{ref}" (at 0 -2.5 {trot}) (layer "F.SilkS") '
            f'(uuid "{u()}") (effects (font (size 1 1) (thickness 0.15))))\n'
            f'\t\t(property "Value" "{name}" (at 0 2.5 {trot}) (layer "F.Fab") '
            f'(uuid "{u()}") (effects (font (size 1 1) (thickness 0.15))))\n'
            + body + "\t)\n")


def card_local(n, v=3.3):
    """ピンn・内側vの点を、原点T(W/2,0)・回転30度のフットプリント
    ローカル座標へ正確に写す。KiCadの30度回転はローカルx軸を
    (cos30,-sin30)、y軸を(sin30,cos30)へ写すので、その逆変換。
    これでパッド中心が配線端点T(pin_x(n),3.3)と一致する。"""
    ox, oy = T((0.0, 0.0), W / 2, 0)
    px, py = T((0.0, 0.0), pin_x(n), v)
    dx, dy = px - ox, py - oy
    c, s = math.cos(math.radians(30)), math.sin(math.radians(30))
    return (c * dx - s * dy, s * dx + c * dy)


def card_edge(org, pins, side):
    body = ""
    for n in pins:
        lx, ly = card_local(n)
        net = PIN_NET.get(n)
        # pad の at にも角度30を明記する。無いとKiCad上でパッド形状が
        # 垂直のままになる(元基板は (at x y 30))。長辺は斜辺に垂直。
        body += (f'\t\t(pad "{n}" smd rect (at {lx:.3f} {ly:.3f} 30) '
                 f'(size {PAD_W} {PAD_L}) (layers "{side}.Cu" "{side}.Mask")'
                 f'{net_ref(net)} (uuid "{u()}"))\n')
        card_pad_angles.append(30)
        pads_abs.append((*T(org, pin_x(n), 3.3), net, f"pin{n}"))
    silk = "B.SilkS" if side == "B" else "F.SilkS"
    mir = " (justify mirror)" if side == "B" else ""
    for n in (pins[0], pins[-1]):
        lx, ly = card_local(n, v=7.1)
        body += (f'\t\t(fp_text user "{n}" (at {lx:.3f} {ly:.3f} 30) '
                 f'(layer "{silk}") (uuid "{u()}") '
                 f'(effects (font (size 0.8 0.8) (thickness 0.12)){mir}))\n')
    return body


def header_fp(org, label):
    body = ""
    nets = ["R", "GND", "G"]
    for i, (hy, net) in enumerate(zip(HDR_Y, nets), 1):
        body += (f'		(pad "{i}" thru_hole circle (at 0 {hy - HDR_Y[0]:.3f}) '
                 f'(size 1.7 1.7) (drill 1.0) (layers "*.Cu" "*.Mask")'
                 f'{net_ref(net)} (uuid "{u()}"))\n')
        pads_abs.append((org[0] + HDR_X, org[1] + hy, net, f"{label}.{i}"))
    body += (f'		(fp_text user "R GND G" (at -2.6 2.54 90) '
             f'(layer "F.SilkS") (uuid "{u()}") '
             f'(effects (font (size 0.8 0.8) (thickness 0.12))))\n')
    return body


def din_fp(org, pins, side):
    """ミニDIN8芯線パッド。右ケーブルに真正面: x一定の垂直一列、
    パッド長辺3.0mmをケーブル方向(水平)、幅1.6mm、ピッチ2.54mm。
    基板A: 1-4をB.Cu(コネクター同面) / 基板B: 5-8をF.Cu(同面)。原点は相対(DIN_X, DIN_Y[0])。"""
    body = ""
    for pin in pins:
        ly = DIN_Y[(pin - 1) % 4] - DIN_Y[0]
        net = DIN_NET[pin]
        body += (f'		(pad "{pin}" smd rect (at 0 {ly:.3f}) (size 3 1.6) '
                 f'(layers "{side}.Cu" "{side}.Mask"){net_ref(net)} '
                 f'(uuid "{u()}"))\n')
        pads_abs.append((org[0] + DIN_X, org[1] + DIN_Y[(pin - 1) % 4],
                         net, f"DIN{pin}"))
        silk = "F.SilkS" if side == "F" else "B.SilkS"
        mir = " (justify mirror)" if side == "B" else ""
        body += (f'		(fp_text user "{pin}" (at -2.7 {ly:.3f} 0) '
                 f'(layer "{silk}") (uuid "{u()}") '
                 f'(effects (font (size 0.8 0.8) (thickness 0.12)){mir}))\n')
    return body


def gr_rect(org):
    """元三角形外形を45x30へ縮小した多角形(ケーブル溝の張り出し付き)。"""
    out = ""
    pts = OUTLINE + OUTLINE[:1]
    for (x1, y1), (x2, y2) in zip(pts, pts[1:]):
        out += (f'\t(gr_line (start {org[0] + x1:.3f} {org[1] + y1:.3f}) '
                f'(end {org[0] + x2:.3f} {org[1] + y2:.3f}) '
                f'(stroke (width 0.05) (type solid)) '
                f'(layer "Edge.Cuts") (uuid "{u()}"))\n')
    return out


def gr_text(org, rx, ry, text, layer="F.SilkS"):
    return (f'\t(gr_text "{text}" (at {org[0] + rx} {org[1] + ry} 0) '
            f'(layer "{layer}") (uuid "{u()}") '
            f'(effects (font (size 1.2 1.2) (thickness 0.18))))\n')


HEADER = """(kicad_pcb
\t(version 20241229)
\t(generator "make_marushin_board")
\t(generator_version "9.0")
\t(general
\t\t(thickness 1.0)
\t\t(legacy_teardrops no)
\t)
\t(paper "A4")
\t(layers
\t\t(0 "F.Cu" signal)
\t\t(2 "B.Cu" signal)
\t\t(9 "F.Adhes" user "F.Adhesive")
\t\t(11 "B.Adhes" user "B.Adhesive")
\t\t(13 "F.Paste" user)
\t\t(15 "B.Paste" user)
\t\t(5 "F.SilkS" user "F.Silkscreen")
\t\t(7 "B.SilkS" user "B.Silkscreen")
\t\t(1 "F.Mask" user)
\t\t(3 "B.Mask" user)
\t\t(17 "Dwgs.User" user "User.Drawings")
\t\t(19 "Cmts.User" user "User.Comments")
\t\t(21 "Eco1.User" user "User.Eco1")
\t\t(23 "Eco2.User" user "User.Eco2")
\t\t(25 "Edge.Cuts" user)
\t\t(27 "Margin" user)
\t\t(31 "F.CrtYd" user "F.Courtyard")
\t\t(29 "B.CrtYd" user "B.Courtyard")
\t\t(35 "F.Fab" user)
\t\t(33 "B.Fab" user)
\t)
\t(setup
\t\t(pad_to_mask_clearance 0)
\t\t(allow_soldermask_bridges_in_footprints no)
\t\t(tenting front back)
\t)
"""


def main():
    build_routes()
    # フットプリント生成は pads_abs(検証用)にも記録する。
    # A側はそのまま、B側は内部原点Bで生成して配置座標をA原点へ移す。
    def shift_b(text):
        # footprint の (at x y [rot]) のうち配置行(タブ2つ)だけを -52mm
        def repl(m):
            x = float(m.group(1)) - (B[0] - A[0])
            return f"\t\t(at {x:.3f} {m.group(2)}{m.group(3) or ''})"
        return re.sub(r"\t\t\(at ([\d.]+) ([\d.]+)( \d+)?\)", repl, text)

    fg_body = (f'\t\t(pad "1" thru_hole circle (at 0 0) (size 2.0 2.0) '
               f'(drill 1.0) (layers "*.Cu" "*.Mask"){net_ref("FG")} '
               f'(uuid "{u()}"))\n')
    pads_abs.append((A[0] + FG_POS[0], A[1] + FG_POS[1], "FG", "J3"))
    # pad角度90必須: 無いと穴が縦向きのまま爪を切断する
    tie_body = "".join(
        f'\t\t(pad "" np_thru_hole oval (at {dx} 0 90) (size 1.3 3.2) '
        f'(drill oval 1.3 3.2) (layers "*.Cu" "*.Mask") (uuid "{u()}"))\n'
        for dx in (-2.4, 2.4))
    fps_a = [
        footprint("RGB21_CardEdge_Odd", "J1A", A, W / 2, 0,
                  "Marushin MRS-671J odd row, pads on B.Cu", "smd",
                  card_edge(A, list(range(1, 22, 2)), "B"), rot=30),
        footprint("MiniDin8_WirePads_A", "J2A", A, DIN_X, DIN_Y[0],
                  "mini-DIN8 1-4 B.Cu same side as connector, vertical row", "smd",
                  din_fp(A, [1, 2, 3, 4], "B"), absolute=True),
        footprint("FG_WirePad", "J3", A, FG_POS[0], FG_POS[1],
                  "shield braid pad at former header position", "through_hole",
                  fg_body, absolute=True),
        footprint("CableTie_Slots", "H1", A, TIE_POS[0], TIE_POS[1],
                  "cable tie slots in cable tab", "board_only exclude_from_pos_files exclude_from_bom",
                  tie_body, rot=90, absolute=True),
        footprint("PinHeader_1x3", "J4A", A, HDR_X, HDR_Y[0],
                  "link A->B: R,GND,G", "through_hole",
                  header_fp(A, "J4A"), absolute=True),
    ]
    fps_b = [shift_b(t) for t in [
        footprint("RGB21_CardEdge_Even", "J1B", B, W / 2, 0,
                  "Marushin MRS-671J even row, pads on F.Cu", "smd",
                  card_edge(B, list(range(2, 21, 2)), "F"), rot=30),
        footprint("MiniDin8_WirePads_B", "J2B", B, DIN_X, DIN_Y[0],
                  "mini-DIN8 5-8 F.Cu same side as connector, vertical row", "smd",
                  din_fp(B, [5, 6, 7, 8], "F"), absolute=True),
        footprint("PinHeader_1x3", "J4B", B, HDR_X, HDR_Y[0],
                  "link A->B: R,GND,G", "through_hole",
                  header_fp(B, "J4B"), absolute=True),
    ]]

    def write_board(path, label, fps):
        # 内部座標でA側 x<148.5 / B側 x>=148.5。BはA原点へ平行移動。
        is_b = label == "B"
        dx = -(B[0] - A[0]) if is_b else 0.0
        def mine(x):
            return (x >= (A[0] + B[0]) / 2 + 22.5) == is_b
        out = [HEADER]
        for i, name in NETS.items():
            out.append(f'\t(net {i} "{name}")\n')
        out.append(gr_rect(A))
        out.append(gr_text(A, 14, 24.5,
                           "A odd DIN1-4 B" if label == "A" else "B even DIN5-8 F"))
        out.extend(fps)
        nseg = nvia = 0
        for x1, y1, x2, y2, w, layer, net in segments:
            if not mine((x1 + x2) / 2):
                continue
            nseg += 1
            out.append(f'\t(segment (start {x1 + dx:.3f} {y1:.3f}) '
                       f'(end {x2 + dx:.3f} {y2:.3f}) '
                       f'(width {w}) (layer "{layer}") (net {NET_ID[net]}) '
                       f'(uuid "{u()}"))\n')
        for x, y, net in vias:
            if not mine(x):
                continue
            nvia += 1
            out.append(f'\t(via (at {x + dx:.3f} {y:.3f}) (size 0.8) (drill 0.4) '
                       f'(layers "F.Cu" "B.Cu") (net {NET_ID[net]}) (uuid "{u()}"))\n')
        out.append(")\n")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(out))
        print(f"wrote {path} segments={nseg} vias={nvia}")

    write_board(OUT_A, "A", fps_a)
    write_board(OUT_B, "B", fps_b)
    verify()
    make_preview()


def make_preview():
    """preview.png を生成(赤=F.Cu / 青=B.Cu)。PILが無ければスキップ。"""
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        print("preview skipped (no PIL)")
        return
    sc = 9
    def X(x): return (x - 98) * sc + 12
    def Y(y): return (y - 98) * sc + 30
    img = Image.new("RGB", (940, 340), "white")
    d = ImageDraw.Draw(img, "RGBA")
    for org, label in ((A, "A odd  DIN1-4 B.Cu"), (B, "B even  DIN5-8 F.Cu")):
        poly = [(X(org[0] + x), Y(org[1] + y)) for x, y in OUTLINE]
        d.polygon(poly, fill=(210, 235, 215, 255), outline="black", width=2)
        d.text((X(org[0] + 3), Y(org[1] + 24.6)), label, fill="black")
    for org, pins, col in ((A, range(1, 22, 2), (30, 30, 200)),
                           (B, range(2, 21, 2), (200, 30, 30))):
        for n in pins:
            # 30度回転した2.0x6.0パッド(長辺は斜辺に垂直)を実形状で描く
            cx, cy = T(org, pin_x(n), 3.3)
            ax = (math.cos(math.radians(30)), -math.sin(math.radians(30)))
            bx = (math.sin(math.radians(30)), math.cos(math.radians(30)))
            corners = [(X(cx + sx * PAD_W / 2 * ax[0] + sy * PAD_L / 2 * bx[0]),
                        Y(cy + sx * PAD_W / 2 * ax[1] + sy * PAD_L / 2 * bx[1]))
                       for sx, sy in ((-1, -1), (1, -1), (1, 1), (-1, 1))]
            d.polygon(corners, fill=col + (110,), outline=col)
    for x1, y1, x2, y2, w, layer, net in segments:
        col = (220, 40, 40, 200) if layer == "F.Cu" else (40, 60, 220, 200)
        d.line([X(x1), Y(y1), X(x2), Y(y2)], fill=col, width=max(2, int(w * sc)))
    for x, y, net in vias:
        d.ellipse([X(x) - 3, Y(y) - 3, X(x) + 3, Y(y) + 3],
                  fill="white", outline="black")
    for org, pins, col in ((A, [1, 2, 3, 4], (40, 60, 220)),
                           (B, [5, 6, 7, 8], (220, 40, 40))):
        for pin in pins:  # DIN垂直一列(ケーブル正面)、パッド3.0x1.6
            cx, cy = org[0] + DIN_X, org[1] + DIN_Y[(pin - 1) % 4]
            d.rectangle([X(cx - 1.75), Y(cy - 1.0), X(cx + 1.75), Y(cy + 1.0)],
                        fill=col + (130,), outline=col)
            d.text((X(cx) - 26, Y(cy) - 5), str(pin), fill="black")
        # ケーブル方向の矢印(右タブからDIN列へ)
        ay = Y(org[1] + 18.4)
        d.line([X(org[0] + 44.5), ay, X(org[0] + 32.0), ay], fill="black", width=2)
        d.polygon([(X(org[0] + 32.0), ay), (X(org[0] + 33.2), ay - 5),
                   (X(org[0] + 33.2), ay + 5)], fill="black")
        d.text((X(org[0] + 39.5), ay - 22), "cable", fill="black")
    for org in (A, B):
        for i, hy in enumerate(HDR_Y):
            cx, cy = org[0] + HDR_X, org[1] + hy
            d.ellipse([X(cx) - 6, Y(cy) - 6, X(cx) + 6, Y(cy) + 6],
                      fill=(255, 200, 0, 170), outline="black")
            d.text((X(cx) + 8, Y(cy) - 5), ["R", "GND", "G"][i], fill="black")
    fx, fy = A[0] + FG_POS[0], A[1] + FG_POS[1]
    d.ellipse([X(fx) - 8, Y(fy) - 8, X(fx) + 8, Y(fy) + 8],
              outline="black", width=2)
    d.text((X(fx) - 4, Y(fy) + 10), "FG", fill="black")
    d.text((12, 8), "Marushin narrow triangle 45x26mm (shell inner 45.6 measured, depth ~26 est.)",
           fill="black")
    d.text((12, 315), "red=F.Cu  blue=B.Cu  J4(1x3): R/GND/G  A->B", fill="black")
    img.save(ROOT / "preview.png")
    img.save(ROOT / "preview-din-front.png")  # キャッシュ回避用の別名
    img.save(ROOT / "preview-header-left-fg.png")
    img.save(ROOT / "preview-din-same-face.png")
    img.save(ROOT / "preview-fg-direct-header-left-down.png")
    img.save(ROOT / "preview-cardedge-30deg.png")  # 今回修正の別名
    print(f"wrote {ROOT / 'preview.png'} and preview-cardedge-30deg.png")


# ---------- 簡易検証 ----------
def _seg_intersect(p1, p2, p3, p4):
    def orient(a, b, c):
        v = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
        return 0 if abs(v) < 1e-9 else (1 if v > 0 else -1)
    def on(a, b, c):  # b on ac (collinear)
        return min(a[0], c[0]) - 1e-9 <= b[0] <= max(a[0], c[0]) + 1e-9 and \
               min(a[1], c[1]) - 1e-9 <= b[1] <= max(a[1], c[1]) + 1e-9
    o1, o2, o3, o4 = orient(p1, p2, p3), orient(p1, p2, p4), \
        orient(p3, p4, p1), orient(p3, p4, p2)
    if o1 != o2 and o3 != o4:
        return True
    return (o1 == 0 and on(p1, p3, p2)) or (o2 == 0 and on(p1, p4, p2)) or \
           (o3 == 0 and on(p3, p1, p4)) or (o4 == 0 and on(p3, p2, p4))


def verify():
    # 同層・異ネット交差(中心線)
    bad = []
    for i, s in enumerate(segments):
        for t in segments[i + 1:]:
            if s[5] == t[5] and s[6] != t[6] and \
               _seg_intersect(s[:2], s[2:4], t[:2], t[2:4]):
                bad.append((s, t))
    print(f"same-layer diff-net crossings: {len(bad)}")
    for s, t in bad:
        print("  CROSS", s, t)
    # 接続グラフ: 端点/パッド/ビアの一致で union-find(ヘッダ同士は連結扱い)
    parent = {}
    def find(x):
        parent.setdefault(x, x)
        while parent[x] != x:
            parent[x] = parent[parent[x]]; x = parent[x]
        return x
    def union(a, b):
        parent[find(a)] = find(b)
    def pt(x, y):
        return (round(x, 3), round(y, 3))
    for x1, y1, x2, y2, w, layer, net in segments:
        union(pt(x1, y1), pt(x2, y2))
    for i, s in enumerate(segments):  # T字接続(同ネット交点)
        for t in segments[i + 1:]:
            if s[6] == t[6] and _seg_intersect(s[:2], s[2:4], t[:2], t[2:4]):
                union(pt(s[0], s[1]), pt(t[0], t[1]))
    # セグメント上にあるパッド/ビア/端点を接続
    nodes = [pt(x, y) for x, y, n, l in pads_abs if n] + \
            [pt(x, y) for x, y, n in vias]
    for x1, y1, x2, y2, w, layer, net in segments:
        for nx, ny in nodes:
            if _seg_intersect((x1, y1), (x2, y2), (nx, ny), (nx, ny)):
                union(pt(x1, y1), (nx, ny))
    for hy in HDR_Y:  # J4A-J4B はピンヘッダで連結
        union(pt(A[0] + HDR_X, A[1] + hy), pt(B[0] + HDR_X, B[1] + hy))
    din = [(l, x, y) for x, y, n, l in pads_abs if l.startswith("DIN")]
    print("DIN pads:", [(l, round(x, 1), round(y, 1)) for l, x, y in din])
    assert len({round(x - (A[0] if i < 4 else B[0]), 3)
                for i, (l, x, y) in enumerate(din)}) == 1, "DIN x not constant"
    assert DIN_SIDE == {**{p: "B" for p in range(1, 5)},
                        **{p: "F" for p in range(5, 9)}}
    print("DIN side: 1-4=B.Cu (same as A connector), 5-8=F.Cu (same as B connector)")
    print("DIN row: x constant (vertical, facing cable), pitch",
          [round(DIN_Y[i + 1] - DIN_Y[i], 2) for i in range(3)])
    assert card_pad_angles == [30] * 21, card_pad_angles
    print("card-edge pads: 21 pads, all angle 30 (long side perpendicular to slant)")
    by_net = {}
    for x, y, net, label in pads_abs:
        if net:
            by_net.setdefault(net, []).append((label, find(pt(x, y))))
    ok = True
    for net, items in sorted(by_net.items()):
        groups = {g for _, g in items}
        print(f"net {net}: pads={[l for l, _ in items]} groups={len(groups)}")
        ok &= len(groups) == 1
    # 外形内チェック(パッド中心、三角形多角形)
    def in_poly(x, y, org):
        px, py = x - org[0], y - org[1]
        inside = False
        pts = OUTLINE
        for (x1, y1), (x2, y2) in zip(pts, pts[1:] + pts[:1]):
            if (y1 > py) != (y2 > py) and \
               px < (x2 - x1) * (py - y1) / (y2 - y1) + x1:
                inside = not inside
        return inside
    for x, y, net, label in pads_abs:
        if not (in_poly(x, y, A) or in_poly(x, y, B)):
            print("  OUT OF BOARD", label, round(x, 2), round(y, 2)); ok = False
    print("VERIFY", "OK" if ok and not bad else "FAIL")


if __name__ == "__main__":
    main()
