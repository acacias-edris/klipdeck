//! Audio decoding (`symphonia`), asynchronous resampling (`rubato`), EBU R128 loudness
//! normalization (`ebur128` -> `-14.0 LUFS`), and 64 KB hybrid RAM + disk-streaming loader.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use ebur128::{EbuR128, Mode};
use ringbuf::traits::*;
use ringbuf::{HeapCons, HeapRb};
use rubato::{Fft, FixedSync, Indexing, Resampler};
use symphonia::core::audio::sample::Sample as SymphoniaSample;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use thiserror::Error;

/// Maximum pre-decoded PCM header cached in RAM per active pad (64 KB = 16,384 `f32` samples).
pub const HEADER_CACHE_BYTES: usize = 64 * 1024;
pub const HEADER_PCM_MAX_SAMPLES: usize = HEADER_CACHE_BYTES / std::mem::size_of::<f32>();
pub const HEADER_PCM_MAX_FRAMES: usize = HEADER_PCM_MAX_SAMPLES / 2;
pub const TARGET_LUFS: f64 = -14.0;
pub const DEFAULT_WAVEFORM_BARS: usize = 120;
const STREAM_RINGBUF_SAMPLES: usize = 131_072; // 512 KB (~1.36s @ 48 kHz stereo)

#[derive(Debug, Error)]
pub enum DecoderError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported or corrupt audio stream: {0}")]
    Decode(String),
    #[error("resampler error: {0}")]
    Resample(String),
    #[error("loudness analysis error: {0}")]
    Loudness(String),
}

pub type DecoderResult<T> = Result<T, DecoderError>;

/// Full decoded 48 kHz stereo `f32` clip (used during analysis and tests).
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub samples_interleaved: Vec<f32>,
    pub total_frames: u64,
    pub source_sample_rate: u32,
    pub source_channels: u16,
    pub measured_lufs: f32,
    pub lufs_gain_db: f32,
    pub duration_ms: u64,
    pub peak_waveform: Vec<f32>,
}

/// Hybrid RAM-capped clip header (<= 64 KB PCM in RAM; tail streamed from disk on trigger).
#[derive(Debug, Clone)]
pub struct CachedClipHeader {
    pub header_interleaved: Arc<[f32]>,
    pub total_frames: u64,
    pub source_sample_rate: u32,
    pub source_channels: u16,
    pub measured_lufs: f32,
    pub lufs_gain_db: f32,
    pub duration_ms: u64,
    pub peak_waveform: Vec<f32>,
    pub source_path: PathBuf,
}

impl CachedClipHeader {
    pub fn has_tail(&self) -> bool {
        (self.total_frames as usize * 2) > self.header_interleaved.len()
    }
}

/// Active background disk-reader handle + lock-free SPSC consumer for clip tails.
pub struct TailStreamHandle {
    pub consumer: HeapCons<f32>,
    pub finished: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
    pub join_handle: Option<JoinHandle<()>>,
}

impl Drop for TailStreamHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Converts arbitrary channel count interleaved PCM into 2-channel stereo interleaved PCM.
fn normalize_channels_to_stereo(samples: &[f32], channels: u16) -> Vec<f32> {
    match channels {
        0 => Vec::new(),
        1 => {
            let mut stereo = Vec::with_capacity(samples.len() * 2);
            for &s in samples {
                stereo.push(s);
                stereo.push(s);
            }
            stereo
        }
        2 => samples.to_vec(),
        n => {
            let ch = n as usize;
            let frames = samples.len() / ch;
            let mut stereo = Vec::with_capacity(frames * 2);
            for frame in samples.chunks_exact(ch) {
                stereo.push(frame[0]);
                stereo.push(frame[1]);
            }
            stereo
        }
    }
}

