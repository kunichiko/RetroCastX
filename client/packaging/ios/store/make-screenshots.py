#!/usr/bin/env python3
"""App Store に載せる画像を作る。

raw/ のアプリの画面(シミュレータの iPhone 6.9インチ / iPad 13インチで、デモを
映して撮ったもの)に見出しと説明を付け、screenshots/ に規定の寸法で書き出す。
App Store は透過のある画像を受け付けないので、JPEG で出す。

    python3 client/packaging/ios/store/make-screenshots.py

要るもの: Google Chrome、sips(macOS)、Google Fonts を読むためのネット接続
"""
import pathlib
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = pathlib.Path(__file__).resolve().parent
PHOTO = HERE.parents[3] / "docs/manual/img/fig01-retrocastx.jpg"
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
# 書き出す寸法(px)。App Store Connect の iPhone 6.9インチ / iPad 13インチ。
# iPhone は 6.3インチの枠にも入れるので、同じ絵を縮めたものも出す(比はほぼ同じ)
SIZES = {"iphone": (1320, 2868), "ipad": (2064, 2752)}
IPHONE_63 = (1206, 2622)

# (見出し, 説明, 画面)。画面が None なら基板の写真
PAGES = [
    ("あのレトロ機の<br>画面を、{dev}で。",
     "アナログRGBやコンポジットの映像を<br>LAN 経由で受けて表示します", "video"),
    ("専用ボードに<br>つなぐだけ。",
     "映像と音声を LAN に送る<br>RetroCast X ボードが別途必要です", None),
    ("機種に合わせて、<br>きれいに。",
     "入力と機種を選んでスキャン。<br>音量も映り方も、ここで調整", "panel"),
    ("ボードが無くても、<br>デモで試せる。",
     "端末の中で作ったテスト映像と音で、<br>操作をひととおり確かめられます", "video2"),
]

CSS = """
*{box-sizing:border-box;margin:0}
body{width:%(w)dpx;height:%(h)dpx;overflow:hidden;background:#050906;color:#a8c4b0;
 font-family:'Noto Sans JP',sans-serif;display:flex;flex-direction:column;align-items:center;
 padding:%(pad)dpx %(pad)dpx 0;text-align:center}
body::before{content:"";position:absolute;inset:0;background:
 repeating-linear-gradient(to bottom,rgba(255,255,255,.028) 0 2px,transparent 2px 8px)}
.tag{font:%(tag)dpx/1 'VT323',monospace;letter-spacing:.08em;color:#6bff9a}
h1{font:400 %(h1)dpx/1.25 'DotGothic16',sans-serif;color:#6bff9a;
 text-shadow:0 0 44px #6bff9a55;margin:%(gap)dpx 0}
p{font-size:%(p)dpx;line-height:1.6}
.dev{margin-top:%(gap2)dpx;border:4px solid #3b3f43;background:#17191b;padding:%(bz)dpx;
 border-radius:%(rad)dpx;box-shadow:0 0 220px #6bff9a44;width:%(dw)dpx}
.dev img{display:block;width:100%%;border-radius:%(irad)dpx}
.photo{margin-top:%(gap2)dpx;width:100%%;border-radius:36px;border:4px solid #2c4635;
 box-shadow:0 0 220px #6bff9a44;display:block}
.flow{margin-top:%(gap2)dpx;font-size:%(p)dpx;color:#d6eadb;line-height:2;font-weight:700}
.flow b{color:#6bff9a}
"""


def page_html(dev, i):
    w, h = SIZES[dev]
    title, text, screen = PAGES[i]
    big = dev == "ipad"
    css = CSS % dict(w=w, h=h, pad=130 if big else 100, tag=64 if big else 60,
                     h1=136 if big else 124, gap=44, gap2=90 if big else 84,
                     p=56 if big else 48, bz=30 if big else 24, rad=80 if big else 150,
                     irad=54 if big else 126, dw=1500 if big else 960)
    if screen:
        src = (HERE / f"raw/{dev}-{screen}.png").as_uri()
        body = f'<div class="dev"><img src="{src}"></div>'
    else:
        body = (f'<img class="photo" src="{PHOTO.as_uri()}"><div class="flow">レトロPC・ゲーム機<br>'
                f'<b>↓ 映像・音声ケーブル</b><br>RetroCast X ボード<br><b>↓ LAN</b><br>'
                f'{"iPad" if big else "iPhone"}</div>')
    title = title.format(dev="iPad" if big else "iPhone")
    return (f'<!doctype html><html lang="ja"><meta charset="utf-8">'
            f'<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DotGothic16'
            f'&family=Noto+Sans+JP:wght@400;700&family=VT323&display=block"><style>{css}</style>'
            f'<body><div class="tag">&gt; RETROCAST X_</div><h1>{title}</h1><p>{text}</p>{body}</body></html>')


def render(job):
    dev, i = job
    w, h = SIZES[dev]
    out = HERE / f"screenshots/{dev}-{i + 1}.jpg"
    with tempfile.TemporaryDirectory() as t:
        t = pathlib.Path(t)
        (t / "p.html").write_text(page_html(dev, i), encoding="utf-8")
        subprocess.run([CHROME, "--headless", "--hide-scrollbars", "--force-device-scale-factor=1",
                        f"--user-data-dir={t}/c", f"--window-size={w},{h}", "--virtual-time-budget=8000",
                        f"--screenshot={t}/p.png", (t / "p.html").as_uri()],
                       check=True, capture_output=True, timeout=50)
        subprocess.run(["sips", "-s", "format", "jpeg", "-s", "formatOptions", "62" if dev == "ipad" else "92",
                        str(t / "p.png"), "--out", str(out)], check=True, capture_output=True)
        if dev == "iphone":
            sw, sh = IPHONE_63
            subprocess.run(["sips", "-z", str(sh), str(sw), "-s", "format", "jpeg", "-s", "formatOptions",
                            "92", str(t / "p.png"), "--out", str(HERE / f"screenshots/iphone63-{i + 1}.jpg")],
                           check=True, capture_output=True)
    return out


if __name__ == "__main__":
    (HERE / "screenshots").mkdir(exist_ok=True)
    jobs = [(d, i) for d in SIZES for i in range(len(PAGES))]
    with ThreadPoolExecutor(3) as ex:
        for o in ex.map(render, jobs):
            print(o)
