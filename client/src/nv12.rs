//! 録画の色の変換(BGRA → NV12、BT.709、16〜235)。Windows の録画で使う。
//!
//! ★**OS の変換に任せない。** Media Foundation は RGB のまま渡しても変換を挟むが、
//!   BT.601 か 709 か、色の位置をどこに取るかが、間に入る部品しだいになる。
//!
//! ★**CPU で変換しない。** ノート PC(i5-12450H)では 1440x1080 の1枚に 11〜20ms かかり、
//!   55Hz のコマの2割前後が抜けた(2026-12-25 実測)。GPU なら読み戻す量も半分以下になる

use eframe::wgpu;

/// 色差は2行の平均で、横は偶数の列を中心に 1:2:1 で混ぜる(H.264 / HEVC の決まりの
/// 位置。2×2 の平均だと、色が横に 1/4 ドットずれる)
const SHADER: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

@fragment fn luma(@builtin(position) p: vec4f) -> @location(0) vec4f {
    let c = textureLoad(src, vec2i(p.xy), 0).rgb;
    let y = dot(c, vec3f(0.2126, 0.7152, 0.0722));
    return vec4f((16.0 + 219.0 * y) / 255.0, 0.0, 0.0, 1.0);
}

fn column(x: i32, y: i32) -> vec3f {
    let q = max(x, 0);
    return textureLoad(src, vec2i(q, y), 0).rgb + textureLoad(src, vec2i(q, y + 1), 0).rgb;
}

@fragment fn chroma(@builtin(position) p: vec4f) -> @location(0) vec4f {
    let at = vec2i(p.xy) * 2;
    let c = (column(at.x - 1, at.y) + 2.0 * column(at.x, at.y) + column(at.x + 1, at.y)) / 8.0;
    let y = dot(c, vec3f(0.2126, 0.7152, 0.0722));
    let uv = vec2f((c.b - y) / 1.8556, (c.r - y) / 1.5748);
    return vec4f((128.0 + 224.0 * uv) / 255.0, 0.0, 1.0);
}
"#;

/// 描いた絵(BGRA のテクスチャ)を NV12 にする
pub struct Nv12 {
    /// 明るさ、色差の順
    planes: [(wgpu::RenderPipeline, wgpu::BindGroup, wgpu::Texture); 2],
}

