//! Sovereign W3C Web Audio API 128-sample-quantum DSP engine,
//! MediaSession metadata/action controller, and Picture-in-Picture state machine.
//!
//! Pure-Rust implementation with zero `unsafe` code:
//! - 128-frame render quantum (`RENDER_QUANTUM_FRAMES`)
//! - `AudioParam` timeline automation (set, linear/exponential ramps, target, value curve)
//! - `AudioBuffer` multi-channel PCM storage & resampling helpers
//! - `OscillatorNode` (sine, square, sawtooth, triangle, custom `PeriodicWave`)
//! - `AudioBufferSourceNode` (looping, playback rate, detune)
//! - `GainNode`, `DelayNode` (fractional ring buffer), `StereoPannerNode` (equal-power)
//! - `BiquadFilterNode` (all 8 RBJ filter types + `get_frequency_response`)
//! - `DynamicsCompressorNode` (soft-knee envelope follower)
//! - `AnalyserNode` (pure-Rust radix-2 Cooley-Tukey FFT, Blackman window, dB bins)
//! - `AudioContext` & `OfflineAudioContext` topological graph evaluator
//! - `MediaSession` & `PictureInPictureController`

use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::fmt;

/// W3C Web Audio API standard render quantum size in sample frames.
pub const RENDER_QUANTUM_FRAMES: usize = 128;

/// Default sample rate in Hz when none is specified.
pub const DEFAULT_SAMPLE_RATE: f32 = 48_000.0;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors produced by Web Audio, MediaSession, or PiP operations.
#[derive(Debug, Clone, PartialEq)]
pub enum WebAudioError {
    InvalidParameter(String),
    InvalidState(String),
    NodeNotFound(NodeId),
    CycleDetected,
    ChannelOutOfRange { channel: usize, available: usize },
    BufferLengthMismatch { expected: usize, actual: usize },
}

impl fmt::Display for WebAudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParameter(msg) => write!(f, "invalid parameter: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid state: {msg}"),
            Self::NodeNotFound(id) => write!(f, "audio node {} not found", id.0),
            Self::CycleDetected => write!(f, "audio graph cycle detected"),
            Self::ChannelOutOfRange { channel, available } => {
                write!(f, "channel {channel} out of range (available: {available})")
            }
            Self::BufferLengthMismatch { expected, actual } => {
                write!(f, "buffer length mismatch: expected {expected}, got {actual}")
            }
        }
    }
}

impl std::error::Error for WebAudioError {}

// ---------------------------------------------------------------------------
// Core Identifiers & Context State
// ---------------------------------------------------------------------------

/// Opaque handle to an audio node inside an `AudioContext` or `OfflineAudioContext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub usize);

/// Lifecycle state of an `AudioContext` (W3C `AudioContextState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioContextState {
    Suspended,
    Running,
    Closed,
}

/// Automation rate for an `AudioParam`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomationRate {
    ARate,
    KRate,
}

// ---------------------------------------------------------------------------
// AudioParam & Timeline Automation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ParamEvent {
    SetValue {
        value: f32,
        time: f64,
    },
    LinearRamp {
        value: f32,
        end_time: f64,
    },
    ExponentialRamp {
        value: f32,
        end_time: f64,
    },
    SetTarget {
        target: f32,
        start_time: f64,
        time_constant: f64,
    },
    SetValueCurve {
        values: Vec<f32>,
        start_time: f64,
        duration: f64,
    },
}

impl ParamEvent {
    fn time(&self) -> f64 {
        match self {
            Self::SetValue { time, .. } => *time,
            Self::LinearRamp { end_time, .. } | Self::ExponentialRamp { end_time, .. } => *end_time,
            Self::SetTarget { start_time, .. } | Self::SetValueCurve { start_time, .. } => {
                *start_time
            }
        }
    }
}

/// W3C `AudioParam` with sample-accurate automation event scheduling.
#[derive(Debug, Clone)]
pub struct AudioParam {
    base_value: f32,
    default_value: f32,
    min_value: f32,
    max_value: f32,
    automation_rate: AutomationRate,
    events: Vec<ParamEvent>,
}

impl AudioParam {
    /// Creates a new `AudioParam` with bounds and default value.
    #[must_use]
    pub fn new(default_value: f32, min_value: f32, max_value: f32, rate: AutomationRate) -> Self {
        let clamped = default_value.clamp(min_value, max_value);
        Self {
            base_value: clamped,
            default_value: clamped,
            min_value,
            max_value,
            automation_rate: rate,
            events: Vec::new(),
        }
    }

    #[must_use]
    pub fn value(&self) -> f32 {
        self.base_value
    }

    pub fn set_value(&mut self, value: f32) {
        self.base_value = value.clamp(self.min_value, self.max_value);
    }

    #[must_use]
    pub fn default_value(&self) -> f32 {
        self.default_value
    }

    #[must_use]
    pub fn min_value(&self) -> f32 {
        self.min_value
    }

    #[must_use]
    pub fn max_value(&self) -> f32 {
        self.max_value
    }

    #[must_use]
    pub fn automation_rate(&self) -> AutomationRate {
        self.automation_rate
    }

    pub fn set_automation_rate(&mut self, rate: AutomationRate) {
        self.automation_rate = rate;
    }

    fn insert_event(&mut self, event: ParamEvent) {
        self.events.push(event);
        self.events
            .sort_by(|a, b| a.time().total_cmp(&b.time()));
    }

    /// Schedules an instantaneous value change at `start_time` seconds.
    pub fn set_value_at_time(&mut self, value: f32, start_time: f64) -> Result<(), WebAudioError> {
        if !start_time.is_finite() || start_time < 0.0 || !value.is_finite() {
            return Err(WebAudioError::InvalidParameter(
                "setValueAtTime requires finite non-negative time and finite value".into(),
            ));
        }
        self.insert_event(ParamEvent::SetValue {
            value: value.clamp(self.min_value, self.max_value),
            time: start_time,
        });
        Ok(())
    }

    /// Schedules a linear ramp to `value` ending at `end_time` seconds.
    pub fn linear_ramp_to_value_at_time(
        &mut self,
        value: f32,
        end_time: f64,
    ) -> Result<(), WebAudioError> {
        if !end_time.is_finite() || end_time < 0.0 || !value.is_finite() {
            return Err(WebAudioError::InvalidParameter(
                "linearRampToValueAtTime requires finite non-negative time and finite value".into(),
            ));
        }
        self.insert_event(ParamEvent::LinearRamp {
            value: value.clamp(self.min_value, self.max_value),
            end_time,
        });
        Ok(())
    }

    /// Schedules an exponential ramp to `value` ending at `end_time` seconds.
    /// Per W3C spec, `value` must be non-zero.
    pub fn exponential_ramp_to_value_at_time(
        &mut self,
        value: f32,
        end_time: f64,
    ) -> Result<(), WebAudioError> {
        if !end_time.is_finite() || end_time < 0.0 || !value.is_finite() || value == 0.0 {
            return Err(WebAudioError::InvalidParameter(
                "exponentialRampToValueAtTime requires non-zero finite value and non-negative time"
                    .into(),
            ));
        }
        self.insert_event(ParamEvent::ExponentialRamp {
            value: value.clamp(self.min_value, self.max_value),
            end_time,
        });
        Ok(())
    }

    /// Schedules an exponential approach toward `target` starting at `start_time` with `time_constant`.
    pub fn set_target_at_time(
        &mut self,
        target: f32,
        start_time: f64,
        time_constant: f64,
    ) -> Result<(), WebAudioError> {
        if !start_time.is_finite()
            || start_time < 0.0
            || !time_constant.is_finite()
            || time_constant < 0.0
            || !target.is_finite()
        {
            return Err(WebAudioError::InvalidParameter(
                "setTargetAtTime requires finite non-negative times and finite target".into(),
            ));
        }
        self.insert_event(ParamEvent::SetTarget {
            target: target.clamp(self.min_value, self.max_value),
            start_time,
            time_constant,
        });
        Ok(())
    }

    /// Schedules an array of values uniformly spaced over `[start_time, start_time + duration]`.
    pub fn set_value_curve_at_time(
        &mut self,
        values: &[f32],
        start_time: f64,
        duration: f64,
    ) -> Result<(), WebAudioError> {
        if values.len() < 2
            || !start_time.is_finite()
            || start_time < 0.0
            || !duration.is_finite()
            || duration <= 0.0
        {
            return Err(WebAudioError::InvalidParameter(
                "setValueCurveAtTime requires >=2 values, non-negative start_time, positive duration"
                    .into(),
            ));
        }
        let clamped = values
            .iter()
            .map(|v| v.clamp(self.min_value, self.max_value))
            .collect();
        self.insert_event(ParamEvent::SetValueCurve {
            values: clamped,
            start_time,
            duration,
        });
        Ok(())
    }

    /// Cancels all scheduled events at or after `cancel_time`.
    pub fn cancel_scheduled_values(&mut self, cancel_time: f64) {
        self.events.retain(|e| e.time() < cancel_time);
    }

    /// Cancels events at or after `cancel_time` and holds the computed value at `cancel_time`.
    pub fn cancel_and_hold_at_time(&mut self, cancel_time: f64) {
        let held = self.value_at(cancel_time);
        self.events.retain(|e| e.time() < cancel_time);
        self.insert_event(ParamEvent::SetValue {
            value: held,
            time: cancel_time,
        });
    }