/// Resamples mono or stereo interleaved PCM from `source_rate` (8/16/44.1/48/96 kHz)
/// into locked `48_000 Hz` stereo `f32` interleaved PCM.
pub fn resample_interleaved_to_48k(
    samples: &[f32],
    source_rate: u32,
    channels: u16,
) -> DecoderResult<Vec<f32>> {
    if source_rate == 0 || channels == 0 {
        return Err(DecoderError::Resample(format!(
            "invalid sample_rate={source_rate} or channels={channels}"
        )));
    }
    let stereo = normalize_channels_to_stereo(samples, channels);
    if stereo.is_empty() || source_rate == crate::INTERNAL_SAMPLE_RATE_HZ {
        return Ok(stereo);
    }

    let input_frames = stereo.len() / 2;
    let mut resampler = Fft::<f32>::new(
        source_rate as usize,
        crate::INTERNAL_SAMPLE_RATE_HZ as usize,
        1024,
        2,
        FixedSync::Both,
    )
    .map_err(|e| DecoderError::Resample(e.to_string()))?;

    let adapter = InterleavedSlice::new(&stereo, 2, input_frames)
        .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
    let output = resampler
        .process_all(&adapter, input_frames, None)
        .map_err(|e| DecoderError::Resample(e.to_string()))?;
    Ok(output.take_data())
}

/// Measures EBU R128 integrated loudness and returns `(measured_lufs, lufs_gain_db)`
/// where `lufs_gain_db = -14.0 - measured_lufs`.
pub fn measure_lufs_offset(stereo_48k: &[f32]) -> DecoderResult<(f32, f32)> {
    let mut meter = EbuR128::new(2, crate::INTERNAL_SAMPLE_RATE_HZ, Mode::I)
        .map_err(|e| DecoderError::Loudness(e.to_string()))?;
    let usable = stereo_48k.len() - (stereo_48k.len() % 2);
    if usable > 0 {
        meter
            .add_frames_f32(&stereo_48k[..usable])
            .map_err(|e| DecoderError::Loudness(e.to_string()))?;
    }
    let loudness = meter
        .loudness_global()
        .map_err(|e| DecoderError::Loudness(e.to_string()))?;
    if !loudness.is_finite() || loudness <= -70.0 {
        Ok((-70.0, 0.0))
    } else {
        let gain_db = (TARGET_LUFS - loudness).clamp(-30.0, 30.0);
        Ok((loudness as f32, gain_db as f32))
    }
}

/// Computes `bars` normalized `[0.0, 1.0]` peak bars from 48 kHz stereo interleaved PCM.
pub fn compute_peak_waveform(stereo_48k: &[f32], bars: usize) -> Vec<f32> {
    if bars == 0 {
        return Vec::new();
    }
    let frames = stereo_48k.len() / 2;
    if frames == 0 {
        return vec![0.0; bars];
    }
    let mut peaks = Vec::with_capacity(bars);
    for b in 0..bars {
        let start = (b * frames) / bars;
        let end = (((b + 1) * frames) / bars).max(start + 1).min(frames);
        let mut peak = 0.0_f32;
        for f in start..end {
            let l = stereo_48k[f * 2].abs();
            let r = stereo_48k[f * 2 + 1].abs();
            peak = peak.max(l).max(r);
        }
        peaks.push(peak.clamp(0.0, 1.0));
    }
    peaks
}

struct StreamedFileInfo {
    source_sample_rate: u32,
    source_channels: u16,
    total_48k_frames: u64,
}

/// Stateful packet-accumulating `rubato` FFT resampler.
///
/// Accumulates arbitrary decoded packet sizes (e.g. 1152-sample MP3 frames) into a stereo FIFO
/// and only calls `rubato` on exact `input_frames_next()` chunks, flushing once at true EOF.
struct StreamingFftResampler {
    resampler: Fft<f32>,
    input_req: usize,
    out_frames_max: usize,
    out_raw: Vec<f32>,
    staging: Vec<f32>,
    total_src_frames: usize,
    total_48k_frames: u64,
    trim_delay: usize,
}

