//! The "LowPass Filter" of `Win32\Lowpass.flt` (MSS pipeline filter, same file in both games), built in.
//!
//! Original (analysis: Ghidra project FLT, `work/re/ghidra/out/flt_fn.txt`): 2-pole Butterworth low-pass per sample,
//! run on the sample's contribution to the mix (after volume and pan), one state per output channel.
//! - Coefficients (`FLTSMP_open_sample` 0x241011c0, `FLTSMP_set_sample_preference` 0x24101520):
//!   C = 1 / tan(pi * fc / rate), a0 = 1 / (1 + sqrt2 * C + C^2), a1 = 2 a0, a2 = a0, b1 = 2 (1 - C^2) a0,
//!   b2 = (1 - sqrt2 * C + C^2) a0; y = a0 x + a1 x1 + a2 x2 - b1 y1 - b2 y2.
//! - Cutoff at open: 100 Hz. Preference "Lowpass Cutoff" (float, Hz): above rate / 2 - 1 -> rate / 2 - 1; below
//!   20 -> 20. The games set 400 Hz.
//! - y1 is stored with +1e-10 (denormal guard); the output is y rounded.

/// Name of the filter provider (`AIL_enumerate_filters`); the games compare it.
pub const NAME: &[u8] = b"LowPass Filter\0";
/// The one sample attribute / preference.
pub const CUTOFF_NAME: &[u8] = b"Lowpass Cutoff\0";
pub const DEFAULT_CUTOFF: f32 = 100.0;

/// `RIB_INTERFACE_ENTRY` of `AIL_enumerate_filter_sample_attributes` (16 bytes on x86): type, name, token,
/// subtype.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AttributeEntry {
    pub ty: u32,
    pub name: *const u8,
    pub token: usize,
    pub subtype: u32,
}

/// `RIB_ATTRIBUTE`, `RIB_FLOAT`.
pub const ATTRIBUTE: u32 = 1;
pub const FLOAT: u32 = 4;

impl AttributeEntry {
    /// The one attribute: "Lowpass Cutoff", float.
    pub fn cutoff() -> Self {
        Self { ty: ATTRIBUTE, name: CUTOFF_NAME.as_ptr(), token: 0, subtype: FLOAT }
    }
}
const MIN_CUTOFF: f32 = 20.0;
const GUARD: f32 = 1e-10;

/// Filter state of one sample.
#[derive(Clone, Debug)]
pub struct Lowpass {
    pub cutoff: f32,
    rate: f32,
    a0: f32,
    a1: f32,
    a2: f32,
    b1: f32,
    b2: f32,
    /// Per channel: x1, x2, y1, y2.
    hist: [[f32; 4]; 2],
}

impl Lowpass {
    /// `FLTSMP_open_sample`: cutoff 100 Hz at the driver rate.
    pub fn new(rate: u32) -> Self {
        let rate = rate.max(1) as f32;
        let mut f =
            Self { cutoff: DEFAULT_CUTOFF, rate, a0: 0.0, a1: 0.0, a2: 0.0, b1: 0.0, b2: 0.0, hist: [[0.0; 4]; 2] };
        f.coefficients();
        f
    }

    fn coefficients(&mut self) {
        let c = 1.0 / (core::f64::consts::PI * f64::from(self.cutoff) / f64::from(self.rate)).tan();
        let s2 = core::f64::consts::SQRT_2;
        let a0 = 1.0 / ((s2 + c) * c + 1.0);
        self.a0 = a0 as f32;
        self.a1 = (a0 + a0) as f32;
        self.a2 = a0 as f32;
        let b1 = (1.0 - c * c) * a0;
        self.b1 = (b1 + b1) as f32;
        self.b2 = ((1.0 - s2 * c + c * c) * a0) as f32;
    }

    /// "Lowpass Cutoff" preference; returns the previous value.
    pub fn set_cutoff(&mut self, hz: f32) -> f32 {
        let previous = self.cutoff;
        let top = self.rate * 0.5 - 1.0;
        self.cutoff = if hz > top {
            top
        } else if hz < MIN_CUTOFF || hz.is_nan() {
            MIN_CUTOFF
        } else {
            hz
        };
        self.coefficients();
        previous
    }

    /// One sample of channel `ch` (0 / 1).
    pub fn process(&mut self, ch: usize, x: f32) -> f32 {
        let h = &mut self.hist[ch & 1];
        let y = self.a0 * x + self.a1 * h[0] + self.a2 * h[1] - self.b1 * h[2] - self.b2 * h[3];
        h[1] = h[0];
        h[0] = x;
        h[3] = h[2];
        h[2] = y + GUARD;
        y.round()
    }
}
