//! 録画の書き出し(Windows の Media Foundation)。形は record_mac.rs と同じ。
//!
//! 1枚ごとに時刻を付けて渡すので、可変フレームレートの MP4 になる。圧縮は、あれば
//! GPU のエンコーダ、無ければ Windows に付いているソフトのエンコーダがする。

use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, Result as WinResult, w};

use crate::record_audio::RATE;

/// Media Foundation の時刻の刻み(100ns)
const TICKS: f64 = 1e7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// 普段使い。Windows にはエンコーダが必ず付いていて、どの PC でも再生できる
    H264,
    /// 同じ画質でファイルが小さい。GPU のエンコーダが要り、再生には Windows の
    /// 「HEVC ビデオ拡張機能」が要ることがある
    Hevc,
}

/// 録画のファイルの拡張子
pub const EXT: &str = "mp4";

impl Codec {
    pub const DEFAULT: Self = Self::H264;
    pub const USAGE: &str = "--record-codec は h264 か hevc";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "h264" => Some(Self::H264),
            "hevc" => Some(Self::Hevc),
            _ => None,
        }
    }
}

/// Media Foundation の入口。
///
/// ★**DLL を起動時に結び付けない。** Media Foundation の無い Windows(N エディション)では、
///   結び付けると録画だけでなく Viewer そのものが起動しなくなる
struct Mf {
    shutdown: unsafe extern "system" fn() -> HRESULT,
    attributes: unsafe extern "system" fn(*mut *mut core::ffi::c_void, u32) -> HRESULT,
    media_type: unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT,
    sample: unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT,
    buffer: unsafe extern "system" fn(u32, *mut *mut core::ffi::c_void) -> HRESULT,
    sink_writer: unsafe extern "system" fn(PCWSTR, *mut core::ffi::c_void, *mut core::ffi::c_void,
                                           *mut *mut core::ffi::c_void) -> HRESULT,
}

/// 関数が書いた COM のポインタを受け取る
///
/// # Safety
/// `f` は成功したとき、渡した先に `T` を1つ(参照を1つ持たせて)書くこと
unsafe fn made<T: Interface>(f: impl FnOnce(*mut *mut core::ffi::c_void) -> HRESULT) -> WinResult<T> {
    let mut p = std::ptr::null_mut();
    unsafe { f(&mut p).ok().map(|()| T::from_raw(p)) }
}

impl Mf {
    fn load() -> Result<Self, String> {
        let missing = || "この Windows には Media Foundation がありません\
                          (N エディションは「メディア機能パック」を入れてください)".to_string();
        // SAFETY: 名前と型は mfapi.h / mfreadwrite.h のとおり。DLL は降ろさないので、
        // 関数はプロセスが終わるまで有効。COM の初期化は Drop の CoUninitialize と対になる
        unsafe {
            let plat = LoadLibraryW(w!("mfplat.dll")).map_err(|_| missing())?;
            let rw = LoadLibraryW(w!("mfreadwrite.dll")).map_err(|_| missing())?;
            macro_rules! get {
                ($dll:expr, $name:literal) => {
                    std::mem::transmute(GetProcAddress($dll, PCSTR($name.as_ptr().cast()))
                        .ok_or_else(missing)?)
                };
            }
            let startup: unsafe extern "system" fn(u32, u32) -> HRESULT = get!(plat, c"MFStartup");
            let me = Self {
                shutdown: get!(plat, c"MFShutdown"),
                attributes: get!(plat, c"MFCreateAttributes"),
                media_type: get!(plat, c"MFCreateMediaType"),
                sample: get!(plat, c"MFCreateSample"),
                buffer: get!(plat, c"MFCreateMemoryBuffer"),
                sink_writer: get!(rw, c"MFCreateSinkWriterFromURL"),
            };
            let com = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = com.ok().and_then(|()| startup(MF_VERSION, 0).ok()) {
                if com.is_ok() {
                    CoUninitialize();
                }
                // `me` の Drop は、始められたときの後始末なので走らせない
                std::mem::forget(me);
                return Err(e.message());
            }
            Ok(me)
        }
    }

    fn attributes(&self) -> WinResult<IMFAttributes> {
        unsafe { made(|p| (self.attributes)(p, 4)) }
    }