impl StreamingFftResampler {
    fn new(source_rate: u32) -> DecoderResult<Self> {
        let resampler = Fft::<f32>::new(
            source_rate as usize,
            crate::INTERNAL_SAMPLE_RATE_HZ as usize,
            1024,
            2,
            FixedSync::Input,
        )
        .map_err(|e| DecoderError::Resample(e.to_string()))?;

        let input_req = resampler.input_frames_next();
        let out_frames_max = resampler.output_frames_max();
        let trim_delay = resampler.output_delay();

        Ok(Self {
            resampler,
            input_req,
            out_frames_max,
            out_raw: vec![0.0_f32; out_frames_max * 2],
            staging: Vec::with_capacity(input_req * 4),
            total_src_frames: 0,
            total_48k_frames: 0,
            trim_delay,
        })
    }

    fn emit_output<F>(
        &mut self,
        produced_frames: usize,
        max_total_frames: Option<usize>,
        on_chunk: &mut F,
    ) -> bool
    where
        F: FnMut(&[f32]) -> bool,
    {
        let mut start_frame = 0usize;
        if self.trim_delay > 0 {
            let drop_frames = self.trim_delay.min(produced_frames);
            self.trim_delay -= drop_frames;
            start_frame = drop_frames;
        }
        let mut valid_frames = produced_frames.saturating_sub(start_frame);
        if let Some(cap) = max_total_frames {
            let remaining = cap.saturating_sub(self.total_48k_frames as usize);
            valid_frames = valid_frames.min(remaining);
        }
        if valid_frames > 0 {
            let s_start = start_frame * 2;
            let s_end = s_start + valid_frames * 2;
            self.total_48k_frames += valid_frames as u64;
            return on_chunk(&self.out_raw[s_start..s_end]);
        }
        true
    }

    fn push_stereo_packet<F>(&mut self, stereo: &[f32], on_chunk: &mut F) -> DecoderResult<bool>
    where
        F: FnMut(&[f32]) -> bool,
    {
        let even_len = stereo.len() & !1;
        if even_len == 0 {
            return Ok(true);
        }
        self.total_src_frames += even_len / 2;
        self.staging.extend_from_slice(&stereo[..even_len]);

        while self.staging.len() / 2 >= self.input_req {
            let adapter = InterleavedSlice::new(&self.staging, 2, self.input_req)
                .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
            let mut out_adapter =
                InterleavedSlice::new_mut(&mut self.out_raw, 2, self.out_frames_max)
                    .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
            let (_in_frames, out_frames) = self
                .resampler
                .process_into_buffer(&adapter, &mut out_adapter, None)
                .map_err(|e| DecoderError::Resample(e.to_string()))?;
            self.staging.drain(..self.input_req * 2);
            if !self.emit_output(out_frames, None, on_chunk) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn flush_eof<F>(&mut self, on_chunk: &mut F) -> DecoderResult<()>
    where
        F: FnMut(&[f32]) -> bool,
    {
        if self.total_src_frames == 0 {
            return Ok(());
        }
        let expected_out_frames =
            ((self.total_src_frames as f64) * self.resampler.resample_ratio()).ceil() as usize;
        let rem_frames = self.staging.len() / 2;
        if rem_frames > 0 {
            self.staging.resize(self.input_req * 2, 0.0);
            let adapter = InterleavedSlice::new(&self.staging, 2, self.input_req)
                .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
            let mut out_adapter =
                InterleavedSlice::new_mut(&mut self.out_raw, 2, self.out_frames_max)
                    .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
            let indexing = Indexing::new().partial_len(rem_frames);
            let (_in_frames, out_frames) = self
                .resampler
                .process_into_buffer(&adapter, &mut out_adapter, Some(&indexing))
                .map_err(|e| DecoderError::Resample(e.to_string()))?;
            if !self.emit_output(out_frames, Some(expected_out_frames), on_chunk) {
                return Ok(());
            }
        }

        let zero_pad = vec![0.0_f32; self.input_req * 2];
        let zero_adapter = InterleavedSlice::new(&zero_pad, 2, self.input_req)
            .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
        let zero_indexing = Indexing::new().partial_len(0);
        while (self.total_48k_frames as usize) < expected_out_frames {
            let mut out_adapter =
                InterleavedSlice::new_mut(&mut self.out_raw, 2, self.out_frames_max)
                    .map_err(|e| DecoderError::Resample(format!("{e:?}")))?;
            let (_in_frames, out_frames) = self
                .resampler
                .process_into_buffer(&zero_adapter, &mut out_adapter, Some(&zero_indexing))
                .map_err(|e| DecoderError::Resample(e.to_string()))?;
            if !self.emit_output(out_frames, Some(expected_out_frames), on_chunk) {
                break;
            }
        }
        Ok(())
    }
}

/// Streams a file through `symphonia` and `rubato` in bounded chunks without storing the full
/// PCM clip in RAM. Every consumer (`decode_audio_file_to_48k`, `load_clip_header`, `start_tail_stream`)
/// runs this exact pipeline so the 64 KB header-to-tail seam is sample-accurate.
fn stream_decode_file_to_48k<F>(
    path: &Path,
    mut on_chunk: F,
) -> DecoderResult<StreamedFileInfo>
where
    F: FnMut(&[f32]) -> bool,
{
    let file = Box::new(File::open(path)?);
    let mss = MediaSourceStream::new(file, Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| DecoderError::Decode(e.to_string()))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| DecoderError::Decode("no audio track found".to_string()))?;
    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|cp| cp.audio())
        .ok_or_else(|| DecoderError::Decode("missing audio codec parameters".to_string()))?
        .clone();

