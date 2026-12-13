//! 30-second 48 kHz stereo `f32` rolling ring buffer (~11.5 MB RAM), 120-bar peak
//! waveform summary generator, and lossless trim-to-WAV export.

use std::path::Path;

use ringbuf::traits::*;
use ringbuf::{HeapCons, HeapProd, HeapRb};
use thiserror::Error;

pub const CLIPPER_SECONDS: usize = 30;
pub const CLIPPER_FRAMES: usize = crate::INTERNAL_SAMPLE_RATE_HZ as usize * CLIPPER_SECONDS; // 1,440,000 frames
pub const CLIPPER_SAMPLES: usize = CLIPPER_FRAMES * crate::INTERNAL_CHANNELS as usize; // 2,880,000 f32s (~11.52 MB)
pub const CLIPPER_WAVEFORM_BARS: usize = 120;

#[derive(Debug, Error)]
pub enum ClipperError {
    #[error("invalid trim range: start_ms ({start_ms}) >= end_ms ({end_ms})")]
    InvalidRange { start_ms: u64, end_ms: u64 },
    #[error("requested trim end_ms ({end_ms}) exceeds buffered duration_ms ({buffered_ms})")]
    OutOfBounds { end_ms: u64, buffered_ms: u64 },
    #[error("WAV export error: {0}")]
    Wav(#[from] hound::Error),
}

pub type ClipperResult<T> = Result<T, ClipperError>;

/// Lock-free audio-thread tap pushing loopback stereo frames into a bounded SPSC ringbuf.
pub struct ClipperTap {
    prod: HeapProd<f32>,
}

impl ClipperTap {
    /// Pushes interleaved stereo frames without locking or allocating.
    pub fn push_interleaved(&mut self, interleaved_stereo: &[f32]) {
        let _pushed = self.prod.push_slice(interleaved_stereo);
    }
}

/// 30-second rolling 48 kHz stereo `f32` ring buffer (~11.52 MB).
pub struct LiveClipper {
    buffer: Vec<f32>,
    write_pos: usize,
    valid_samples: usize,
    tap_cons: Option<HeapCons<f32>>,
}

impl LiveClipper {
    pub fn new() -> Self {
        Self {
            buffer: vec![0.0_f32; CLIPPER_SAMPLES],
            write_pos: 0,
            valid_samples: 0,
            tap_cons: None,
        }
    }

    pub fn with_lockfree_tap() -> (Self, ClipperTap) {
        let rb = HeapRb::<f32>::new(65_536);
        let (prod, cons) = rb.split();
        let mut clipper = Self::new();
        clipper.tap_cons = Some(cons);
        (clipper, ClipperTap { prod })
    }

    /// Drains any pending samples from the lock-free `ClipperTap` into the 30s rolling buffer.
    pub fn drain_tap(&mut self) -> usize {
        let Some(mut cons) = self.tap_cons.take() else {
            return 0;
        };
        let mut drained = 0usize;
        let mut scratch = [0.0_f32; 4096];
        loop {
            let n = cons.pop_slice(&mut scratch);
            if n == 0 {
                break;
            }
            if let Some(slice) = scratch.get(..n) {
                self.push_interleaved(slice);
            }
            drained += n;
        }
        self.tap_cons = Some(cons);
        drained
    }

    /// Appends interleaved 48 kHz stereo `f32` samples into the 30s rolling buffer.
    pub fn push_interleaved(&mut self, interleaved_stereo: &[f32]) {
        let usable = interleaved_stereo.len() - (interleaved_stereo.len() % 2);
        let Some(src_slice) = interleaved_stereo.get(..usable) else {
            return;
        };
        for &sample in src_slice {
            if let Some(slot) = self.buffer.get_mut(self.write_pos) {
                *slot = sample;
            }
            self.write_pos += 1;
            if self.write_pos >= CLIPPER_SAMPLES {
                self.write_pos = 0;
            }
            if self.valid_samples < CLIPPER_SAMPLES {
                self.valid_samples += 1;
            }
        }
    }

    pub fn buffered_frames(&self) -> usize {
        self.valid_samples / 2
    }

    pub fn buffered_duration_ms(&self) -> u64 {
        (self.buffered_frames() as u64 * 1000) / u64::from(crate::INTERNAL_SAMPLE_RATE_HZ)
    }

    #[inline]
    fn oldest_start_index(&self) -> usize {
        if self.valid_samples < CLIPPER_SAMPLES {
            0
        } else {
            self.write_pos
        }
    }

    #[inline]
    fn sample_at_logical_offset(&self, logical_idx: usize) -> f32 {
        let start = self.oldest_start_index();
        let phys = (start + logical_idx) % CLIPPER_SAMPLES;
        self.buffer.get(phys).copied().unwrap_or(0.0)
    }

    /// Computes a 120-bar normalized peak summary over the currently buffered window.
    pub fn peak_waveform_120(&self) -> Vec<f32> {
        let frames = self.buffered_frames();
        if frames == 0 {
            return vec![0.0; CLIPPER_WAVEFORM_BARS];
        }
        let mut peaks = Vec::with_capacity(CLIPPER_WAVEFORM_BARS);
        for bar in 0..CLIPPER_WAVEFORM_BARS {
            let f_start = (bar * frames) / CLIPPER_WAVEFORM_BARS;
            let f_end = (((bar + 1) * frames) / CLIPPER_WAVEFORM_BARS).max(f_start + 1).min(frames);
            let mut max_amp = 0.0_f32;
            for f in f_start..f_end {
                let l = self.sample_at_logical_offset(f * 2).abs();
                let r = self.sample_at_logical_offset(f * 2 + 1).abs();
                max_amp = max_amp.max(l).max(r);
            }
            peaks.push(max_amp.clamp(0.0, 1.0));
        }
        peaks
    }

