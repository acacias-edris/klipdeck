//! Strict Bus 1 vocal DSP chain with zero per-frame heap allocations:
//! `80 Hz 2nd-order Butterworth HPF -> 480-sample (10 ms @ 48 kHz) lock-free FIFO frame adapter -> nnnoiseless (RNNoise) -> soft expander/noise gate`.

use std::f32::consts::{FRAC_1_SQRT_2, PI};

use nnnoiseless::DenoiseState;

pub const RNNOISE_FRAME_SIZE: usize = DenoiseState::FRAME_SIZE; // 480 samples (10 ms @ 48 kHz)
const FIFO_CAPACITY: usize = 4096;
const FIFO_MASK: usize = FIFO_CAPACITY - 1;
const MAX_SUBCHUNK: usize = 2048;

/// Lock-free, zero-allocation fixed-capacity ring FIFO for adapting arbitrary audio callback
/// block sizes (e.g. 256, 512) into fixed 480-sample frames.
pub struct FrameAdapter480 {
    in_buf: [f32; FIFO_CAPACITY],
    in_head: usize,
    in_tail: usize,
    in_len: usize,
    out_buf: [f32; FIFO_CAPACITY],
    out_head: usize,
    out_tail: usize,
    out_len: usize,
    scratch_in: [f32; RNNOISE_FRAME_SIZE],
    scratch_out: [f32; RNNOISE_FRAME_SIZE],
}

impl FrameAdapter480 {
    pub fn new() -> Self {
        let mut adapter = Self {
            in_buf: [0.0; FIFO_CAPACITY],
            in_head: 0,
            in_tail: 0,
            in_len: 0,
            out_buf: [0.0; FIFO_CAPACITY],
            out_head: 0,
            out_tail: 0,
            out_len: 0,
            scratch_in: [0.0; RNNOISE_FRAME_SIZE],
            scratch_out: [0.0; RNNOISE_FRAME_SIZE],
        };
        // Pre-prime output FIFO with 480 samples (10 ms lookahead) so `in_len + out_len == 480`
        // holds across any input block size without underruns or dropped samples.
        adapter.out_tail = RNNOISE_FRAME_SIZE;
        adapter.out_len = RNNOISE_FRAME_SIZE;
        adapter
    }

    #[inline]
    fn push_in(&mut self, sample: f32) {
        if self.in_len < FIFO_CAPACITY {
            if let Some(slot) = self.in_buf.get_mut(self.in_tail & FIFO_MASK) {
                *slot = sample;
            }
            self.in_tail = (self.in_tail + 1) & FIFO_MASK;
            self.in_len += 1;
        }
    }

    #[inline]
    fn pop_in(&mut self) -> f32 {
        if self.in_len == 0 {
            return 0.0;
        }
        let sample = self.in_buf.get(self.in_head & FIFO_MASK).copied().unwrap_or(0.0);
        self.in_head = (self.in_head + 1) & FIFO_MASK;
        self.in_len -= 1;
        sample
    }

    #[inline]
    fn push_out(&mut self, sample: f32) {
        if self.out_len < FIFO_CAPACITY {
            if let Some(slot) = self.out_buf.get_mut(self.out_tail & FIFO_MASK) {
                *slot = sample;
            }
            self.out_tail = (self.out_tail + 1) & FIFO_MASK;
            self.out_len += 1;
        }
    }

    #[inline]
    fn pop_out(&mut self) -> f32 {
        if self.out_len == 0 {
            return 0.0;
        }
        let sample = self.out_buf.get(self.out_head & FIFO_MASK).copied().unwrap_or(0.0);
        self.out_head = (self.out_head + 1) & FIFO_MASK;
        self.out_len -= 1;
        sample
    }

    /// Processes `input.len()` samples through `frame_fn` in exact 480-sample frames,
    /// writing `input.len()` samples to `output` with zero heap allocations.
    pub fn process_with<F>(&mut self, input: &[f32], output: &mut [f32], mut frame_fn: F)
    where
        F: FnMut(&[f32; RNNOISE_FRAME_SIZE], &mut [f32; RNNOISE_FRAME_SIZE]),
    {
        self.process_with_pre(input, output, |s| s, &mut frame_fn);
    }

