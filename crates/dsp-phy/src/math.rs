//! f64 math shim: intrinsics on std, libm on no_std.
//! Hot per-sample DSP paths do NOT use this (pure integer); this is for
//! template building and estimation only.

#[cfg(feature = "std")]
pub(crate) mod f {
    pub fn sqrt(x: f64) -> f64 {
        x.sqrt()
    }
    pub fn sin(x: f64) -> f64 {
        x.sin()
    }
    pub fn cos(x: f64) -> f64 {
        x.cos()
    }
    pub fn atan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }
}

#[cfg(all(not(feature = "std"), feature = "libm"))]
pub(crate) mod f {
    pub use libm::atan2;
    pub use libm::cos;
    pub use libm::sin;
    pub use libm::sqrt;
}

#[cfg(feature = "std")]
pub(crate) use std::f64::consts::{FRAC_PI_2, PI};

#[cfg(all(not(feature = "std"), feature = "libm"))]
pub(crate) mod consts {
    // libm has no constant exports; these are the exact f64 values of
    // PI and PI/2 (not approximations).
    pub(crate) const PI: f64 = 3.141_592_653_589_793_238_462_643_383_279_502_88;
    pub(crate) const FRAC_PI_2: f64 = 1.570_796_326_794_896_619_231_321_691_639_75;
}
#[cfg(all(not(feature = "std"), feature = "libm"))]
pub(crate) use consts::{FRAC_PI_2, PI};