    /// Extracts an exact `[start_ms, end_ms)` 48 kHz stereo `f32` interleaved slice
    /// from the oldest-to-newest buffered window.
    pub fn trim_slice(&self, start_ms: u64, end_ms: u64) -> ClipperResult<Vec<f32>> {
        if start_ms >= end_ms {
            return Err(ClipperError::InvalidRange { start_ms, end_ms });
        }
        let buffered_ms = self.buffered_duration_ms();
        if end_ms > buffered_ms {
            return Err(ClipperError::OutOfBounds {
                end_ms,
                buffered_ms,
            });
        }

        let sr = u64::from(crate::INTERNAL_SAMPLE_RATE_HZ);
        let start_frame = ((start_ms * sr) / 1000) as usize;
        let end_frame = ((end_ms * sr) / 1000) as usize;
        let frame_count = end_frame.saturating_sub(start_frame);
        let mut out = Vec::with_capacity(frame_count * 2);

        for f in start_frame..end_frame {
            out.push(self.sample_at_logical_offset(f * 2));
            out.push(self.sample_at_logical_offset(f * 2 + 1));
        }
        Ok(out)
    }

    /// Exports the trimmed `[start_ms, end_ms)` range losslessly as a 48 kHz stereo 32-bit float WAV.
    pub fn trim_to_wav(&self, start_ms: u64, end_ms: u64, dest: &Path) -> ClipperResult<u64> {
        let samples = self.trim_slice(start_ms, end_ms)?;
        let spec = hound::WavSpec {
            channels: crate::INTERNAL_CHANNELS,
            sample_rate: crate::INTERNAL_SAMPLE_RATE_HZ,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(dest, spec)?;
        for &s in &samples {
            writer.write_sample(s)?;
        }
        writer.finalize()?;
        Ok((samples.len() / 2) as u64)
    }
}

impl Default for LiveClipper {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn clipper_buffer_stays_bounded_at_30s_and_trims_exact_ms_slices() {
        let mut clipper = LiveClipper::new();
        assert_eq!(clipper.buffer.capacity(), CLIPPER_SAMPLES);

        // Push 1.0 second at 0.2, then 1.0 second at 0.6, then 1.0 second at 0.9.
        let sec_frames = 48_000;
        clipper.push_interleaved(&vec![0.2_f32; sec_frames * 2]);
        clipper.push_interleaved(&vec![0.6_f32; sec_frames * 2]);
        clipper.push_interleaved(&vec![0.9_f32; sec_frames * 2]);

        assert_eq!(clipper.buffered_duration_ms(), 3000);
        let peaks = clipper.peak_waveform_120();
        assert_eq!(peaks.len(), CLIPPER_WAVEFORM_BARS);
        assert!((peaks[0] - 0.2).abs() < 1e-5);
        assert!((peaks[119] - 0.9).abs() < 1e-5);

        let middle = clipper.trim_slice(1000, 2000).expect("trim middle 1s");
        assert_eq!(middle.len(), sec_frames * 2);
        assert!(middle.iter().all(|&s| (s - 0.6).abs() < 1e-6));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let wav_path = std::env::temp_dir().join(format!("klipdeck_clip_{nanos}.wav"));
        let frames_written = clipper
            .trim_to_wav(1000, 2000, &wav_path)
            .expect("export trimmed wav");
        assert_eq!(frames_written, sec_frames as u64);

        let reader = hound::WavReader::open(&wav_path).expect("reopen exported wav");
        assert_eq!(reader.spec().sample_rate, 48_000);
        assert_eq!(reader.spec().channels, 2);
        assert_eq!(reader.len() as usize, sec_frames * 2);

        let _ = std::fs::remove_file(&wav_path);
    }

    #[test]
    fn clipper_wraps_cleanly_past_30s_and_drains_lockfree_tap() {
        let (mut clipper, mut tap) = LiveClipper::with_lockfree_tap();
        // Push 1.0s via lock-free tap and drain.
        let one_sec = vec![0.25_f32; 48_000 * 2];
        for chunk in one_sec.chunks(1024) {
            tap.push_interleaved(chunk);
            clipper.drain_tap();
        }
        assert_eq!(clipper.buffered_duration_ms(), 1000);

        // Push 30 more seconds directly so total = 31s -> must remain capped at 30,000 ms.
        let five_sec_block = vec![0.42_f32; 48_000 * 5 * 2];
        for _ in 0..6 {
            clipper.push_interleaved(&five_sec_block);
        }
        assert_eq!(clipper.buffered_duration_ms(), 30_000);
        assert_eq!(clipper.buffer.capacity(), CLIPPER_SAMPLES);
        let newest = clipper.trim_slice(29_000, 30_000).expect("newest 1s");
        assert!(newest.iter().all(|&s| (s - 0.42).abs() < 1e-6));
    }
}