impl Nv12 {
    /// `src` の幅と高さは偶数
    pub fn new(device: &wgpu::Device, src: &wgpu::Texture) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nv12"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let plane = |fs: &str, format: wgpu::TextureFormat, div: u32| {
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("nv12"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    targets: &[Some(format.into())],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("nv12"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&src.create_view(&Default::default())),
                }],
            });
            let target = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("nv12"),
                size: wgpu::Extent3d {
                    width: src.width() / div, height: src.height() / div, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            (pipeline, bind, target)
        };
        Self { planes: [plane("luma", wgpu::TextureFormat::R8Unorm, 1),
                        plane("chroma", wgpu::TextureFormat::Rg8Unorm, 2)] }
    }

    /// 変換して `buf` へ写す。1行は `stride` バイトで、明るさの行の後に色差の行が続く
    pub fn encode(&self, enc: &mut wgpu::CommandEncoder, buf: &wgpu::Buffer, stride: u32) {
        let mut offset = 0;
        for (pipeline, bind, target) in &self.planes {
            {
                let view = target.create_view(&Default::default());
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("nv12"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                rp.set_pipeline(pipeline);
                rp.set_bind_group(0, bind, &[]);
                rp.draw(0..3, 0..1);
            }
            enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo {
                buffer: buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset, bytes_per_row: Some(stride), rows_per_image: None },
            }, target.size());
            offset += stride as u64 * target.height() as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 係数は 16bit の固定小数。色差は R+G+B の和が 0 になるように丸めてある(無彩色に色を付けない)
    const Y: [i32; 3] = [11966, 40254, 4064];
    const CB: [i32; 3] = [-6596, -22189, 28785];
    const CR: [i32; 3] = [28785, -26145, -2640];

    /// GPU の答え合わせ用に、同じ変換を整数で書いたもの。
    ///
    /// `bgra`(1行 `stride` バイト)を `out` に書く。幅と高さは偶数。`out` は w*h*3/2 バイト
    fn convert(bgra: &[u8], stride: usize, w: usize, h: usize, out: &mut [u8]) {
        let (luma, chroma) = out[..w * h * 3 / 2].split_at_mut(w * h);
        // 2行ぶんの和。両端は同じ値を1つ足しておき、端の列も同じ式で済ませる
        let mut sum = vec![[0i32; 3]; w + 2];
        for ((y2, uv), rows) in luma.chunks_exact_mut(w * 2)
            .zip(chroma.chunks_exact_mut(w))
            .zip(bgra.chunks(stride * 2))
        {
            let (a, b) = (&rows[..w * 4], &rows[stride..][..w * 4]);
            let (ya, yb) = y2.split_at_mut(w);
            for (row, y) in [(a, ya), (b, yb)] {
                for (p, y) in row.chunks_exact(4).zip(y) {
                    let v = Y[0] * p[2] as i32 + Y[1] * p[1] as i32 + Y[2] * p[0] as i32;
                    *y = ((v + (16 << 16) + (1 << 15)) >> 16) as u8;
                }
            }
            for ((p, q), s) in a.chunks_exact(4).zip(b.chunks_exact(4)).zip(&mut sum[1..]) {
                *s = [p[2] as i32 + q[2] as i32, p[1] as i32 + q[1] as i32, p[0] as i32 + q[0] as i32];
            }
            sum[0] = sum[1];
            for (x, uv) in uv.chunks_exact_mut(2).enumerate() {
                let s = &sum[x * 2..x * 2 + 3];
                let c = [0, 1, 2].map(|i| s[0][i] + 2 * s[1][i] + s[2][i]); // 8倍
                for (k, uv) in [CB, CR].iter().zip(uv) {
                    let v = k[0] * c[0] + k[1] * c[1] + k[2] * c[2];
                    *uv = ((v + (128 << 19) + (1 << 18)) >> 19) as u8;
                }
            }
        }
    }

    fn flat(b: u8, g: u8, r: u8) -> [u8; 3] {
        // 行の後ろに余りがあっても読まない
        let (w, h, stride) = (8, 4, 40);
        let mut px = vec![99u8; stride * h];
        for row in px.chunks_exact_mut(stride) {
            for p in row[..w * 4].chunks_exact_mut(4) {
                p.copy_from_slice(&[b, g, r, 255]);
            }
        }
        let mut out = vec![0; w * h * 3 / 2];
        convert(&px, stride, w, h, &mut out);
        assert!(out[..w * h].iter().all(|v| *v == out[0]));
        assert!(out[w * h..].chunks(2).all(|c| c == &out[w * h..][..2]));
        [out[0], out[w * h], out[w * h + 1]]
    }

    /// BT.709 の決まった値(カラーバー)
    #[test]
    fn known_colors() {
        assert_eq!(flat(0, 0, 0), [16, 128, 128]);
        assert_eq!(flat(255, 255, 255), [235, 128, 128]);
        assert_eq!(flat(128, 128, 128), [126, 128, 128]);
        assert_eq!(flat(0, 0, 255), [63, 102, 240]);
        assert_eq!(flat(0, 255, 0), [173, 42, 26]);
        assert_eq!(flat(255, 0, 0), [32, 240, 118]);
    }

    /// GPU の変換が、整数で書いたものと 1 以内で一致する
    #[test]
    fn gpu_matches_reference() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("GPU が無いので飛ばします");
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let (w, h) = (130usize, 34usize);
        // 隣どうしで大きく変わる色。位置を1つ間違えても値が変わる
        let mut seed = 1u32;
        let px: Vec<u8> = (0..w * h * 4).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        }).collect();
        let src = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(src.as_image_copy(), &px, wgpu::TexelCopyBufferLayout {
            offset: 0, bytes_per_row: Some(w as u32 * 4), rows_per_image: None }, src.size());
        let stride = 256usize;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (stride * h * 3 / 2) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        Nv12::new(&device, &src).encode(&mut enc, &buf, stride as u32);
        queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let got: Vec<u8> = buf.slice(..).get_mapped_range().chunks(stride)
            .flat_map(|r| r[..w].to_vec()).collect();
        let mut want = vec![0; w * h * 3 / 2];
        convert(&px, w * 4, w, h, &mut want);
        for (i, (a, b)) in got.iter().zip(&want).enumerate() {
            assert!(a.abs_diff(*b) <= 1, "{},{}: {a} {b}", i % w, i / w);
        }
        assert_eq!(got.len(), want.len());
    }
}