    /// Evaluates the parameter's automated value at `time_secs`.
    #[must_use]
    pub fn value_at(&self, time_secs: f64) -> f32 {
        if self.events.is_empty() {
            return self.base_value;
        }

        let mut current_val = self.base_value;
        let mut current_time = 0.0_f64;

        for (idx, event) in self.events.iter().enumerate() {
            match event {
                ParamEvent::SetValue { value, time } => {
                    if time_secs < *time {
                        return current_val;
                    }
                    current_val = *value;
                    current_time = *time;
                }
                ParamEvent::LinearRamp { value, end_time } => {
                    if time_secs < *end_time {
                        let span = (*end_time - current_time).max(1e-12);
                        let frac = ((time_secs - current_time) / span).clamp(0.0, 1.0) as f32;
                        return (current_val + (*value - current_val) * frac)
                            .clamp(self.min_value, self.max_value);
                    }
                    current_val = *value;
                    current_time = *end_time;
                }
                ParamEvent::ExponentialRamp { value, end_time } => {
                    if time_secs < *end_time {
                        let span = (*end_time - current_time).max(1e-12);
                        let frac = ((time_secs - current_time) / span).clamp(0.0, 1.0);
                        let out = if current_val == 0.0 || (current_val > 0.0) != (*value > 0.0) {
                            current_val
                        } else {
                            let ratio = (*value as f64) / (current_val as f64);
                            (current_val as f64 * ratio.powf(frac)) as f32
                        };
                        return out.clamp(self.min_value, self.max_value);
                    }
                    current_val = *value;
                    current_time = *end_time;
                }
                ParamEvent::SetTarget {
                    target,
                    start_time,
                    time_constant,
                } => {
                    if time_secs < *start_time {
                        return current_val;
                    }
                    let next_event_time = self.events.get(idx + 1).map(|e| e.time());
                    let eval_time = match next_event_time {
                        Some(nt) if time_secs >= nt => nt,
                        _ => time_secs,
                    };
                    let computed = if *time_constant <= 0.0 {
                        *target
                    } else {
                        let dt = eval_time - *start_time;
                        let decay = (-dt / *time_constant).exp() as f32;
                        *target + (current_val - *target) * decay
                    };
                    if next_event_time.is_none_or(|nt| time_secs < nt) {
                        return computed.clamp(self.min_value, self.max_value);
                    }
                    current_val = computed;
                    current_time = eval_time;
                }
                ParamEvent::SetValueCurve {
                    values,
                    start_time,
                    duration,
                } => {
                    if time_secs < *start_time {
                        return current_val;
                    }
                    let end_time = *start_time + *duration;
                    if time_secs < end_time {
                        let norm = ((time_secs - *start_time) / *duration).clamp(0.0, 1.0);
                        let pos = norm * ((values.len() - 1) as f64);
                        let i0 = (pos.floor() as usize).min(values.len() - 1);
                        let i1 = (i0 + 1).min(values.len() - 1);
                        let frac = (pos - i0 as f64) as f32;
                        return (values[i0] + (values[i1] - values[i0]) * frac)
                            .clamp(self.min_value, self.max_value);
                    }
                    current_val = *values.last().unwrap_or(&current_val);
                    current_time = end_time;
                }
            }
        }

        current_val.clamp(self.min_value, self.max_value)
    }

    /// Fills a 128-sample render quantum buffer with parameter values.
    pub fn fill_block(&self, start_time: f64, sample_rate: f32, out: &mut [f32; RENDER_QUANTUM_FRAMES]) {
        if self.events.is_empty() || self.automation_rate == AutomationRate::KRate {
            let v = self.value_at(start_time);
            out.fill(v);
            return;
        }
        let inv_sr = 1.0 / f64::from(sample_rate);
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.value_at(start_time + (i as f64) * inv_sr);
        }
    }
}

// ---------------------------------------------------------------------------
// AudioBuffer
// ---------------------------------------------------------------------------

/// Multi-channel PCM audio buffer (`AudioBuffer`).
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    channels: Vec<Vec<f32>>,
    length: usize,
    sample_rate: f32,
}

