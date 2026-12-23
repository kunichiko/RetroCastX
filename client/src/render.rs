//! 表示の共通描画(GPU)。
//!
//! 通常モードとフルスクリーンで見え方が食い違わないよう、切り出し・管面への
//! 引き伸ばし・回転・補間を1つのシェーダにまとめる。両モードともこれを使う。
//!
//! 考え方は実際のCRTと同じ:
//!   1. 受け取った絵から有効映像を切り出す
//!   2. それを「管面」(縦横比だけが決まった長方形)いっぱいに引き伸ばす
//!      → 512x256 でも 768x512 でも同じ管面に映る。CRTの偏向がやっていること
//!   3. 管面をウィンドウ/画面に収める(余った側は黒)
//!
//! 補間は sharp-bilinear を既定にしている。非整数倍で拡大すると、ニアレストでは
//! ドットの幅が不揃いになり(512→3840なら7.5倍で7pxと8pxが混ざる)、バイリニア
//! では全体がぼやける。sharp-bilinear はドットの内部をそのまま保ち、境目だけを
//! 出力1画素分で繋ぐので、どちらの欠点も出ない。

use eframe::wgpu;

/// 補間方式
pub const FILTER_NEAREST: u32 = 0;
pub const FILTER_LINEAR: u32 = 1;
pub const FILTER_SHARP: u32 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// 回転 0/1/2/3 = 時計回りに 0/90/180/270 度
    pub rotate: u32,
    /// 管面の縦横比 (幅/高さ)。0 なら表示する時間窓の比をそのまま使う
    pub tube: f32,
    pub filter: u32,
    /// 1ライン当たりのサンプル数(= pll_divide)。0 なら幾何計算をやめて全体表示
    pub htotal: u32,
    /// バッファ先頭サンプルが、HSYNCから何サンプル後か
    pub hs_offset: u32,
    /// 1フレーム当たりのライン数
    /// 1VSYNC周期に入る半ラインスロット数。**整数ではなく実数で持つ。**
    ///
    /// ★インターレースは 262.5 ライン/フィールドなので、ボードが測る vtotal は
    ///   262 と 263 を**交互に**返すのが正常。その瞬間値を幾何に使うと縦の
    ///   スケールがフレームごとに 0.38% 変わり、絵が上下に震える(実機で
    ///   「横線の縦位置がフレームごとに動いて二重線に見える」形で出た)。
    ///   呼び出し側で平滑した値を入れること。
    pub vtotal: f32,
    /// バッファ先頭行が、VSYNCから何行後か
    pub vbp: u32,
    /// 管面が映す時間窓。ラインとフレームに対する割合 [h0, h1, v0, v1]
    /// time_based=false のときだけ使う(旧方式)。
    pub window: [f32; 4],
    /// 水平同期周波数[Hz]。0 なら時間ベースの計算をやめる
    pub fh_hz: u32,
    /// 有効映像のサンプル数/ライン数。管面の中心を決めるのに使う
    pub hactive: u32,
    pub vactive: u32,
    /// 管面プロファイル(モニタの帯域ごとのプリセット)。
    ///
    /// 3モードディスプレイの偏向は「1HSYNC周期でブラウン管の左右をちょうど掃引する」
    /// ように周波数ごとに速度が切り替わる。だから管面の横幅は 1/fH そのもので、
    /// 掃引時間は自由パラメータではない。縦も同様に 1VSYNC周期が管面の高さになる。
    ///
    /// プロファイルが持つのは「その周期のうち実際に管面へ出る割合」と「位置」だけ。
    /// 1.0 なら周期全体(帰線期間まで)が見える。実際のCRTは帰線の間ビームが戻るので
    /// 少し小さい値(0.85〜0.95)が現実に近いが、既定は何も切れない 1.0 にしてある。
    pub h_size: f32,
    pub h_pos: f32,
    pub v_size: f32,
    pub v_pos: f32,
    /// 実測した有効映像の外接矩形[サンプル/ライン]。管面の中心と、縦の連動に使う。
    /// MODEの hactive はゲートウェアのラインバッファの幅(定数 2048)で有効映像の
    /// 幅ではないため(docs/protocol-v0.md の MODE の注記)、
    /// 実測値が要る。0 のときは中心を0.5とみなす
    pub act_x: u32,
    pub act_y: u32,
    pub act_w: u32,
    pub act_h: u32,
    /// 時間ベースで管面を決める(false なら window の割合をそのまま使う)
    pub time_based: bool,
    /// 絵が 512 ドットの復元(1ドット 1.5 サンプル、dots512.rs)なら
    /// [組の左端, 1ドット目の代表サンプル]。バッファの幅は 1104 のままなので、
    /// ドットを同じ幅で並べるのはシェーダの仕事
    pub dots512: Option<[f32; 2]>,
}

