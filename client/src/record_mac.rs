//! 録画の書き出し(macOS の AVAssetWriter)。
//!
//! 1枚ごとに時刻を付けて渡せるので、可変フレームレートの動画になる。圧縮は OS が
//! ハードウェアで行い、ファイルの形(MOV / MP4)も OS が作る。

use std::path::Path;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2_av_foundation::*;
use objc2_avf_audio::*;
use objc2_core_audio_types::{
    kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM,
    kAudioFormatMPEG4AAC, AudioStreamBasicDescription,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::*;
use objc2_core_video::*;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

use crate::record_audio::RATE;

/// 時刻の刻み。信号の周期(55.459Hz など)が割り切れないので細かく取る
const TIMESCALE: i32 = 1_000_000;
/// 途中で落ちても、ここまで書いた分は再生できるように区切る間隔[秒]
const FRAGMENT_S: i64 = 5;
/// エンコーダが受け取れるようになるまで待つ上限
const READY_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// 普段使い。色は縦横半分(4:2:0)
    Hevc,
    /// 編集・保存用。色を間引かない(MOV だけ)
    ProRes4444,
}

/// 録画のファイルの拡張子
pub const EXT: &str = "mov";

impl Codec {
    pub const DEFAULT: Self = Self::Hevc;
    pub const USAGE: &str = "--record-codec は hevc か prores";

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "hevc" => Some(Self::Hevc),
            "prores" => Some(Self::ProRes4444),
            _ => None,
        }
    }
}

fn time(sec: f64) -> CMTime {
    unsafe { CMTime::new((sec * TIMESCALE as f64).round() as i64, TIMESCALE) }
}