    fn media_type(&self, major: &GUID, sub: &GUID) -> WinResult<IMFMediaType> {
        unsafe {
            let t: IMFMediaType = made(|p| (self.media_type)(p))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
            t.SetGUID(&MF_MT_SUBTYPE, sub)?;
            Ok(t)
        }
    }

    /// `len` バイトの中身を `fill` に書かせて、時刻 `at` のサンプルにする
    fn sample(&self, len: usize, at: i64, fill: impl FnOnce(&mut [u8])) -> WinResult<IMFSample> {
        // SAFETY: 確保した len バイトの中だけを、ロックしている間だけ触る。
        // 前の中身は不定だが、u8 として書くだけ
        unsafe {
            let buf: IMFMediaBuffer = made(|p| (self.buffer)(len as u32, p))?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::write_bytes(p, 0, len);
            fill(std::slice::from_raw_parts_mut(p, len));
            buf.Unlock()?;
            buf.SetCurrentLength(len as u32)?;
            let s: IMFSample = made(|p| (self.sample)(p))?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(at)?;
            Ok(s)
        }
    }
}

impl Drop for Mf {
    fn drop(&mut self) {
        // SAFETY: load で始めた分を1回だけ終える(同じスレッド)
        unsafe {
            let _ = (self.shutdown)();
            CoUninitialize();
        }
    }
}

fn ticks(sec: f64) -> i64 {
    (sec * TICKS).round() as i64
}

fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

pub struct Writer {
    /// ★`mf` より先に離す(MFShutdown の後に COM のオブジェクトを触らない)
    writer: ManuallyDrop<IMFSinkWriter>,
    video: u32,
    audio: u32,
    size: (usize, usize),
    /// まだ渡していない1枚。**次の時刻が決まってから渡す**(1枚の長さが要るため)
    held: Option<(IMFSample, i64)>,
    path: PathBuf,
    mf: Mf,
}