    let source_rate = codec_params.sample_rate.unwrap_or(crate::INTERNAL_SAMPLE_RATE_HZ);
    let source_channels = codec_params
        .channels
        .as_ref()
        .map(|c| c.count() as u16)
        .unwrap_or(crate::INTERNAL_CHANNELS);

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&codec_params, &AudioDecoderOptions::default())
        .map_err(|e| DecoderError::Decode(e.to_string()))?;

    let mut raw_scratch: Vec<f32> = Vec::new();
    let mut total_48k_frames: u64 = 0;

    if source_rate == crate::INTERNAL_SAMPLE_RATE_HZ {
        loop {
            let packet = match format.next_packet() {
                Ok(Some(pkt)) => pkt,
                Ok(None) => break,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(e) => return Err(DecoderError::Decode(e.to_string())),
            };
            if packet.track_id != track_id {
                continue;
            }
            match decoder.decode(&packet) {
                Ok(audio_buf) => {
                    let ch = audio_buf.spec().channels().count() as u16;
                    raw_scratch.resize(audio_buf.samples_interleaved(), f32::MID);
                    audio_buf.copy_to_slice_interleaved(&mut raw_scratch);
                    for s in &mut raw_scratch {
                        if !s.is_finite() {
                            *s = 0.0;
                        }
                    }
                    let stereo = normalize_channels_to_stereo(&raw_scratch, ch);
                    if !stereo.is_empty() {
                        total_48k_frames += (stereo.len() / 2) as u64;
                        if !on_chunk(&stereo) {
                            break;
                        }
                    }
                }
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(e) => return Err(DecoderError::Decode(e.to_string())),
            }
        }
        return Ok(StreamedFileInfo {
            source_sample_rate: source_rate,
            source_channels,
            total_48k_frames,
        });
    }

    let mut streaming = StreamingFftResampler::new(source_rate)?;
    let mut cancelled = false;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(pkt)) => pkt,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(e) => return Err(DecoderError::Decode(e.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(audio_buf) => {
                let ch = audio_buf.spec().channels().count() as u16;
                raw_scratch.resize(audio_buf.samples_interleaved(), f32::MID);
                audio_buf.copy_to_slice_interleaved(&mut raw_scratch);
                for s in &mut raw_scratch {
                    if !s.is_finite() {
                        *s = 0.0;
                    }
                }
                let stereo = normalize_channels_to_stereo(&raw_scratch, ch);
                if !streaming.push_stereo_packet(&stereo, &mut on_chunk)? {
                    cancelled = true;
                    break;
                }
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(e) => return Err(DecoderError::Decode(e.to_string())),
        }
    }

    if !cancelled {
        streaming.flush_eof(&mut on_chunk)?;
    }

    Ok(StreamedFileInfo {
        source_sample_rate: source_rate,
        source_channels,
        total_48k_frames: streaming.total_48k_frames,
    })
}