impl Params {
    /// 管面が映す時間窓を、ラインとフレームに対する割合で返す。
    ///
    /// 3モードディスプレイの偏向は「1HSYNC周期でブラウン管の左右をちょうど掃引する」
    /// ように周波数ごとに速度が切り替わる。よって管面の横幅は 1/fH そのもので、
    /// 縦は 1VSYNC周期。ここで返す割合は「その周期のどこからどこまでが管面に
    /// 出るか」で、モニタ固有かつモードに依らない。
    ///
    /// pll_divide を変えても絵が動かないのが要点。サンプル k の位置は
    /// (hs_offset + k)/htotal で、htotal = pll_divide、k も pll_divide に比例して
    /// 増えるので時間としては同じ場所を指す。ただし hs_offset はサンプル単位
    /// なので、pll_divide を変えたら同じ比で動かす必要がある(Viewer側で行う)。
    pub fn effective_window(&self) -> [f32; 4] {
        if !self.time_based || self.htotal == 0 || self.vtotal <= 0.0 {
            return self.window;
        }
        // 管面は「1周期のうち h_size の割合」を映す。位置は周期の中心からのずれ。
        // pll_divide を変えても htotal と k が同じ比で動くので絵は動かない
        // (hs_offset もサンプル単位なので、pll_divide に追従させる必要がある。
        //  それはViewer側で送るときに行う)。
        let hs = self.h_size.clamp(0.05, 4.0);
        let vs = self.v_size.clamp(0.05, 4.0);
        // 位置の値は「絵をどちらへ動かすか」を表す。管面の中心を動かすと絵は逆へ
        // 動くので符号を反転する(スライダーを右へ→絵が右へ、下へ→絵が下へ)。
        let ch = 0.5 - self.h_pos;
        let cv = 0.5 - self.v_pos;
        [ch - hs * 0.5, ch + hs * 0.5, cv - vs * 0.5, cv + vs * 0.5]
    }
}

/// 測定した vtotal(スロット数)を幾何用に平滑する。
///
/// ★**瞬間値をそのまま使ってはいけない。** インターレースは 262.5 ライン/
///   フィールドなので、ボードが測る vtotal は 262 と 263 を**交互に**返すのが
///   正常。これを幾何に入れると縦のスケールがフレームごとに 0.38% 変わり、
///   絵が上下に震える。実機では「横線の縦位置がフレームごとに動いて二重線に
///   見える」形で出た。**片フィールド表示にしても残った**ので、織り込みでは
///   なく幾何側だと切り分けられた。
///
/// `reset` はモードが変わったとき。追従を待つと一瞬絵が伸びるので即座に飛ばす。
/// 大きく外れた値(8スロット超)も同様に飛ばす。
///
/// ★**時定数は時間で決める。フレーム数で決めてはいけない。**
///
///   最初は毎描画フレームで `cur += (raw - cur) * 0.1` としていたが、これでは
///   平均されない。`raw` の出どころは MODE パケットで、届くのは**1秒に1〜2回**。
///   一方この関数は描画のたび(60Hz)に呼ばれるので、同じ `raw` に対して0.5秒ほどで
///   収束しきってしまう。つまり 260 と 261 を平均するのではなく、MODEが来るたびに
///   新しい値へ**追従**していた。
///
///   実機の症状(2026-09-03、X68000 15kHz インターレース): 数秒に1回、縦に数ピクセル
///   伸び縮みする。MODEの vtotal は 260 と 261 をほぼ半々(31:28)で返していて、
///   2スロット = 0.38% が 848行に対して約3ピクセルにあたる。
///
///   `dt` を受けて `alpha = 1 - exp(-dt/TAU)` にすれば、呼ばれる頻度に依らず
///   時定数どおりになる。TAU=3秒なら1Hzで交互に来る2スロットの揺れは
///   0.3スロット(0.06%、1ピクセル未満)まで落ちる。
const VTOTAL_TAU_S: f32 = 3.0;

pub fn smooth_vtotal(cur: f32, raw: f32, reset: bool, dt_s: f32) -> f32 {
    if !(raw > 0.0) {
        return cur;
    }
    if reset || (raw - cur).abs() > 8.0 {
        return raw;
    }
    // dt が異常(初回・スリープ復帰・巨大な停止)でも 0..1 に収まる
    let alpha = 1.0 - (-dt_s.clamp(0.0, 10.0) / VTOTAL_TAU_S).exp();
    cur + (raw - cur) * alpha
}

impl Default for Params {
    fn default() -> Self {
        Self {
            rotate: 0, tube: 0.0, filter: FILTER_SHARP,
            htotal: 0, hs_offset: 0, vtotal: 0.0, vbp: 0,
            window: [0.22, 0.94, 0.07, 0.98],
            fh_hz: 0, hactive: 0, vactive: 0,
            h_size: 1.0, h_pos: 0.0, v_size: 1.0, v_pos: 0.0,
            act_x: 0, act_y: 0, act_w: 0, act_h: 0,
            time_based: true,
            dots512: None,
        }
    }
}

