#!/usr/bin/env python3
"""録画した動画のコマの重複・抜けを数える。

    retrocastx-devsim --headless --counter --input rgb15=x68000:0
    retrocastx-viewer --record out.mov --headless 30 --audio 0
    python3 client/tools/count_frames.py out.mov

devsim が絵に入れたフレームの番号(devsim/src/pattern.rs の counter)を全コマから
読み、番号の進み方と、動画に書かれた時刻の進み方を突き合わせる。合図の音が
入っていれば、絵とのずれも出す。ffmpeg が要る。
"""
import array
import collections
import json
import statistics
import subprocess
import sys


def probe(path):
    out = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
         "stream=width,height,codec_name,pix_fmt:frame=pts_time", "-of", "json", path],
        check=True, capture_output=True).stdout
    j = json.loads(out)
    return j["streams"][0], [float(f["pts_time"]) for f in j["frames"]]


def rows(path, w):
    """升の上の段と下の段から2行ずつ。絵は管面の中央、高さ 90% にある"""
    vf = ("split[a][b];[a]crop=iw:2:0:ih*0.454[a];[b]crop=iw:2:0:ih*0.544[b];"
          "[a][b]vstack,format=gray")
    p = subprocess.Popen(["ffmpeg", "-v", "error", "-i", path, "-vf", vf, "-fps_mode",
                          "passthrough", "-enc_time_base", "1:1000000", "-f", "rawvideo", "-"], stdout=subprocess.PIPE)
    while len(b := p.stdout.read(w * 4)) == w * 4:
        yield b[:w], b[2 * w:3 * w]
    if p.wait():
        sys.exit("ffmpeg が失敗しました")


def bits(row):
    lit = [i for i, v in enumerate(row) if v > 128]
    if not lit:
        return None
    x0, cell = lit[0], (lit[-1] + 1 - lit[0]) / 18
    n = 0
    for i in range(1, 17):
        n = n * 2 + (row[int(x0 + (i + 0.5) * cell)] > 128)
    return n


def number(up, down):
    """番号。黒いコマは None、2つのフレームが混ざっていれば -1"""
    a, b = bits(up), bits(down)
    if a is None and b is None:
        return None
    return a if a is not None and b is not None and a ^ b == 0xFFFF else -1


RATE = 48_000
# devsim/src/engine.rs の BEEP_EVERY と beep_pcm(1kHz の cos で始まる)
BEEP_EVERY = 64


def beeps(path):
    """合図の音が始まった時刻[秒]。動画の 0 秒から数える"""
    # 音声の途中の抜けや先頭のずれも、時刻どおりに並べてから読む
    raw = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", path, "-map", "0:a:0", "-af", "aresample=async=1:first_pts=0",
         "-ac", "1", "-ar", str(RATE), "-f", "s16le", "-"], capture_output=True).stdout
    pcm = array.array("h", raw)
    out, quiet = [], RATE
    for i, v in enumerate(pcm):
        if abs(v) > 6000:
            if quiet > RATE // 10:
                out.append(i / RATE)
            quiet = 0
        else:
            quiet += 1
    return out


def sound(path, nums, pts):
    """絵と音のずれ。合図は「番号のフレームを画面の半分まで送った瞬間」なので、
    そのコマを映している時間の真ん中と比べる"""
    marks = [(t + u) / 2 for n, t, u in zip(nums, pts, pts[1:]) if n not in (None, -1) and n % BEEP_EVERY == 0]
    heard = beeps(path)
    if not heard:
        print("音: 合図の音が入っていません")
        return
    late, alone = [], 0
    for m in marks:
        b = min(heard, key=lambda b: abs(b - m))
        if abs(b - m) < 0.4:
            late.append(((b - m) * 1000, m))
        else:
            alone += 1
    ms = [v for v, _ in late]
    print(f"音の遅れ(絵に対して) 中央値 {statistics.median(ms):+.2f}  最小 {min(ms):+.2f}  最大 {max(ms):+.2f} ms"
          f"  合図 {len(ms)} 回(音の無い合図 {alone})")
    k = max(1, len(ms) // 4)
    print(f"  前の1/4 {statistics.mean(ms[:k]):+.2f}  後の1/4 {statistics.mean(ms[-k:]):+.2f} ms")


def main(path):
    st, pts = probe(path)
    nums = [number(u, d) for u, d in rows(path, st["width"])]
    print(f"{st['codec_name']} {st['pix_fmt']} {st['width']}x{st['height']}  "
          f"{len(nums)} コマ  {pts[-1]:.3f} 秒")
    if len(nums) != len(pts):
        sys.exit(f"コマ数と時刻の数が合いません({len(nums)} / {len(pts)})")
    dup = gap = back = 0
    gaps, step = [], []
    for (a, ta), (b, tb) in zip(zip(nums, pts), list(zip(nums, pts))[1:]):
        if a in (None, -1) or b in (None, -1):
            continue
        d = (b - a) & 0xFFFF
        if d == 0:
            dup += 1
        elif d >= 0x8000:
            back += 1
        elif d > 1:
            gap += d - 1
            gaps.append((round(ta, 3), d - 1))
        else:
            step.append((tb - ta) * 1000)
    print(f"重複 {dup}  抜け {gap}  逆順 {back}  混ざり {nums.count(-1)}  黒 {nums.count(None)}")
    if gaps:
        print("  抜けた所(秒, 枚数):", gaps[:10])
    # 黒を挟んだ区間ごとに、番号1つあたりの時刻の進みを出す
    runs, cur = [], []
    for n, t in zip(nums, pts):
        if n in (None, -1):
            if cur:
                runs.append(cur)
            cur = []
        else:
            cur.append((n, t))
    if cur:
        runs.append(cur)
    for r in runs:
        if len(r) > 30:
            # 番号は 16bit(55Hz なら約20分で1周)なので、1コマずつ足す
            n = sum((b[0] - a[0]) & 0xFFFF for a, b in zip(r, r[1:]))
            print(f"  {r[0][1]:7.3f}〜{r[-1][1]:7.3f} 秒: {len(r)} コマ  {n / (r[-1][1] - r[0][1]):.4f} Hz")
    if step:
        print(f"コマの間隔 中央値 {statistics.median(step):.3f}  最小 {min(step):.3f}  最大 {max(step):.3f} ms")
        top = collections.Counter(round(s) for s in step).most_common(4)
        print("  分布(ms: コマ数)", ", ".join(f"{k}: {v}" for k, v in sorted(top)))
    sound(path, nums, pts)
    return dup + gap + back + nums.count(-1)


if __name__ == "__main__":
    sys.exit(1 if main(sys.argv[1]) else 0)