    /// Processes `input` with an inline pre-sample filter (`pre_fn`) before the 480-sample FIFO.
    pub fn process_with_pre<P, F>(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        mut pre_fn: P,
        mut frame_fn: F,
    ) where
        P: FnMut(f32) -> f32,
        F: FnMut(&[f32; RNNOISE_FRAME_SIZE], &mut [f32; RNNOISE_FRAME_SIZE]),
    {
        let total = input.len().min(output.len());
        let mut offset = 0;
        while offset < total {
            let chunk_len = (total - offset).min(MAX_SUBCHUNK);
            if let (Some(in_chunk), Some(out_chunk)) = (
                input.get(offset..offset + chunk_len),
                output.get_mut(offset..offset + chunk_len),
            ) {
                for &s in in_chunk {
                    let filtered = pre_fn(s);
                    self.push_in(filtered);
                }

                while self.in_len >= RNNOISE_FRAME_SIZE {
                    for i in 0..RNNOISE_FRAME_SIZE {
                        let sample = self.pop_in();
                        if let Some(slot) = self.scratch_in.get_mut(i) {
                            *slot = sample;
                        }
                    }
                    frame_fn(&self.scratch_in, &mut self.scratch_out);
                    for i in 0..RNNOISE_FRAME_SIZE {
                        let processed = self.scratch_out.get(i).copied().unwrap_or(0.0);
                        self.push_out(processed);
                    }
                }

                for dst in out_chunk {
                    *dst = self.pop_out();
                }
            }
            offset += chunk_len;
        }
    }
}

impl Default for FrameAdapter480 {
    fn default() -> Self {
        Self::new()
    }
}

