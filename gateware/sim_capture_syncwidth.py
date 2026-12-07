#!/usr/bin/env python3
"""同期パルスの幅と位置の測定(Viewer のタイミングチャート)を検証(実機不要)。

ボードは同期の**位置**(エッジ)しか使っていないので、以前は幅を測っていなかった。
タイミングチャートで Sync と Back Porch を分けるために、次を足した:

  入力3  生HSYNC: Low/High の長さ・立ち下がり/立ち上がりの HSOUT からの位置
         生VSYNC: Low/High の長さ
  入力1・2 SOGOUT: 生HSYNC と同じもの + ブロードパルスの区間(垂直同期の幅)

確かめること:
  - 幅が入れた値どおり(Low が同期、High が残り)
  - 位置が HSOUT からの差どおり。**HSOUT より前に始まるパルスは負**で読める
    (SOGOUT は HSOUT より先に来る。TVP が HSOUT を作るのに時間が掛かるため)
  - 垂直同期の幅が、最初のブロードパルスの始まりから最後の終わりまで

Run:  python3 sim_capture_syncwidth.py
"""
import os
import sys

sys.path.insert(0, os.path.dirname(__file__))
from migen import *
from retrocastx_capture import TvpCapture

W = 8
H = 16
HS_TOTAL = 32          # 1ラインの pix クロック数(短くして回す)
VTOTAL = 80            # 測るのは VSOUT から 64 ライン目なので、それより長く
RAW_OFF = 4            # 生HSYNC は HSOUT の 4 クロック後から
RAW_HSW = 5
RAW_VSW_LINES = 3
SOG_OFF = -3           # SOGOUT は HSOUT の 3 クロック前から
SOG_HSW = 7
SOG_VTH = 20
BROAD_LOW = 26         # ブロードパルス(各ラインの頭から 26 クロック Low)
BROAD_LINES = 3


class _Pads:
    def __init__(self):
        self.r = Signal(8); self.g = Signal(8); self.b = Signal(8)
        self.hs = Signal(reset=1); self.vs = Signal(reset=1)
        self.hs_raw = Signal(reset=1); self.vs_raw = Signal(reset=1)
        self.sogout = Signal(reset=1)


class Wrap(Module):
    def __init__(self):
        self.clock_domains.cd_sys = ClockDomain()
        self.clock_domains.cd_pix = ClockDomain()
        self.pads = _Pads()
        self.submodules.cap = TvpCapture(
            self.pads, width=W, height=H, nface=8,
            vtotal=VTOTAL, vs_min_rows=VTOTAL - 2, vs_offset=0, hs_offset=0,
            vs_row_at_sync=0)