impl Writer {
    pub fn new(path: &Path, size: (u32, u32), codec: Codec) -> Result<Self, String> {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXT)) {
            return Err("Windows では .mp4 にだけ書けます".into());
        }
        // 既にあるファイルは消さない
        if path.exists() {
            return Err(format!("{} は既にあります", path.display()));
        }
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let mf = Mf::load()?;
        // GPU のエンコーダが断る設定(大きさ・画質の指定)があるので、順に譲って試す
        let mut err = String::new();
        for (gpu, quality) in [(true, true), (true, false), (false, true), (false, false)] {
            match Self::open(&mf, &path, size, codec, gpu, quality) {
                Ok((writer, video, audio)) => {
                    eprintln!("録画: {codec:?}  GPU のエンコーダを{}  {}",
                              if gpu { "使ってよい" } else { "使わない" },
                              if quality { "画質を一定に" } else { "ビットレートを指定" });
                    return Ok(Self {
                        writer: ManuallyDrop::new(writer), video, audio,
                        size: (size.0 as usize, size.1 as usize), held: None, path, mf,
                    });
                }
                Err(e) => {
                    err = e.message();
                    // 試した回の作りかけ
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        Err(format!("エンコーダを使えません: {err}"))
    }

    fn open(mf: &Mf, path: &Path, (w, h): (u32, u32), codec: Codec, gpu: bool, quality: bool)
        -> WinResult<(IMFSinkWriter, u32, u32)>
    {
        // SAFETY: Media Foundation の決まった順(作る → 出力 → 入力 → 始める)で、
        // このスレッドからだけ呼ぶ
        unsafe {
            let attrs = mf.attributes()?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, gpu as u32)?;
            // ★**区切って書く MP4(FMPEG4)は使わない。** 途中で落ちても再生できる利点はあるが、
            //   区切り(約1/3秒)ごとに最後の1枚の長さが MF_MT_FRAME_RATE の目安に化けることがあり、
            //   55Hz では絵が音から1秒に 4ms ずつ離れていった(2026-12-25 実測)。
            //   HEVC は、そもそも区切る形では書けない(SetInputMediaType が断る)
            attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            let url = HSTRING::from(path);
            let writer: IMFSinkWriter = made(|p| (mf.sink_writer)(
                PCWSTR(url.as_ptr()), std::ptr::null_mut(), attrs.as_raw(), p))?;

            let video = |sub: &GUID| -> WinResult<IMFMediaType> {
                let t = mf.media_type(&MFMediaType_Video, sub)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
                // 目安。実際の間隔は1枚ごとの時刻で決まる。
                t.SetUINT64(&MF_MT_FRAME_RATE, pair(60, 1))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                Ok(t)
            };
            let out = video(match codec {
                Codec::H264 => &MFVideoFormat_H264,
                Codec::Hevc => &MFVideoFormat_HEVC,
            })?;
            // 1画素あたり 0.35bit(1440x1080 の 60Hz で約 33Mbps)
            let rate = (w as f64 * h as f64 * 60.0 * 0.35) as u32;
            out.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
            if codec == Codec::H264 {
                out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            }
            let v = writer.AddStream(&out)?;
            let enc = mf.attributes()?;
            // 前後のコマの並べ替え(B フレーム)をさせない。編集ソフトや再生ソフトで扱いやすい
            enc.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
            if quality {
                enc.SetUINT32(&CODECAPI_AVEncCommonRateControlMode,
                              eAVEncCommonRateControlMode_Quality.0 as u32)?;
                enc.SetUINT32(&CODECAPI_AVEncCommonQuality, 85)?;
            } else {
                enc.SetUINT32(&CODECAPI_AVEncCommonRateControlMode,
                              eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32)?;
            }
            writer.SetInputMediaType(v, &video(&MFVideoFormat_NV12)?, &enc)?;

            let audio = |sub: &GUID, bytes: u32| -> WinResult<IMFMediaType> {
                let t = mf.media_type(&MFMediaType_Audio, sub)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
                Ok(t)
            };
            // 192kbps(Windows の AAC エンコーダの上限)
            let a = writer.AddStream(&audio(&MFAudioFormat_AAC, 24_000)?)?;
            let pcm = audio(&MFAudioFormat_PCM, RATE * 4)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            writer.SetInputMediaType(a, &pcm, None)?;
            writer.BeginWriting()?;
            Ok((writer, v, a))
        }
    }

    /// 音声を書く。`from` は動画の先頭からのフレーム番号(`RATE` で数える)
    pub fn append_audio(&mut self, pcm: &[[i16; 2]], from: u64) -> Result<(), String> {
        let at = |n: u64| (n as i128 * 10_000_000 / RATE as i128) as i64;
        let (t, end) = (at(from), at(from + pcm.len() as u64));
        self.mf.sample(pcm.len() * 4, t, |out| {
            for (o, v) in out.chunks_exact_mut(2).zip(pcm.as_flattened()) {
                o.copy_from_slice(&v.to_le_bytes());
            }
        }).and_then(|s| unsafe {
            s.SetSampleDuration(end - t)?;
            self.writer.WriteSample(self.audio, &s)
        }).map_err(|e| e.message())
    }

    /// NV12(1行 `stride` バイト。nv12.rs)を1枚書く。`t` は動画の先頭からの時刻[秒]
    pub fn append(&mut self, nv12: &[u8], stride: usize, t: f64) -> Result<(), String> {
        let (w, h) = self.size;
        let t = ticks(t);
        self.flush(t)?;
        let s = self.mf.sample(w * h * 3 / 2, t, |out| {
            for (o, r) in out.chunks_exact_mut(w).zip(nv12.chunks(stride)) {
                o.copy_from_slice(&r[..w]);
            }
        }).map_err(|e| e.message())?;
        self.held = Some((s, t));
        Ok(())
    }

    /// 持っている1枚を、`until` まで映すものとして渡す
    fn flush(&mut self, until: i64) -> Result<(), String> {
        let Some((s, t)) = self.held.take() else { return Ok(()) };
        unsafe {
            s.SetSampleDuration((until - t).max(1))
                .and_then(|()| self.writer.WriteSample(self.video, &s))
        }.map_err(|e| e.message())
    }

    /// 何も書かずにやめる。作りかけのファイルは消す
    pub fn cancel(self) {
        let path = self.path.clone();
        drop(self);
        let _ = std::fs::remove_file(path);
    }

    /// 最後の1枚を `end` 秒まで映して閉じる
    pub fn finish(mut self, end: f64) -> Result<(), String> {
        self.flush(ticks(end))?;
        unsafe { self.writer.Finalize() }.map_err(|e| e.message())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.held = None;
        // SAFETY: ここで1回だけ。この後は触らない
        unsafe { ManuallyDrop::drop(&mut self.writer) }
    }
}