/// 2nd-order Butterworth high-pass biquad filter at 80 Hz / 48 kHz.
pub struct ButterworthHpf80 {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl ButterworthHpf80 {
    pub fn new(sample_rate_hz: f32, cutoff_hz: f32) -> Self {
        let w0 = 2.0 * PI * cutoff_hz / sample_rate_hz;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;

        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let clean_x = if x.is_finite() { x } else { 0.0 };
        let y = self.b0 * clean_x + self.z1;
        self.z1 = self.b1 * clean_x - self.a1 * y + self.z2;
        self.z2 = self.b2 * clean_x - self.a2 * y;
        if y.is_finite() {
            y
        } else {
            self.z1 = 0.0;
            self.z2 = 0.0;
            0.0
        }
    }
}

/// Bus 1 vocal denoiser chain:
/// `80 Hz HPF -> 480-sample FIFO -> nnnoiseless -> soft expander/gate`.
pub struct VocalDenoiser {
    hpf: ButterworthHpf80,
    adapter: FrameAdapter480,
    rnnoise: Box<DenoiseState<'static>>,
    rn_in: [f32; RNNOISE_FRAME_SIZE],
    rn_out: [f32; RNNOISE_FRAME_SIZE],
    gate_threshold_lin: f32,
    gate_env: f32,
    gate_gain: f32,
    gate_attack_coeff: f32,
    gate_release_coeff: f32,
    enabled: bool,
}

impl VocalDenoiser {
    pub fn new() -> Self {
        let sr = crate::INTERNAL_SAMPLE_RATE_HZ as f32;
        Self {
            hpf: ButterworthHpf80::new(sr, 80.0),
            adapter: FrameAdapter480::new(),
            rnnoise: DenoiseState::new(),
            rn_in: [0.0; RNNOISE_FRAME_SIZE],
            rn_out: [0.0; RNNOISE_FRAME_SIZE],
            gate_threshold_lin: 0.008, // ~ -42 dBFS soft expander threshold
            gate_env: 0.0,
            gate_gain: 1.0,
            gate_attack_coeff: 1.0 - (-1.0 / (sr * 0.002)).exp(),
            gate_release_coeff: 1.0 - (-1.0 / (sr * 0.060)).exp(),
            enabled: true,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Processes mono vocal block (`input.len() == output.len()`) with zero heap allocations.
    pub fn process_block(&mut self, input: &[f32], output: &mut [f32]) {
        let len = input.len().min(output.len());
        if !self.enabled {
            if let (Some(src), Some(dst)) = (input.get(..len), output.get_mut(..len)) {
                for (d, &s) in dst.iter_mut().zip(src.iter()) {
                    *d = if s.is_finite() { s } else { 0.0 };
                }
            }
            return;
        }

        let hpf = &mut self.hpf;
        let rnnoise = &mut self.rnnoise;
        let rn_in = &mut self.rn_in;
        let rn_out = &mut self.rn_out;
        let gate_thresh = self.gate_threshold_lin;
        let gate_env = &mut self.gate_env;
        let gate_gain = &mut self.gate_gain;
        let attack = self.gate_attack_coeff;
        let release = self.gate_release_coeff;

        self.adapter.process_with_pre(
            input,
            output,
            |s| hpf.process_sample(s),
            |frame_in, frame_out| {
                // nnnoiseless expects i16-scaled f32 in [-32768.0, 32767.0].
                for (dst, &src) in rn_in.iter_mut().zip(frame_in.iter()) {
                    *dst = if src.is_finite() {
                        (src * 32_768.0).clamp(-32_768.0, 32_767.0)
                    } else {
                        0.0
                    };
                }
                let _vad = rnnoise.process_frame(rn_out, rn_in);

                for (dst, &src_scaled) in frame_out.iter_mut().zip(rn_out.iter()) {
                    let s = if src_scaled.is_finite() {
                        src_scaled * (1.0 / 32_768.0)
                    } else {
                        0.0
                    };
                    let abs_s = s.abs();
                    let env_coeff = if abs_s > *gate_env { attack } else { release };
                    *gate_env += env_coeff * (abs_s - *gate_env);

                    let target_gain = if *gate_env >= gate_thresh {
                        1.0
                    } else {
                        let ratio = (*gate_env / gate_thresh).clamp(0.0, 1.0);
                        (ratio * ratio).max(0.05)
                    };
                    let gain_coeff = if target_gain > *gate_gain {
                        attack
                    } else {
                        release
                    };
                    *gate_gain += gain_coeff * (target_gain - *gate_gain);

                    *dst = s * *gate_gain;
                }
            },
        );
    }
}

impl Default for VocalDenoiser {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn fifo_adapter_handles_irregular_512_and_256_blocks_with_zero_dropped_samples() {
        let mut adapter = FrameAdapter480::new();
        let total = 2560;
        let input: Vec<f32> = (0..total).map(|i| (i as f32) * 0.001 + 0.1).collect();
        let mut output = Vec::with_capacity(total);

        // Feed irregular alternating 512 and 256 blocks.
        let block_sizes = [512, 256, 512, 256, 512, 256, 256];
        let mut offset = 0;
        for &sz in &block_sizes {
            let mut out_block = vec![0.0_f32; sz];
            adapter.process_with(&input[offset..offset + sz], &mut out_block, |src, dst| {
                dst.copy_from_slice(src);
            });
            output.extend_from_slice(&out_block);
            offset += sz;
        }
        assert_eq!(offset, total);
        assert_eq!(output.len(), total);

        // After the initial 480-sample latency offset, every single sample must match 1:1.
        for i in RNNOISE_FRAME_SIZE..total {
            let expected = input[i - RNNOISE_FRAME_SIZE];
            assert!(
                (output[i] - expected).abs() < 1e-6,
                "sample drop or shift at index {i}: got {}, expected {expected}",
                output[i]
            );
        }
    }

    #[test]
    fn vocal_denoiser_hpf_attenuates_low_rumble_and_runs_irregular_blocks() {
        let mut denoiser = VocalDenoiser::new();
        let mut rumble = Vec::new();
        for i in 0..4800 {
            rumble.push((2.0 * PI * 30.0 * (i as f32 / 48_000.0)).sin() * 0.4);
        }
        let mut out = vec![0.0_f32; 4800];
        let mut pos = 0;
        for &blk in &[512, 256, 512, 256, 512, 256, 512, 256, 512, 256, 512, 448] {
            denoiser.process_block(&rumble[pos..pos + blk], &mut out[pos..pos + blk]);
            pos += blk;
        }
        assert_eq!(pos, 4800);
        assert!(out.iter().all(|s| s.is_finite()));

        // Steady-state tail RMS of 30 Hz rumble must be heavily attenuated by 80 Hz HPF + gate.
        let tail_rms = (out[2400..].iter().map(|s| s * s).sum::<f32>() / 2400.0).sqrt();
        assert!(
            tail_rms < 0.05,
            "30 Hz rumble was not attenuated enough: tail_rms={tail_rms}"
        );
    }
}