/// Decodes an audio file to locked 48 kHz stereo `f32` with LUFS offset and peak summary.
pub fn decode_audio_file_to_48k(path: &Path) -> DecoderResult<DecodedAudio> {
    let mut samples_interleaved = Vec::new();
    let info = stream_decode_file_to_48k(path, |chunk| {
        samples_interleaved.extend_from_slice(chunk);
        true
    })?;

    let (measured_lufs, lufs_gain_db) = measure_lufs_offset(&samples_interleaved)?;
    let duration_ms =
        (info.total_48k_frames * 1000) / u64::from(crate::INTERNAL_SAMPLE_RATE_HZ);
    let peak_waveform = compute_peak_waveform(&samples_interleaved, DEFAULT_WAVEFORM_BARS);

    Ok(DecodedAudio {
        samples_interleaved,
        total_frames: info.total_48k_frames,
        source_sample_rate: info.source_sample_rate,
        source_channels: info.source_channels,
        measured_lufs,
        lufs_gain_db,
        duration_ms,
        peak_waveform,
    })
}

/// Loads ONLY the first 64 KB pre-decoded PCM header into RAM while computing `-14.0 LUFS` and peaks.
pub fn load_clip_header(path: &Path) -> DecoderResult<CachedClipHeader> {
    let mut header_vec = Vec::with_capacity(HEADER_PCM_MAX_SAMPLES);
    let mut meter = EbuR128::new(2, crate::INTERNAL_SAMPLE_RATE_HZ, Mode::I)
        .map_err(|e| DecoderError::Loudness(e.to_string()))?;

    // Track coarse frame peaks across fixed chunk windows, then downsample to 120 bars.
    let mut chunk_peaks: Vec<f32> = Vec::with_capacity(512);
    let mut loudness_err: Option<DecoderError> = None;

    let info = stream_decode_file_to_48k(path, |chunk| {
        if header_vec.len() < HEADER_PCM_MAX_SAMPLES {
            let room = HEADER_PCM_MAX_SAMPLES - header_vec.len();
            let take = room.min(chunk.len()) & !1;
            header_vec.extend_from_slice(&chunk[..take]);
        }

        if loudness_err.is_none() {
            if let Err(e) = meter.add_frames_f32(chunk) {
                loudness_err = Some(DecoderError::Loudness(e.to_string()));
            }
        }

        // Accumulate block peak per ~480 frames (10 ms) to keep analysis RAM tiny.
        for sub in chunk.chunks(960) {
            let peak = sub.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
            chunk_peaks.push(peak.clamp(0.0, 1.0));
        }
        true
    })?;

    if let Some(err) = loudness_err {
        return Err(err);
    }

    let raw_lufs = meter
        .loudness_global()
        .map_err(|e| DecoderError::Loudness(e.to_string()))?;
    let (measured_lufs, lufs_gain_db) = if !raw_lufs.is_finite() || raw_lufs <= -70.0 {
        (-70.0, 0.0)
    } else {
        (raw_lufs as f32, (TARGET_LUFS - raw_lufs).clamp(-30.0, 30.0) as f32)
    };

    let peak_waveform = downsample_peaks(&chunk_peaks, DEFAULT_WAVEFORM_BARS);
    let duration_ms =
        (info.total_48k_frames * 1000) / u64::from(crate::INTERNAL_SAMPLE_RATE_HZ);

    Ok(CachedClipHeader {
        header_interleaved: Arc::from(header_vec),
        total_frames: info.total_48k_frames,
        source_sample_rate: info.source_sample_rate,
        source_channels: info.source_channels,
        measured_lufs,
        lufs_gain_db,
        duration_ms,
        peak_waveform,
        source_path: path.to_path_buf(),
    })
}