def levels(n, vsout=True):
    """クロック n の (hs, vs, hs_raw, vs_raw, sogout)。どれも負極性。
    vsout=False は TVP が VSOUT を出さない機種(PC-8801 の4線で実際にあった)"""
    x = n % HS_TOTAL
    l = (n // HS_TOTAL) % VTOTAL
    nxt = (l + 1) % VTOTAL
    hs = 0 if x == 0 else 1
    vs = 0 if (l == 0 and vsout) else 1
    hs_raw = 0 if 0 <= x - RAW_OFF < RAW_HSW else 1
    vs_raw = 0 if l < RAW_VSW_LINES else 1
    # SOGOUT: 垂直区間はブロードパルス、それ以外は HSOUT の 3 クロック前から
    broad = l < BROAD_LINES and x < BROAD_LOW
    # 次のラインの同期が、このラインの終わり(x = 32-3 = 29)から始まる
    head = x >= HS_TOTAL + SOG_OFF and (nxt >= BROAD_LINES or nxt == 0)
    tail = x < SOG_HSW + SOG_OFF and l >= BROAD_LINES
    sog = 0 if (broad or head or tail) else 1
    return hs, vs, hs_raw, vs_raw, sog


def run(vsout=True):
    dut = Wrap()
    p = dut.pads
    cap = dut.cap
    got = {}

    def tb():
        yield cap.cfg_hs_total.eq(HS_TOTAL)
        yield cap.cfg_sog_vth.eq(SOG_VTH)
        for n in range(HS_TOTAL * VTOTAL * 3):
            hs, vs, hr, vr, sg = levels(n, vsout)
            yield p.hs.eq(hs)
            yield p.vs.eq(vs)
            yield p.hs_raw.eq(hr)
            yield p.vs_raw.eq(vr)
            yield p.sogout.eq(sg)
            yield
        for k in ("stat_raw_hs_len", "stat_raw_hs_pos", "stat_raw_vs_lo",
                  "stat_raw_vs_hi", "stat_sog_hs_len", "stat_sog_hs_pos",
                  "stat_sog_vsw"):
            got[k] = yield getattr(cap, k)

    run_simulation(dut, tb(), clocks={"sys": 10, "pix": 10})
    return got


def s16(v):
    return v - 0x10000 if v & 0x8000 else v


def main():
    r = run()
    ok = []

    def check(name, cond, detail=""):
        print("%s %s%s" % ("PASS" if cond else "FAIL", name,
                           "" if cond else "  <- " + detail))
        ok.append(cond)

    for k, v in r.items():
        print("  %-16s = 0x%08x" % (k, v))

    lo, hi = r["stat_raw_hs_len"] & 0xFFFF, r["stat_raw_hs_len"] >> 16
    check("生HSYNC の幅(Low)", lo == RAW_HSW, "Low=%d 期待 %d" % (lo, RAW_HSW))
    check("生HSYNC の残り(High)", hi == HS_TOTAL - RAW_HSW, "High=%d" % hi)
    fall, rise = s16(r["stat_raw_hs_pos"] & 0xFFFF), s16(r["stat_raw_hs_pos"] >> 16)
    check("生HSYNC の始まりは HSOUT の 4 クロック後", fall == RAW_OFF, "立ち下がり %d" % fall)
    check("生HSYNC の終わり", rise == RAW_OFF + RAW_HSW, "立ち上がり %d" % rise)

    vlo, vhi = r["stat_raw_vs_lo"], r["stat_raw_vs_hi"]
    check("生VSYNC の幅(Low)", vlo == RAW_VSW_LINES * HS_TOTAL,
          "Low=%d 期待 %d" % (vlo, RAW_VSW_LINES * HS_TOTAL))
    check("生VSYNC の残り(High)", vhi == (VTOTAL - RAW_VSW_LINES) * HS_TOTAL, "High=%d" % vhi)

    lo, hi = r["stat_sog_hs_len"] & 0xFFFF, r["stat_sog_hs_len"] >> 16
    check("SOGOUT の H 幅(Low)", lo == SOG_HSW, "Low=%d 期待 %d" % (lo, SOG_HSW))
    check("SOGOUT の残り(High)", hi == HS_TOTAL - SOG_HSW, "High=%d" % hi)
    fall = s16(r["stat_sog_hs_pos"] & 0xFFFF)
    # 測るラインの頭より前(前のラインの終わり)に始まるので、負で読めること。
    # ラッチは次の HSOUT なので、そのラインの終わりに始まった次のパルスの
    # 位置(HS_TOTAL - 3)が入ることもある。受信側は htotal/2 を超えたら引く
    fall_n = fall - HS_TOTAL if fall > HS_TOTAL // 2 else fall
    check("SOGOUT は HSOUT の 3 クロック前から(負で読める)", fall_n == SOG_OFF,
          "立ち下がり %d(折り返し後 %d)" % (fall, fall_n))

    # 最初のブロードパルスは前のラインの x=29 から(その前の H 同期とつながる)、
    # 最後は 2 ライン後の x=26 まで
    expect = -SOG_OFF + (BROAD_LINES - 1) * HS_TOTAL + BROAD_LOW
    v = r["stat_sog_vsw"]
    check("SOGOUT の垂直同期の幅(ブロードパルスの区間)", abs(v - expect) <= 2,
          "%d 期待 %d" % (v, expect))

    # ★**VSOUT が来なくても H を測れること。** 取り込みの行は自走で回るので、
    #   その行 64 で測る(VSOUT から数えると止まる)
    r2 = run(vsout=False)
    lo, hi = r2["stat_raw_hs_len"] & 0xFFFF, r2["stat_raw_hs_len"] >> 16
    check("VSOUT が無くても生HSYNC の幅を測る", (lo, hi) == (RAW_HSW, HS_TOTAL - RAW_HSW),
          "Low=%d High=%d" % (lo, hi))
    lo = r2["stat_sog_hs_len"] & 0xFFFF
    check("VSOUT が無くても SOGOUT の幅を測る", lo == SOG_HSW, "Low=%d" % lo)

    print("\n%d/%d PASS" % (sum(ok), len(ok)))
    return 0 if all(ok) else 1


if __name__ == "__main__":
    raise SystemExit(main())