fn dict(items: &[(Option<&NSString>, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = items.iter().map(|i| i.0.expect("AVFoundation の定数")).collect();
    let vals: Vec<&AnyObject> = items.iter().map(|i| i.1).collect();
    NSDictionary::from_slices(&keys, &vals)
}

pub struct Writer {
    writer: Retained<AVAssetWriter>,
    input: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    size: (usize, usize),
    audio: Retained<AVAssetWriterInput>,
    audio_format: CFRetained<CMFormatDescription>,
}

impl Writer {
    pub fn new(path: &Path, (w, h): (u32, u32), codec: Codec) -> Result<Self, String> {
        let mp4 = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
        if mp4 && codec == Codec::ProRes4444 {
            return Err("ProRes は .mov にだけ書けます".into());
        }
        // 既にあるファイルは消さない
        if path.exists() {
            return Err(format!("{} は既にあります", path.display()));
        }
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        // SAFETY: どれも AVFoundation の決まった順(作る → 入力を足す → 始める)で、
        // このスレッドからだけ呼ぶ。辞書の値の型は各キーの説明のとおり
        autoreleasepool(|_| unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let ftype = if mp4 { AVFileTypeMPEG4 } else { AVFileTypeQuickTimeMovie };
            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url, ftype.unwrap())
                .map_err(|e| e.localizedDescription().to_string())?;
            writer.setMovieFragmentInterval(CMTime::new(FRAGMENT_S, 1));

            let color = dict(&[
                (AVVideoColorPrimariesKey, AVVideoColorPrimaries_ITU_R_709_2.unwrap()),
                (AVVideoTransferFunctionKey, AVVideoTransferFunction_ITU_R_709_2.unwrap()),
                (AVVideoYCbCrMatrixKey, AVVideoYCbCrMatrix_ITU_R_709_2.unwrap()),
            ]);
            let (nw, nh) = (NSNumber::new_u32(w), NSNumber::new_u32(h));
            let kind = match codec {
                Codec::Hevc => AVVideoCodecTypeHEVC,
                Codec::ProRes4444 => AVVideoCodecTypeAppleProRes4444,
            }.unwrap();
            // ★Intel の HEVC エンコーダは品質の指定を受け付けず、入力を作るところで例外を
            //   投げてアプリごと落ちる(MacBookPro16,1 / macOS 26.7.4 で確認)。Intel では
            //   ビットレートで指定する。1画素あたり 0.25bit(1440x1080 の 60Hz で約 23Mbps)
            let quality = NSNumber::new_f64(0.85);
            let rate = NSNumber::new_u32((w as f64 * h as f64 * 60.0 * 0.25) as u32);
            let comp = if cfg!(target_arch = "x86_64") {
                dict(&[(AVVideoAverageBitRateKey, &rate)])
            } else {
                dict(&[(AVVideoQualityKey, &quality)])
            };
            let mut items: Vec<(Option<&NSString>, &AnyObject)> = vec![
                (AVVideoCodecKey, kind), (AVVideoWidthKey, &nw), (AVVideoHeightKey, &nh),
                (AVVideoColorPropertiesKey, &color),
            ];
            if codec == Codec::Hevc {
                items.push((AVVideoCompressionPropertiesKey, &comp));
            }
            let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                AVMediaTypeVideo.unwrap(), Some(&dict(&items)));
            input.setExpectsMediaDataInRealTime(true);
            input.setMediaTimeScale(TIMESCALE);

            let key = |k: &objc2_core_foundation::CFString| NSString::from_str(&k.to_string());
            let (kf, kw, kh) = (key(kCVPixelBufferPixelFormatTypeKey),
                                key(kCVPixelBufferWidthKey), key(kCVPixelBufferHeightKey));
            let fmt = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
            let attrs = dict(&[(Some(&kf), &fmt), (Some(&kw), &nw), (Some(&kh), &nh)]);
            let adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                &input, Some(&attrs));
            if !writer.canAddInput(&input) {
                return Err("この設定では録画できません".into());
            }
            writer.addInput(&input);
            // 音声。編集用の ProRes は圧縮しない
            let pcm = codec == Codec::ProRes4444;
            let id = NSNumber::new_u32(if pcm { kAudioFormatLinearPCM } else { kAudioFormatMPEG4AAC });
            let (rate, ch, kbps) = (NSNumber::new_u32(RATE), NSNumber::new_u32(2),
                                    NSNumber::new_u32(256_000));
            let (bits, no) = (NSNumber::new_u32(16), NSNumber::new_bool(false));
            let mut items: Vec<(Option<&NSString>, &AnyObject)> = vec![
                (AVFormatIDKey, &id), (AVSampleRateKey, &rate), (AVNumberOfChannelsKey, &ch)];
            if pcm {
                items.extend::<[(Option<&NSString>, &AnyObject); 4]>([
                    (AVLinearPCMBitDepthKey, &bits), (AVLinearPCMIsBigEndianKey, &no),
                    (AVLinearPCMIsFloatKey, &no), (AVLinearPCMIsNonInterleaved, &no)]);
            } else {
                items.push((AVEncoderBitRateKey, &kbps));
            }
            let audio = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                AVMediaTypeAudio.unwrap(), Some(&dict(&items)));
            audio.setExpectsMediaDataInRealTime(true);
            if !writer.canAddInput(&audio) {
                return Err("この設定では音声を録れません".into());
            }
            writer.addInput(&audio);
            let asbd = AudioStreamBasicDescription {
                mSampleRate: RATE as f64,
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
                mBytesPerPacket: 4, mFramesPerPacket: 1, mBytesPerFrame: 4,
                mChannelsPerFrame: 2, mBitsPerChannel: 16, mReserved: 0,
            };
            let mut out: *const CMFormatDescription = std::ptr::null();
            let r = CMAudioFormatDescriptionCreate(None, NonNull::from(&asbd), 0, std::ptr::null(),
                0, std::ptr::null(), None, NonNull::from(&mut out));
            let audio_format = NonNull::new(out.cast_mut())
                .map(|p| CFRetained::from_raw(p))
                .ok_or_else(|| format!("音声の形式を作れません ({r})"))?;
            let me = Self { writer, input, adaptor, size: (w as usize, h as usize), audio,
                            audio_format };
            if !me.writer.startWriting() {
                return Err(me.error());
            }
            me.writer.startSessionAtSourceTime(time(0.0));
            Ok(me)
        })
    }

    fn error(&self) -> String {
        unsafe { self.writer.error() }
            .map_or("録画に失敗しました".into(), |e| e.localizedDescription().to_string())
    }

    fn wait_ready(&self, input: &AVAssetWriterInput) -> Result<(), String> {
        let t0 = Instant::now();
        // SAFETY: 状態を読むだけ
        unsafe {
            while !input.isReadyForMoreMediaData() {
                if self.writer.status() == AVAssetWriterStatus::Failed || t0.elapsed() > READY_WAIT {
                    return Err(self.error());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// 音声を書く。`from` は動画の先頭からのフレーム番号(`RATE` で数える)
    pub fn append_audio(&mut self, pcm: &[[i16; 2]], from: u64) -> Result<(), String> {
        let bytes = std::mem::size_of_val(pcm);
        // SAFETY: 入れ物は CoreMedia に確保させ、pcm の中身を長さどおりに写す。
        // pcm はリトルエンディアンの機械の i16 なので、asbd の言う並びと同じ
        autoreleasepool(|_| unsafe {
            self.wait_ready(&self.audio)?;
            let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
            let r = CMBlockBuffer::create_with_memory_block(
                None, std::ptr::null_mut(), bytes, None, std::ptr::null(), 0, bytes,
                kCMBlockBufferAssureMemoryNowFlag, NonNull::from(&mut block));
            let block = NonNull::new(block).map(|p| CFRetained::from_raw(p))
                .ok_or_else(|| format!("音声の入れ物を作れません ({r})"))?;
            CMBlockBuffer::replace_data_bytes(NonNull::from(pcm).cast(), &block, 0, bytes);
            let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
            let r = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
                None, &block, &self.audio_format, pcm.len() as _,
                CMTime::new(from as i64, RATE as i32), std::ptr::null(), NonNull::from(&mut out));
            let buf = NonNull::new(out).map(|p| CFRetained::from_raw(p))
                .ok_or_else(|| format!("音声の入れ物を作れません ({r})"))?;
            if !self.audio.appendSampleBuffer(&buf) {
                return Err(self.error());
            }
            Ok(())
        })
    }

    /// BGRA を1枚書く。`t` は動画の先頭からの時刻[秒]
    pub fn append(&mut self, bgra: &[u8], stride: usize, t: f64) -> Result<(), String> {
        // SAFETY: 画素はロックしている間だけ触り、行の長さは CoreVideo が言う値を使う
        autoreleasepool(|_| unsafe {
            self.wait_ready(&self.input)?;
            let pool = self.adaptor.pixelBufferPool().ok_or_else(|| self.error())?;
            let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
            let r = CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
            let pb = match NonNull::new(out) {
                Some(p) if r == kCVReturnSuccess => CFRetained::from_raw(p),
                _ => return Err(format!("画素の入れ物を作れません ({r})")),
            };
            CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0));
            let base = CVPixelBufferGetBaseAddress(&pb) as *mut u8;
            let row = CVPixelBufferGetBytesPerRow(&pb);
            let (w, h) = self.size;
            for y in 0..h {
                std::ptr::copy_nonoverlapping(bgra[y * stride..][..w * 4].as_ptr(),
                                              base.add(y * row), w * 4);
            }
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
            // 渡す絵の色の規格を、書き出しと同じと言っておく(変換させない)
            for (k, v) in [
                (kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2),
                (kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2),
                (kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
            ] {
                pb.set_attachment(k, v, CVAttachmentMode::ShouldPropagate);
            }
            if !self.adaptor.appendPixelBuffer_withPresentationTime(&pb, time(t)) {
                return Err(self.error());
            }
            Ok(())
        })
    }

    /// 何も書かずにやめる。作りかけのファイルは OS が消す
    pub fn cancel(self) {
        // SAFETY: append も finish もしていない(self を取る)
        unsafe { self.writer.cancelWriting() }
    }

    /// 最後の1枚を `end` 秒まで映して閉じる
    pub fn finish(self, end: f64) -> Result<(), String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let done = block2::RcBlock::new(move || {
            let _ = tx.send(());
        });
        // SAFETY: append の後に1回だけ呼ぶ(self を取る)
        unsafe {
            self.writer.endSessionAtSourceTime(time(end));
            self.input.markAsFinished();
            self.audio.markAsFinished();
            self.writer.finishWritingWithCompletionHandler(&done);
            let _ = rx.recv_timeout(Duration::from_secs(60));
            if self.writer.status() != AVAssetWriterStatus::Completed {
                return Err(self.error());
            }
        }
        Ok(())
    }
}