fn downsample_peaks(chunk_peaks: &[f32], bars: usize) -> Vec<f32> {
    if bars == 0 {
        return Vec::new();
    }
    if chunk_peaks.is_empty() {
        return vec![0.0; bars];
    }
    let mut out = Vec::with_capacity(bars);
    for b in 0..bars {
        let start = (b * chunk_peaks.len()) / bars;
        let end = (((b + 1) * chunk_peaks.len()) / bars)
            .max(start + 1)
            .min(chunk_peaks.len());
        let max_v = chunk_peaks[start..end]
            .iter()
            .copied()
            .fold(0.0_f32, f32::max);
        out.push(max_v);
    }
    out
}

/// Spawns a background disk-reader thread streaming frames after `header.header_interleaved`
/// through a pre-allocated lock-free `ringbuf 0.6.0` SPSC channel.
pub fn start_tail_stream(header: &CachedClipHeader) -> DecoderResult<TailStreamHandle> {
    let rb = HeapRb::<f32>::new(STREAM_RINGBUF_SAMPLES);
    let (mut prod, cons) = rb.split();
    let finished = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));

    let path = header.source_path.clone();
    let skip_samples = header.header_interleaved.len() & !1;
    let finished_flag = Arc::clone(&finished);
    let cancel_flag = Arc::clone(&cancel);

    let join_handle = std::thread::Builder::new()
        .name("klipdeck-tail-stream".to_string())
        .spawn(move || {
            let mut skipped = 0usize;
            let _ = stream_decode_file_to_48k(&path, |chunk| {
                if cancel_flag.load(Ordering::Acquire) {
                    return false;
                }
                let raw_slice = if skipped < skip_samples {
                    let rem_skip = skip_samples - skipped;
                    if chunk.len() <= rem_skip {
                        skipped += chunk.len();
                        return true;
                    }
                    skipped = skip_samples;
                    &chunk[rem_skip..]
                } else {
                    chunk
                };
                let aligned_len = raw_slice.len() & !1;
                let slice = &raw_slice[..aligned_len];

                let mut offset = 0usize;
                while offset < slice.len() {
                    if cancel_flag.load(Ordering::Acquire) {
                        return false;
                    }
                    let even_vacant = prod.vacant_len() & !1;
                    let remaining = slice.len() - offset;
                    let chunk_len = even_vacant.min(remaining);
                    if chunk_len > 0 {
                        let pushed = prod.push_slice(&slice[offset..offset + chunk_len]);
                        offset += pushed;
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                true
            });
            finished_flag.store(true, Ordering::Release);
        })?;

    Ok(TailStreamHandle {
        consumer: cons,
        finished,
        cancel,
        join_handle: Some(join_handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_sine_interleaved(
        sample_rate: u32,
        channels: u16,
        seconds: f32,
        freq_hz: f32,
        amp: f32,
    ) -> Vec<f32> {
        let frames = (sample_rate as f32 * seconds).round() as usize;
        let mut out = Vec::with_capacity(frames * channels as usize);
        for i in 0..frames {
            let s = (2.0 * PI * freq_hz * (i as f32 / sample_rate as f32)).sin() * amp;
            for _ in 0..channels {
                out.push(s);
            }
        }
        out
    }

    fn write_test_wav(path: &Path, sample_rate: u32, channels: u16, samples_interleaved: &[f32]) {
        let spec = hound::WavSpec {
            channels,
            sample_rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec).expect("create test wav");
        for &s in samples_interleaved {
            writer.write_sample(s).expect("write wav sample");
        }
        writer.finalize().expect("finalize wav");
    }

    #[test]
    fn resamples_16khz_and_44_1khz_to_48khz_stereo_with_exact_length_and_stability() {
        let input_16k = make_sine_interleaved(16_000, 1, 1.0, 440.0, 0.5);
        let out_16k = resample_interleaved_to_48k(&input_16k, 16_000, 1).expect("resample 16k");
        let frames_16k = out_16k.len() / 2;
        assert!(
            (frames_16k as isize - 48_000).abs() <= 64,
            "16k -> 48k frame count mismatch: {frames_16k}"
        );
        assert!(out_16k.iter().all(|s| s.is_finite() && s.abs() <= 1.1));

        let input_44k = make_sine_interleaved(44_100, 2, 1.0, 440.0, 0.5);
        let out_44k = resample_interleaved_to_48k(&input_44k, 44_100, 2).expect("resample 44.1k");
        let frames_44k = out_44k.len() / 2;
        assert!(
            (frames_44k as isize - 48_000).abs() <= 64,
            "44.1k -> 48k frame count mismatch: {frames_44k}"
        );
        assert!(out_44k.iter().all(|s| s.is_finite() && s.abs() <= 1.1));

        let input_8k = make_sine_interleaved(8_000, 1, 0.5, 300.0, 0.5);
        let out_8k = resample_interleaved_to_48k(&input_8k, 8_000, 1).expect("resample 8k");
        let frames_8k = out_8k.len() / 2;
        assert!(
            (frames_8k as isize - 24_000).abs() <= 64,
            "8k -> 48k frame count mismatch: {frames_8k}"
        );

        let input_96k = make_sine_interleaved(96_000, 2, 0.5, 440.0, 0.5);
        let out_96k = resample_interleaved_to_48k(&input_96k, 96_000, 2).expect("resample 96k");
        let frames_96k = out_96k.len() / 2;
        assert!(
            (frames_96k as isize - 24_000).abs() <= 64,
            "96k -> 48k frame count mismatch: {frames_96k}"
        );
    }

    #[test]
    fn lufs_normalization_targets_minus_14_within_1_lufs() {
        let quiet_sine = make_sine_interleaved(48_000, 2, 1.5, 1000.0, 0.05);
        let (measured, gain_db) = measure_lufs_offset(&quiet_sine).expect("measure quiet sine");
        let gain_lin = 10.0_f32.powf(gain_db / 20.0);
        let normalized: Vec<f32> = quiet_sine.iter().map(|&s| s * gain_lin).collect();
        let (after_lufs, _) = measure_lufs_offset(&normalized).expect("remeasure normalized");

        assert!(
            measured < -20.0,
            "quiet sine expected < -20 LUFS, got {measured}"
        );
        assert!(
            (after_lufs - (-14.0)).abs() <= 1.0,
            "normalized loudness {after_lufs} not within +/- 1.0 of -14.0 LUFS"
        );
    }

    #[test]
    fn hybrid_64kb_header_and_ringbuf_stream_seamless_across_seam() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wav_path = std::env::temp_dir().join(format!("klipdeck_hybrid_{nanos}.wav"));

        // 1.0s at 44.1 kHz stereo -> ~48,000 stereo frames = 384 KB (> 64 KB header cache).
        let src = make_sine_interleaved(44_100, 2, 1.0, 330.0, 0.4);
        write_test_wav(&wav_path, 44_100, 2, &src);

        let full = decode_audio_file_to_48k(&wav_path).expect("full decode");
        let cached = load_clip_header(&wav_path).expect("load 64kb header");

        assert_eq!(cached.header_interleaved.len(), HEADER_PCM_MAX_SAMPLES);
        assert!(cached.has_tail());

        let mut tail = start_tail_stream(&cached).expect("start tail stream");
        let mut combined = cached.header_interleaved.to_vec();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while combined.len() < full.samples_interleaved.len() {
            if let Some(s) = tail.consumer.try_pop() {
                combined.push(s);
            } else if tail.finished.load(Ordering::Acquire) {
                while let Some(s) = tail.consumer.try_pop() {
                    combined.push(s);
                }
                break;
            } else {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for tail stream"
                );
                std::thread::yield_now();
            }
        }

        assert_eq!(combined.len(), full.samples_interleaved.len());
        let seam_idx = HEADER_PCM_MAX_SAMPLES;
        let seam_delta_l = (combined[seam_idx] - combined[seam_idx - 2]).abs();
        let seam_delta_r = (combined[seam_idx + 1] - combined[seam_idx - 1]).abs();
        assert!(
            seam_delta_l < 0.05 && seam_delta_r < 0.05,
            "seam discontinuity detected: L={seam_delta_l}, R={seam_delta_r}"
        );

        let max_err = combined
            .iter()
            .zip(full.samples_interleaved.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_err < 1e-5,
            "hybrid stream diverged from full decode by {max_err}"
        );

        let _ = std::fs::remove_file(&wav_path);
    }

    #[test]
    fn streaming_resampler_handles_irregular_1152_sample_mp3_packets_without_clicks() {
        // 1.0 s continuous 44.1 kHz stereo 440 Hz sine wave split into 1152-frame MP3-sized packets.
        let src = make_sine_interleaved(44_100, 2, 1.0, 440.0, 0.5);
        let mut resampler = StreamingFftResampler::new(44_100).expect("44.1k streaming resampler");
        let mut resampled = Vec::with_capacity(48_000 * 2);

        let mut on_chunk = |chunk: &[f32]| -> bool {
            assert_eq!(chunk.len() % 2, 0, "emitted chunk must be stereo frame-aligned");
            resampled.extend_from_slice(chunk);
            true
        };

        for packet in src.chunks(1152 * 2) {
            let keep_going = resampler
                .push_stereo_packet(packet, &mut on_chunk)
                .expect("push 1152-sample packet");
            assert!(keep_going);
        }
        resampler.flush_eof(&mut on_chunk).expect("flush at EOF");

        let out_frames = resampled.len() / 2;
        assert!(
            (out_frames as isize - 48_000).abs() <= 64,
            "expected ~48000 frames, got {out_frames}"
        );
        assert!(resampled.iter().all(|s| s.is_finite() && s.abs() <= 0.75));

        // Check steady-state smoothness across every frame (skipping edge taper):
        // A 440 Hz @ 48 kHz sine of amplitude 0.5 has max 2nd-difference < 0.002;
        // any packet-boundary click or channel swap produces a spike > 0.05.
        let mut max_second_diff_l = 0.0_f32;
        let mut max_second_diff_r = 0.0_f32;
        for f in 64..(out_frames - 64) {
            let d2_l = (resampled[(f + 1) * 2] - 2.0 * resampled[f * 2] + resampled[(f - 1) * 2]).abs();
            let d2_r =
                (resampled[(f + 1) * 2 + 1] - 2.0 * resampled[f * 2 + 1] + resampled[(f - 1) * 2 + 1])
                    .abs();
            max_second_diff_l = max_second_diff_l.max(d2_l);
            max_second_diff_r = max_second_diff_r.max(d2_r);
        }
        assert!(
            max_second_diff_l < 0.005 && max_second_diff_r < 0.005,
            "packet boundary click detected: max_d2_l={max_second_diff_l}, max_d2_r={max_second_diff_r}"
        );

        // Verify 64 KB header-to-ringbuf seam alignment has zero frame offset.
        assert_eq!(HEADER_PCM_MAX_SAMPLES % 2, 0);
        let seam_frame = HEADER_PCM_MAX_SAMPLES / 2;
        let seam_jump_l = (resampled[seam_frame * 2] - resampled[(seam_frame - 1) * 2]).abs();
        let seam_jump_r =
            (resampled[seam_frame * 2 + 1] - resampled[(seam_frame - 1) * 2 + 1]).abs();
        assert!(
            seam_jump_l < 0.04 && seam_jump_r < 0.04,
            "64KB seam discontinuity: L={seam_jump_l}, R={seam_jump_r}"
        );
    }
}