/// 管面に映る範囲をバッファの座標で返す [左端x, 幅, 上端y, 高さ]。
///
/// ★**シェーダと計測帯の目盛りが同じ値を使う。** 別々に計算すると、目盛りが
///   絵とずれる(以前は目盛りをバッファの画素数から作っていて、H位置や V幅を
///   回しても動かなかった)。
pub fn shown_range(p: &Params, tex_w: u32, tex_h: u32) -> [f32; 4] {
    let geom = p.htotal > 0 && p.vtotal > 0.0;
    if !geom {
        // 幾何が使えないときは、バッファ全体がちょうど窓になる
        return [0.0, tex_w.max(1) as f32, 0.0, tex_h.max(1) as f32];
    }
    let (ht, vt) = (p.htotal as f32, p.vtotal);
    let w = p.effective_window();
    [w[0] * ht - p.hs_offset as f32, (w[1] - w[0]) * ht,
     w[2] * vt - p.vbp as f32, (w[3] - w[2]) * vt]
}

/// 管面の画面上の 横・縦 に並ぶバッファ座標の (始点, 終点)。回転はシェーダと同じ向き。
///
/// 90°/270° では横と縦が入れ替わり、片方は逆向きに並ぶ。
pub fn screen_axes(range: [f32; 4], rotate: u32) -> [(f32, f32); 2] {
    let x = (range[0], range[0] + range[1]);
    let y = (range[2], range[2] + range[3]);
    let rev = |a: (f32, f32)| (a.1, a.0);
    match rotate % 4 {
        0 => [x, y],
        1 => [rev(y), x],
        2 => [rev(x), rev(y)],
        _ => [y, rev(x)],
    }
}

/// 管面の縦横比(幅/高さ。回転前)。
///
/// ★**シェーダと画面の枠(管面の矩形・配信窓)は必ずこれで揃える。** 以前は枠の側が
///   「そのまま」のときテクスチャの画素数の比を使っていた。テクスチャの幅は
///   htotal に絞ってある(assembler.rs の want_w)ので、X68000 の 31kHz では
///   1104×1136 ≒ 1:1 になり、シェーダが 4:3 で描く絵の周りに正方形の管面が出た。
/// 管面は物理的な形なので、時間ベースのときは指定が無ければ 4:3 にする(時間窓の比を
/// 使うとモードごとに管面の形が変わってしまう)。時間ベースでなければ、映している
/// 範囲(`shown_range`)の比
pub fn tube_aspect(p: &Params, tex_w: u32, tex_h: u32) -> f32 {
    let geom = p.htotal > 0 && p.vtotal > 0.0;
    if p.tube > 0.0 {
        p.tube
    } else if p.time_based && geom {
        4.0 / 3.0
    } else {
        let r = shown_range(p, tex_w, tex_h);
        r[1] / r[3].max(1.0)
    }
}

/// シェーダへ渡す値。16バイト境界に合わせて4つのvec4にまとめる。
///
/// 幾何は時間で決まる。バッファのサンプルkはラインの (hs_offset + k)/htotal の
/// 位置にあり、これは映像の内容に一切依存しない。管面はラインの中の時間窓を
/// 映すので、その窓とこの対応から、どのサンプルが画面のどこに来るかが決まる。
fn uniforms(p: &Params, tex_w: u32, tex_h: u32, dst_w: f32, dst_h: f32) -> [u8; 64] {
    let (tw, th) = (tex_w.max(1) as f32, tex_h.max(1) as f32);
    // htotal/vtotal が無い(MODE未受信など)ときはバッファ全体をそのまま出す
    let [left, span_x, top, span_y] = shown_range(p, tex_w, tex_h);
    let aspect = tube_aspect(p, tex_w, tex_h);
    let (fw, fh) = if p.rotate % 2 == 1 { (1.0, aspect) } else { (aspect, 1.0) };
    let sc = (dst_w / fw).min(dst_h / fh);
    let (draw_w, draw_h) = (fw * sc, fh * sc);
    let (kx, ky) = (dst_w / draw_w.max(1e-6), dst_h / draw_h.max(1e-6));
    // sharp-bilinear 用: 1サンプルが出力何画素に拡大されるか
    let (su, sv) = if p.rotate % 2 == 1 {
        (draw_h / span_x.max(1e-6), draw_w / span_y.max(1e-6))
    } else {
        (draw_w / span_x.max(1e-6), draw_h / span_y.max(1e-6))
    };
    let vals: [f32; 16] = [
        kx, ky, p.rotate as f32, p.filter as f32,
        left, span_x, top, span_y,
        su.max(1e-6), sv.max(1e-6), tw, th,
        if p.dots512.is_some() { 1.0 } else { 0.0 },
        p.dots512.map_or(0.0, |g| g[0]), p.dots512.map_or(0.0, |g| g[1]), 0.0,
    ];
    let mut buf = [0u8; 64];
    for (i, v) in vals.iter().enumerate() {
        buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_ne_bytes());
    }
    buf
}

pub const SHADER: &str = r#"
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