impl AudioBuffer {
    /// Allocates a silent `AudioBuffer` with `number_of_channels`, `length` frames, and `sample_rate`.
    pub fn new(
        number_of_channels: usize,
        length: usize,
        sample_rate: f32,
    ) -> Result<Self, WebAudioError> {
        if number_of_channels == 0 || number_of_channels > 32 {
            return Err(WebAudioError::InvalidParameter(
                "number_of_channels must be in 1..=32".into(),
            ));
        }
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(WebAudioError::InvalidParameter(
                "sample_rate must be positive and finite".into(),
            ));
        }
        Ok(Self {
            channels: vec![vec![0.0; length]; number_of_channels],
            length,
            sample_rate,
        })
    }

    /// Constructs an `AudioBuffer` from existing per-channel sample vectors.
    pub fn from_channels(channels: Vec<Vec<f32>>, sample_rate: f32) -> Result<Self, WebAudioError> {
        if channels.is_empty() || channels.len() > 32 {
            return Err(WebAudioError::InvalidParameter(
                "channels must be non-empty and <= 32".into(),
            ));
        }
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(WebAudioError::InvalidParameter(
                "sample_rate must be positive and finite".into(),
            ));
        }
        let length = channels[0].len();
        for ch in &channels {
            if ch.len() != length {
                return Err(WebAudioError::BufferLengthMismatch {
                    expected: length,
                    actual: ch.len(),
                });
            }
        }
        Ok(Self {
            channels,
            length,
            sample_rate,
        })
    }

    #[must_use]
    pub fn number_of_channels(&self) -> usize {
        self.channels.len()
    }

    #[must_use]
    pub fn length(&self) -> usize {
        self.length
    }

    #[must_use]
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    #[must_use]
    pub fn duration(&self) -> f64 {
        (self.length as f64) / f64::from(self.sample_rate)
    }

    pub fn channel_data(&self, channel: usize) -> Result<&[f32], WebAudioError> {
        self.channels
            .get(channel)
            .map(Vec::as_slice)
            .ok_or(WebAudioError::ChannelOutOfRange {
                channel,
                available: self.channels.len(),
            })
    }

    pub fn channel_data_mut(&mut self, channel: usize) -> Result<&mut [f32], WebAudioError> {
        let available = self.channels.len();
        self.channels
            .get_mut(channel)
            .map(Vec::as_mut_slice)
            .ok_or(WebAudioError::ChannelOutOfRange { channel, available })
    }

    /// Copies samples from `channel` starting at `buffer_offset` into `destination`.
    pub fn copy_from_channel(
        &self,
        destination: &mut [f32],
        channel: usize,
        buffer_offset: usize,
    ) -> Result<(), WebAudioError> {
        let src = self.channel_data(channel)?;
        if buffer_offset >= src.len() {
            destination.fill(0.0);
            return Ok(());
        }
        let available = src.len() - buffer_offset;
        let n = destination.len().min(available);
        destination[..n].copy_from_slice(&src[buffer_offset..buffer_offset + n]);
        if n < destination.len() {
            destination[n..].fill(0.0);
        }
        Ok(())
    }

    /// Copies samples from `source` into `channel` starting at `buffer_offset`.
    pub fn copy_to_channel(
        &mut self,
        source: &[f32],
        channel: usize,
        buffer_offset: usize,
    ) -> Result<(), WebAudioError> {
        let dst = self.channel_data_mut(channel)?;
        if buffer_offset >= dst.len() {
            return Ok(());
        }
        let n = source.len().min(dst.len() - buffer_offset);
        dst[buffer_offset..buffer_offset + n].copy_from_slice(&source[..n]);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Render Quantum Bus
// ---------------------------------------------------------------------------

/// Fixed 128-frame multi-channel audio bus passed between nodes during a render quantum.
#[derive(Debug, Clone)]
pub struct AudioBus {
    channels: Vec<[f32; RENDER_QUANTUM_FRAMES]>,
}

impl AudioBus {
    #[must_use]
    pub fn new(num_channels: usize) -> Self {
        Self {
            channels: vec![[0.0; RENDER_QUANTUM_FRAMES]; num_channels.max(1)],
        }
    }

    #[must_use]
    pub fn num_channels(&self) -> usize {
        self.channels.len()
    }

    pub fn clear(&mut self) {
        for ch in &mut self.channels {
            ch.fill(0.0);
        }
    }

    /// Sums `other` into `self` with W3C speaker up/down-mixing (mono <-> stereo, N-ch).
    pub fn sum_from(&mut self, other: &Self) {
        let dst_ch = self.channels.len();
        let src_ch = other.channels.len();
        if dst_ch == src_ch {
            for (d, s) in self.channels.iter_mut().zip(&other.channels) {
                for i in 0..RENDER_QUANTUM_FRAMES {
                    d[i] += s[i];
                }
            }
        } else if src_ch == 1 && dst_ch >= 2 {
            // Mono up-mix to L/R
            let s = &other.channels[0];
            for d in self.channels.iter_mut().take(2) {
                for i in 0..RENDER_QUANTUM_FRAMES {
                    d[i] += s[i];
                }
            }
        } else if src_ch >= 2 && dst_ch == 1 {
            // Stereo down-mix to mono: 0.5 * (L + R)
            let d = &mut self.channels[0];
            let l = &other.channels[0];
            let r = &other.channels[1];
            for i in 0..RENDER_QUANTUM_FRAMES {
                d[i] += 0.5 * (l[i] + r[i]);
            }
        } else {
            let n = dst_ch.min(src_ch);
            for c in 0..n {
                for i in 0..RENDER_QUANTUM_FRAMES {
                    self.channels[c][i] += other.channels[c][i];
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// OscillatorNode & PeriodicWave
// ---------------------------------------------------------------------------

/// Waveform shape for `OscillatorNode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscillatorType {
    Sine,
    Square,
    Sawtooth,
    Triangle,
    Custom,
}

/// Custom Fourier-series periodic waveform (`PeriodicWave`).
#[derive(Debug, Clone, PartialEq)]
pub struct PeriodicWave {
    real: Vec<f32>,
    imag: Vec<f32>,
}

impl PeriodicWave {
    /// Creates a `PeriodicWave` from cosine (`real`) and sine (`imag`) Fourier coefficients.
    pub fn new(real: Vec<f32>, imag: Vec<f32>) -> Result<Self, WebAudioError> {
        if real.len() != imag.len() || real.is_empty() {
            return Err(WebAudioError::InvalidParameter(
                "PeriodicWave real and imag must be non-empty and equal length".into(),
            ));
        }
        Ok(Self { real, imag })
    }

    #[must_use]
    pub fn sample(&self, phase_0_to_1: f32) -> f32 {
        let theta = phase_0_to_1 * TAU;
        let mut sum = 0.0_f32;
        for (k, (&a, &b)) in self.real.iter().zip(&self.imag).enumerate().skip(1) {
            let angle = (k as f32) * theta;
            sum += a * angle.cos() + b * angle.sin();
        }
        sum
    }
}

/// W3C `OscillatorNode`.
#[derive(Debug, Clone)]
pub struct OscillatorNode {
    pub oscillator_type: OscillatorType,
    pub frequency: AudioParam,
    pub detune: AudioParam,
    pub periodic_wave: Option<PeriodicWave>,
    start_time: Option<f64>,
    stop_time: Option<f64>,
    phase: f64,
}

impl OscillatorNode {
    #[must_use]
    pub fn new(sample_rate: f32) -> Self {
        let nyquist = sample_rate * 0.5;
        Self {
            oscillator_type: OscillatorType::Sine,
            frequency: AudioParam::new(440.0, -nyquist, nyquist, AutomationRate::ARate),
            detune: AudioParam::new(0.0, -4800.0, 4800.0, AutomationRate::ARate),
            periodic_wave: None,
            start_time: None,
            stop_time: None,
            phase: 0.0,
        }
    }

    pub fn start(&mut self, when: f64) {
        self.start_time = Some(when.max(0.0));
    }

    pub fn stop(&mut self, when: f64) {
        self.stop_time = Some(when.max(0.0));
    }

    pub fn set_periodic_wave(&mut self, wave: PeriodicWave) {
        self.periodic_wave = Some(wave);
        self.oscillator_type = OscillatorType::Custom;
    }

    fn eval_waveform(&self, phase: f32) -> f32 {
        match self.oscillator_type {
            OscillatorType::Sine => (phase * TAU).sin(),
            OscillatorType::Square => {
                if phase < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            OscillatorType::Sawtooth => 2.0 * phase - 1.0,
            OscillatorType::Triangle => {
                if phase < 0.25 {
                    4.0 * phase
                } else if phase < 0.75 {
                    2.0 - 4.0 * phase
                } else {
                    4.0 * phase - 4.0
                }
            }
            OscillatorType::Custom => self
                .periodic_wave
                .as_ref()
                .map_or(0.0, |w| w.sample(phase)),
        }
    }

    pub fn process(&mut self, start_time: f64, sample_rate: f32, out: &mut AudioBus) {
        out.clear();
        let Some(t_start) = self.start_time else {
            return;
        };
        let mut freqs = [0.0_f32; RENDER_QUANTUM_FRAMES];
        let mut detunes = [0.0_f32; RENDER_QUANTUM_FRAMES];
        self.frequency.fill_block(start_time, sample_rate, &mut freqs);
        self.detune.fill_block(start_time, sample_rate, &mut detunes);

        let inv_sr = 1.0 / f64::from(sample_rate);
        for i in 0..RENDER_QUANTUM_FRAMES {
            let t = start_time + (i as f64) * inv_sr;
            if t < t_start {
                continue;
            }
            if let Some(t_stop) = self.stop_time
                && t >= t_stop
            {
                continue;
            }
            let effective_freq =
                f64::from(freqs[i]) * 2.0_f64.powf(f64::from(detunes[i]) / 1200.0);
            let sample = self.eval_waveform(self.phase as f32);
            for ch in &mut out.channels {
                ch[i] = sample;
            }
            self.phase = (self.phase + effective_freq * inv_sr).rem_euclid(1.0);
        }
    }
}

// ---------------------------------------------------------------------------
// AudioBufferSourceNode
// ---------------------------------------------------------------------------

/// W3C `AudioBufferSourceNode` with fractional playback, looping, and detune.
#[derive(Debug, Clone)]
pub struct AudioBufferSourceNode {
    pub buffer: Option<AudioBuffer>,
    pub playback_rate: AudioParam,
    pub detune: AudioParam,
    pub loop_enabled: bool,
    pub loop_start: f64,
    pub loop_end: f64,
    start_time: Option<f64>,
    stop_time: Option<f64>,
    offset_secs: f64,
    duration_secs: Option<f64>,
    cursor_frames: f64,
    started: bool,
}

impl AudioBufferSourceNode {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: None,
            playback_rate: AudioParam::new(1.0, 0.0, 16.0, AutomationRate::KRate),
            detune: AudioParam::new(0.0, -4800.0, 4800.0, AutomationRate::KRate),
            loop_enabled: false,
            loop_start: 0.0,
            loop_end: 0.0,
            start_time: None,
            stop_time: None,
            offset_secs: 0.0,
            duration_secs: None,
            cursor_frames: 0.0,
            started: false,
        }
    }

    pub fn start(&mut self, when: f64, offset: Option<f64>, duration: Option<f64>) {
        self.start_time = Some(when.max(0.0));
        self.offset_secs = offset.unwrap_or(0.0).max(0.0);
        self.duration_secs = duration.map(|d| d.max(0.0));
        self.started = false;
    }

    pub fn stop(&mut self, when: f64) {
        self.stop_time = Some(when.max(0.0));
    }

    pub fn process(&mut self, start_time: f64, sample_rate: f32, out: &mut AudioBus) {
        out.clear();
        let Some(t_start) = self.start_time else {
            return;
        };
        let Some(buf) = &self.buffer else {
            return;
        };
        if buf.length() == 0 {
            return;
        }

        let mut rates = [1.0_f32; RENDER_QUANTUM_FRAMES];
        let mut detunes = [0.0_f32; RENDER_QUANTUM_FRAMES];
        self.playback_rate.fill_block(start_time, sample_rate, &mut rates);
        self.detune.fill_block(start_time, sample_rate, &mut detunes);

        let inv_sr = 1.0 / f64::from(sample_rate);
        let buf_sr = f64::from(buf.sample_rate());
        let loop_start_frame = (self.loop_start * buf_sr).clamp(0.0, buf.length() as f64);
        let loop_end_frame = if self.loop_end > self.loop_start {
            (self.loop_end * buf_sr).min(buf.length() as f64)
        } else {
            buf.length() as f64
        };

        for i in 0..RENDER_QUANTUM_FRAMES {
            let t = start_time + (i as f64) * inv_sr;
            if t < t_start {
                continue;
            }
            if !self.started {
                self.cursor_frames = self.offset_secs * buf_sr;
                self.started = true;
            }
            if let Some(t_stop) = self.stop_time
                && t >= t_stop
            {
                continue;
            }
            if let Some(dur) = self.duration_secs
                && t >= t_start + dur
            {
                continue;
            }

            if self.loop_enabled && loop_end_frame > loop_start_frame {
                if self.cursor_frames >= loop_end_frame {
                    let span = loop_end_frame - loop_start_frame;
                    self.cursor_frames =
                        loop_start_frame + (self.cursor_frames - loop_start_frame).rem_euclid(span);
                }
            } else if self.cursor_frames >= buf.length() as f64 {
                continue;
            }

            let idx0 = (self.cursor_frames.floor() as usize).min(buf.length() - 1);
            let idx1 = if idx0 + 1 < buf.length() {
                idx0 + 1
            } else if self.loop_enabled {
                (loop_start_frame.floor() as usize).min(buf.length() - 1)
            } else {
                idx0
            };
            let frac = (self.cursor_frames - idx0 as f64) as f32;

            let out_channels = out.channels.len().min(buf.number_of_channels());
            for ch in 0..out_channels {
                let s0 = buf.channels[ch][idx0];
                let s1 = buf.channels[ch][idx1];
                out.channels[ch][i] = s0 + (s1 - s0) * frac;
            }
            // If buffer is mono and output bus is stereo, duplicate to channel 1.
            if buf.number_of_channels() == 1 && out.channels.len() >= 2 {
                out.channels[1][i] = out.channels[0][i];
            }

            let rate = f64::from(rates[i]) * 2.0_f64.powf(f64::from(detunes[i]) / 1200.0);
            self.cursor_frames += rate * (buf_sr / f64::from(sample_rate));
        }
    }
}

impl Default for AudioBufferSourceNode {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// GainNode
// ---------------------------------------------------------------------------

/// W3C `GainNode` applying sample-accurate `gain` automation.
#[derive(Debug, Clone)]
pub struct GainNode {
    pub gain: AudioParam,
}

impl GainNode {
    #[must_use]
    pub fn new() -> Self {
        Self {
            gain: AudioParam::new(1.0, f32::NEG_INFINITY, f32::INFINITY, AutomationRate::ARate),
        }
    }

    pub fn process(&self, start_time: f64, sample_rate: f32, input: &AudioBus, out: &mut AudioBus) {
        let mut gains = [1.0_f32; RENDER_QUANTUM_FRAMES];
        self.gain.fill_block(start_time, sample_rate, &mut gains);
        let n_ch = out.channels.len().min(input.channels.len());
        for c in 0..n_ch {
            for ((dst, &src), &g) in out.channels[c]
                .iter_mut()
                .zip(&input.channels[c])
                .zip(&gains)
            {
                *dst = src * g;
            }
        }
    }
}

impl Default for GainNode {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// BiquadFilterNode (RBJ Audio EQ Cookbook / W3C Web Audio API)
// ---------------------------------------------------------------------------

/// Filter type for `BiquadFilterNode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiquadFilterType {
    Lowpass,
    Highpass,
    Bandpass,
    Lowshelf,
    Highshelf,
    Peaking,
    Notch,
    Allpass,
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadChannelState {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

/// W3C `BiquadFilterNode` with all 8 RBJ filter types and `get_frequency_response`.
#[derive(Debug, Clone)]
pub struct BiquadFilterNode {
    pub filter_type: BiquadFilterType,
    pub frequency: AudioParam,
    pub detune: AudioParam,
    pub q: AudioParam,
    pub gain: AudioParam,
    states: Vec<BiquadChannelState>,
}

impl BiquadFilterNode {
    #[must_use]
    pub fn new(sample_rate: f32) -> Self {
        let nyquist = sample_rate * 0.5;
        Self {
            filter_type: BiquadFilterType::Lowpass,
            frequency: AudioParam::new(350.0, 10.0, nyquist, AutomationRate::ARate),
            detune: AudioParam::new(0.0, -4800.0, 4800.0, AutomationRate::ARate),
            q: AudioParam::new(1.0, 0.0001, 1000.0, AutomationRate::ARate),
            gain: AudioParam::new(0.0, -40.0, 40.0, AutomationRate::ARate),
            states: vec![BiquadChannelState::default(); 2],
        }
    }

    fn compute_coeffs(
        filter_type: BiquadFilterType,
        freq_hz: f64,
        q: f64,
        gain_db: f64,
        sample_rate: f64,
    ) -> BiquadCoeffs {
        let nyquist = sample_rate * 0.5;
        let clamped_f = freq_hz.clamp(1.0, nyquist - 1.0);
        let w0 = 2.0 * std::f64::consts::PI * clamped_f / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();

        let (b0, b1, b2, a0, a1, a2) = match filter_type {
            BiquadFilterType::Lowpass => {
                // W3C Web Audio defines Q in dB for lowpass/highpass: Q_lin = 10^(Q_db/20)
                let q_lin = 10.0_f64.powf(q / 20.0).max(1e-6);
                let alpha = sin_w0 / (2.0 * q_lin);
                let b1 = 1.0 - cos_w0;
                let b0 = b1 * 0.5;
                let b2 = b0;
                let a0 = 1.0 + alpha;
                let a1 = -2.0 * cos_w0;
                let a2 = 1.0 - alpha;
                (b0, b1, b2, a0, a1, a2)
            }
            BiquadFilterType::Highpass => {
                let q_lin = 10.0_f64.powf(q / 20.0).max(1e-6);
                let alpha = sin_w0 / (2.0 * q_lin);
                let b0 = (1.0 + cos_w0) * 0.5;
                let b1 = -(1.0 + cos_w0);
                let b2 = b0;
                let a0 = 1.0 + alpha;
                let a1 = -2.0 * cos_w0;
                let a2 = 1.0 - alpha;
                (b0, b1, b2, a0, a1, a2)
            }
            BiquadFilterType::Bandpass => {
                let alpha = sin_w0 / (2.0 * q.max(1e-6));
                (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            BiquadFilterType::Notch => {
                let alpha = sin_w0 / (2.0 * q.max(1e-6));
                (
                    1.0,
                    -2.0 * cos_w0,
                    1.0,
                    1.0 + alpha,
                    -2.0 * cos_w0,
                    1.0 - alpha,
                )
            }
            BiquadFilterType::Allpass => {
                let alpha = sin_w0 / (2.0 * q.max(1e-6));
                (
                    1.0 - alpha,
                    -2.0 * cos_w0,
                    1.0 + alpha,
                    1.0 + alpha,
                    -2.0 * cos_w0,
                    1.0 - alpha,
                )
            }
            BiquadFilterType::Peaking => {
                let a = 10.0_f64.powf(gain_db / 40.0);
                let alpha = sin_w0 / (2.0 * q.max(1e-6));
                (
                    1.0 + alpha * a,
                    -2.0 * cos_w0,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos_w0,
                    1.0 - alpha / a,
                )
            }
            BiquadFilterType::Lowshelf => {
                let a = 10.0_f64.powf(gain_db / 40.0);
                let alpha = sin_w0 / 2.0 * 2.0_f64.sqrt();
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
                let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
                let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
                let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
                let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
                let a2 = (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha;
                (b0, b1, b2, a0, a1, a2)
            }
            BiquadFilterType::Highshelf => {
                let a = 10.0_f64.powf(gain_db / 40.0);
                let alpha = sin_w0 / 2.0 * 2.0_f64.sqrt();
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
                let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
                let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
                let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
                let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
                let a2 = (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha;
                (b0, b1, b2, a0, a1, a2)
            }
        };

        let inv_a0 = 1.0 / a0;
        BiquadCoeffs {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        }
    }

    pub fn process(
        &mut self,
        start_time: f64,
        sample_rate: f32,
        input: &AudioBus,
        out: &mut AudioBus,
    ) {
        let n_ch = out.channels.len().min(input.channels.len());
        if self.states.len() < n_ch {
            self.states.resize(n_ch, BiquadChannelState::default());
        }

        let mut freqs = [0.0_f32; RENDER_QUANTUM_FRAMES];
        let mut detunes = [0.0_f32; RENDER_QUANTUM_FRAMES];
        let mut qs = [0.0_f32; RENDER_QUANTUM_FRAMES];
        let mut gains = [0.0_f32; RENDER_QUANTUM_FRAMES];

        self.frequency.fill_block(start_time, sample_rate, &mut freqs);
        self.detune.fill_block(start_time, sample_rate, &mut detunes);
        self.q.fill_block(start_time, sample_rate, &mut qs);
        self.gain.fill_block(start_time, sample_rate, &mut gains);

        let sr = f64::from(sample_rate);
        for i in 0..RENDER_QUANTUM_FRAMES {
            let eff_freq = f64::from(freqs[i]) * 2.0_f64.powf(f64::from(detunes[i]) / 1200.0);
            let c = Self::compute_coeffs(
                self.filter_type,
                eff_freq,
                f64::from(qs[i]),
                f64::from(gains[i]),
                sr,
            );
            for ch in 0..n_ch {
                let st = &mut self.states[ch];
                let x = f64::from(input.channels[ch][i]);
                let y = c.b0 * x + c.b1 * st.x1 + c.b2 * st.x2 - c.a1 * st.y1 - c.a2 * st.y2;
                st.x2 = st.x1;
                st.x1 = x;
                st.y2 = st.y1;
                st.y1 = y;
                out.channels[ch][i] = y as f32;
            }
        }
    }

    /// Evaluates the magnitude and phase response at the requested `frequency_hz` array.
    pub fn get_frequency_response(
        &self,
        sample_rate: f32,
        frequency_hz: &[f32],
        mag_response: &mut [f32],
        phase_response: &mut [f32],
    ) -> Result<(), WebAudioError> {
        if frequency_hz.len() != mag_response.len() || frequency_hz.len() != phase_response.len() {
            return Err(WebAudioError::BufferLengthMismatch {
                expected: frequency_hz.len(),
                actual: mag_response.len().min(phase_response.len()),
            });
        }
        let eff_freq =
            f64::from(self.frequency.value()) * 2.0_f64.powf(f64::from(self.detune.value()) / 1200.0);
        let c = Self::compute_coeffs(
            self.filter_type,
            eff_freq,
            f64::from(self.q.value()),
            f64::from(self.gain.value()),
            f64::from(sample_rate),
        );

        for (i, &f_hz) in frequency_hz.iter().enumerate() {
            let omega = 2.0 * std::f64::consts::PI * f64::from(f_hz) / f64::from(sample_rate);
            let cos1 = omega.cos();
            let sin1 = (-omega).sin();
            let cos2 = (2.0 * omega).cos();
            let sin2 = (-2.0 * omega).sin();

            let num_re = c.b0 + c.b1 * cos1 + c.b2 * cos2;
            let num_im = c.b1 * sin1 + c.b2 * sin2;
            let den_re = 1.0 + c.a1 * cos1 + c.a2 * cos2;
            let den_im = c.a1 * sin1 + c.a2 * sin2;

            let den_mag2 = (den_re * den_re + den_im * den_im).max(1e-24);
            let h_re = (num_re * den_re + num_im * den_im) / den_mag2;
            let h_im = (num_im * den_re - num_re * den_im) / den_mag2;

            mag_response[i] = (h_re * h_re + h_im * h_im).sqrt() as f32;
            phase_response[i] = h_im.atan2(h_re) as f32;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// DelayNode
// ---------------------------------------------------------------------------

/// W3C `DelayNode` using a per-channel ring buffer with linear interpolation.
#[derive(Debug, Clone)]
pub struct DelayNode {
    pub delay_time: AudioParam,
    max_delay_time: f64,
    buffers: Vec<Vec<f32>>,
    write_pos: usize,
}

impl DelayNode {
    pub fn new(sample_rate: f32, max_delay_time: f64) -> Result<Self, WebAudioError> {
        if !max_delay_time.is_finite() || max_delay_time <= 0.0 || max_delay_time >= 180.0 {
            return Err(WebAudioError::InvalidParameter(
                "maxDelayTime must be in (0, 180)".into(),
            ));
        }
        let ring_len = ((max_delay_time * f64::from(sample_rate)).ceil() as usize) + 2;
        Ok(Self {
            delay_time: AudioParam::new(0.0, 0.0, max_delay_time as f32, AutomationRate::ARate),
            max_delay_time,
            buffers: vec![vec![0.0; ring_len]; 2],
            write_pos: 0,
        })
    }

    #[must_use]
    pub fn max_delay_time(&self) -> f64 {
        self.max_delay_time
    }

    pub fn process(
        &mut self,
        start_time: f64,
        sample_rate: f32,
        input: &AudioBus,
        out: &mut AudioBus,
    ) {
        let n_ch = out.channels.len().min(input.channels.len());
        let ring_len = self.buffers[0].len();
        if self.buffers.len() < n_ch {
            self.buffers.resize(n_ch, vec![0.0; ring_len]);
        }

        let mut delays = [0.0_f32; RENDER_QUANTUM_FRAMES];
        self.delay_time.fill_block(start_time, sample_rate, &mut delays);

        for (i, &delay_sec) in delays.iter().enumerate() {
            let delay_samples = (f64::from(delay_sec) * f64::from(sample_rate))
                .clamp(0.0, (ring_len - 2) as f64);
            let d_floor = delay_samples.floor() as usize;
            let frac = (delay_samples - d_floor as f64) as f32;

            let idx0 = (self.write_pos + ring_len - d_floor) % ring_len;
            let idx1 = (idx0 + ring_len - 1) % ring_len;

            for ch in 0..n_ch {
                self.buffers[ch][self.write_pos] = input.channels[ch][i];
                let s0 = self.buffers[ch][idx0];
                let s1 = self.buffers[ch][idx1];
                out.channels[ch][i] = s0 + (s1 - s0) * frac;
            }
            self.write_pos = (self.write_pos + 1) % ring_len;
        }
    }
}

// ---------------------------------------------------------------------------
// StereoPannerNode
// ---------------------------------------------------------------------------

/// W3C `StereoPannerNode` using the equal-power panning law.
#[derive(Debug, Clone)]
pub struct StereoPannerNode {
    pub pan: AudioParam,
}

impl StereoPannerNode {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pan: AudioParam::new(0.0, -1.0, 1.0, AutomationRate::ARate),
        }
    }

    pub fn process(&self, start_time: f64, sample_rate: f32, input: &AudioBus, out: &mut AudioBus) {
        out.clear();
        let mut pans = [0.0_f32; RENDER_QUANTUM_FRAMES];
        self.pan.fill_block(start_time, sample_rate, &mut pans);

        let src_ch = input.channels.len();
        if out.channels.len() < 2 {
            return;
        }
        for (i, &raw_pan) in pans.iter().enumerate() {
            let pan = raw_pan.clamp(-1.0, 1.0);
            if src_ch == 1 {
                let x = (pan + 1.0) * 0.5;
                let gain_l = (x * FRAC_PI_2).cos();
                let gain_r = (x * FRAC_PI_2).sin();
                let s = input.channels[0][i];
                out.channels[0][i] = s * gain_l;
                out.channels[1][i] = s * gain_r;
            } else {
                let l = input.channels[0][i];
                let r = input.channels[1][i];
                let x = if pan <= 0.0 { pan + 1.0 } else { pan };
                let gain_l = (x * FRAC_PI_2).cos();
                let gain_r = (x * FRAC_PI_2).sin();
                if pan <= 0.0 {
                    out.channels[0][i] = l + r * gain_l;
                    out.channels[1][i] = r * gain_r;
                } else {
                    out.channels[0][i] = l * gain_l;
                    out.channels[1][i] = r + l * gain_r;
                }
            }
        }
    }
}

impl Default for StereoPannerNode {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// DynamicsCompressorNode
// ---------------------------------------------------------------------------

/// W3C `DynamicsCompressorNode` with soft-knee gain reduction and attack/release smoothing.
#[derive(Debug, Clone)]
pub struct DynamicsCompressorNode {
    pub threshold: AudioParam,
    pub knee: AudioParam,
    pub ratio: AudioParam,
    pub attack: AudioParam,
    pub release: AudioParam,
    envelope_db: f32,
    reduction_db: f32,
}

impl DynamicsCompressorNode {
    #[must_use]
    pub fn new() -> Self {
        Self {
            threshold: AudioParam::new(-24.0, -100.0, 0.0, AutomationRate::KRate),
            knee: AudioParam::new(30.0, 0.0, 40.0, AutomationRate::KRate),
            ratio: AudioParam::new(12.0, 1.0, 20.0, AutomationRate::KRate),
            attack: AudioParam::new(0.003, 0.0, 1.0, AutomationRate::KRate),
            release: AudioParam::new(0.25, 0.0, 1.0, AutomationRate::KRate),
            envelope_db: -100.0,
            reduction_db: 0.0,
        }
    }

    #[must_use]
    pub fn reduction(&self) -> f32 {
        self.reduction_db
    }

    pub fn process(
        &mut self,
        start_time: f64,
        sample_rate: f32,
        input: &AudioBus,
        out: &mut AudioBus,
    ) {
        let thresh = self.threshold.value_at(start_time);
        let knee = self.knee.value_at(start_time);
        let ratio = self.ratio.value_at(start_time).max(1.0);
        let attack_s = self.attack.value_at(start_time).max(1e-4);
        let release_s = self.release.value_at(start_time).max(1e-4);

        let alpha_atk = (-1.0 / (attack_s * sample_rate)).exp();
        let alpha_rel = (-1.0 / (release_s * sample_rate)).exp();
        let n_ch = out.channels.len().min(input.channels.len());

        for i in 0..RENDER_QUANTUM_FRAMES {
            let mut peak = 0.0_f32;
            for chan in input.channels.iter().take(n_ch) {
                peak = peak.max(chan[i].abs());
            }
            let level_db = if peak > 1e-6 {
                20.0 * peak.log10()
            } else {
                -120.0
            };

            let alpha = if level_db > self.envelope_db {
                alpha_atk
            } else {
                alpha_rel
            };
            self.envelope_db = alpha * self.envelope_db + (1.0 - alpha) * level_db;

            let half_knee = knee * 0.5;
            let overshoot = self.envelope_db - thresh;
            let gain_db = if knee > 0.0 && overshoot > -half_knee && overshoot < half_knee {
                let x = overshoot + half_knee;
                ((1.0 / ratio - 1.0) * x * x) / (2.0 * knee)
            } else if overshoot >= half_knee {
                overshoot * (1.0 / ratio - 1.0)
            } else {
                0.0
            };

            self.reduction_db = gain_db;
            let linear_gain = 10.0_f32.powf(gain_db / 20.0);
            for ch in 0..n_ch {
                out.channels[ch][i] = input.channels[ch][i] * linear_gain;
            }
        }
    }
}

impl Default for DynamicsCompressorNode {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// AnalyserNode & Pure-Rust Radix-2 Cooley-Tukey FFT
// ---------------------------------------------------------------------------

/// Pure-Rust in-place radix-2 Cooley-Tukey FFT. `re.len()` and `im.len()` must be equal and a power of 2.
pub fn fft_radix2(re: &mut [f32], im: &mut [f32]) -> Result<(), WebAudioError> {
    let n = re.len();
    if n != im.len() || !n.is_power_of_two() || n == 0 {
        return Err(WebAudioError::InvalidParameter(
            "FFT size must be a non-zero power of 2 with equal re/im lengths".into(),
        ));
    }

    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterfly stages
    let mut len = 2usize;
    while len <= n {
        let half = len / 2;
        let angle = -TAU / (len as f32);
        let w_len_re = angle.cos();
        let w_len_im = angle.sin();

        let mut start = 0;
        while start < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for k in 0..half {
                let u_idx = start + k;
                let v_idx = u_idx + half;
                let t_re = re[v_idx] * w_re - im[v_idx] * w_im;
                let t_im = re[v_idx] * w_im + im[v_idx] * w_re;
                re[v_idx] = re[u_idx] - t_re;
                im[v_idx] = im[u_idx] - t_im;
                re[u_idx] += t_re;
                im[u_idx] += t_im;

                let next_w_re = w_re * w_len_re - w_im * w_len_im;
                w_im = w_re * w_len_im + w_im * w_len_re;
                w_re = next_w_re;
            }
            start += len;
        }
        len <<= 1;
    }

    Ok(())
}

/// W3C `AnalyserNode` with Blackman windowing, radix-2 FFT, and dB frequency bins.
#[derive(Debug, Clone)]
pub struct AnalyserNode {
    fft_size: usize,
    pub min_decibels: f32,
    pub max_decibels: f32,
    pub smoothing_time_constant: f32,
    time_ring: Vec<f32>,
    write_pos: usize,
    prev_magnitudes: Vec<f32>,
}

impl AnalyserNode {
    #[must_use]
    pub fn new() -> Self {
        let fft_size = 2048;
        Self {
            fft_size,
            min_decibels: -100.0,
            max_decibels: -30.0,
            smoothing_time_constant: 0.8,
            time_ring: vec![0.0; 32_768],
            write_pos: 0,
            prev_magnitudes: vec![0.0; fft_size / 2],
        }
    }

    #[must_use]
    pub fn fft_size(&self) -> usize {
        self.fft_size
    }

    pub fn set_fft_size(&mut self, fft_size: usize) -> Result<(), WebAudioError> {
        if !(32..=32_768).contains(&fft_size) || !fft_size.is_power_of_two() {
            return Err(WebAudioError::InvalidParameter(
                "fftSize must be a power of 2 in 32..=32768".into(),
            ));
        }
        self.fft_size = fft_size;
        self.prev_magnitudes = vec![0.0; fft_size / 2];
        Ok(())
    }

    #[must_use]
    pub fn frequency_bin_count(&self) -> usize {
        self.fft_size / 2
    }

    /// Pass-through processing that records mono-downmixed samples into the ring buffer.
    pub fn process(&mut self, input: &AudioBus, out: &mut AudioBus) {
        let n_ch = input.channels.len().max(1);
        let ring_len = self.time_ring.len();
        for i in 0..RENDER_QUANTUM_FRAMES {
            let mut sum = 0.0_f32;
            for ch in &input.channels {
                sum += ch[i];
            }
            self.time_ring[self.write_pos] = sum / (n_ch as f32);
            self.write_pos = (self.write_pos + 1) % ring_len;
        }
        let copy_ch = out.channels.len().min(input.channels.len());
        for c in 0..copy_ch {
            out.channels[c] = input.channels[c];
        }
    }

    /// Copies the most recent `fft_size` time-domain samples into `out`.
    pub fn get_float_time_domain_data(&self, out: &mut [f32]) {
        let ring_len = self.time_ring.len();
        let n = out.len().min(self.fft_size);
        let start = (self.write_pos + ring_len - self.fft_size) % ring_len;
        for (i, slot) in out.iter_mut().take(n).enumerate() {
            *slot = self.time_ring[(start + i) % ring_len];
        }
    }

    /// Copies the most recent `fft_size` time-domain samples quantized to `0..=255`.
    pub fn get_byte_time_domain_data(&self, out: &mut [u8]) {
        let mut floats = vec![0.0_f32; out.len().min(self.fft_size)];
        self.get_float_time_domain_data(&mut floats);
        for (dst, &s) in out.iter_mut().zip(&floats) {
            let scaled = 128.0 * (1.0 + s);
            *dst = scaled.round().clamp(0.0, 255.0) as u8;
        }
    }

    fn compute_fft_db(&mut self) -> Vec<f32> {
        let n = self.fft_size;
        let bins = n / 2;
        let mut re = vec![0.0_f32; n];
        let mut im = vec![0.0_f32; n];
        self.get_float_time_domain_data(&mut re);

        // Apply W3C Blackman window (alpha = 0.16)
        let alpha = 0.16_f32;
        let a0 = (1.0 - alpha) * 0.5;
        let a1 = 0.5;
        let a2 = alpha * 0.5;
        let denom = (n - 1).max(1) as f32;
        for (i, sample) in re.iter_mut().enumerate() {
            let frac = (i as f32) / denom;
            let w = a0 - a1 * (TAU * frac).cos() + a2 * (2.0 * TAU * frac).cos();
            *sample *= w;
        }

        let _ = fft_radix2(&mut re, &mut im);
        let inv_n = 1.0 / (n as f32);
        let k = self.smoothing_time_constant.clamp(0.0, 1.0);
        let mut dbs = vec![self.min_decibels; bins];

        for i in 0..bins {
            let mag = (re[i] * re[i] + im[i] * im[i]).sqrt() * inv_n;
            let smoothed = k * self.prev_magnitudes[i] + (1.0 - k) * mag;
            self.prev_magnitudes[i] = smoothed;
            dbs[i] = if smoothed > 1e-12 {
                20.0 * smoothed.log10()
            } else {
                -240.0
            };
        }
        dbs
    }

    /// Computes normalized dB magnitude spectrum into `out` (up to `frequency_bin_count()`).
    pub fn get_float_frequency_data(&mut self, out: &mut [f32]) {
        let dbs = self.compute_fft_db();
        let n = out.len().min(dbs.len());
        out[..n].copy_from_slice(&dbs[..n]);
    }

    /// Maps dB magnitude spectrum into `[0, 255]` using `min_decibels` and `max_decibels`.
    pub fn get_byte_frequency_data(&mut self, out: &mut [u8]) {
        let dbs = self.compute_fft_db();
        let span = (self.max_decibels - self.min_decibels).max(1e-6);
        let n = out.len().min(dbs.len());
        for i in 0..n {
            let norm = (dbs[i] - self.min_decibels) / span;
            out[i] = (norm * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

impl Default for AnalyserNode {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Audio Graph & Contexts
// ---------------------------------------------------------------------------

/// Polymorphic node storage inside `AudioContext` / `OfflineAudioContext`.
#[derive(Debug, Clone)]
pub enum AudioNodeKind {
    Destination,
    Oscillator(OscillatorNode),
    BufferSource(AudioBufferSourceNode),
    Gain(GainNode),
    BiquadFilter(BiquadFilterNode),
    Delay(DelayNode),
    StereoPanner(StereoPannerNode),
    DynamicsCompressor(DynamicsCompressorNode),
    Analyser(AnalyserNode),
}

#[derive(Debug, Clone)]
struct GraphNode {
    kind: AudioNodeKind,
    inputs: Vec<NodeId>,
    outputs: Vec<NodeId>,
    bus: AudioBus,
}

/// Core 128-sample-quantum audio graph engine shared by `AudioContext` and `OfflineAudioContext`.
#[derive(Debug, Clone)]
pub struct AudioGraph {
    sample_rate: f32,
    num_channels: usize,
    current_frame: u64,
    destination_id: NodeId,
    nodes: HashMap<NodeId, GraphNode>,
    next_id: usize,
}

impl AudioGraph {
    #[must_use]
    pub fn new(sample_rate: f32, num_channels: usize) -> Self {
        let dest = NodeId(0);
        let mut nodes = HashMap::new();
        nodes.insert(
            dest,
            GraphNode {
                kind: AudioNodeKind::Destination,
                inputs: Vec::new(),
                outputs: Vec::new(),
                bus: AudioBus::new(num_channels),
            },
        );
        Self {
            sample_rate,
            num_channels: num_channels.max(1),
            current_frame: 0,
            destination_id: dest,
            nodes,
            next_id: 1,
        }
    }

    #[must_use]
    pub fn destination(&self) -> NodeId {
        self.destination_id
    }

    #[must_use]
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    #[must_use]
    pub fn current_time(&self) -> f64 {
        (self.current_frame as f64) / f64::from(self.sample_rate)
    }

    pub fn insert_node(&mut self, kind: AudioNodeKind) -> NodeId {
        let id = NodeId(self.next_id);
        self.next_id += 1;
        self.nodes.insert(
            id,
            GraphNode {
                kind,
                inputs: Vec::new(),
                outputs: Vec::new(),
                bus: AudioBus::new(self.num_channels),
            },
        );
        id
    }

    pub fn node(&self, id: NodeId) -> Result<&AudioNodeKind, WebAudioError> {
        self.nodes
            .get(&id)
            .map(|n| &n.kind)
            .ok_or(WebAudioError::NodeNotFound(id))
    }

    pub fn node_mut(&mut self, id: NodeId) -> Result<&mut AudioNodeKind, WebAudioError> {
        self.nodes
            .get_mut(&id)
            .map(|n| &mut n.kind)
            .ok_or(WebAudioError::NodeNotFound(id))
    }

    /// Connects `src` -> `dst`, rejecting cycles.
    pub fn connect(&mut self, src: NodeId, dst: NodeId) -> Result<(), WebAudioError> {
        if !self.nodes.contains_key(&src) {
            return Err(WebAudioError::NodeNotFound(src));
        }
        if !self.nodes.contains_key(&dst) {
            return Err(WebAudioError::NodeNotFound(dst));
        }
        if src == dst || self.would_create_cycle(src, dst) {
            return Err(WebAudioError::CycleDetected);
        }
        if let Some(s) = self.nodes.get_mut(&src)
            && !s.outputs.contains(&dst)
        {
            s.outputs.push(dst);
        }
        if let Some(d) = self.nodes.get_mut(&dst)
            && !d.inputs.contains(&src)
        {
            d.inputs.push(src);
        }
        Ok(())
    }

    pub fn disconnect(&mut self, src: NodeId, dst: NodeId) -> Result<(), WebAudioError> {
        if !self.nodes.contains_key(&src) {
            return Err(WebAudioError::NodeNotFound(src));
        }
        if let Some(s) = self.nodes.get_mut(&src) {
            s.outputs.retain(|&id| id != dst);
        }
        if let Some(d) = self.nodes.get_mut(&dst) {
            d.inputs.retain(|&id| id != src);
        }
        Ok(())
    }

    pub fn disconnect_all(&mut self, src: NodeId) -> Result<(), WebAudioError> {
        let outputs = self
            .nodes
            .get(&src)
            .ok_or(WebAudioError::NodeNotFound(src))?
            .outputs
            .clone();
        for dst in outputs {
            if let Some(d) = self.nodes.get_mut(&dst) {
                d.inputs.retain(|&id| id != src);
            }
        }
        if let Some(s) = self.nodes.get_mut(&src) {
            s.outputs.clear();
        }
        Ok(())
    }

    fn would_create_cycle(&self, src: NodeId, dst: NodeId) -> bool {
        // Adding edge src -> dst creates a cycle iff src is reachable from dst.
        let mut stack = vec![dst];
        let mut visited = HashSet::new();
        while let Some(curr) = stack.pop() {
            if curr == src {
                return true;
            }
            if visited.insert(curr)
                && let Some(node) = self.nodes.get(&curr)
            {
                stack.extend(node.outputs.iter().copied());
            }
        }
        false
    }

    fn topological_order(&self) -> Vec<NodeId> {
        let mut in_degree: HashMap<NodeId, usize> =
            self.nodes.iter().map(|(&id, n)| (id, n.inputs.len())).collect();
        let mut queue: VecDeque<NodeId> = in_degree
            .iter()
            .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
            .collect();
        let mut order = Vec::with_capacity(self.nodes.len());

        while let Some(id) = queue.pop_front() {
            order.push(id);
            if let Some(node) = self.nodes.get(&id) {
                for &out_id in &node.outputs {
                    if let Some(deg) = in_degree.get_mut(&out_id) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            queue.push_back(out_id);
                        }
                    }
                }
            }
        }
        order
    }

    /// Renders a single 128-frame quantum and returns the destination bus channels.
    pub fn render_quantum(&mut self) -> Vec<[f32; RENDER_QUANTUM_FRAMES]> {
        let start_time = self.current_time();
        let sr = self.sample_rate;
        let order = self.topological_order();

        for id in order {
            let input_ids = self
                .nodes
                .get(&id)
                .map(|n| n.inputs.clone())
                .unwrap_or_default();

            let mut summed_input = AudioBus::new(self.num_channels);
            for in_id in input_ids {
                if let Some(in_node) = self.nodes.get(&in_id) {
                    summed_input.sum_from(&in_node.bus);
                }
            }

            if let Some(node) = self.nodes.get_mut(&id) {
                node.bus.clear();
                match &mut node.kind {
                    AudioNodeKind::Destination => {
                        node.bus.sum_from(&summed_input);
                    }
                    AudioNodeKind::Oscillator(osc) => osc.process(start_time, sr, &mut node.bus),
                    AudioNodeKind::BufferSource(src) => src.process(start_time, sr, &mut node.bus),
                    AudioNodeKind::Gain(gain) => {
                        gain.process(start_time, sr, &summed_input, &mut node.bus);
                    }
                    AudioNodeKind::BiquadFilter(flt) => {
                        flt.process(start_time, sr, &summed_input, &mut node.bus);
                    }
                    AudioNodeKind::Delay(dly) => {
                        dly.process(start_time, sr, &summed_input, &mut node.bus);
                    }
                    AudioNodeKind::StereoPanner(pan) => {
                        pan.process(start_time, sr, &summed_input, &mut node.bus);
                    }
                    AudioNodeKind::DynamicsCompressor(comp) => {
                        comp.process(start_time, sr, &summed_input, &mut node.bus);
                    }
                    AudioNodeKind::Analyser(an) => an.process(&summed_input, &mut node.bus),
                }
            }
        }

        self.current_frame += RENDER_QUANTUM_FRAMES as u64;
        self.nodes
            .get(&self.destination_id)
            .map(|n| n.bus.channels.clone())
            .unwrap_or_default()
    }
}

/// Real-time W3C `AudioContext`.
#[derive(Debug, Clone)]
pub struct AudioContext {
    state: AudioContextState,
    graph: AudioGraph,
}

impl AudioContext {
    #[must_use]
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            DEFAULT_SAMPLE_RATE
        };
        Self {
            state: AudioContextState::Suspended,
            graph: AudioGraph::new(sr, 2),
        }
    }

    #[must_use]
    pub fn state(&self) -> AudioContextState {
        self.state
    }

    #[must_use]
    pub fn sample_rate(&self) -> f32 {
        self.graph.sample_rate()
    }

    #[must_use]
    pub fn current_time(&self) -> f64 {
        self.graph.current_time()
    }

    #[must_use]
    pub fn destination(&self) -> NodeId {
        self.graph.destination()
    }

    pub fn resume(&mut self) -> Result<(), WebAudioError> {
        if self.state == AudioContextState::Closed {
            return Err(WebAudioError::InvalidState(
                "cannot resume closed AudioContext".into(),
            ));
        }
        self.state = AudioContextState::Running;
        Ok(())
    }

    pub fn suspend(&mut self) -> Result<(), WebAudioError> {
        if self.state == AudioContextState::Closed {
            return Err(WebAudioError::InvalidState(
                "cannot suspend closed AudioContext".into(),
            ));
        }
        self.state = AudioContextState::Suspended;
        Ok(())
    }

    pub fn close(&mut self) {
        self.state = AudioContextState::Closed;
    }

    pub fn create_oscillator(&mut self) -> NodeId {
        let sr = self.graph.sample_rate();
        self.graph
            .insert_node(AudioNodeKind::Oscillator(OscillatorNode::new(sr)))
    }

    pub fn create_buffer_source(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::BufferSource(AudioBufferSourceNode::new()))
    }

    pub fn create_gain(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::Gain(GainNode::new()))
    }

    pub fn create_biquad_filter(&mut self) -> NodeId {
        let sr = self.graph.sample_rate();
        self.graph
            .insert_node(AudioNodeKind::BiquadFilter(BiquadFilterNode::new(sr)))
    }

    pub fn create_delay(&mut self, max_delay_time: f64) -> Result<NodeId, WebAudioError> {
        let sr = self.graph.sample_rate();
        let node = DelayNode::new(sr, max_delay_time)?;
        Ok(self.graph.insert_node(AudioNodeKind::Delay(node)))
    }

    pub fn create_stereo_panner(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::StereoPanner(StereoPannerNode::new()))
    }

    pub fn create_dynamics_compressor(&mut self) -> NodeId {
        self.graph.insert_node(AudioNodeKind::DynamicsCompressor(
            DynamicsCompressorNode::new(),
        ))
    }

    pub fn create_analyser(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::Analyser(AnalyserNode::new()))
    }

    pub fn connect(&mut self, src: NodeId, dst: NodeId) -> Result<(), WebAudioError> {
        self.graph.connect(src, dst)
    }

    pub fn disconnect(&mut self, src: NodeId, dst: NodeId) -> Result<(), WebAudioError> {
        self.graph.disconnect(src, dst)
    }

    pub fn node(&self, id: NodeId) -> Result<&AudioNodeKind, WebAudioError> {
        self.graph.node(id)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Result<&mut AudioNodeKind, WebAudioError> {
        self.graph.node_mut(id)
    }

    /// Renders a single 128-frame quantum when `Running`, or silence when `Suspended`.
    pub fn render_quantum(&mut self) -> Result<Vec<[f32; RENDER_QUANTUM_FRAMES]>, WebAudioError> {
        if self.state == AudioContextState::Closed {
            return Err(WebAudioError::InvalidState(
                "cannot render closed AudioContext".into(),
            ));
        }
        if self.state == AudioContextState::Suspended {
            return Ok(vec![[0.0; RENDER_QUANTUM_FRAMES]; 2]);
        }
        Ok(self.graph.render_quantum())
    }
}

/// Offline W3C `OfflineAudioContext` for deterministic faster-than-real-time rendering.
#[derive(Debug, Clone)]
pub struct OfflineAudioContext {
    number_of_channels: usize,
    length: usize,
    rendered: bool,
    graph: AudioGraph,
}

impl OfflineAudioContext {
    pub fn new(
        number_of_channels: usize,
        length: usize,
        sample_rate: f32,
    ) -> Result<Self, WebAudioError> {
        if number_of_channels == 0 || number_of_channels > 32 {
            return Err(WebAudioError::InvalidParameter(
                "numberOfChannels must be in 1..=32".into(),
            ));
        }
        if length == 0 || !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(WebAudioError::InvalidParameter(
                "length must be > 0 and sampleRate must be positive finite".into(),
            ));
        }
        Ok(Self {
            number_of_channels,
            length,
            rendered: false,
            graph: AudioGraph::new(sample_rate, number_of_channels),
        })
    }

    #[must_use]
    pub fn length(&self) -> usize {
        self.length
    }

    #[must_use]
    pub fn sample_rate(&self) -> f32 {
        self.graph.sample_rate()
    }

    #[must_use]
    pub fn destination(&self) -> NodeId {
        self.graph.destination()
    }

    pub fn create_oscillator(&mut self) -> NodeId {
        let sr = self.graph.sample_rate();
        self.graph
            .insert_node(AudioNodeKind::Oscillator(OscillatorNode::new(sr)))
    }

    pub fn create_buffer_source(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::BufferSource(AudioBufferSourceNode::new()))
    }

    pub fn create_gain(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::Gain(GainNode::new()))
    }

    pub fn create_biquad_filter(&mut self) -> NodeId {
        let sr = self.graph.sample_rate();
        self.graph
            .insert_node(AudioNodeKind::BiquadFilter(BiquadFilterNode::new(sr)))
    }

    pub fn create_delay(&mut self, max_delay_time: f64) -> Result<NodeId, WebAudioError> {
        let sr = self.graph.sample_rate();
        let node = DelayNode::new(sr, max_delay_time)?;
        Ok(self.graph.insert_node(AudioNodeKind::Delay(node)))
    }

    pub fn create_stereo_panner(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::StereoPanner(StereoPannerNode::new()))
    }

    pub fn create_dynamics_compressor(&mut self) -> NodeId {
        self.graph.insert_node(AudioNodeKind::DynamicsCompressor(
            DynamicsCompressorNode::new(),
        ))
    }

    pub fn create_analyser(&mut self) -> NodeId {
        self.graph
            .insert_node(AudioNodeKind::Analyser(AnalyserNode::new()))
    }

    pub fn connect(&mut self, src: NodeId, dst: NodeId) -> Result<(), WebAudioError> {
        self.graph.connect(src, dst)
    }

    pub fn node(&self, id: NodeId) -> Result<&AudioNodeKind, WebAudioError> {
        self.graph.node(id)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Result<&mut AudioNodeKind, WebAudioError> {
        self.graph.node_mut(id)
    }

    /// Renders all `length` frames in 128-sample quanta and returns the resulting `AudioBuffer`.
    pub fn start_rendering(&mut self) -> Result<AudioBuffer, WebAudioError> {
        if self.rendered {
            return Err(WebAudioError::InvalidState(
                "OfflineAudioContext::start_rendering may only be called once".into(),
            ));
        }
        self.rendered = true;
        let mut channels = vec![Vec::with_capacity(self.length); self.number_of_channels];
        let mut remaining = self.length;
        while remaining > 0 {
            let block = self.graph.render_quantum();
            let take = remaining.min(RENDER_QUANTUM_FRAMES);
            for (c, ch_out) in channels.iter_mut().enumerate() {
                if let Some(src) = block.get(c) {
                    ch_out.extend_from_slice(&src[..take]);
                } else {
                    ch_out.extend(std::iter::repeat_n(0.0, take));
                }
            }
            remaining -= take;
        }
        AudioBuffer::from_channels(channels, self.graph.sample_rate())
    }
}

// ---------------------------------------------------------------------------
// W3C MediaSession API
// ---------------------------------------------------------------------------

/// `MediaSessionPlaybackState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaPlaybackState {
    #[default]
    None,
    Paused,
    Playing,
}

/// Artwork entry for `MediaMetadata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaImage {
    pub src: String,
    pub sizes: String,
    pub mime_type: String,
}

/// `MediaMetadata` displayed by OS media controls.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork: Vec<MediaImage>,
}

/// `MediaPositionState` for OS scrubbers and lock-screen timelines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaPositionState {
    pub duration: f64,
    pub playback_rate: f64,
    pub position: f64,
}

impl MediaPositionState {
    pub fn new(duration: f64, playback_rate: f64, position: f64) -> Result<Self, WebAudioError> {
        if !duration.is_finite()
            || duration < 0.0
            || !playback_rate.is_finite()
            || !position.is_finite()
            || position < 0.0
            || position > duration
        {
            return Err(WebAudioError::InvalidParameter(
                "invalid MediaPositionState values".into(),
            ));
        }
        Ok(Self {
            duration,
            playback_rate,
            position,
        })
    }

    /// Extrapolates the playback position after `elapsed_secs`.
    #[must_use]
    pub fn position_at(&self, elapsed_secs: f64) -> f64 {
        (self.position + self.playback_rate * elapsed_secs.max(0.0)).clamp(0.0, self.duration)
    }
}

/// `MediaSessionAction` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaSessionAction {
    Play,
    Pause,
    SeekBackward,
    SeekForward,
    PreviousTrack,
    NextTrack,
    SkipAd,
    Stop,
    SeekTo,
}

/// Details passed when dispatching a `MediaSessionAction`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaSessionActionDetails {
    pub action: MediaSessionAction,
    pub seek_offset: Option<f64>,
    pub seek_time: Option<f64>,
    pub fast_seek: bool,
}

impl MediaSessionActionDetails {
    #[must_use]
    pub fn simple(action: MediaSessionAction) -> Self {
        Self {
            action,
            seek_offset: None,
            seek_time: None,
            fast_seek: false,
        }
    }
}

/// W3C `MediaSession` controller managing metadata, playback state, position, and action handlers.
#[derive(Debug, Clone, Default)]
pub struct MediaSession {
    pub metadata: Option<MediaMetadata>,
    pub playback_state: MediaPlaybackState,
    position_state: Option<MediaPositionState>,
    registered_actions: HashSet<MediaSessionAction>,
    pending_events: VecDeque<MediaSessionActionDetails>,
    microphone_active: bool,
    camera_active: bool,
}

impl MediaSession {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_metadata(&mut self, metadata: Option<MediaMetadata>) {
        self.metadata = metadata;
    }

    pub fn set_playback_state(&mut self, state: MediaPlaybackState) {
        self.playback_state = state;
    }

    pub fn set_position_state(
        &mut self,
        state: Option<MediaPositionState>,
    ) -> Result<(), WebAudioError> {
        if let Some(s) = state {
            // Re-validate in case constructed directly
            let _ = MediaPositionState::new(s.duration, s.playback_rate, s.position)?;
        }
        self.position_state = state;
        Ok(())
    }

    #[must_use]
    pub fn position_state(&self) -> Option<MediaPositionState> {
        self.position_state
    }

    /// Registers or unregisters an action handler.
    pub fn set_action_handler(&mut self, action: MediaSessionAction, enabled: bool) {
        if enabled {
            self.registered_actions.insert(action);
        } else {
            self.registered_actions.remove(&action);
        }
    }

    #[must_use]
    pub fn has_action_handler(&self, action: MediaSessionAction) -> bool {
        self.registered_actions.contains(&action)
    }

    /// Dispatches an OS/hardware media action if a handler is registered.
    pub fn dispatch_action(&mut self, details: MediaSessionActionDetails) -> bool {
        if self.registered_actions.contains(&details.action) {
            self.pending_events.push_back(details);
            true
        } else {
            false
        }
    }

    /// Drains pending dispatched actions for the JS/host event loop.
    pub fn drain_actions(&mut self) -> Vec<MediaSessionActionDetails> {
        self.pending_events.drain(..).collect()
    }

    pub fn set_microphone_active(&mut self, active: bool) {
        self.microphone_active = active;
    }

    pub fn set_camera_active(&mut self, active: bool) {
        self.camera_active = active;
    }

    #[must_use]
    pub fn microphone_active(&self) -> bool {
        self.microphone_active
    }

    #[must_use]
    pub fn camera_active(&self) -> bool {
        self.camera_active
    }
}

// ---------------------------------------------------------------------------
// Picture-in-Picture (PiP) State Controller
// ---------------------------------------------------------------------------

/// `PictureInPictureWindow` dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureInPictureWindow {
    pub width: u32,
    pub height: u32,
}

/// Lifecycle state of a Picture-in-Picture session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PictureInPictureState {
    #[default]
    Inactive,
    Entering,
    Active,
    Exiting,
}

