// SPDX-License-Identifier: AGPL-3.0-only
//! Open network compiler for the Qualcomm NPU230 (SM8250).
//!
//! Written only from `docs/npu-network-format.md`, see README.md. Give a
//! [`Graph`] to [`compile`]; the result has the network, the constants and the
//! patch list. [`reference`] computes the same graph in software and `drm` runs
//! it through the kernel driver.

pub mod check;
pub mod drm;
pub mod emit;
pub mod few;
pub mod graph;
pub mod lower;
pub mod lut;
pub mod network;
pub mod plan;
pub mod quant;
pub mod reference;
pub mod tensor;
pub mod text;
pub mod tflite;
pub mod tile;
mod uapi;

pub use graph::{Bias, Graph, Input, Layer, LutFunc, LutSegment, Op, Padding, Range};
pub use lower::{Lowered, lower};
pub use network::{Compiled, compile, compile_with};
pub use plan::{LayerPlan, Schedule};

/// A graph that cannot be compiled, or a device call that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Return an [`Error`] with a formatted message.
#[macro_export]
macro_rules! fail {
    ($($t:tt)*) => { return Err($crate::Error(format!($($t)*))) };
}

/// a / b, rounded up.
pub(crate) fn up(a: u32, b: u32) -> u32 {
    a.div_ceil(b)
}