// a: kx, ky, rotate, filter
// b: 管面の左端に来るサンプル番号 x, その幅[サンプル] y, 同 上端の行 z, 高さ w
// c: 1サンプルあたりの出力画素数 u, v / テクスチャ寸法 w, h
// d: 512ドットの復元か x, 組の左端[サンプル] y, 1ドット目の代表サンプル z
struct U { a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<f32> };
@group(0) @binding(2) var<uniform> u: U;

struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex fn vs(@builtin(vertex_index) i: u32) -> VOut {
    var p = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    var out: VOut;
    out.pos = vec4<f32>(p[i], 0.0, 1.0);
    out.uv = vec2<f32>((p[i].x + 1.0) * 0.5, 1.0 - (p[i].y + 1.0) * 0.5);
    return out;
}

// 512ドットの復元: 3サンプルの組に2ドット。ドット番号 k の代表サンプルの u 座標
fn dot_u(k: f32) -> f32 {
    let g = floor(k * 0.5);
    return (u.d.z + g * 3.0 + (k - g * 2.0) + 0.5) / u.c.z;
}

@fragment fn fs(in: VOut) -> @location(0) vec4<f32> {
    // 描画先の中で、管面が占める部分だけを使う。外側は黒(letterbox/pillarbox)
    let e = vec2<f32>(0.5, 0.5) + (in.uv - vec2<f32>(0.5, 0.5)) * u.a.xy;
    if (e.x < 0.0 || e.x > 1.0 || e.y < 0.0 || e.y > 1.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    // 回転(管面座標 → 切り出した絵の座標)
    var q: vec2<f32>;
    let r = u.a.z;
    if (r < 0.5) {
        q = e;
    } else if (r < 1.5) {
        q = vec2<f32>(e.y, 1.0 - e.x);
    } else if (r < 2.5) {
        q = vec2<f32>(1.0 - e.x, 1.0 - e.y);
    } else {
        q = vec2<f32>(1.0 - e.y, e.x);
    }

    let tex = u.c.zw;
    // 管面の座標 → バッファ内のサンプル座標(時間で決まる。内容に依存しない)
    let texel0 = vec2<f32>(u.b.x + q.x * u.b.y, u.b.z + q.y * u.b.w);
    // 取り込み窓の外は情報が無いので黒
    if (texel0.x < 0.0 || texel0.x > tex.x || texel0.y < 0.0 || texel0.y > tex.y) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let uv0 = texel0 / tex;
    let mode = u.a.w;

    if (u.d.x > 0.5) {
        // 横はドット単位(1ドット 1.5 サンプル)、縦はサンプル単位で下の3つと同じ補間をする
        let q2 = vec2<f32>((texel0.x - u.d.y) / 1.5, texel0.y);
        let b2 = floor(q2);
        var p2 = q2;
        if (mode < 0.5) {
            p2 = b2 + vec2<f32>(0.5, 0.5);
        } else if (mode >= 1.5) {
            let s2 = max(vec2<f32>(u.c.x * 1.5, u.c.y), vec2<f32>(1.0, 1.0));
            let r2 = vec2<f32>(0.5, 0.5) - vec2<f32>(0.5, 0.5) / s2;
            let d2 = q2 - b2 - vec2<f32>(0.5, 0.5);
            p2 = b2 + (d2 - clamp(d2, -r2, r2)) * s2 + vec2<f32>(0.5, 0.5);
        }
        // 隣り合うドットの代表サンプルは等間隔に並ばないので、2つ読んで自分で混ぜる
        let k = floor(p2.x - 0.5);
        let v = p2.y / tex.y;
        return mix(textureSampleLevel(t, samp, vec2<f32>(dot_u(k), v), 0.0),
                   textureSampleLevel(t, samp, vec2<f32>(dot_u(k + 1.0), v), 0.0),
                   p2.x - 0.5 - k);
    }

    if (mode < 0.5) {
        // ニアレスト: テクセル中心へ吸着させてから線形サンプラで拾う
        let c = (floor(uv0 * tex) + vec2<f32>(0.5, 0.5)) / tex;
        return textureSample(t, samp, c);
    }
    if (mode < 1.5) {
        return textureSample(t, samp, uv0);
    }
    // sharp-bilinear: テクセルの内部はそのまま、境目だけ出力1画素分で繋ぐ。
    // 非整数倍でもドット幅が不揃いにならず、かつ全体がぼやけない。
    let texel = uv0 * tex;
    let base = floor(texel);
    let frac = texel - base;
    let scale = max(u.c.xy, vec2<f32>(1.0, 1.0));
    let range = vec2<f32>(0.5, 0.5) - vec2<f32>(0.5, 0.5) / scale;
    let dist = frac - vec2<f32>(0.5, 0.5);
    let f = (dist - clamp(dist, -range, range)) * scale + vec2<f32>(0.5, 0.5);
    return textureSample(t, samp, (base + f) / tex);
}
"#;

/// パイプラインとサンプラ。テクスチャは呼び出し側が持つ。
pub struct Pipeline {
    pub pipeline: wgpu::RenderPipeline,
    pub layout: wgpu::BindGroupLayout,
    pub sampler: wgpu::Sampler,
}

impl Pipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("retrocastx-blit"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("retrocastx-blit"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("retrocastx-blit"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        // 補間はシェーダ側で決めるので、サンプラは線形で固定する
        // (ニアレストもテクセル中心へ吸着させて実現している)
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        Self { pipeline, layout, sampler }
    }

    pub fn write_uniforms(
        &self, queue: &wgpu::Queue, buf: &wgpu::Buffer,
        p: &Params, tex_w: u32, tex_h: u32, dst_w: f32, dst_h: f32,
    ) {
        queue.write_buffer(buf, 0, &uniforms(p, tex_w, tex_h, dst_w, dst_h));
    }

    pub fn make_uniform_buffer(&self, device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("retrocastx-blit-u"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    pub fn bind_group(
        &self, device: &wgpu::Device, view: &wgpu::TextureView, uniform: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
            ],
        })
    }
}

// ---- egui(通常モード)から同じシェーダを使うための paint callback ----

/// egui の描画中に GPU リソースへ触れるための入れ物。
/// eframe の RenderState に1つだけ登録し、フレームごとに更新して使う。
pub struct EguiBlit {
    pub pipeline: Pipeline,
    pub uniform: wgpu::Buffer,
    /// (テクスチャ, ビュー, バインド, 幅, 高さ)
    pub tex: Option<(wgpu::Texture, wgpu::TextureView, wgpu::BindGroup, u32, u32)>,
    /// 映像テクスチャのフォーマット。**描画先に合わせて決める**(video_tex_format)
    tex_format: wgpu::TextureFormat,
}

/// 映像テクスチャのフォーマットを描画先に合わせて選ぶ。
///
/// ★**フレームバッファは表示用の値をそのまま持っている**(assembler が作る
///   8bit の RGB)。だから画面までに何の変換もかからないのが正しい。
///   ところがテクスチャとレンダーターゲットの sRGB 性が食い違うと、GPU が
///   片側だけ変換して素通りしなくなる:
///
///     テクスチャ Srgb + 描画先リニア → サンプル時に sRGB→リニア へ復号
///       されるが再符号化されないので、**暗部が大きく潰れる**。
///       実測(2026-09-03): FB 8/16/24/32/41/49/57 が画面上で
///       1/1/2/4/6/8/11 になっていた。sRGB→リニアの曲線そのもの。
///     テクスチャ Unorm + 描画先 Srgb → 復号されないまま符号化され、
///       二重にかかって中間調が持ち上がる(フルスクリーンで実際に起きた)。
///
///   どちらも「片側だけ変換」が原因なので、**両者の sRGB 性を揃える**。
///   揃えれば復号と再符号化が打ち消し合う(または両方起きない)ので、
///   格納バイトがそのまま画面に出る。
/// 描画 API を選ぶ。環境変数 RCX_BACKEND(`dx12` / `vulkan` / `metal` / `gl`、
/// カンマ区切りで複数も可)があればそれ、無ければ OS ごとの既定。
/// None は wgpu に任せる。
///
/// ★**Windows の既定は DX12。** wgpu に任せると Vulkan が選ばれる(バックエンドを
///   Vulkan → DX12 の順に数えるため)。実測(2026-11-15, Quadro P620 + 60Hz 液晶、
///   低遅延全画面、フォトトランジスタ): Vulkan・frame latency 3 で平均 103.5ms、
///   DX12・frame latency 1 で平均 78.6ms。DX12 では PresentMon で
///   `Hardware: Independent Flip`(合成を経ない)を確認した
pub fn preferred_backends() -> Option<wgpu::Backends> {
    if let Ok(v) = std::env::var("RCX_BACKEND") {
        let b = wgpu::Backends::from_comma_list(&v);
        if !b.is_empty() {
            return Some(b);
        }
        eprintln!("RCX_BACKEND={v} は分からないので無視します(dx12 / vulkan / metal / gl)");
    }
    if cfg!(windows) { Some(wgpu::Backends::DX12) } else { None }
}

/// RCX_BACKEND が指定されているか(指定されていれば、その API で動かなくても
/// 他へ逃げない。測り比べの最中に黙って別の API になると結果を取り違える)
pub fn backend_overridden() -> bool {
    std::env::var("RCX_BACKEND").is_ok_and(|v| !wgpu::Backends::from_comma_list(&v).is_empty())
}

/// 選ばれたアダプタの1行(起動時のログ用)。どの API で動いているかを残す
pub fn describe_adapter(info: &wgpu::AdapterInfo) -> String {
    format!("{:?} / {} ({:?}) / driver {} {}",
            info.backend, info.name, info.device_type, info.driver, info.driver_info)
}

pub fn video_tex_format(target: wgpu::TextureFormat) -> wgpu::TextureFormat {
    if target.is_srgb() {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    }
}

/// この寸法の映像テクスチャを作れるか。
///
/// ★**作れない寸法で `create_texture` を呼ぶと wgpu が panic してアプリごと落ちる。**
///   ボード(やアプリ内デモ)の MODE が vactive 0 を言うと高さ 0 のフレームが組み上がる。
///   デモはダミーが測り終える前の最初の MODE が 0 で、繋いだ直後にまれに iOS で落ちた。
///   どんなパケットが来ても落ちないよう、描く側で弾いて前の絵のままにする
pub fn texture_fits(device: &wgpu::Device, rgba: &[u8], w: u32, h: u32) -> bool {
    let max = device.limits().max_texture_dimension_2d;
    w > 0 && h > 0 && w <= max && h <= max && rgba.len() >= w as usize * h as usize * 4
}

impl EguiBlit {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let pipeline = Pipeline::new(device, format);
        let uniform = pipeline.make_uniform_buffer(device);
        let tex_format = video_tex_format(format);
        eprintln!("video texture format: {tex_format:?} (target {format:?})");
        Self { pipeline, uniform, tex: None, tex_format }
    }

    /// 受信した RGBA をテクスチャへ載せる(寸法が変わったら作り直す)
    pub fn upload(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        rgba: &[u8], w: u32, h: u32,
    ) {
        if !texture_fits(device, rgba, w, h) {
            return;
        }
        let need = self.tex.as_ref().map(|t| (t.3, t.4)) != Some((w, h));
        if need {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // 描画先の sRGB 性に合わせる。詳細は video_tex_format
                format: self.tex_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let bind = self.pipeline.bind_group(device, &view, &self.uniform);
            self.tex = Some((tex, view, bind, w, h));
        }
        let (tex, ..) = self.tex.as_ref().unwrap();
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
}

/// ウィンドウごとの映像テクスチャ置き場。
///
/// ★**`CallbackResources` は型で索く辞書。** `EguiBlit` を直接入れると
///   アプリ全体で1つしか持てず、**2つ目のウィンドウが1つ目の映像を映す**。
///   ウィンドウ番号で引ける入れ物にして、型の下に並べる。
#[derive(Default)]
pub struct Blits(pub std::collections::HashMap<u32, EguiBlit>);

impl Blits {
    /// そのウィンドウの置き場を用意する(無ければ作る)。
    pub fn entry<'a>(
        &'a mut self,
        id: u32,
        device: &wgpu::Device,
        target: wgpu::TextureFormat,
    ) -> &'a mut EguiBlit {
        self.0.entry(id).or_insert_with(|| EguiBlit::new(device, target))
    }

    /// ウィンドウを閉じたら捨てる。**GPUメモリはフレーム1枚ぶん(数MB)ある。**
    pub fn remove(&mut self, id: u32) {
        self.0.remove(&id);
    }
}