/// Controller for W3C Picture-in-Picture state transitions and window geometry.
#[derive(Debug, Clone, Default)]
pub struct PictureInPictureController {
    state: PictureInPictureState,
    window: Option<PictureInPictureWindow>,
    pub auto_pip_enabled: bool,
    disable_pip: bool,
}

impl PictureInPictureController {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn state(&self) -> PictureInPictureState {
        self.state
    }

    #[must_use]
    pub fn window(&self) -> Option<PictureInPictureWindow> {
        self.window
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.state == PictureInPictureState::Active
    }

    pub fn set_disable_picture_in_picture(&mut self, disabled: bool) {
        self.disable_pip = disabled;
    }

    pub fn request_picture_in_picture(&mut self) -> Result<(), WebAudioError> {
        if self.disable_pip {
            return Err(WebAudioError::InvalidState(
                "disablePictureInPicture is set".into(),
            ));
        }
        if self.state != PictureInPictureState::Inactive {
            return Err(WebAudioError::InvalidState(
                "PiP session already active or transitioning".into(),
            ));
        }
        self.state = PictureInPictureState::Entering;
        Ok(())
    }

    pub fn complete_enter(&mut self, width: u32, height: u32) -> Result<(), WebAudioError> {
        if self.state != PictureInPictureState::Entering {
            return Err(WebAudioError::InvalidState(
                "PiP is not in Entering state".into(),
            ));
        }
        self.state = PictureInPictureState::Active;
        self.window = Some(PictureInPictureWindow {
            width: width.max(1),
            height: height.max(1),
        });
        Ok(())
    }

    pub fn resize_window(&mut self, width: u32, height: u32) -> Result<(), WebAudioError> {
        if self.state != PictureInPictureState::Active {
            return Err(WebAudioError::InvalidState("PiP is not Active".into()));
        }
        self.window = Some(PictureInPictureWindow {
            width: width.max(1),
            height: height.max(1),
        });
        Ok(())
    }

    pub fn exit_picture_in_picture(&mut self) -> Result<(), WebAudioError> {
        if self.state != PictureInPictureState::Active {
            return Err(WebAudioError::InvalidState("PiP is not Active".into()));
        }
        self.state = PictureInPictureState::Exiting;
        Ok(())
    }

    pub fn complete_exit(&mut self) -> Result<(), WebAudioError> {
        if self.state != PictureInPictureState::Exiting
            && self.state != PictureInPictureState::Entering
        {
            return Err(WebAudioError::InvalidState(
                "PiP is not in Exiting or Entering state".into(),
            ));
        }
        self.state = PictureInPictureState::Inactive;
        self.window = None;
        Ok(())
    }
}