/// egui の Shape として積む描画命令。矩形は egui 側で決め、その中を
/// フルスクリーンと同じシェーダで塗る。
pub struct Callback {
    pub params: Params,
    /// 描画先の画素数(論理座標ではなく実画素。Retinaでは2倍になる)
    pub dst: (f32, f32),
    /// どのウィンドウの映像を描くか
    pub session: u32,
}

impl eframe::egui_wgpu::CallbackTrait for Callback {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &eframe::egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        res: &mut eframe::egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(b) = res.get::<Blits>().and_then(|m| m.0.get(&self.session)) {
            if let Some((_, _, _, w, h)) = b.tex.as_ref() {
                b.pipeline.write_uniforms(
                    queue, &b.uniform, &self.params, *w, *h, self.dst.0, self.dst.1);
            }
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: eframe::egui::PaintCallbackInfo,
        rp: &mut wgpu::RenderPass<'static>,
        res: &eframe::egui_wgpu::CallbackResources,
    ) {
        if let Some(b) = res.get::<Blits>().and_then(|m| m.0.get(&self.session)) {
            if let Some((_, _, bind, _, _)) = b.tex.as_ref() {
                rp.set_pipeline(&b.pipeline.pipeline);
                rp.set_bind_group(0, bind, &[]);
                rp.draw(0..3, 0..1);
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// ★**目盛りがつまみで動くこと。** 以前はバッファの画素数を等分していて、
    ///   H位置/V幅を回しても数字が変わらなかった。
    #[test]
    fn tube_aspect_same_as_shader_not_texture() {
        // X68000 31kHz: テクスチャは htotal に絞って 1104×1136(ほぼ正方形)
        let p = Params {
            htotal: 1104, vtotal: 1136.0, time_based: true, tube: 0.0,
            ..Default::default()
        };
        // 「そのまま」でも時間ベースなら 4:3(テクスチャの比ではない)
        assert!((tube_aspect(&p, 1104, 1136) - 4.0 / 3.0).abs() < 1e-6);
        // 指定があればそれ
        let q = Params { tube: 16.0 / 9.0, ..p };
        assert!((tube_aspect(&q, 1104, 1136) - 16.0 / 9.0).abs() < 1e-6);
        // 時間ベースでなければ映している範囲の比
        let r = Params { time_based: false, ..p };
        let s = shown_range(&r, 1104, 1136);
        assert!((tube_aspect(&r, 1104, 1136) - s[1] / s[3]).abs() < 1e-6);
        // MODE が無ければバッファ全体
        let none = Params { htotal: 0, vtotal: 0.0, time_based: true, ..Default::default() };
        assert!((tube_aspect(&none, 640, 480) - 640.0 / 480.0).abs() < 1e-6);
    }

    #[test]
    fn shown_range_follows_knobs() {
        let base = Params {
            htotal: 1104, vtotal: 1136.0, vbp: 70, time_based: true,
            h_size: 0.7, h_pos: -0.05, v_size: 0.9, v_pos: 0.0,
            ..Default::default()
        };
        let r0 = shown_range(&base, 1104, 1136);
        // H位置を右へ = 絵が右へ = 管面の左端に来る番号が小さくなる
        let r = shown_range(&Params { h_pos: 0.0, ..base }, 1104, 1136);
        assert!(r[0] < r0[0] && (r[1] - r0[1]).abs() < 1e-3, "{r0:?} → {r:?}");
        // V幅を広げる = 管面に入る行が増える
        let r = shown_range(&Params { v_size: 1.0, ..base }, 1104, 1136);
        assert!(r[3] > r0[3], "{r0:?} → {r:?}");
        // 帰線期間まで見せれば、端は負やバッファ外の番号になる
        let r = shown_range(&Params { h_size: 1.2, h_pos: 0.0, ..base }, 1104, 1136);
        assert!(r[0] < 0.0 && r[0] + r[1] > 1104.0, "{r:?}");
    }

    /// ★**回転しても、目盛りの両端がシェーダの写像と一致すること。**
    ///   シェーダの回転(fs の q)をここに写して、管面の四隅で突き合わせる。
    #[test]
    fn screen_axes_match_shader_rotation() {
        let range = [100.0, 600.0, -20.0, 500.0];
        let src = |q: (f32, f32)| (range[0] + q.0 * range[1], range[2] + q.1 * range[3]);
        for rot in 0..4u32 {
            let ax = screen_axes(range, rot);
            for (ex, ey) in [(0.0, 0.5), (1.0, 0.5), (0.5, 0.0), (0.5, 1.0)] {
                let q = match rot {
                    0 => (ex, ey),
                    1 => (ey, 1.0 - ex),
                    2 => (1.0 - ex, 1.0 - ey),
                    _ => (1.0 - ey, ex),
                };
                let (sx, sy) = src(q);
                // 画面の横方向の端では、横の目盛りの値がその点のバッファ座標
                let lerp = |a: (f32, f32), t: f32| a.0 + (a.1 - a.0) * t;
                let want = if rot % 2 == 0 { (sx, sy) } else { (sy, sx) };
                if ey == 0.5 {
                    assert!((lerp(ax[0], ex) - want.0).abs() < 1e-3, "rot{rot} x端 {ex}");
                } else {
                    assert!((lerp(ax[1], ey) - want.1).abs() < 1e-3, "rot{rot} y端 {ey}");
                }
            }
        }
    }

    /// **交互する vtotal で幾何が動かないこと。** これが崩れると絵が上下に震える。
    ///
    /// ★**実際の呼ばれ方を再現すること。** 以前のテストは「1呼び出しごとに値が
    ///   交互に変わる」前提で書いていたので通っていたが、実機はそうならない。
    ///   `raw` の出どころは MODE パケットで**1秒に1〜2回**しか更新されないのに、
    ///   この関数は描画のたび(60Hz)に呼ばれる。同じ値が60回続けて入るので
    ///   フレーム数ベースの減衰では収束しきってしまい、平均されずに追従した
    ///   (実機で数秒に1回、縦に数ピクセル伸び縮みした)。
    ///   ここでは 60Hz の呼び出しの中で 1Hz ごとに値が変わる形を再現する。
    #[test]
    fn smooth_vtotal_averages_the_alternation() {
        const DT: f32 = 1.0 / 60.0;
        // インターレースの 262.5 ライン/フィールド → スロットでは 524/526 が交互
        let mut v = 524.0f32;
        let sample = |sec: usize| if sec % 2 == 0 { 524.0 } else { 526.0 };
        for frame in 0..60 * 40 {
            v = smooth_vtotal(v, sample(frame / 60), false, DT);
        }
        assert!((v - 525.0).abs() < 0.3, "525付近へ収束していない: {v:.2}");

        // 収束後、1秒(=MODEが1回更新される間)で動く量が「見える」量を下回ること。
        // 瞬間値をそのまま使うと 2スロット(=0.38%、848行で約3px)動いていた。
        let mut lo = v;
        for _ in 0..60 { lo = smooth_vtotal(lo, 524.0, false, DT); }
        let mut hi = v;
        for _ in 0..60 { hi = smooth_vtotal(hi, 526.0, false, DT); }
        assert!((hi - lo).abs() < 0.7,
                "平滑後も1秒で {:.2} スロット動く(生の値なら2.0)", (hi - lo).abs());
    }

    /// 時定数がフレームレートに依らないこと。
    ///
    /// 同じ実時間ぶん進めたら、呼ばれる回数が違っても同じところへ来る。
    /// ここが崩れると、描画レートの違う機械で挙動が変わる。
    #[test]
    fn smooth_vtotal_is_frame_rate_independent() {
        let step = |n: usize, dt: f32| {
            let mut v = 520.0f32;
            for _ in 0..n { v = smooth_vtotal(v, 526.0, false, dt); }
            v
        };
        let a = step(60, 1.0 / 60.0);      // 60Hzで1秒
        let b = step(240, 1.0 / 240.0);    // 240Hzで1秒
        assert!((a - b).abs() < 0.05, "レート依存がある: {a:.3} vs {b:.3}");
    }

    /// モード切替では待たずに飛ぶこと(追従を待つと一瞬絵が伸びる)
    #[test]
    fn smooth_vtotal_jumps_on_mode_change() {
        const DT: f32 = 1.0 / 60.0;
        assert_eq!(smooth_vtotal(525.0, 1050.0, true, DT), 1050.0);
        // reset が来なくても、大きく外れたら飛ぶ
        assert_eq!(smooth_vtotal(525.0, 626.0, false, DT), 626.0);
        // 0以下は無視(MODE未受信)
        assert_eq!(smooth_vtotal(525.0, 0.0, false, DT), 525.0);
    }

    /// 512ドットの復元: シェーダが 2サンプル+1サンプルの組を、同じ幅の2ドットで描くこと。
    /// GPU の無い環境(CI)では何も確かめずに終わる
    #[test]
    fn dots512_are_drawn_with_equal_widths() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("GPU が無いので飛ばす");
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        // 48サンプル = 32ドット。代表は組の2つ目のサンプル(dots512::Grid::uniform)なので、
        // 組は 0 サンプル目から。左端は 0.75
        let (w, h, z) = (48u32, 4u32, 1usize);
        let val = |k: i32| if k < 0 { 0 } else { (k * 7 % 32 * 8) as u8 };
        let mut img = vec![0u8; (w * h * 4) as usize];
        for (i, p) in img.chunks_exact_mut(4).enumerate() {
            let x = (i as u32 % w) as i32 - (z as i32 - 1);
            let k = x.div_euclid(3) * 2 + (x.rem_euclid(3) == 2) as i32;
            p.copy_from_slice(&[val(k), val(k), val(k), 255]);
        }
        let texture = |w: u32, h: u32, usage| device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format, usage, view_formats: &[],
        });
        let src = texture(w, h, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
        queue.write_texture(src.as_image_copy(), &img,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            src.size());
        // 1サンプルを4画素、つまり1ドットを6画素で描く
        let (dw, dh) = (w * 4, h * 4);
        let dst = texture(dw, dh, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let stride = (dw * 4).next_multiple_of(256);
        let pipe = Pipeline::new(&device, format);
        for filter in [FILTER_NEAREST, FILTER_LINEAR, FILTER_SHARP] {
            let uni = pipe.make_uniform_buffer(&device);
            let p = Params { filter, tube: w as f32 / h as f32,
                             dots512: Some([0.75, z as f32]), ..Default::default() };
            pipe.write_uniforms(&queue, &uni, &p, w, h, dw as f32, dh as f32);
            let bind = pipe.bind_group(&device, &src.create_view(&Default::default()), &uni);
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: None, size: (stride * dh) as u64, mapped_at_creation: false,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            });
            let mut enc = device.create_command_encoder(&Default::default());
            {
                let view = dst.create_view(&Default::default());
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, depth_slice: None, resolve_target: None,
                        ops: wgpu::Operations::default(),
                    })],
                    ..Default::default()
                });
                rp.set_pipeline(&pipe.pipeline);
                rp.set_bind_group(0, &bind, &[]);
                rp.draw(0..3, 0..1);
            }
            enc.copy_texture_to_buffer(dst.as_image_copy(), wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0, bytes_per_row: Some(stride), rows_per_image: None },
            }, dst.size());
            queue.submit([enc.finish()]);
            buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let px = buf.slice(..).get_mapped_range();
            let row = &px[(stride * 6) as usize..];
            for k in 1..30i32 {
                // ドット k は 0.75 + 1.5k サンプルから。画素では 3 + 6k から6画素
                let at = |i: i32| row[((3 + 6 * k + i) * 4) as usize] as i32;
                let (l, c, r) = (val(k - 1) as i32, val(k) as i32, val(k + 1) as i32);
                for i in 0..6 {
                    let want = if filter == FILTER_LINEAR {
                        let f = (i as f32 + 0.5) / 6.0 - 0.5;
                        let n = if f < 0.0 { l } else { r };
                        c + ((n - c) as f32 * f.abs()).round() as i32
                    } else { c };
                    assert!((at(i) - want).abs() <= 2, "補間{filter} ドット{k}+{i}: {} != {want}", at(i));
                }
            }
        }
    }
}
